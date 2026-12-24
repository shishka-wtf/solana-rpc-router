use crate::app::constants::{CONNECT_TIMEOUT, FAILURE_LOG_INTERVAL, MAX_IDLE, RESPONSE_TIMEOUT};
use crate::app::stats::{Counters, bump};
use crate::logger::LoggerTitle;
use anyhow::{Context as _, Error, Result};
use http_body_util::Full;
use hyper::body::{Body, Bytes, Frame, Incoming, SizeHint};
use hyper::client::conn::http1::{SendRequest, handshake};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use logger_base::warn;
use std::cell::{Cell, RefCell};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Instant;
use tokio::net::TcpStream;
use tokio::task::spawn_local;
use tokio::time::timeout;
use valuable::Valuable;

pub type Sender = SendRequest<Full<Bytes>>;

pub struct Upstream {
    address: String,
    counters: &'static Counters,
    idle: RefCell<Vec<Sender>>,
    logged: Cell<Option<Instant>>,
}

pub struct Relay {
    body: Incoming,
    lease: Option<(Sender, &'static Upstream)>,
}

impl Upstream {
    pub fn new(address: String, counters: &'static Counters) -> Self {
        Self {
            address,
            counters,
            idle: RefCell::new(Vec::new()),
            logged: Cell::new(None),
        }
    }

    pub async fn send(
        &'static self,
        request: Request<Full<Bytes>>,
    ) -> Result<Response<Relay>, StatusCode> {
        bump(&self.counters.requests);
        match timeout(RESPONSE_TIMEOUT, self.exchange(request)).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(error)) => {
                bump(&self.counters.failures);
                self.report(error);
                Err(StatusCode::BAD_GATEWAY)
            }
            Err(_) => {
                bump(&self.counters.timeouts);
                Err(StatusCode::GATEWAY_TIMEOUT)
            }
        }
    }

    async fn exchange(&'static self, mut request: Request<Full<Bytes>>) -> Result<Response<Relay>> {
        loop {
            let pooled = self.idle.borrow_mut().pop();
            let reused = pooled.is_some();
            let mut sender = match pooled {
                Some(sender) => sender,
                None => self.connect().await?,
            };
            if reused && sender.ready().await.is_err() {
                continue;
            }
            match sender.try_send_request(request).await {
                Ok(response) => return Ok(response.map(|body| Relay::new(body, sender, self))),
                Err(mut error) => match error.take_message() {
                    Some(unsent) if reused => request = unsent,
                    _ => return Err(error.into_error()).context("upstream exchange"),
                },
            }
        }
    }

    async fn connect(&self) -> Result<Sender> {
        let stream = timeout(CONNECT_TIMEOUT, TcpStream::connect(self.address.as_str()))
            .await
            .context("upstream connect timeout")?
            .context("upstream connect")?;
        stream.set_nodelay(true).context("upstream nodelay")?;
        let (sender, connection) = handshake(TokioIo::new(stream))
            .await
            .context("upstream handshake")?;
        spawn_local(connection);
        Ok(sender)
    }

    fn put(&self, sender: Sender) {
        let mut idle = self.idle.borrow_mut();
        if idle.len() < MAX_IDLE {
            idle.push(sender);
        }
    }

    fn report(&self, error: Error) {
        let now = Instant::now();
        if self
            .logged
            .get()
            .is_none_or(|logged| now.duration_since(logged) >= FAILURE_LOG_INTERVAL)
        {
            self.logged.set(Some(now));
            warn(
                LoggerTitle::UpstreamFailed,
                UpstreamFailure {
                    address: self.address.clone(),
                    reason: format!("{error:#}"),
                },
            );
        }
    }
}

impl Relay {
    fn new(body: Incoming, sender: Sender, upstream: &'static Upstream) -> Self {
        let mut relay = Self {
            body,
            lease: Some((sender, upstream)),
        };
        relay.settle(false);
        relay
    }

    fn settle(&mut self, ended: bool) {
        if (ended || self.body.is_end_stream())
            && let Some((sender, upstream)) = self.lease.take()
        {
            upstream.put(sender);
        }
    }
}

impl Body for Relay {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, hyper::Error>>> {
        let frame = ready!(Pin::new(&mut self.body).poll_frame(context));
        self.settle(frame.is_none());
        Poll::Ready(frame)
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

#[derive(Valuable)]
struct UpstreamFailure {
    address: String,
    reason: String,
}
