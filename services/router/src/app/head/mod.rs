pub mod answer;
pub mod constants;
pub mod geyser;
pub mod index;

pub use answer::answer;

use crate::app::compress::{Coding, Open};
use crate::app::config::HeadConfig;
use crate::app::stats::Gauges;
use anyhow::{Context, Result, ensure};
use constants::{MEGABYTE, RESULT_PREFIX, SIGNATURES_PER_SLOT, THREAD_NAME};
use index::Index;
use prost::Message;
use serde::Serialize;
use solana_storage_proto::convert::generated;
use solana_transaction_status::{
    BlockEncodingOptions, ConfirmedBlock, ConfirmedTransactionWithStatusMeta, TransactionDetails,
    TransactionWithStatusMeta, UiTransactionEncoding,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};
use tokio::runtime::{Builder, Runtime};
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::task::JoinHandle;

#[derive(Default)]
pub struct Memo {
    claimed: AtomicBool,
    pub open: OnceLock<Option<Open>>,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Shape {
    pub encoding: UiTransactionEncoding,
    pub details: TransactionDetails,
    pub rewards: bool,
    pub version: Option<u8>,
    pub coding: Option<Coding>,
}

pub struct Block {
    pub slot: u64,
    pub time: Option<i64>,
    pub bytes: Box<[u8]>,
    pub ends: Box<[u32]>,
    pub memos: RwLock<Vec<(Shape, Arc<Memo>)>>,
    pub head: &'static Head,
}

pub struct Head {
    blocks: Box<[RwLock<Option<Arc<Block>>>]>,
    pub index: Index,
    pub gauges: &'static Gauges,
    pub memo_limit: u64,
    pub threads: usize,
    encodes: Semaphore,
    runtime: Runtime,
}

impl Head {
    pub fn new(config: &HeadConfig, gauges: &'static Gauges) -> Result<Self> {
        ensure!(
            config.slots > 0 && config.threads > 0,
            "head slots and threads"
        );
        Ok(Self {
            blocks: (0..config.slots).map(|_| RwLock::new(None)).collect(),
            index: Index::new(config.slots * SIGNATURES_PER_SLOT),
            gauges,
            memo_limit: config.memo_megabytes * MEGABYTE,
            threads: config.threads,
            encodes: Semaphore::new(config.threads),
            runtime: Builder::new_multi_thread()
                .worker_threads(config.threads)
                .thread_name(THREAD_NAME)
                .enable_all()
                .build()
                .context("head runtime")?,
        })
    }

    pub fn insert(&self, block: Block) {
        let slot = block.slot;
        self.gauges
            .bytes
            .fetch_add(block.bytes.len() as u64, Ordering::Relaxed);
        *self
            .cell(slot)
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(block));
        self.gauges.slot.fetch_max(slot, Ordering::Relaxed);
    }

    pub fn block(&self, slot: u64) -> Option<Arc<Block>> {
        let newest = self.gauges.slot.load(Ordering::Relaxed);
        if slot > newest || newest - slot >= self.blocks.len() as u64 {
            return None;
        }
        self.cell(slot)
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .filter(|block| block.slot == slot)
    }

    pub fn permit(&'static self) -> Option<SemaphorePermit<'static>> {
        let permit = self.encodes.try_acquire().ok();
        if permit.is_none() {
            self.gauges.refusals.fetch_add(1, Ordering::Relaxed);
        }
        permit
    }

    pub fn busy(&self) -> usize {
        self.threads - self.encodes.available_permits()
    }

    pub fn run<T: Send + 'static>(
        &self,
        permit: SemaphorePermit<'static>,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> JoinHandle<T> {
        self.runtime.spawn(async move {
            let _permit = permit;
            work()
        })
    }

    pub fn finalized(&self, slot: u64) -> bool {
        slot <= self.gauges.finalized.load(Ordering::Relaxed)
    }

    fn reserve(&self, bytes: u64) -> bool {
        if self.gauges.memo.fetch_add(bytes, Ordering::Relaxed) + bytes <= self.memo_limit {
            return true;
        }
        self.gauges.memo.fetch_sub(bytes, Ordering::Relaxed);
        false
    }

    fn cell(&self, slot: u64) -> &RwLock<Option<Arc<Block>>> {
        &self.blocks[(slot % self.blocks.len() as u64) as usize]
    }
}

impl Block {
    pub fn memo(&self, shape: Shape) -> Arc<Memo> {
        let find = |memos: &[(Shape, Arc<Memo>)]| {
            memos
                .iter()
                .find(|(known, _)| *known == shape)
                .map(|(_, memo)| memo.clone())
        };
        if let Some(memo) = find(&self.memos.read().unwrap_or_else(PoisonError::into_inner)) {
            return memo;
        }
        let mut memos = self.memos.write().unwrap_or_else(PoisonError::into_inner);
        find(&memos).unwrap_or_else(|| {
            memos.push((shape, Arc::default()));
            memos[memos.len() - 1].1.clone()
        })
    }

    pub fn encode(&self, shape: Shape) -> Option<Open> {
        let block =
            ConfirmedBlock::try_from(generated::ConfirmedBlock::decode(&self.bytes[..]).ok()?)
                .ok()?;
        let options = BlockEncodingOptions {
            transaction_details: shape.details,
            show_rewards: shape.rewards,
            max_supported_transaction_version: shape.version,
        };
        let open = render(
            &block.encode_with_options(shape.encoding, options).ok()?,
            shape.coding,
        )?;
        self.head.reserve(open.bytes.len() as u64).then_some(open)
    }

    pub fn transaction(
        &self,
        position: usize,
        signature: &str,
        encoding: UiTransactionEncoding,
        version: Option<u8>,
    ) -> Option<Open> {
        let end = *self.ends.get(position)? as usize;
        let start = position
            .checked_sub(1)
            .map_or(0, |previous| self.ends[previous] as usize);
        let single = generated::ConfirmedBlock::decode(&self.bytes[start..end]).ok()?;
        let transaction =
            TransactionWithStatusMeta::try_from(single.transactions.into_iter().next()?).ok()?;
        if transaction.transaction_signature().to_string() != signature {
            return None;
        }
        let confirmed = ConfirmedTransactionWithStatusMeta {
            slot: self.slot,
            tx_with_meta: transaction,
            block_time: self.time,
            index: position as u32,
        };
        render(&confirmed.encode(encoding, version).ok()?, None)
    }
}

fn render(result: &impl Serialize, coding: Option<Coding>) -> Option<Open> {
    let mut body = RESULT_PREFIX.to_vec();
    serde_json::to_writer(&mut body, result).ok()?;
    Open::new(coding, body).ok()
}

impl Memo {
    pub fn claim(&self) -> bool {
        !self.claimed.swap(true, Ordering::Relaxed)
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        let memos = self.memos.get_mut().unwrap_or_else(PoisonError::into_inner);
        let memo: usize = memos
            .iter()
            .filter_map(|(_, memo)| memo.open.get())
            .flatten()
            .map(|open| open.bytes.len())
            .sum();
        self.head
            .gauges
            .memo
            .fetch_sub(memo as u64, Ordering::Relaxed);
        self.head
            .gauges
            .bytes
            .fetch_sub(self.bytes.len() as u64, Ordering::Relaxed);
    }
}
