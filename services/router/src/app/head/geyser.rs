use crate::app::head::constants::{
    CONNECT_TIMEOUT, FILTER, KEEP_ALIVE_INTERVAL, KEEP_ALIVE_TIMEOUT, MAX_MESSAGE_BYTES,
    RECONNECT_BACKOFF, STREAM_IDLE_TIMEOUT, TOKEN_VARIABLE,
};
use crate::app::head::{Block, Head};
use crate::logger::LoggerTitle;
use anyhow::{Context, Result};
use logger_base::{info, warn};
use prost::Message;
use solana_signature::Signature;
use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::Ordering;
use tokio::time::{sleep, timeout};
use valuable::Valuable;
use yellowstone_grpc_client::GeyserGrpcClient;
use yellowstone_grpc_proto::geyser::subscribe_update::UpdateOneof;
use yellowstone_grpc_proto::geyser::{
    CommitmentLevel, SlotStatus, SubscribeRequest, SubscribeRequestFilterBlocks,
    SubscribeRequestFilterSlots, SubscribeUpdateBlock,
};
use yellowstone_grpc_proto::solana::storage::confirmed_block::{
    ConfirmedBlock, ConfirmedTransaction,
};
use yellowstone_grpc_proto::tonic::codec::CompressionEncoding;
use yellowstone_grpc_proto::tonic::codegen::tokio_stream::StreamExt;
use yellowstone_grpc_proto::tonic::transport::ClientTlsConfig;

pub async fn run(head: &'static Head, endpoint: String) {
    loop {
        if let Err(error) = follow(head, &endpoint).await {
            warn(
                LoggerTitle::HeadStreamEnded,
                StreamEnded {
                    reason: format!("{error:#}"),
                },
            );
        }
        sleep(RECONNECT_BACKOFF).await;
    }
}

async fn follow(head: &'static Head, endpoint: &str) -> Result<()> {
    let mut client = GeyserGrpcClient::build_from_shared(endpoint.to_string())
        .context("geyser endpoint")?
        .x_token(std::env::var(TOKEN_VARIABLE).ok())
        .context("geyser token")?
        .tls_config(ClientTlsConfig::new().with_native_roots())
        .context("geyser tls")?
        .max_decoding_message_size(MAX_MESSAGE_BYTES)
        .accept_compressed(CompressionEncoding::Zstd)
        .connect_timeout(CONNECT_TIMEOUT)
        .http2_keep_alive_interval(KEEP_ALIVE_INTERVAL)
        .keep_alive_timeout(KEEP_ALIVE_TIMEOUT)
        .keep_alive_while_idle(true)
        .connect()
        .await
        .context("geyser connect")?;
    let mut updates = client
        .subscribe_once(request())
        .await
        .context("geyser subscribe")?;
    info(LoggerTitle::HeadStreamStarted, None::<String>);
    head.gauges.streams.fetch_add(1, Ordering::Relaxed);
    loop {
        let update = timeout(STREAM_IDLE_TIMEOUT, updates.next())
            .await
            .context("geyser idle")?
            .context("geyser closed")?
            .context("geyser stream")?;
        match update.update_oneof {
            Some(UpdateOneof::Block(block)) => ingest(head, block)?,
            Some(UpdateOneof::Slot(slot)) if slot.status == SlotStatus::SlotFinalized as i32 => {
                head.gauges
                    .finalized
                    .fetch_max(slot.slot, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

fn request() -> SubscribeRequest {
    SubscribeRequest {
        slots: HashMap::from([(FILTER.to_string(), SubscribeRequestFilterSlots::default())]),
        blocks: HashMap::from([(
            FILTER.to_string(),
            SubscribeRequestFilterBlocks {
                include_transactions: Some(true),
                include_accounts: Some(false),
                include_entries: Some(false),
                ..Default::default()
            },
        )]),
        commitment: Some(CommitmentLevel::Confirmed as i32),
        ..Default::default()
    }
}

fn ingest(head: &'static Head, update: SubscribeUpdateBlock) -> Result<()> {
    let slot = update.slot;
    let mut bytes = Vec::with_capacity(update.encoded_len());
    let mut transactions = update.transactions;
    transactions.sort_unstable_by_key(|info| info.index);
    let mut ends = Vec::with_capacity(transactions.len());
    let mut signatures = Vec::with_capacity(transactions.len());
    for info in transactions {
        signatures.push(
            Signature::try_from(info.signature)
                .ok()
                .context("geyser signature")?
                .to_string(),
        );
        let single = ConfirmedBlock {
            transactions: vec![ConfirmedTransaction {
                transaction: info.transaction,
                meta: info.meta,
            }],
            ..Default::default()
        };
        single.encode(&mut bytes).context("transaction encode")?;
        ends.push(u32::try_from(bytes.len()).context("block size")?);
    }
    let rewards = update.rewards.unwrap_or_default();
    let header = ConfirmedBlock {
        previous_blockhash: update.parent_blockhash,
        blockhash: update.blockhash,
        parent_slot: update.parent_slot,
        transactions: Vec::new(),
        rewards: rewards.rewards,
        block_time: update.block_time,
        block_height: update.block_height,
        num_partitions: rewards.num_partitions,
    };
    header.encode(&mut bytes).context("header encode")?;
    head.insert(Block {
        slot,
        time: update.block_time.map(|time| time.timestamp),
        bytes: bytes.into(),
        ends: ends.into(),
        memos: RwLock::default(),
        head,
    });
    for (position, signature) in signatures.iter().enumerate() {
        head.index.insert(signature.as_bytes(), slot, position);
    }
    Ok(())
}

#[derive(Valuable)]
struct StreamEnded {
    reason: String,
}
