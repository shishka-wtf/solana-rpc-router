use crate::app::compress::{Coding, Open};
use crate::app::constants::ID_KEY;
use crate::app::head::constants::{CLOSE, ID_PREFIX, PARAMS_KEY};
use crate::app::head::{Head, Shape};
use crate::app::proxy::{Reply, json};
use crate::app::scan::{first, member, string};
use crate::app::stats::bump;
use crate::app::types::Hook;
use crate::app::worker::Worker;
use hyper::body::Bytes;
use hyper::header::{CONTENT_ENCODING, HeaderMap};
use serde::Deserialize;
use serde::de::IgnoredAny;
use solana_transaction_status::{TransactionDetails, UiTransactionEncoding};

#[derive(Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Commitment {
    Processed,
    Confirmed,
    #[default]
    Finalized,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct BlockOptions {
    encoding: Option<UiTransactionEncoding>,
    transaction_details: Option<TransactionDetails>,
    rewards: Option<bool>,
    commitment: Option<Commitment>,
    max_supported_transaction_version: Option<u8>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransactionOptions {
    encoding: Option<UiTransactionEncoding>,
    commitment: Option<Commitment>,
    max_supported_transaction_version: Option<u8>,
}

#[derive(Deserialize)]
struct BlockParams(IgnoredAny, #[serde(default)] Option<BlockOptions>);

#[derive(Deserialize)]
struct TransactionParams(String, #[serde(default)] Option<TransactionOptions>);

pub async fn answer(
    worker: &'static Worker,
    hook: Hook,
    headers: &HeaderMap,
    body: &Bytes,
) -> Option<Reply> {
    let head = worker.head?;
    let open = match hook {
        Hook::None => return None,
        Hook::Block => block(head, member(body, PARAMS_KEY)?, worker.coding(headers))?,
        Hook::Transaction => transaction(head, member(body, PARAMS_KEY)?).await?,
    };
    let end = open.close([ID_PREFIX, member(body, ID_KEY)?, CLOSE].concat())?;
    let mut reply = json([open.bytes, end]);
    if let Some(coding) = open.coding {
        reply.headers_mut().insert(CONTENT_ENCODING, coding.value());
    }
    bump(&worker.own.hits[hook as usize]);
    Some(reply)
}

fn block(head: &'static Head, params: &[u8], coding: Option<Coding>) -> Option<Open> {
    let slot = std::str::from_utf8(first(params)?).ok()?.parse().ok()?;
    let block = head.block(slot)?;
    let BlockParams(_, options) = serde_json::from_slice(params).ok()?;
    let options = options.unwrap_or_default();
    if !visible(head, options.commitment, slot) {
        return None;
    }
    let shape = Shape {
        encoding: options.encoding.unwrap_or(UiTransactionEncoding::Json),
        details: options.transaction_details.unwrap_or_default(),
        rewards: options.rewards.unwrap_or(true),
        version: options.max_supported_transaction_version,
        coding,
    };
    let memo = block.memo(shape);
    if let Some(open) = memo.open.get() {
        return open.clone();
    }
    let permit = head.permit()?;
    if memo.claim() {
        head.run(permit, move || memo.open.set(block.encode(shape)));
    }
    None
}

async fn transaction(head: &'static Head, params: &[u8]) -> Option<Open> {
    let mut candidates = head.index.find(string(first(params)?)?).peekable();
    candidates.peek()?;
    let TransactionParams(signature, options) = serde_json::from_slice(params).ok()?;
    let options = options.unwrap_or_default();
    let encoding = options.encoding.unwrap_or(UiTransactionEncoding::Json);
    let (block, position) = candidates
        .filter(|(slot, _)| visible(head, options.commitment, *slot))
        .find_map(|(slot, position)| Some((head.block(slot)?, position)))?;
    let encode = move || {
        block.transaction(
            position,
            &signature,
            encoding,
            options.max_supported_transaction_version,
        )
    };
    head.run(head.permit()?, encode).await.ok()?
}

fn visible(head: &Head, commitment: Option<Commitment>, slot: u64) -> bool {
    match commitment.unwrap_or_default() {
        Commitment::Processed => false,
        Commitment::Confirmed => true,
        Commitment::Finalized => head.finalized(slot),
    }
}
