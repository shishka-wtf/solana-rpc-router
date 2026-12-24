use crate::app::constants::CACHE_LINE;
use crate::app::types::Backend;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
#[repr(align(64))]
pub struct Stats {
    pub backends: [Counters; Backend::COUNT],
    pub head: AtomicU64,
}

const _: () = assert!(align_of::<Stats>() == CACHE_LINE);

#[derive(Default)]
pub struct Gauges {
    pub slot: AtomicU64,
    pub finalized: AtomicU64,
    pub bytes: AtomicU64,
    pub memo: AtomicU64,
}

#[derive(Default)]
pub struct Counters {
    pub requests: AtomicU64,
    pub failures: AtomicU64,
    pub timeouts: AtomicU64,
}

#[inline]
pub fn bump(counter: &AtomicU64) {
    counter.store(
        counter.load(Ordering::Relaxed).wrapping_add(1),
        Ordering::Relaxed,
    );
}

pub fn snapshot(stats: &[Stats], gauges: &Gauges) -> String {
    let total = |pick: fn(&Stats) -> &AtomicU64| {
        stats
            .iter()
            .map(|worker| pick(worker).load(Ordering::Relaxed))
            .sum::<u64>()
    };
    let mut fields = vec![
        format!("\"workers\":{}", stats.len()),
        format!(
            "\"head\":{{\"hits\":{},\"slot\":{},\"finalized\":{},\"bytes\":{},\"memo\":{}}}",
            total(|worker| &worker.head),
            gauges.slot.load(Ordering::Relaxed),
            gauges.finalized.load(Ordering::Relaxed),
            gauges.bytes.load(Ordering::Relaxed),
            gauges.memo.load(Ordering::Relaxed),
        ),
    ];
    for backend in Backend::ALL {
        let counters = |pick: fn(&Counters) -> &AtomicU64| {
            stats
                .iter()
                .map(|worker| pick(&worker.backends[*backend as usize]).load(Ordering::Relaxed))
                .sum::<u64>()
        };
        fields.push(format!(
            "\"{}\":{{\"requests\":{},\"failures\":{},\"timeouts\":{}}}",
            backend.name(),
            counters(|counters| &counters.requests),
            counters(|counters| &counters.failures),
            counters(|counters| &counters.timeouts),
        ));
    }
    format!("{{{}}}", fields.join(","))
}
