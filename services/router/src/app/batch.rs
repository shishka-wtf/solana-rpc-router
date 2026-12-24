use crate::app::constants::{ID_KEY, MAX_BATCH_REPLY_BYTES, METHOD_KEY};
use crate::app::proxy::{Reply, forward, json, strip};
use crate::app::scan::{member, split, string};
use crate::app::types::Backend;
use crate::app::worker::Worker;
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::header::{ACCEPT_ENCODING, CONTENT_LENGTH, HeaderMap};
use hyper::http::request::Parts;
use hyper::{Method, Request, StatusCode, Uri};
use std::array::from_fn;
use tokio::task::spawn_local;

enum Plan {
    Whole(Backend),
    Mixed {
        bodies: [Vec<u8>; Backend::COUNT],
        order: Vec<Option<Backend>>,
    },
}

pub async fn answer(
    worker: &'static Worker,
    mut parts: Parts,
    body: Bytes,
) -> Result<Reply, StatusCode> {
    let (bodies, order) = match plan(worker, &body) {
        Plan::Whole(backend) => return forward(worker, backend, parts, body).await,
        Plan::Mixed { bodies, order } => (bodies, order),
    };
    strip(&mut parts.headers);
    parts.headers.remove(CONTENT_LENGTH);
    parts.headers.remove(ACCEPT_ENCODING);
    let tasks: Vec<_> = Backend::ALL
        .iter()
        .zip(bodies)
        .map(|(backend, body)| {
            spawn_local(exchange(
                worker,
                *backend,
                parts.uri.clone(),
                parts.headers.clone(),
                body,
            ))
        })
        .collect();
    let mut replies = Vec::with_capacity(Backend::COUNT);
    for task in tasks {
        replies.push(task.await.map_err(|_| StatusCode::BAD_GATEWAY)??);
    }
    merge(&replies, &order)
}

fn plan(worker: &Worker, body: &[u8]) -> Plan {
    let fallback = worker.table.fallback.backend;
    let Some(elements) = split(body) else {
        return Plan::Whole(fallback);
    };
    let methods: Vec<Option<&[u8]>> = elements
        .iter()
        .map(|element| member(element, METHOD_KEY).and_then(string))
        .collect();
    let backends: Vec<Backend> = methods
        .iter()
        .map(|method| method.map_or(fallback, |method| worker.table.lookup(method).backend))
        .collect();
    let first = backends.first().copied().unwrap_or(fallback);
    if backends.iter().all(|backend| *backend == first) {
        return Plan::Whole(first);
    }
    let mut bodies: [Vec<u8>; Backend::COUNT] = from_fn(|_| Vec::new());
    let mut order = Vec::with_capacity(elements.len());
    for ((element, method), backend) in elements.iter().zip(methods).zip(backends) {
        let body = &mut bodies[backend as usize];
        body.push(if body.is_empty() { b'[' } else { b',' });
        body.extend_from_slice(element);
        let notification = method.is_some() && member(element, ID_KEY).is_none();
        order.push((!notification).then_some(backend));
    }
    for body in bodies.iter_mut().filter(|body| !body.is_empty()) {
        body.push(b']');
    }
    Plan::Mixed { bodies, order }
}

async fn exchange(
    worker: &'static Worker,
    backend: Backend,
    uri: Uri,
    headers: HeaderMap,
    body: Vec<u8>,
) -> Result<Bytes, StatusCode> {
    if body.is_empty() {
        return Ok(Bytes::new());
    }
    let mut request = Request::new(Full::new(Bytes::from(body)));
    *request.method_mut() = Method::POST;
    *request.uri_mut() = uri;
    *request.headers_mut() = headers;
    let response = worker.upstreams[backend as usize].send(request).await?;
    if response.status() != StatusCode::OK {
        return Err(StatusCode::BAD_GATEWAY);
    }
    match Limited::new(response.into_body(), MAX_BATCH_REPLY_BYTES)
        .collect()
        .await
    {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(_) => Err(StatusCode::BAD_GATEWAY),
    }
}

fn merge(replies: &[Bytes], order: &[Option<Backend>]) -> Result<Reply, StatusCode> {
    let mut queues = Vec::with_capacity(replies.len());
    for (backend, reply) in Backend::ALL.iter().zip(replies) {
        let expected = order.iter().flatten().any(|target| target == backend);
        let elements = if expected {
            split(reply).ok_or(StatusCode::BAD_GATEWAY)?
        } else {
            Vec::new()
        };
        queues.push(elements.into_iter());
    }
    let mut body = Vec::with_capacity(replies.iter().map(Bytes::len).sum());
    for backend in order.iter().flatten() {
        let element = queues[*backend as usize]
            .next()
            .ok_or(StatusCode::BAD_GATEWAY)?;
        body.push(if body.is_empty() { b'[' } else { b',' });
        body.extend_from_slice(element);
    }
    if queues.iter().any(|queue| queue.len() != 0) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    if !body.is_empty() {
        body.push(b']');
    }
    Ok(json([Bytes::from(body)]))
}
