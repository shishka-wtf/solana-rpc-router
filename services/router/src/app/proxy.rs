use crate::app::batch;
use crate::app::compress::{Coding, Compressed, compress};
use crate::app::constants::{
    BODY_TIMEOUT, HEALTH_PATH, HOP_BY_HOP, JSON, MAX_REQUEST_BYTES, METRICS_PATH, METRICS_TEXT,
};
#[cfg(feature = "head")]
use crate::app::head;
use crate::app::metrics::page;
use crate::app::pool::now;
use crate::app::scan::{Envelope, envelope};
use crate::app::stats::{Active, add, snapshot};
use crate::app::types::Backend;
use crate::app::upstream::Relay;
use crate::app::worker::Worker;
use http_body_util::{BodyExt, Either, Full, LengthLimitError, Limited};
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue};
use hyper::http::request::Parts;
use hyper::{Method, Request, Response, StatusCode, Version};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::pin::Pin;
use std::task::{Context, Poll};
use tokio::time::timeout;

pub type Reply = Response<Either<Relay, Pieces>>;

#[derive(Default)]
pub struct Pieces {
    pieces: VecDeque<Bytes>,
}

pub async fn handle(
    worker: &'static Worker,
    request: Request<Incoming>,
) -> Result<Response<Compressed<Either<Relay, Pieces>>>, Infallible> {
    let coding = worker.coding(request.headers());
    if request.method() != Method::POST {
        let reply = conclude(worker, probe(worker, &request));
        return Ok(compress(reply, coding, worker, None));
    }
    let active = Active::new(&worker.own.active);
    let started = now();
    let mut label = worker.table.fallback.label;
    let reply = answer(worker, request, &mut label).await;
    worker.own.methods[label as usize].record(now().saturating_sub(started));
    Ok(compress(
        conclude(worker, reply),
        coding,
        worker,
        Some(active),
    ))
}

fn conclude(worker: &Worker, reply: Result<Reply, StatusCode>) -> Reply {
    reply.unwrap_or_else(|status| {
        worker.own.reject(status);
        failure(status)
    })
}

async fn answer(
    worker: &'static Worker,
    request: Request<Incoming>,
    label: &mut u8,
) -> Result<Reply, StatusCode> {
    let (mut parts, body) = request.into_parts();
    let body = read(body).await?;
    add(&worker.own.received, body.len() as u64);
    let body = expand(&mut parts.headers, body)?;
    let route = match envelope(&body) {
        Envelope::Call(method) => worker.table.lookup(method),
        Envelope::Batch => {
            *label = worker.table.batch;
            return batch::answer(worker, parts, body).await;
        }
        Envelope::Other => worker.table.fallback,
    };
    *label = route.label;
    #[cfg(feature = "head")]
    if let Some(reply) = head::answer(worker, route.hook, &parts.headers, &body).await {
        return Ok(reply);
    }
    forward(worker, route.backend, parts, body).await
}

pub async fn forward(
    worker: &'static Worker,
    backend: Backend,
    mut parts: Parts,
    body: Bytes,
) -> Result<Reply, StatusCode> {
    strip(&mut parts.headers);
    parts.version = Version::HTTP_11;
    let response = worker.pools[backend as usize]
        .send(Request::from_parts(parts, Full::new(body)))
        .await?;
    let (mut parts, body) = response.into_parts();
    strip(&mut parts.headers);
    Ok(Response::from_parts(parts, Either::Left(body)))
}

pub fn strip(headers: &mut HeaderMap) {
    headers.retain(|name, _| !HOP_BY_HOP.contains(&name.as_str()));
}

pub fn json(pieces: impl Into<VecDeque<Bytes>>) -> Reply {
    typed(JSON, pieces)
}

fn typed(kind: &'static str, pieces: impl Into<VecDeque<Bytes>>) -> Reply {
    let mut reply = Response::new(Either::Right(Pieces {
        pieces: pieces.into(),
    }));
    reply
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static(kind));
    reply
}

async fn read(body: Incoming) -> Result<Bytes, StatusCode> {
    if body.size_hint().lower() > MAX_REQUEST_BYTES as u64 {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    match timeout(
        BODY_TIMEOUT,
        Limited::new(body, MAX_REQUEST_BYTES).collect(),
    )
    .await
    {
        Ok(Ok(collected)) => Ok(collected.to_bytes()),
        Ok(Err(error)) if error.is::<LengthLimitError>() => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Ok(Err(_)) => Err(StatusCode::BAD_REQUEST),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

fn expand(headers: &mut HeaderMap, body: Bytes) -> Result<Bytes, StatusCode> {
    let Some(declared) = headers.remove(CONTENT_ENCODING) else {
        return Ok(body);
    };
    let coding = declared
        .to_str()
        .ok()
        .and_then(Coding::named)
        .ok_or(StatusCode::UNSUPPORTED_MEDIA_TYPE)?;
    let plain = coding.expand(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    if plain.len() > MAX_REQUEST_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    headers.remove(CONTENT_LENGTH);
    Ok(plain.into())
}

fn probe(worker: &'static Worker, request: &Request<Incoming>) -> Result<Reply, StatusCode> {
    match (request.method(), request.uri().path()) {
        (&Method::GET, HEALTH_PATH) => Ok(json([Bytes::from(snapshot(
            &worker.pools,
            worker.stats,
            worker.gauges,
        ))])),
        (&Method::GET, METRICS_PATH) => Ok(typed(METRICS_TEXT, [Bytes::from(page(worker))])),
        _ => Err(StatusCode::METHOD_NOT_ALLOWED),
    }
}

fn failure(status: StatusCode) -> Reply {
    let mut reply = Response::new(Either::Right(Pieces::default()));
    *reply.status_mut() = status;
    reply
}

impl Body for Pieces {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        Poll::Ready(self.pieces.pop_front().map(|piece| Ok(Frame::data(piece))))
    }

    fn is_end_stream(&self) -> bool {
        self.pieces.is_empty()
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.pieces.iter().map(|piece| piece.len() as u64).sum())
    }
}
