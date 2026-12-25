use crate::app::compress::Coding;
use crate::app::constants::{
    DESCRIPTORS, KILOBYTE, LATENCY_BUCKETS, LIMITS, MICROS_PER_SECOND, NANOS_PER_SECOND,
    OPEN_FILES_KEY, REJECTIONS, RESIDENT_KEY, STATUS, TASK_NAME, TASK_SCHEDULE, TASKS,
};
#[cfg(feature = "head")]
use crate::app::head::Head;
#[cfg(feature = "head")]
use crate::app::methods::HOOKS;
use crate::app::pool::{Node, mean, now};
use crate::app::stats::{Histogram, Stats, views};
use crate::app::types::Backend;
use crate::app::worker::Worker;
use std::collections::BTreeMap;
use std::fmt::Display;
use std::fs::{read_dir, read_to_string};
use std::sync::atomic::{AtomicU64, Ordering};

const COUNTER: &str = "counter";
const GAUGE: &str = "gauge";
const HISTOGRAM: &str = "histogram";
const INFINITE: &str = "+Inf";
const REQUEST_SECONDS: &str = "router_request_seconds";
const NODE_SECONDS: &str = "router_node_seconds";

type Family<T> = (
    &'static str,
    &'static str,
    &'static str,
    fn(&T) -> &AtomicU64,
);

type Mean = (&'static str, &'static str, fn(&Node, u64) -> Option<f64>);

struct Page(String);

pub fn page(worker: &Worker) -> String {
    let mut page = Page(String::new());
    page.work(worker);
    page.workers(worker.stats);
    page.nodes(worker);
    #[cfg(feature = "head")]
    if let Some(head) = worker.head {
        page.head(worker, head);
    }
    page.threads();
    page.process();
    page.0
}

impl Page {
    fn family(&mut self, name: &str, kind: &str, help: &str) {
        self.0
            .push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
    }

