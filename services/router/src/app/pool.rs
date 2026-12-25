use crate::app::constants::{
    LATENCY_STEP, LATENCY_WINDOW, NANOS_PER_SECOND, NODE_RETEST, RESPONSE_TIMEOUT, SEND_ATTEMPTS,
};
use crate::app::stats::{Active, Histogram, bump};
use crate::app::upstream::{Outgoing, Relay, Upstream};
use hyper::{Response, StatusCode};
use std::cell::Cell;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::time::timeout;

const WINDOW: f64 = LATENCY_WINDOW.as_nanos() as f64;
const STEP: u64 = LATENCY_STEP.as_nanos() as u64;
const RETEST: u64 = NODE_RETEST.as_nanos() as u64;

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

#[derive(Default)]
#[repr(C, align(64))]
pub struct Node {
    pub requests: AtomicU64,
    pub failures: AtomicU64,
    pub timeouts: AtomicU64,
    pub connects: AtomicU64,
    pub pending: AtomicU64,
    latency: AtomicU64,
    seen: AtomicU64,
    rest: AtomicU64,
    pub waits: Histogram,
    pub retries: AtomicU64,
}

pub struct Pool {
    upstreams: Box<[Upstream]>,
    nodes: &'static [Node],
    turn: Cell<usize>,
}

pub fn now() -> u64 {
    let elapsed = STARTED.elapsed();
    elapsed.as_secs() * NANOS_PER_SECOND + u64::from(elapsed.subsec_nanos())
}

fn failing(status: StatusCode) -> bool {
    status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS
}

pub fn choose(nodes: &[Node], turn: usize, now: u64) -> usize {
    let mut best = turn;
    let mut least = nodes[turn].score(now);
    for index in (turn + 1..nodes.len()).chain(0..turn) {
        let score = nodes[index].score(now);
        if score < least {
            best = index;
            least = score;
        }
    }
    best
}

pub fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, count) = values.fold((0.0, 0), |(sum, count), value| (sum + value, count + 1));
    (count > 0).then(|| sum / count as f64)
}

impl Node {
    pub fn latency(&self, now: u64) -> Option<f64> {
        let latency = f64::from_bits(self.latency.load(Ordering::Relaxed));
        let age = now.saturating_sub(self.seen.load(Ordering::Relaxed));
        (latency > 0.0 && age <= RETEST).then_some(latency)
    }

    pub fn resting(&self, now: u64) -> bool {
        now < self.rest.load(Ordering::Relaxed)
    }

    pub fn rating(&self, now: u64) -> Option<f64> {
        let waiting = self.pending.load(Ordering::Relaxed) + 1;
        Some(self.latency(now)? * waiting as f64)
    }

    fn score(&self, now: u64) -> f64 {
        match self.rating(now) {
            Some(rating) => rating,
            None if self.pending.load(Ordering::Relaxed) == 0 && !self.resting(now) => 0.0,
            None => f64::INFINITY,
        }
    }

    pub fn answered(&self, sent: u64, now: u64) {
        let latency = f64::from_bits(self.latency.load(Ordering::Relaxed));
        let age = now.saturating_sub(self.seen.load(Ordering::Relaxed));
        if latency > 0.0 && age < STEP {
            return;
        }
        let sample = now.saturating_sub(sent).max(1) as f64;
        let next = if latency > 0.0 {
            latency * (sample / latency).powf((age as f64 / WINDOW).min(1.0))
        } else {
            sample
        };
        self.latency.store(next.to_bits(), Ordering::Relaxed);
        self.seen.store(now, Ordering::Relaxed);
        self.rest.store(0, Ordering::Relaxed);
    }

    pub fn failed(&self, now: u64) {
        self.latency.store(0.0f64.to_bits(), Ordering::Relaxed);
        self.rest.store(now + RETEST, Ordering::Relaxed);
    }
}

impl Pool {
    pub fn new(addresses: &[String], nodes: &'static [Node]) -> Self {
        Self {
            upstreams: addresses
                .iter()
                .zip(nodes)
                .map(|(address, node)| Upstream::new(address.clone(), node))
                .collect(),
            nodes,
            turn: Cell::new(0),
        }
    }

    pub fn addresses(&self) -> impl Iterator<Item = &str> {
        self.upstreams.iter().map(Upstream::address)
    }

    pub async fn send(&'static self, mut request: Outgoing) -> Result<Response<Relay>, StatusCode> {
        let mut attempts = SEND_ATTEMPTS.min(self.nodes.len());
        loop {
            let sent = now();
            let index = self.pick(sent);
            let (node, upstream) = (&self.nodes[index], &self.upstreams[index]);
            bump(&node.requests);
            let flight = Active::new(&node.pending);
            let outcome = timeout(RESPONSE_TIMEOUT, upstream.exchange(request)).await;
            drop(flight);
            let now = now();
            attempts -= 1;
            let unsent = match outcome {
                Ok(Ok(response)) => {
                    node.waits.record(now.saturating_sub(sent));
                    if failing(response.status()) {
                        bump(&node.failures);
                        node.failed(now);
                    } else {
                        node.answered(sent, now);
                    }
                    return Ok(response);
                }
                Ok(Err((error, unsent))) => {
                    bump(&node.failures);
                    node.failed(now);
                    upstream.report(error);
                    unsent
                        .filter(|_| attempts > 0)
                        .ok_or(StatusCode::BAD_GATEWAY)?
                }
                Err(_) => {
                    bump(&node.timeouts);
                    node.failed(now);
                    return Err(StatusCode::GATEWAY_TIMEOUT);
                }
            };
            bump(&node.retries);
            request = *unsent;
        }
    }

    fn pick(&self, now: u64) -> usize {
        let turn = self.turn.get();
        self.turn.set(if turn + 1 < self.nodes.len() {
            turn + 1
        } else {
            0
        });
        choose(self.nodes, turn, now)
    }
}
