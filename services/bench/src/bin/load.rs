use anyhow::{Context, Result};
use bench::{
    BLOCK_ID, BLOCK_METHOD, HEAVY_METHOD, MEDIUM_ID, MEDIUM_METHOD, PERCENT, call, exchange,
    health, knob, request,
};
use http_body_util::BodyExt;
use hyper::body::Bytes;
use hyper::client::conn::http1::handshake;
use hyper::header::{ACCEPT_ENCODING, HeaderValue};
use hyper::{Method, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use solana_rpc_router::app::config::Config;
use std::env::var;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::join;
use tokio::net::TcpStream;
use tokio::time::sleep;

const ACCOUNT: &str = r#"["vines1vzrYbzLMRdu58ou5XTby4qAqVRLmqo36NKPTg",{"encoding":"base64","commitment":"confirmed"}]"#;
const SIGNATURE: &str = r#"["5VERv8NMvzbJMEkV8xnrLkEaWRtSz9CosKDYjCJjBRnbJLgp8uirBgmQpjKhoR4tjF3ZpRzrFmBV6UjKdiSZkQUW",{"maxSupportedTransactionVersion":0}]"#;
const CONFIRMED: &str = r#"{"commitment":"confirmed","maxSupportedTransactionVersion":1}"#;
const LISTED: &str =
    r#"{"commitment":"confirmed","transactionDetails":"signatures","rewards":false}"#;
const SCENARIOS: &[&str] = &[
    "single",
    "mix",
    "medium",
    "large",
    "batch",
    "block",
    "transaction",
];
const HEAD_SLOTS: u64 = 8;
const HEAD_LAG: u64 = 2;
const HEAD_SIGNATURES: usize = 64;
const HEAD_ENCODING: Duration = Duration::from_millis(500);
const WARMUP: Duration = Duration::from_secs(1);

#[derive(Default)]
struct Tally {
    micros: Vec<u32>,
    failures: u64,
    bytes: u64,
    total: u64,
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let target = var("TARGET").unwrap_or_else(|_| config.listen.to_string());
    let connections = knob("CONNECTIONS", 64)?;
    let seconds = Duration::from_secs(knob("SECONDS", 10)? as u64);
    let wanted = var("SCENARIO").ok();
    let names = match &wanted {
        Some(wanted) => vec![wanted.as_str()],
        None => SCENARIOS.to_vec(),
    };
    let encoding = var("ENCODING")
        .ok()
        .map(|encoding| HeaderValue::from_str(&encoding))
        .transpose()
        .context("encoding header")?;
    for name in names {
        let payloads: Arc<[Bytes]> = payloads(name, &target)
            .await?
            .into_iter()
            .map(Bytes::from)
            .collect();
        if payloads.is_empty() {
            continue;
        }
        let from = Instant::now() + WARMUP;
        let (tally, before) = join!(
            run(
                &target,
                connections,
                from,
                seconds,
                payloads,
                encoding.clone()
            ),
            async {
                sleep(WARMUP).await;
                hits(&target).await
            }
        );
        report(
            name,
            connections,
            seconds,
            tally?,
            hits(&target).await.saturating_sub(before),
        );
    }
    Ok(())
}

async fn payloads(name: &str, target: &str) -> Result<Vec<String>> {
    Ok(match name {
        "single" => vec![call(1, "getAccountInfo", ACCOUNT)],
        "mix" => mix(),
        "medium" => vec![call(MEDIUM_ID, MEDIUM_METHOD, ACCOUNT)],
        "large" => vec![call(BLOCK_ID, BLOCK_METHOD, "[1]")],
        "batch" => vec![format!("[{}]", mix()[..8].join(","))],
        "block" => head(target).await?.0,
        "transaction" => head(target).await?.1,
        "pool" => (0..PERCENT)
            .map(|turn| {
                let method = if turn == 0 {
                    HEAVY_METHOD
                } else {
                    "getAccountInfo"
                };
                call(1, method, ACCOUNT)
            })
            .collect(),
        _ => Vec::new(),
    })
}

fn mix() -> Vec<String> {
    vec![
        call(1, "getAccountInfo", ACCOUNT),
        call(2, "getSignatureStatuses", SIGNATURE),
        call(3, "getBalance", ACCOUNT),
        call(4, "getLatestBlockhash", "[]"),
        call(5, "getMultipleAccounts", ACCOUNT),
        call(6, "sendTransaction", SIGNATURE),
        call(7, "getTokenAccountsByOwner", ACCOUNT),
        call(8, "getTransaction", SIGNATURE),
        call(9, "getSlot", "[]"),
        call(10, "simulateTransaction", SIGNATURE),
    ]
}

async fn head(target: &str) -> Result<(Vec<String>, Vec<String>)> {
    let newest = health(target)
        .await
        .ok()
        .and_then(|stats| stats["head"]["slot"].as_u64())
        .unwrap_or_default()
        .saturating_sub(HEAD_LAG);
    let slots = newest.saturating_sub(HEAD_SLOTS)..newest;
    for slot in slots.clone() {
        listing(target, slot).await?;
    }
    sleep(HEAD_ENCODING).await;
    let mut blocks = Vec::new();
    let mut transactions = Vec::new();
    for slot in slots {
        let Some(signatures) = listing(target, slot).await? else {
            continue;
        };
        blocks.push(call(slot, BLOCK_METHOD, &format!("[{slot},{CONFIRMED}]")));
        let sampled = signatures
            .iter()
            .step_by(signatures.len() / HEAD_SIGNATURES + 1);
        transactions.extend(sampled.map(|signature| {
            call(
                slot,
                "getTransaction",
                &format!("[{signature},{CONFIRMED}]"),
            )
        }));
    }
    Ok((blocks, transactions))
}

async fn listing(target: &str, slot: u64) -> Result<Option<Vec<Value>>> {
    let listing = call(slot, BLOCK_METHOD, &format!("[{slot},{LISTED}]"));
    let reply = exchange(target, request(target, Method::POST, Bytes::from(listing))?).await?;
    let reply: Value = serde_json::from_slice(reply.body()).unwrap_or_default();
    Ok(reply["result"]["signatures"].as_array().cloned())
}

async fn hits(target: &str) -> u64 {
    health(target)
        .await
        .ok()
        .and_then(|stats| stats["head"]["hits"].as_u64())
        .unwrap_or_default()
}

async fn run(
    target: &str,
    connections: usize,
    from: Instant,
    seconds: Duration,
    payloads: Arc<[Bytes]>,
    encoding: Option<HeaderValue>,
) -> Result<Tally> {
    let until = from + seconds;
    let tasks: Vec<_> = (0..connections)
        .map(|turn| {
            tokio::spawn(drive(
                target.to_string(),
                payloads.clone(),
                encoding.clone(),
                turn,
                from,
                until,
            ))
        })
        .collect();
    let mut total = Tally::default();
    for task in tasks {
        let tally = task.await.context("connection task")??;
        total.micros.extend(tally.micros);
        total.failures += tally.failures;
        total.bytes += tally.bytes;
        total.total += tally.total;
    }
    total.micros.sort_unstable();
    Ok(total)
}

async fn drive(
    target: String,
    payloads: Arc<[Bytes]>,
    encoding: Option<HeaderValue>,
    mut turn: usize,
    from: Instant,
    until: Instant,
) -> Result<Tally> {
    let stream = TcpStream::connect(&target).await.context("connect")?;
    stream.set_nodelay(true).context("nodelay")?;
    let (mut sender, connection) = handshake(TokioIo::new(stream)).await.context("handshake")?;
    tokio::spawn(connection);
    let mut tally = Tally::default();
    loop {
        let started = Instant::now();
        if started >= until {
            return Ok(tally);
        }
        turn += 1;
        let mut request = request(
            &target,
            Method::POST,
            payloads[turn % payloads.len()].clone(),
        )?;
        if let Some(encoding) = &encoding {
            request
                .headers_mut()
                .insert(ACCEPT_ENCODING, encoding.clone());
        }
        let response = sender.send_request(request).await.context("send")?;
        let status = response.status();
        let body = response
            .into_body()
            .collect()
            .await
            .context("body")?
            .to_bytes();
        tally.total += 1;
        if started >= from {
            tally.micros.push(started.elapsed().as_micros() as u32);
            tally.failures += (status != StatusCode::OK || body.is_empty()) as u64;
            tally.bytes += body.len() as u64;
        }
    }
}

fn report(name: &str, connections: usize, seconds: Duration, tally: Tally, cached: u64) {
    let quantile = |share: f64| {
        tally
            .micros
            .get(
                ((tally.micros.len() as f64 * share) as usize)
                    .min(tally.micros.len().saturating_sub(1)),
            )
            .copied()
            .unwrap_or_default()
    };
    println!(
        "{name:<11} connections={connections:<4} rps={:<8.0} p50={}us p99={}us p99.9={}us failures={} MiB/s={:.1} cached={cached} total={} max={}us",
        tally.micros.len() as f64 / seconds.as_secs_f64(),
        quantile(0.50),
        quantile(0.99),
        quantile(0.999),
        tally.failures,
        tally.bytes as f64 / seconds.as_secs_f64() / (1 << 20) as f64,
        tally.total,
        tally.micros.last().copied().unwrap_or_default(),
    );
}
