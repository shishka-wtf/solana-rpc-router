use anyhow::{Context, Result, ensure};
use http_body_util::{BodyExt, Full};
use hyper::body::Bytes;
use hyper::client::conn::http1::handshake;
use hyper::header::{CONTENT_TYPE, HOST};
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use std::env::var;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

pub const JSON: &str = "application/json";
pub const PAD_BYTES: usize = 256;
pub const BLOCK_BYTES: usize = 1 << 20;
pub const BLOCK_METHOD: &str = "getBlock";
pub const BLOCK_ID: u64 = 1;
pub const MEDIUM_BYTES: usize = 8 << 10;
pub const MEDIUM_METHOD: &str = "getMultipleAccounts";
pub const MEDIUM_ID: u64 = 2;
pub const CASE_TIMEOUT: Duration = Duration::from_secs(5);
pub const HEALTH_PATH: &str = "/health";
pub const METRICS_PATH: &str = "/metrics";
pub const HEAVY_METHOD: &str = "getProgramAccounts";
pub const DEFLATE: &str = "deflate";
pub const PAD_SEED: u64 = 0x9E37_79B9_7F4A_7C15;
pub const PAD_POOL: usize = 256;
pub const PAD_REUSE_PERCENT: usize = 60;
pub const PAD_OWNERS: usize = 8;
pub const PAD_KEY_BYTES: usize = 44;
pub const PAD_DATA_BYTES: usize = 24;
pub const PAD_LAMPORTS: usize = 1_000_000_000;
pub const PERCENT: usize = 100;
pub const BASE58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

struct Random(u64);

pub fn knob(name: &str, default: usize) -> Result<usize> {
    match var(name) {
        Ok(value) => value.parse().context("knob value"),
        Err(_) => Ok(default),
    }
}

impl Random {
    fn next(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 as usize
    }

    fn word(&mut self, length: usize) -> String {
        (0..length)
            .map(|_| BASE58[self.next() % BASE58.len()] as char)
            .collect()
    }
}

pub fn pad(bytes: usize) -> String {
    let mut random = Random(PAD_SEED);
    let owners: Vec<String> = (0..PAD_OWNERS)
        .map(|_| random.word(PAD_KEY_BYTES))
        .collect();
    let record = |random: &mut Random| {
        let owner = &owners[random.next() % PAD_OWNERS];
        let (key, lamports, data) = (
            random.word(PAD_KEY_BYTES),
            random.next() % PAD_LAMPORTS,
            random.word(PAD_DATA_BYTES),
        );
        format!(
            "pubkey={key};lamports={lamports};owner={owner};data={data};executable=false;rentEpoch=361;space=82|"
        )
    };
    let pool: Vec<String> = (0..PAD_POOL).map(|_| record(&mut random)).collect();
    let mut pad = String::new();
    while pad.len() < bytes {
        let known = random.next() % PERCENT < PAD_REUSE_PERCENT;
        pad.push_str(&if known {
            pool[random.next() % PAD_POOL].clone()
        } else {
            record(&mut random)
        });
    }
    pad.truncate(bytes);
    pad
}

pub fn call(id: u64, method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#)
}

pub fn request(target: &str, method: Method, body: Bytes) -> Result<Request<Full<Bytes>>> {
    Request::builder()
        .method(method)
        .uri("/")
        .header(HOST, target)
        .header(CONTENT_TYPE, JSON)
        .body(Full::new(body))
        .context("request")
}

pub async fn exchange(target: &str, request: Request<Full<Bytes>>) -> Result<Response<Bytes>> {
    let label = format!(
        "{} {} {:?}",
        request.method(),
        request.uri(),
        request.body()
    );
    timeout(CASE_TIMEOUT, async {
        let stream = TcpStream::connect(target).await.context("connect")?;
        let (mut sender, connection) =
            handshake(TokioIo::new(stream)).await.context("handshake")?;
        tokio::spawn(connection);
        let (parts, body) = sender
            .send_request(request)
            .await
            .context("send")?
            .into_parts();
        Ok(Response::from_parts(
            parts,
            body.collect().await.context("body")?.to_bytes(),
        ))
    })
    .await
    .with_context(|| format!("no reply in time: {label}"))?
}

pub async fn get(target: &str, path: &str) -> Result<Response<Bytes>> {
    let mut request = request(target, Method::GET, Bytes::new())?;
    *request.uri_mut() = path.parse().context("get uri")?;
    exchange(target, request).await
}

pub async fn health(target: &str) -> Result<Value> {
    let reply = get(target, HEALTH_PATH).await?;
    ensure!(
        reply.status() == StatusCode::OK,
        "health status {}",
        reply.status()
    );
    serde_json::from_slice(reply.body()).context("health json")
}

pub async fn raw(target: &str, request: &str) -> Result<String> {
    timeout(CASE_TIMEOUT, async {
        let mut stream = TcpStream::connect(target).await.context("raw connect")?;
        stream
            .write_all(request.as_bytes())
            .await
            .context("raw write")?;
        let mut reply = Vec::new();
        stream.read_to_end(&mut reply).await.context("raw read")?;
        Ok(String::from_utf8_lossy(&reply).into_owned())
    })
    .await
    .with_context(|| format!("no reply in time: {request}"))?
}
