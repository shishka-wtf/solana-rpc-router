use crate::app::constants::CACHE_LINE;
use crate::app::head::constants::{INDEX_SEED, POSITION_BITS};
use crate::app::table::hash;
use std::sync::atomic::{AtomicU64, Ordering};

const WAYS: usize = CACHE_LINE / size_of::<Entry>();

#[derive(Default)]
struct Entry {
    key: AtomicU64,
    location: AtomicU64,
}

#[derive(Default)]
#[repr(align(64))]
struct Bucket {
    entries: [Entry; WAYS],
}

const _: () = assert!(size_of::<Bucket>() == CACHE_LINE);

pub struct Index {
    buckets: Box<[Bucket]>,
}

impl Index {
    pub fn new(signatures: usize) -> Self {
        Self {
            buckets: (0..(signatures / WAYS).next_power_of_two())
                .map(|_| Bucket::default())
                .collect(),
        }
    }

    pub fn insert(&self, signature: &[u8], slot: u64, position: usize) {
        if position >> POSITION_BITS != 0 {
            return;
        }
        let key = hash(INDEX_SEED, signature);
        let entries = &self.bucket(key).entries;
        let same = entries
            .iter()
            .find(|entry| entry.key.load(Ordering::Relaxed) == key);
        if let Some(entry) = same.or_else(|| {
            entries
                .iter()
                .min_by_key(|entry| entry.location.load(Ordering::Relaxed))
        }) {
            entry.key.store(key, Ordering::Relaxed);
            entry
                .location
                .store(slot << POSITION_BITS | position as u64, Ordering::Relaxed);
        }
    }

    pub fn find(&self, signature: &[u8]) -> impl Iterator<Item = (u64, usize)> {
        let key = hash(INDEX_SEED, signature);
        self.bucket(key)
            .entries
            .iter()
            .filter(move |entry| entry.key.load(Ordering::Relaxed) == key)
            .map(|entry| entry.location.load(Ordering::Relaxed))
            .filter(|location| *location != 0)
            .map(|location| {
                (
                    location >> POSITION_BITS,
                    (location & ((1 << POSITION_BITS) - 1)) as usize,
                )
            })
    }

    pub fn bytes(&self) -> usize {
        size_of_val(&*self.buckets)
    }

    fn bucket(&self, key: u64) -> &Bucket {
        &self.buckets[key as usize & (self.buckets.len() - 1)]
    }
}
