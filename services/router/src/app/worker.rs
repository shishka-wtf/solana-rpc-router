use crate::app::App;
use crate::app::compress::{Coding, Encoders};
use crate::app::constants::{
    ACCEPT_BACKOFF, BACKLOG, DRAIN_TIMEOUT, HEADER_TIMEOUT, IO_EVENTS_PER_TICK,
};
#[cfg(feature = "head")]
use crate::app::head::Head;
use crate::app::pool::Pool;
use crate::app::proxy::handle;
use crate::app::stats::{Active, Gauges, Stats, bump};
use crate::app::table::Table;
use crate::app::types::Backend;
use anyhow::{Context, Result, ensure};
use core_affinity::CoreId;
use hyper::header::HeaderMap;
use hyper::server::conn::http1::Builder;
use hyper::service::service_fn;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use socket2::{Domain, Protocol, Socket, Type};
use std::array::from_fn;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::runtime::LocalOptions;
use tokio::sync::watch::Receiver;
use tokio::task::spawn_local;
use tokio::time::{sleep, timeout};

pub struct Worker {
    pub table: &'static Table,
    pub pools: [Pool; Backend::COUNT],
    pub stats: &'static [Stats],
    pub own: &'static Stats,
    pub gauges: &'static Gauges,
    pub compress: bool,
    pub encoders: Encoders,
    #[cfg(feature = "head")]
    pub head: Option<&'static Head>,
}

impl Worker {
    pub fn new(app: &App, index: usize) -> Self {
        let own = &app.stats[index];
        let pools = from_fn(|backend| {
            Pool::new(
                app.config.backends.addresses(Backend::ALL[backend]),
                &own.backends[backend],
            )
        });
        Self {
            table: app.table,
            pools,
            stats: app.stats,
            own,
            gauges: app.gauges,
            compress: app.config.compress != Some(false),
            encoders: Encoders::default(),
            #[cfg(feature = "head")]
            head: app.head,
        }
    }

    pub fn coding(&self, headers: &HeaderMap) -> Option<Coding> {
        if self.compress {
            Coding::accepted(headers)
        } else {
            None
        }
    }
}

pub fn listen(address: SocketAddr) -> Result<std::net::TcpListener> {
    let socket = Socket::new(
        Domain::for_address(address),
        Type::STREAM,
        Some(Protocol::TCP),
    )
    .context("listen socket")?;
    socket
        .set_reuse_address(true)
        .context("listen reuse address")?;
    socket.set_reuse_port(true).context("listen reuse port")?;
    socket.set_nonblocking(true).context("listen nonblocking")?;
    socket.bind(&address.into()).context("listen bind")?;
    socket.listen(BACKLOG).context("listen backlog")?;
    Ok(socket.into())
}

pub fn run(
    worker: Worker,
    listener: std::net::TcpListener,
    stopped: Receiver<bool>,
    core: Option<usize>,
) -> Result<()> {
    if let Some(id) = core {
        ensure!(
            core_affinity::set_for_current(CoreId { id }),
            "worker core pin"
        );
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_io_events_per_tick(IO_EVENTS_PER_TICK)
        .build_local(LocalOptions::default())
        .context("worker runtime")?;
    runtime.block_on(serve(Box::leak(Box::new(worker)), listener, stopped))
}

async fn serve(
    worker: &'static Worker,
    listener: std::net::TcpListener,
    mut stopped: Receiver<bool>,
) -> Result<()> {
    let listener = TcpListener::from_std(listener).context("listener registration")?;
    let mut http = Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(HEADER_TIMEOUT);
    let graceful = GracefulShutdown::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    if stream.set_nodelay(true).is_ok() {
                        let open = Active::new(&worker.own.connections);
                        let service = service_fn(move |request| {
                            let _open = &open;
                            handle(worker, request)
                        });
                        spawn_local(graceful.watch(http.serve_connection(TokioIo::new(stream), service)));
                    }
                }
                Err(_) => {
                    bump(&worker.own.refused);
                    sleep(ACCEPT_BACKOFF).await;
                }
            },
            _ = stopped.changed() => break,
        }
    }
    drop(listener);
    timeout(DRAIN_TIMEOUT, graceful.shutdown()).await.ok();
    Ok(())
}