    fn sample(&mut self, name: &str, labels: &str, value: impl Display) {
        let labels = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{labels}}}")
        };
        self.0.push_str(&format!("{name}{labels} {value}\n"));
    }

    fn single(&mut self, name: &str, kind: &str, help: &str, value: impl Display) {
        self.family(name, kind, help);
        self.sample(name, "", value);
    }

    fn histogram<'a>(
        &mut self,
        name: &str,
        labels: &str,
        parts: impl Iterator<Item = &'a Histogram>,
    ) {
        let (buckets, nanos) = Histogram::merge(parts);
        let total: u64 = buckets.iter().sum();
        if total == 0 {
            return;
        }
        let mut below = 0;
        for (index, count) in buckets.iter().enumerate() {
            below += count;
            let bound = if index + 1 < LATENCY_BUCKETS {
                ((1u64 << index) as f64 / MICROS_PER_SECOND).to_string()
            } else {
                INFINITE.to_string()
            };
            self.sample(
                &format!("{name}_bucket"),
                &format!("{labels},le=\"{bound}\""),
                below,
            );
        }
        self.sample(
            &format!("{name}_sum"),
            labels,
            nanos as f64 / NANOS_PER_SECOND as f64,
        );
        self.sample(&format!("{name}_count"), labels, total);
    }

    fn work(&mut self, worker: &Worker) {
        let stats = worker.stats;
        let total = |pick: fn(&Stats) -> &AtomicU64| {
            stats
                .iter()
                .map(|stats| pick(stats).load(Ordering::Relaxed))
                .sum::<u64>()
        };
        self.family(
            REQUEST_SECONDS,
            HISTOGRAM,
            "Time from the request head to the response head, by JSON-RPC method.",
        );
        for (index, method) in worker.table.labels.iter().enumerate() {
            self.histogram(
                REQUEST_SECONDS,
                &format!("method={method:?}"),
                stats.iter().map(|stats| &stats.methods[index]),
            );
        }
        self.single(
            "router_request_bytes_total",
            COUNTER,
            "Request body bytes received from clients.",
            total(|stats| &stats.received),
        );
        self.single(
            "router_response_bytes_total",
            COUNTER,
            "Response body bytes sent to clients, after compression.",
            total(|stats| &stats.sent),
        );
        self.family(
            "router_rejected_total",
            COUNTER,
            "Requests the router answered with an error status of its own.",
        );
        for (index, status) in REJECTIONS.iter().enumerate() {
            let rejected: u64 = stats
                .iter()
                .map(|stats| stats.rejected[index].load(Ordering::Relaxed))
                .sum();
            self.sample(
                "router_rejected_total",
                &format!("status=\"{}\"", status.as_u16()),
                rejected,
            );
        }
        self.family(
            "router_compressed_total",
            COUNTER,
            "Responses the router compressed itself, by coding.",
        );
        for coding in Coding::ALL {
            let packed: u64 = stats
                .iter()
                .map(|stats| stats.packed[coding as usize].load(Ordering::Relaxed))
                .sum();
            self.sample(
                "router_compressed_total",
                &format!("coding=\"{}\"", coding.name()),
                packed,
            );
        }
    }

    fn workers(&mut self, stats: &[Stats]) {
        let families: [Family<Stats>; 3] = [
            (
                "router_inflight_requests",
                GAUGE,
                "Requests being served, by worker.",
                |stats| &stats.active,
            ),
            (
                "router_client_connections",
                GAUGE,
                "Open client connections, by worker.",
                |stats| &stats.connections,
            ),
            (
                "router_accept_errors_total",
                COUNTER,
                "Client connections a worker failed to accept.",
                |stats| &stats.refused,
            ),
        ];
        for (name, kind, help, pick) in families {
            self.family(name, kind, help);
            for (worker, stats) in stats.iter().enumerate() {
                self.sample(
                    name,
                    &format!("worker=\"{worker}\""),
                    pick(stats).load(Ordering::Relaxed),
                );
            }
        }
    }

    fn nodes(&mut self, worker: &Worker) {
        let now = now();
        let nodes: Vec<(String, Vec<&Node>)> = Backend::ALL
            .iter()
            .zip(&worker.pools)
            .flat_map(|(backend, pool)| {
                pool.addresses().enumerate().map(|(index, address)| {
                    (
                        format!("backend=\"{}\",node={address:?}", backend.name()),
                        views(worker.stats, *backend, index).collect(),
                    )
                })
            })
            .collect();
        let families: [Family<Node>; 6] = [
            (
                "router_node_requests_total",
                COUNTER,
                "Requests sent to a node.",
                |node| &node.requests,
            ),
            (
                "router_node_failures_total",
                COUNTER,
                "Requests a node failed: no connection, a broken connection, or a 5xx or 429 answer.",
                |node| &node.failures,
            ),
            (
                "router_node_timeouts_total",
                COUNTER,
                "Requests a node did not start to answer in time.",
                |node| &node.timeouts,
            ),
            (
                "router_node_retries_total",
                COUNTER,
                "Requests a node never received and another node got instead.",
                |node| &node.retries,
            ),
            (
                "router_node_connects_total",
                COUNTER,
                "Connections opened to a node.",
                |node| &node.connects,
            ),
            (
                "router_node_pending",
                GAUGE,
                "Requests waiting for the response head of a node.",
                |node| &node.pending,
            ),
        ];
        for (name, kind, help, pick) in families {
            self.family(name, kind, help);
            for (labels, views) in &nodes {
                let total: u64 = views
                    .iter()
                    .map(|node| pick(node).load(Ordering::Relaxed))
                    .sum();
                self.sample(name, labels, total);
            }
        }
        self.family(
            "router_node_resting",
            GAUGE,
            "Workers that leave a node alone after a failure.",
        );
        for (labels, views) in &nodes {
            let resting = views.iter().filter(|node| node.resting(now)).count();
            self.sample("router_node_resting", labels, resting);
        }
        let means: [Mean; 2] = [
            (
                "router_node_latency_seconds",
                "Latency estimate of a node: the time to its response head, averaged over about one second. The mean over the workers that have one.",
                Node::latency,
            ),
            (
                "router_node_rating_seconds",
                "Rating the workers choose a node by: its latency estimate times its requests in flight plus one. Lower is better. The mean over the workers that have one.",
                Node::rating,
            ),
        ];
        for (name, help, pick) in means {
            self.family(name, GAUGE, help);
            for (labels, views) in &nodes {
                if let Some(value) = mean(views.iter().filter_map(|node| pick(node, now))) {
                    self.sample(name, labels, value / NANOS_PER_SECOND as f64);
                }
            }
        }
        self.family(
            NODE_SECONDS,
            HISTOGRAM,
            "Time from sending a request to a node until its response head.",
        );
        for (labels, views) in &nodes {
            self.histogram(NODE_SECONDS, labels, views.iter().map(|node| &node.waits));
        }
    }

    #[cfg(feature = "head")]
    fn head(&mut self, worker: &Worker, head: &Head) {
        let gauges = worker.gauges;
        self.family(
            "router_head_hits_total",
            COUNTER,
            "Answers given from the head cache, by method.",
        );
        for (method, hook) in HOOKS {
            let hits: u64 = worker
                .stats
                .iter()
                .map(|stats| stats.hits[*hook as usize].load(Ordering::Relaxed))
                .sum();
            self.sample(
                "router_head_hits_total",
                &format!("method=\"{method}\""),
                hits,
            );
        }
        let singles = [
            (
                "router_head_slot",
                GAUGE,
                "Newest slot in the head cache.",
                gauges.slot.load(Ordering::Relaxed),
            ),
            (
                "router_head_finalized_slot",
                GAUGE,
                "Newest finalized slot the stream reported.",
                gauges.finalized.load(Ordering::Relaxed),
            ),
            (
                "router_head_bytes",
                GAUGE,
                "Bytes of stored blocks.",
                gauges.bytes.load(Ordering::Relaxed),
            ),
            (
                "router_head_memo_bytes",
                GAUGE,
                "Bytes of finished getBlock answers kept for reuse.",
                gauges.memo.load(Ordering::Relaxed),
            ),
            (
                "router_head_memo_limit_bytes",
                GAUGE,
                "Limit for finished getBlock answers kept for reuse.",
                head.memo_limit,
            ),
            (
                "router_head_encoders",
                GAUGE,
                "Encoder threads.",
                head.threads as u64,
            ),
            (
                "router_head_encoders_busy",
                GAUGE,
                "Encoder threads at work.",
                head.busy() as u64,
            ),
            (
                "router_head_encoder_refusals_total",
                COUNTER,
                "Requests that went to a backend because every encoder thread was busy.",
                gauges.refusals.load(Ordering::Relaxed),
            ),
            (
                "router_head_streams_total",
                COUNTER,
                "Times the block stream was started.",
                gauges.streams.load(Ordering::Relaxed),
            ),
        ];
        for (name, kind, help, value) in singles {
            self.single(name, kind, help, value);
        }
    }

    fn threads(&mut self) {
        let mut usage: BTreeMap<String, [u64; 2]> = BTreeMap::new();
        for task in read_dir(TASKS).into_iter().flatten().flatten() {
            let (Ok(name), Ok(schedule)) = (
                read_to_string(task.path().join(TASK_NAME)),
                read_to_string(task.path().join(TASK_SCHEDULE)),
            ) else {
                continue;
            };
            let mut fields = schedule
                .split_whitespace()
                .map(|field| field.parse::<u64>().unwrap_or_default());
            for total in usage.entry(name.trim().to_string()).or_default() {
                *total += fields.next().unwrap_or_default();
            }
        }
        let families = [
            (
                "router_thread_cpu_seconds_total",
                "Time the threads of one name spent on a CPU.",
            ),
            (
                "router_thread_runqueue_seconds_total",
                "Time the threads of one name were ready to run and waited for a CPU.",
            ),
        ];
        for (column, (name, help)) in families.into_iter().enumerate() {
            self.family(name, COUNTER, help);
            for (thread, totals) in &usage {
                self.sample(
                    name,
                    &format!("thread={thread:?}"),
                    totals[column] as f64 / NANOS_PER_SECOND as f64,
                );
            }
        }
    }

    fn process(&mut self) {
        let value = |text: &str, key: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(key))
                .and_then(|rest| rest.split_whitespace().next()?.parse::<u64>().ok())
        };
        if let Some(kilobytes) = value(&read_to_string(STATUS).unwrap_or_default(), RESIDENT_KEY) {
            self.single(
                "process_resident_memory_bytes",
                GAUGE,
                "Resident memory of the process.",
                kilobytes * KILOBYTE,
            );
        }
        if let Ok(open) = read_dir(DESCRIPTORS) {
            self.single(
                "process_open_fds",
                GAUGE,
                "Open file descriptors.",
                open.count(),
            );
        }
        if let Some(limit) = value(&read_to_string(LIMITS).unwrap_or_default(), OPEN_FILES_KEY) {
            self.single(
                "process_max_fds",
                GAUGE,
                "Limit of open file descriptors.",
                limit,
            );
        }
    }
}
