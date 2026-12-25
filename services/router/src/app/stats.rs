use crate::app::compress::Coding;
use crate::app::config::Backends;
use crate::app::constants::{
    BUCKETS_PER_LINE, CACHE_LINE, LATENCY_BUCKETS, NANOS_PER_MICRO, REJECTIONS,
};
use crate::app::pool::{Node, Pool, mean, now};
use crate::app::types::{Backend, Hook};
use hyper::StatusCode;
use std::array::from_fn;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
#[repr(C, align(64))]
pub struct Stats {
    pub active: AtomicU64,
    pub received: AtomicU64,
    pub sent: AtomicU64,
    pub connections: AtomicU64,
    pub refused: AtomicU64,
    pub hits: [AtomicU64; Hook::COUNT],
    pub rejected: [AtomicU64; REJECTIONS.len()],
    pub packed: [AtomicU64; Coding::ALL.len()],
    pub backends: [Box<[Node]>; Backend::COUNT],
    pub methods: Box<[Histogram]>,
}

const _: () = assert!(align_of::<Stats>() == CACHE_LINE);

#[derive(Default)]
pub struct Gauges {
    pub slot: AtomicU64,
    pub finalized: AtomicU64,
    pub bytes: AtomicU64,
    pub memo: AtomicU64,
    pub refusals: AtomicU64,
    pub streams: AtomicU64,
}

#[derive(Default)]
pub struct Histogram {
    lines: [Line; LATENCY_BUCKETS / BUCKETS_PER_LINE],
}

#[derive(Default)]
#[repr(C, align(64))]
struct Line {
    buckets: [AtomicU64; BUCKETS_PER_LINE],
    nanos: AtomicU64,
}

const _: () = assert!(size_of::<Line>() == CACHE_LINE);
const _: () = assert!(LATENCY_BUCKETS.is_multiple_of(BUCKETS_PER_LINE));

pub struct Active(&'static AtomicU64);

#[inline]
pub fn bump(counter: &AtomicU64) {
    add(counter, 1);
}

#[inline]
pub fn add(counter: &AtomicU64, amount: u64) {
    counter.store(
        counter.load(Ordering::Relaxed).wrapping_add(amount),
        Ordering::Relaxed,
    );
}

pub fn views(stats: &[Stats], backend: Backend, index: usize) -> impl Iterator<Item = &Node> {
    stats
        .iter()
        .map(move |worker| &worker.backends[backend as usize][index])
}

pub fn snapshot(pools: &[Pool], stats: &[Stats], gauges: &Gauges) -> String {
    let now = now();
    let hits: u64 = stats
        .iter()
        .flat_map(|worker| &worker.hits)
        .map(|hits| hits.load(Ordering::Relaxed))
        .sum();
    let mut fields = vec![
        format!("\"workers\":{}", stats.len()),
        format!(
            "\"head\":{{\"hits\":{hits},\"slot\":{},\"finalized\":{},\"bytes\":{},\"memo\":{}}}",
            gauges.slot.load(Ordering::Relaxed),
            gauges.finalized.load(Ordering::Relaxed),
            gauges.bytes.load(Ordering::Relaxed),
            gauges.memo.load(Ordering::Relaxed),
        ),
    ];
    for (backend, pool) in Backend::ALL.iter().zip(pools) {
        let nodes: Vec<String> = pool
            .addresses()
            .enumerate()
            .map(|(index, address)| {
                let total = |pick: fn(&Node) -> &AtomicU64| {
                    views(stats, *backend, index)
                        .map(|node| pick(node).load(Ordering::Relaxed))
                        .sum::<u64>()
                };
                format!(
                    "{{\"address\":{address:?},\"requests\":{},\"failures\":{},\"timeouts\":{},\"latency_us\":{:.0},\"resting\":{}}}",
                    total(|node| &node.requests),
                    total(|node| &node.failures),
                    total(|node| &node.timeouts),
                    mean(views(stats, *backend, index).filter_map(|node| node.latency(now)))
                        .unwrap_or_default()
                        / NANOS_PER_MICRO as f64,
                    views(stats, *backend, index)
                        .filter(|node| node.resting(now))
                        .count(),
                )
            })
            .collect();
        fields.push(format!("\"{}\":[{}]", backend.name(), nodes.join(",")));
    }
    format!("{{{}}}", fields.join(","))
}

impl Stats {
    pub fn new(backends: &Backends, methods: usize) -> Self {
        Self {
            backends: from_fn(|backend| {
                backends
                    .addresses(Backend::ALL[backend])
                    .iter()
                    .map(|_| Node::default())
                    .collect()
            }),
            methods: (0..methods).map(|_| Histogram::default()).collect(),
            ..Self::default()
        }
    }

    pub fn reject(&self, status: StatusCode) {
        if let Some(index) = REJECTIONS.iter().position(|code| *code == status) {
            bump(&self.rejected[index]);
        }
    }
}

impl Histogram {
    #[inline]
    pub fn record(&self, nanos: u64) {
        let micros = nanos.div_ceil(NANOS_PER_MICRO).max(1);
        let bucket = (u64::BITS - (micros - 1).leading_zeros()) as usize;
        let bucket = bucket.min(LATENCY_BUCKETS - 1);
        let line = &self.lines[bucket / BUCKETS_PER_LINE];
        bump(&line.buckets[bucket % BUCKETS_PER_LINE]);
        add(&line.nanos, nanos);
    }

    pub fn merge<'a>(parts: impl Iterator<Item = &'a Histogram>) -> ([u64; LATENCY_BUCKETS], u64) {
        let mut buckets = [0; LATENCY_BUCKETS];
        let mut nanos = 0;
        for part in parts {
            let counts = part.lines.iter().flat_map(|line| &line.buckets);
            for (total, bucket) in buckets.iter_mut().zip(counts) {
                *total += bucket.load(Ordering::Relaxed);
            }
            for line in &part.lines {
                nanos += line.nanos.load(Ordering::Relaxed);
            }
        }
        (buckets, nanos)
    }
}

impl Active {
    pub fn new(gauge: &'static AtomicU64) -> Self {
        bump(gauge);
        Self(gauge)
    }
}

impl Drop for Active {
    fn drop(&mut self) {
        self.0.store(
            self.0.load(Ordering::Relaxed).wrapping_sub(1),
            Ordering::Relaxed,
        );
    }
}
