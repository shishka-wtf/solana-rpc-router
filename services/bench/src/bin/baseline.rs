use anyhow::{Context, Result};
use bench::JSON;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper::header::{CONTENT_TYPE, HeaderValue};
use hyper::server::conn::http1::Builder;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::{TokioExecutor, TokioIo};
use serde_json::Value;
use solana_rpc_router::app::config::Config;
use solana_rpc_router::app::methods::routes;
use solana_rpc_router::app::types::Backend;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::thread::available_parallelism;
use tokio::net::TcpListener;

struct Naive {
    client: Client<HttpConnector, Full<Bytes>>,
    routes: HashMap<String, Backend>,
    fallback: Backend,
    urls: Vec<String>,
}

fn main() -> Result<()> {
    let config = Config::load()?;
    let workers = match config.workers {
        Some(workers) => workers,
        None => available_parallelism()
            .context("available parallelism")?
            .get(),
    };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
        .context("runtime")?;
    runtime.block_on(serve(config))
}

async fn serve(config: Config) -> Result<()> {
    let mut connector = HttpConnector::new();
    connector.set_nodelay(true);
    let naive = Arc::new(Naive {
        client: Client::builder(TokioExecutor::new()).build(connector),
        routes: routes(&config.routes, false)
            .into_iter()
            .map(|(method, route)| (method, route.backend))
            .collect(),
        fallback: config.fallback,
        urls: Backend::ALL
            .iter()
            .map(|backend| format!("http://{}/", config.backends.addresses(*backend)[0]))
            .collect(),
    });
    let listener = TcpListener::bind(config.listen).await.context("bind")?;
    loop {
        let (stream, _) = listener.accept().await.context("accept")?;
        stream.set_nodelay(true).context("nodelay")?;
        let naive = naive.clone();
        tokio::spawn(Builder::new().serve_connection(
            TokioIo::new(stream),
            service_fn(move |request| handle(naive.clone(), request)),
        ));
    }
}

async fn handle(
    naive: Arc<Naive>,
    request: Request<Incoming>,
) -> Result<Response<Full<Bytes>>, Infallible> {
    Ok(match proxy(&naive, request).await {
        Ok(response) => response,
        Err(_) => {
            let mut response = Response::new(Full::default());
            *response.status_mut() = StatusCode::BAD_GATEWAY;
            response
        }
    })
}

async fn proxy(naive: &Naive, request: Request<Incoming>) -> Result<Response<Full<Bytes>>> {
    let body = request
        .into_body()
        .collect()
        .await
        .context("request body")?
        .to_bytes();
    let call: Value = serde_json::from_slice(&body).context("request json")?;
    let backend = call
        .get("method")
        .and_then(Value::as_str)
        .and_then(|method| naive.routes.get(method))
        .copied()
        .unwrap_or(naive.fallback);
    let forwarded = Request::post(naive.urls[backend as usize].as_str())
        .header(CONTENT_TYPE, JSON)
        .body(Full::new(Bytes::from(
            serde_json::to_vec(&call).context("request encode")?,
        )))
        .context("upstream request")?;
    let reply = naive
        .client
        .request(forwarded)
        .await
        .context("upstream")?
        .into_body()
        .collect()
        .await
        .context("upstream body")?
        .to_bytes();
    let mut response = Response::new(Full::new(reply));
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(JSON));
    Ok(response)
}
