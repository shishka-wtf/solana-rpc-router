use anyhow::{Context, Result, ensure};
use bench::{
    BLOCK_BYTES, BLOCK_ID, BLOCK_METHOD, DEFLATE, METRICS_PATH, call, exchange, get, health, raw,
    request,
};
use flate2::Compression;
use flate2::read::{GzDecoder, ZlibDecoder};
use flate2::write::GzEncoder;
use hyper::body::Bytes;
use hyper::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderName, HeaderValue};
use hyper::{Method, Response, StatusCode};
use serde_json::{Value, json};
use solana_rpc_router::app::config::Config;
use solana_rpc_router::app::methods::{AGAVE, CLOUDBREAK, SUPERBANK};
use solana_rpc_router::app::types::Backend;
use std::env::var;
use std::io::{Read, Write};
use tokio::net::TcpStream;

const GZIP: &str = "gzip";
const ZSTD: &str = "zstd";
const BOMB_BYTES: usize = 2 << 20;
const METRICS_TEXT: &str = "text/plain";
const SLOT_BUCKETS: &str = r#"router_request_seconds_bucket{method="getSlot","#;
const SLOT_COUNT: &str = r#"router_request_seconds_count{method="getSlot"}"#;
const REJECTIONS: [&str; 4] = ["400", "405", "413", "415"];

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let target = var("TARGET").unwrap_or_else(|_| config.listen.to_string());
    let mut cases = 0;
    cases += methods(&target).await?;
    cases += shapes(&target).await?;
    cases += batches(&target).await?;
    cases += transport(&target).await?;
    cases += codings(&target).await?;
    cases += metrics(&target).await?;
    cases += pools(&target, &config).await?;
    println!("check: {cases} cases ok");
    Ok(())
}

