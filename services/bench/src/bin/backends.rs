use anyhow::{Context, Result};
use bench::{
    BLOCK_BYTES, BLOCK_ID, BLOCK_METHOD, DEFLATE, HEAVY_METHOD, JSON, MEDIUM_BYTES, MEDIUM_ID,
    MEDIUM_METHOD, PAD_BYTES, knob, pad,
};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_TYPE, HeaderValue};
use hyper::server::conn::http1::Builder;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use serde_json::Value;
use solana_rpc_router::app::config::Config;
use solana_rpc_router::app::types::Backend;
use std::convert::Infallible;
use std::env::var;
use std::io::Write;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time::sleep;

struct Mock {
    name: &'static str,
    pad: String,
    medium: Bytes,
    block: Bytes,
    delay: Duration,
    heavy: Duration,
    limit: Semaphore,
    status: StatusCode,
}

#[tokio::main]
async fn main() -> Result<()> {
    let config = Config::load()?;
    let only = var("ONLY").ok();
    let mut servers = Vec::new();
    for backend in Backend::ALL {
        let mock = Arc::new(mock(backend.name())?);
        for address in config.backends.addresses(*backend) {
            let port = address.rsplit(':').next().unwrap_or_default();
            if only
                .as_ref()
                .is_some_and(|only| !only.split(',').any(|served| served == port))
            {
                continue;
            }
            let listener = TcpListener::bind(address).await.context("mock bind")?;
            servers.push(tokio::spawn(serve(listener, mock.clone())));
        }
    }
    for server in servers {
        server.await.context("mock task")??;
    }
    Ok(())
}

fn mock(name: &'static str) -> Result<Mock> {
    let medium = Bytes::from(answer(
        name,
        MEDIUM_METHOD,
        &pad(MEDIUM_BYTES),
        &Value::from(MEDIUM_ID),
    ));
    let block = Bytes::from(answer(
        name,
        BLOCK_METHOD,
        &pad(BLOCK_BYTES),
        &Value::from(BLOCK_ID),
    ));
    Ok(Mock {
        name,
        pad: pad(PAD_BYTES),
        medium,
        block,
        delay: Duration::from_millis(knob("DELAY_MS", 0)? as u64),
        heavy: Duration::from_millis(knob("HEAVY_MS", 0)? as u64),
        limit: Semaphore::new(knob("LIMIT", Semaphore::MAX_PERMITS)?),
        status: StatusCode::from_u16(knob("STATUS", StatusCode::OK.as_u16().into())? as u16)
            .context("mock status")?,
    })
}

async fn serve(listener: TcpListener, mock: Arc<Mock>) -> Result<()> {
    loop {
        let (stream, _) = listener.accept().await.context("mock accept")?;
        stream.set_nodelay(true).context("mock nodelay")?;
        let mock = mock.clone();
        tokio::spawn(Builder::new().serve_connection(
            TokioIo::new(stream),
            service_fn(move |request| handle(mock.clone(), request)),
        ));
    }
}

async fn handle(
    mock: Arc<Mock>,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    let deflated = request
        .headers()
        .get(ACCEPT_ENCODING)
        .is_some_and(|accepted| accepted.as_bytes().starts_with(DEFLATE.as_bytes()));
    let body = match request.into_body().collect().await {
        Ok(collected) => collected.to_bytes(),
        Err(_) => Bytes::new(),
    };
    let heavy = body
        .windows(HEAVY_METHOD.len())
        .any(|window| window == HEAVY_METHOD.as_bytes());
    let wait = if heavy {
        mock.delay + mock.heavy
    } else {
        mock.delay
    };
    let _served = mock.limit.acquire().await;
    if !wait.is_zero() {
        sleep(wait).await;
    }
    let reply = reply(&mock, &body);
    let mut response = Response::new(Full::new(if deflated { deflate(&reply) } else { reply }));
    *response.status_mut() = mock.status;
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON));
    if deflated {
        response
            .headers_mut()
            .insert(CONTENT_ENCODING, HeaderValue::from_static(DEFLATE));
    }
    Ok(response)
}

fn deflate(plain: &[u8]) -> Bytes {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    encoder
        .write_all(plain)
        .and_then(|_| encoder.finish())
        .map(Bytes::from)
        .unwrap_or_default()
}

fn reply(mock: &Mock, body: &[u8]) -> Bytes {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Array(calls)) if !calls.is_empty() => {
            let replies: Vec<String> = calls
                .iter()
                .filter_map(|call| single(mock, call))
                .map(|reply| String::from_utf8_lossy(&reply).into_owned())
                .collect();
            if replies.is_empty() {
                Bytes::new()
            } else {
                Bytes::from(format!("[{}]", replies.join(",")))
            }
        }
        Ok(Value::Array(_)) => Bytes::from(failure(mock.name, -32600, &Value::Null)),
        Ok(call) => single(mock, &call).unwrap_or_default(),
        Err(_) => Bytes::from(failure(mock.name, -32700, &Value::Null)),
    }
}

fn single(mock: &Mock, call: &Value) -> Option<Bytes> {
    match (call.get("method").and_then(Value::as_str), call.get("id")) {
        (Some(_), None) => None,
        (Some(BLOCK_METHOD), Some(id)) if id.as_u64() == Some(BLOCK_ID) => Some(mock.block.clone()),
        (Some(MEDIUM_METHOD), Some(id)) if id.as_u64() == Some(MEDIUM_ID) => {
            Some(mock.medium.clone())
        }
        (Some(method), Some(id)) => Some(Bytes::from(answer(mock.name, method, &mock.pad, id))),
        (None, id) => Some(Bytes::from(failure(
            mock.name,
            -32600,
            id.unwrap_or(&Value::Null),
        ))),
    }
}

fn answer(name: &str, method: &str, pad: &str, id: &Value) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","result":{{"backend":"{name}","method":"{method}","pad":"{pad}"}},"id":{id}}}"#
    )
}

fn failure(name: &str, code: i64, id: &Value) -> String {
    format!(r#"{{"jsonrpc":"2.0","error":{{"code":{code},"message":"{name}"}},"id":{id}}}"#)
}
