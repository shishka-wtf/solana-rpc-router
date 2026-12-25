use crate::app::constants::{
    BATCH_METHOD, CACHE_LINE, HASH_MULTIPLIER, OTHER_METHOD, SEED_ATTEMPTS, SLOTS_PER_METHOD,
};
use crate::app::types::Route;
use anyhow::{Result, bail, ensure};
use std::collections::BTreeMap;

pub const NAME_BYTES: usize = CACHE_LINE - size_of::<u8>() - size_of::<Route>();

#[derive(Clone, Copy)]
#[repr(C, align(64))]
pub struct Slot {
    name: [u8; NAME_BYTES],
    len: u8,
    route: Route,
}

const _: () = assert!(size_of::<Slot>() == CACHE_LINE);

pub struct Table {
    slots: Box<[Slot]>,
    seed: u64,
    pub fallback: Route,
    pub batch: u8,
    pub labels: Box<[String]>,
}

impl Table {
    pub fn new(routes: &BTreeMap<String, Route>, fallback: Route) -> Result<Self> {
        for method in routes.keys() {
            ensure!(
                (1..=NAME_BYTES).contains(&method.len()),
                "route method name length: {method}"
            );
        }
        ensure!(
            routes.len() < u8::MAX as usize,
            "route count: {}",
            routes.len()
        );
        let fallback = Route {
            label: routes.len() as u8,
            ..fallback
        };
        let labels = routes
            .keys()
            .cloned()
            .chain([OTHER_METHOD, BATCH_METHOD].map(String::from))
            .collect();
        let capacity = (routes.len() * SLOTS_PER_METHOD).next_power_of_two();
        for seed in 0..SEED_ATTEMPTS {
            if let Some(slots) = place(routes, fallback, capacity, seed) {
                return Ok(Self {
                    slots,
                    seed,
                    fallback,
                    batch: fallback.label + 1,
                    labels,
                });
            }
        }
        bail!("route table seed")
    }

    #[inline]
    pub fn lookup(&self, method: &[u8]) -> Route {
        let slot = &self.slots[index(self.seed, method, self.slots.len())];
        if slot.len as usize == method.len() && slot.name[..method.len()] == *method {
            slot.route
        } else {
            self.fallback
        }
    }
}

fn place(
    routes: &BTreeMap<String, Route>,
    fallback: Route,
    capacity: usize,
    seed: u64,
) -> Option<Box<[Slot]>> {
    let empty = Slot {
        name: [0; NAME_BYTES],
        len: 0,
        route: fallback,
    };
    let mut slots = vec![empty; capacity].into_boxed_slice();
    for (position, (method, route)) in routes.iter().enumerate() {
        let name = method.as_bytes();
        let slot = &mut slots[index(seed, name, capacity)];
        if slot.len != 0 {
            return None;
        }
        slot.name[..name.len()].copy_from_slice(name);
        slot.len = name.len() as u8;
        slot.route = Route {
            label: position as u8,
            ..*route
        };
    }
    Some(slots)
}

#[inline]
fn index(seed: u64, bytes: &[u8], capacity: usize) -> usize {
    hash(seed, bytes) as usize & (capacity - 1)
}

#[inline]
pub fn hash(seed: u64, bytes: &[u8]) -> u64 {
    let (words, tail) = bytes.as_chunks::<{ size_of::<u64>() }>();
    let mut last = [0; size_of::<u64>()];
    last[..tail.len()].copy_from_slice(tail);
    let mut state = seed ^ bytes.len() as u64;
    for word in words {
        state = mix(state ^ u64::from_le_bytes(*word));
    }
    mix(state ^ u64::from_le_bytes(last))
}

#[inline]
fn mix(value: u64) -> u64 {
    let product = value.wrapping_mul(HASH_MULTIPLIER);
    product ^ (product >> (u64::BITS / 2))
}