async fn send(
    target: &str,
    body: impl Into<Bytes>,
    headers: &[(HeaderName, &'static str)],
) -> Result<Response<Bytes>> {
    let mut request = request(target, Method::POST, body.into())?;
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    exchange(target, request).await
}

async fn post(target: &str, body: &str) -> Result<(StatusCode, Bytes)> {
    let reply = send(target, body.to_string(), &[]).await?;
    Ok((reply.status(), reply.into_body()))
}

fn encode(coding: &str, plain: &[u8]) -> Result<Vec<u8>> {
    if coding == ZSTD {
        return zstd::encode_all(plain, 0).context("zstd encode");
    }
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(plain).context("gzip encode")?;
    encoder.finish().context("gzip finish")
}

fn decode(coding: &str, packed: &[u8]) -> Result<Vec<u8>> {
    let mut plain = Vec::new();
    match coding {
        ZSTD => return zstd::decode_all(packed).context("zstd decode"),
        GZIP => GzDecoder::new(packed)
            .read_to_end(&mut plain)
            .context("gzip decode")?,
        _ => ZlibDecoder::new(packed)
            .read_to_end(&mut plain)
            .context("deflate decode")?,
    };
    Ok(plain)
}

async fn value(target: &str, body: &str) -> Result<Value> {
    let (status, reply) = post(target, body).await?;
    ensure!(status == StatusCode::OK, "status {status} for {body}");
    serde_json::from_slice(&reply).context("reply json")
}

fn served(reply: &Value, backend: Backend, method: &str, id: Value) -> Result<()> {
    ensure!(
        reply["result"]["backend"] == backend.name(),
        "backend of {method}: {reply}"
    );
    ensure!(
        reply["result"]["method"] == method,
        "method of {method}: {reply}"
    );
    ensure!(reply["id"] == id, "id of {method}: {reply}");
    Ok(())
}

fn refused(reply: &Value, backend: Backend, code: i64) -> Result<()> {
    ensure!(
        reply["error"]["message"] == backend.name() && reply["error"]["code"] == code,
        "refusal: {reply}"
    );
    Ok(())
}

async fn methods(target: &str) -> Result<usize> {
    let mut cases = 0;
    for (backend, methods) in [
        (Backend::Cloudbreak, CLOUDBREAK),
        (Backend::Superbank, SUPERBANK),
        (Backend::Agave, AGAVE),
    ] {
        for method in methods.iter().filter(|method| **method != BLOCK_METHOD) {
            cases += 1;
            served(
                &value(target, &call(cases as u64, method, "[]")).await?,
                backend,
                method,
                json!(cases),
            )?;
        }
    }
    served(
        &value(target, &call(7, "getNothing", "[]")).await?,
        Backend::Agave,
        "getNothing",
        json!(7),
    )?;
    Ok(cases + 1)
}

async fn shapes(target: &str) -> Result<usize> {
    let decoys = " {\n \"params\" : [ {\"method\":\"getBlock\"}, \"\\\"method\\\":\\\"getTransaction\\\"\" ] ,\r\n\t\"id\" : \"a\" , \"method\"\t:\t\"getBalance\" , \"jsonrpc\" : \"2.0\" } ";
    served(
        &value(target, decoys).await?,
        Backend::Cloudbreak,
        "getBalance",
        json!("a"),
    )?;
    let nested = r#"{"jsonrpc":"2.0","id":null,"params":{"method":"getBlock","deep":[[{"method":"sendTransaction"}]]},"method":"getEpochSchedule"}"#;
    served(
        &value(target, nested).await?,
        Backend::Superbank,
        "getEpochSchedule",
        Value::Null,
    )?;
    refused(&value(target, "hello").await?, Backend::Agave, -32700)?;
    refused(&value(target, r#"{"id":1}"#).await?, Backend::Agave, -32600)?;
    refused(
        &value(target, r#"{"id":1,"method":5}"#).await?,
        Backend::Agave,
        -32600,
    )?;
    refused(
        &value(target, r#"{"id":1,"method":"getSlot""#).await?,
        Backend::Cloudbreak,
        -32700,
    )?;
    let block = value(target, &call(BLOCK_ID, BLOCK_METHOD, "[1]")).await?;
    served(&block, Backend::Superbank, BLOCK_METHOD, json!(BLOCK_ID))?;
    ensure!(
        block["result"]["pad"].as_str().map(str::len) == Some(BLOCK_BYTES),
        "block pad length"
    );
    Ok(7)
}

async fn batches(target: &str) -> Result<usize> {
    let same = format!(
        "[{},{},{}]",
        call(1, "getSlot", "[]"),
        call(2, "getBalance", "[]"),
        call(3, "getAccountInfo", "[]")
    );
    let replies = value(target, &same).await?;
    for (index, method) in ["getSlot", "getBalance", "getAccountInfo"]
        .iter()
        .enumerate()
    {
        served(
            &replies[index],
            Backend::Cloudbreak,
            method,
            json!(index + 1),
        )?;
    }
    let mixed = format!(
        r#" [ {} , {}, {},{}, {{"jsonrpc":"2.0","method":"sendTransaction","params":[]}}, {{"id":"x","method":"getTransaction"}}, 5 ] "#,
        call(1, "getSlot", "[]"),
        call(2, "sendTransaction", "[\"]\"]"),
        call(3, "getBlockHeight", "[]"),
        call(4, "getBalance", "[{\"a\":[1,2]}]"),
    );
    let replies = value(target, &mixed).await?;
    ensure!(
        replies.as_array().map(Vec::len) == Some(6),
        "mixed batch length: {replies}"
    );
    served(&replies[0], Backend::Cloudbreak, "getSlot", json!(1))?;
    served(&replies[1], Backend::Agave, "sendTransaction", json!(2))?;
    served(&replies[2], Backend::Superbank, "getBlockHeight", json!(3))?;
    served(&replies[3], Backend::Cloudbreak, "getBalance", json!(4))?;
    served(
        &replies[4],
        Backend::Superbank,
        "getTransaction",
        json!("x"),
    )?;
    refused(&replies[5], Backend::Agave, -32600)?;
    refused(&value(target, "[]").await?, Backend::Agave, -32600)?;
    let silent =
        r#"[{"jsonrpc":"2.0","method":"getSlot"},{"jsonrpc":"2.0","method":"sendTransaction"}]"#;
    let (status, reply) = post(target, silent).await?;
    ensure!(
        status == StatusCode::OK && reply.is_empty(),
        "notification batch"
    );
    let (status, reply) = post(target, r#"[{"jsonrpc":"2.0","method":"getSlot"}]"#).await?;
    ensure!(status == StatusCode::OK && reply.is_empty(), "notification");
    Ok(5)
}

async fn transport(target: &str) -> Result<usize> {
    let reply = exchange(target, request(target, Method::GET, Bytes::new())?).await?;
    ensure!(
        reply.status() == StatusCode::METHOD_NOT_ALLOWED && reply.body().is_empty(),
        "get is refused"
    );
    let stats = health(target).await?;
    ensure!(
        stats["cloudbreak"][0]["requests"].as_u64() > Some(0),
        "health: {stats}"
    );
    let body = call(9, "getSlot", "[]");
    let chunked = format!(
        "POST / HTTP/1.1\r\nHost: router\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
        4,
        &body[..4],
        body.len() - 4,
        &body[4..]
    );
    let reply = raw(target, &chunked).await?;
    ensure!(
        reply.starts_with("HTTP/1.1 200") && reply.contains(r#""backend":"cloudbreak""#),
        "chunked request: {reply}"
    );
    let first = call(1, "getSlot", "[]");
    let second = call(2, "sendTransaction", "[]");
    let pipelined = format!(
        "POST / HTTP/1.1\r\nHost: router\r\nContent-Length: {}\r\n\r\n{first}POST / HTTP/1.1\r\nHost: router\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{second}",
        first.len(),
        second.len()
    );
    let reply = raw(target, &pipelined).await?;
    let (cloudbreak, agave) = (
        reply.find(r#""backend":"cloudbreak""#),
        reply.find(r#""backend":"agave""#),
    );
    ensure!(
        cloudbreak.is_some() && cloudbreak < agave && reply.matches("HTTP/1.1 200").count() == 2,
        "pipelined requests: {reply}"
    );
    let oversized = format!(
        "POST / HTTP/1.1\r\nHost: router\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        usize::MAX / 2
    );
    ensure!(
        raw(target, &oversized).await?.starts_with("HTTP/1.1 413"),
        "oversized request"
    );
    Ok(5)
}

async fn codings(target: &str) -> Result<usize> {
    let block = call(BLOCK_ID, BLOCK_METHOD, "[1]");
    let (_, plain) = post(target, &block).await?;
    for (accepted, coding) in [
        ("br, gzip", GZIP),
        ("gzip;q=0, zstd", ZSTD),
        ("gzip, zstd;q=0.5", ZSTD),
        ("deflate, gzip", DEFLATE),
    ] {
        let reply = send(target, block.clone(), &[(ACCEPT_ENCODING, accepted)]).await?;
        ensure!(
            reply
                .headers()
                .get(CONTENT_ENCODING)
                .is_some_and(|value| value == coding),
            "coding for {accepted}: {:?}",
            reply.headers()
        );
        ensure!(
            reply.body().len() < plain.len() && decode(coding, reply.body())? == plain,
            "{coding} answer for {accepted}"
        );
    }
    let small = send(
        target,
        call(1, "getSlot", "[]"),
        &[(ACCEPT_ENCODING, "gzip, zstd")],
    )
    .await?;
    ensure!(
        !small.headers().contains_key(CONTENT_ENCODING),
        "small answer stays plain: {:?}",
        small.headers()
    );
    served(
        &serde_json::from_slice(small.body()).context("small answer")?,
        Backend::Cloudbreak,
        "getSlot",
        json!(1),
    )?;
    for coding in [GZIP, ZSTD] {
        let reply = send(
            target,
            encode(coding, call(4, "getBlockHeight", "[]").as_bytes())?,
            &[(CONTENT_ENCODING, coding)],
        )
        .await?;
        served(
            &serde_json::from_slice(reply.body()).context("answer to a compressed request")?,
            Backend::Superbank,
            "getBlockHeight",
            json!(4),
        )?;
    }
    let unknown = send(
        target,
        call(1, "getSlot", "[]"),
        &[(CONTENT_ENCODING, "br")],
    )
    .await?;
    ensure!(
        unknown.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unknown request coding: {}",
        unknown.status()
    );
    let bomb = send(
        target,
        encode(GZIP, &vec![b' '; BOMB_BYTES])?,
        &[(CONTENT_ENCODING, GZIP)],
    )
    .await?;
    ensure!(
        bomb.status() == StatusCode::PAYLOAD_TOO_LARGE,
        "request that expands over the limit: {}",
        bomb.status()
    );
    let broken = send(target, "hello", &[(CONTENT_ENCODING, ZSTD)]).await?;
    ensure!(
        broken.status() == StatusCode::BAD_REQUEST,
        "broken compressed request: {}",
        broken.status()
    );
    let methods = [
        "getSlot",
        "sendTransaction",
        "getBlockHeight",
        "getBalance",
        "getTransaction",
        "getIdentity",
    ];
    let calls: Vec<String> = methods
        .iter()
        .zip(1..)
        .map(|(method, id)| call(id, method, "[]"))
        .collect();
    let batch = send(
        target,
        encode(GZIP, format!("[{}]", calls.join(",")).as_bytes())?,
        &[(CONTENT_ENCODING, GZIP), (ACCEPT_ENCODING, ZSTD)],
    )
    .await?;
    ensure!(
        batch
            .headers()
            .get(CONTENT_ENCODING)
            .is_some_and(|value| value == ZSTD),
        "merged batch coding: {:?}",
        batch.headers()
    );
    let replies: Value =
        serde_json::from_slice(&decode(ZSTD, batch.body())?).context("merged batch")?;
    for ((method, id), backend) in methods.iter().zip(1..).zip([
        Backend::Cloudbreak,
        Backend::Agave,
        Backend::Superbank,
        Backend::Cloudbreak,
        Backend::Superbank,
        Backend::Agave,
    ]) {
        served(&replies[id - 1], backend, method, json!(id))?;
    }
    Ok(11)
}

async fn metrics(target: &str) -> Result<usize> {
    let reply = get(target, METRICS_PATH).await?;
    ensure!(
        reply.status() == StatusCode::OK
            && reply
                .headers()
                .get(CONTENT_TYPE)
                .is_some_and(|kind| kind.as_bytes().starts_with(METRICS_TEXT.as_bytes())),
        "metrics reply: {:?}",
        reply.headers()
    );
    let page = String::from_utf8(reply.body().to_vec()).context("metrics text")?;
    let mut samples = Vec::new();
    for line in page.lines().filter(|line| !line.starts_with('#')) {
        let (series, value) = line.rsplit_once(' ').context("metric line")?;
        let value: f64 = value
            .parse()
            .with_context(|| format!("metric value: {line}"))?;
        ensure!(
            page.contains(&format!(
                "# TYPE {} ",
                series
                    .split('{')
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches("_bucket")
                    .trim_end_matches("_sum")
                    .trim_end_matches("_count")
            )),
            "metric without a type: {line}"
        );
        samples.push((series, value));
    }
    let value = |wanted: &str| {
        samples
            .iter()
            .find(|(series, _)| *series == wanted)
            .map(|(_, value)| *value)
    };
    let buckets: Vec<f64> = samples
        .iter()
        .filter(|(series, _)| series.starts_with(SLOT_BUCKETS))
        .map(|(_, value)| *value)
        .collect();
    ensure!(
        buckets.is_sorted() && buckets.last().copied() == value(SLOT_COUNT) && buckets.len() > 1,
        "request histogram: {buckets:?}"
    );
    for status in REJECTIONS {
        ensure!(
            value(&format!("router_rejected_total{{status=\"{status}\"}}")) > Some(0.0),
            "rejections with {status}"
        );
    }
    for series in [
        "process_open_fds",
        "process_resident_memory_bytes",
        "router_request_bytes_total",
        "router_response_bytes_total",
        r#"router_thread_cpu_seconds_total{thread="router-0"}"#,
        r#"router_compressed_total{coding="zstd"}"#,
    ] {
        ensure!(value(series) > Some(0.0), "metric {series}");
    }
    let open: f64 = samples
        .iter()
        .filter(|(series, _)| series.starts_with("router_client_connections{"))
        .map(|(_, value)| value)
        .sum();
    ensure!(open > 0.0, "open client connections: {open}");
    Ok(4)
}

async fn pools(target: &str, config: &Config) -> Result<usize> {
    let stats = health(target).await?;
    let mut cases = 0;
    for backend in Backend::ALL {
        for (index, address) in config.backends.addresses(*backend).iter().enumerate() {
            let node = &stats[backend.name()][index];
            let alive = TcpStream::connect(address).await.is_ok();
            ensure!(
                node["address"] == address.as_str() && node["requests"].as_u64() > Some(0),
                "node without requests: {node}"
            );
            ensure!(
                (node["failures"].as_u64() == Some(0)) == alive,
                "failures of a node that is {}: {node}",
                if alive { "up" } else { "down" }
            );
            cases += 1;
        }
    }
    Ok(cases)
}
