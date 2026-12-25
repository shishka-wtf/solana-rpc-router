pub mod batch;
pub mod compress;
pub mod config;
pub mod constants;
#[cfg(feature = "head")]
pub mod head;
pub mod methods;
pub mod metrics;
pub mod pool;
pub mod proxy;
pub mod scan;
pub mod stats;
pub mod table;
pub mod types;
pub mod upstream;
pub mod worker;

use crate::logger::LoggerTitle;
use anyhow::{Context, Result, bail, ensure};
use config::Config;
use logger_base::info;
use methods::routes;
use stats::{Gauges, Stats};
use std::thread::{Builder, available_parallelism};
use table::Table;
use tokio::signal::ctrl_c;
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch::channel;
use types::{Backend, Hook, Route};
use valuable::Valuable;
use worker::{Worker, listen, run};

pub struct App {
    pub config: Config,
    pub table: &'static Table,
    pub stats: &'static [Stats],
    pub gauges: &'static Gauges,
    #[cfg(feature = "head")]
    pub head: Option<&'static head::Head>,
}

impl App {
    pub fn new(config: Config) -> Result<Self> {
        let workers = match (&config.cores, config.workers) {
            (Some(cores), _) => cores.len(),
            (None, Some(workers)) => workers,
            (None, None) => available_parallelism()
                .context("available parallelism")?
                .get(),
        };
        let fallback = Route {
            backend: config.fallback,
            hook: Hook::None,
            label: 0,
        };
        ensure!(
            cfg!(feature = "head") || config.head.is_none(),
            "head section needs a build with the head feature"
        );
        for backend in Backend::ALL {
            ensure!(
                !config.backends.addresses(*backend).is_empty(),
                "backend {} needs an address",
                backend.name()
            );
        }
        let table = Box::leak(Box::new(Table::new(
            &routes(&config.routes, config.head.is_some()),
            fallback,
        )?));
        let stats = Box::leak(
            (0..workers)
                .map(|_| Stats::new(&config.backends, table.labels.len()))
                .collect::<Box<[Stats]>>(),
        );
        let gauges = Box::leak(Box::new(Gauges::default()));
        Ok(Self {
            #[cfg(feature = "head")]
            head: match &config.head {
                Some(head) => Some(Box::leak(Box::new(head::Head::new(head, gauges)?))),
                None => None,
            },
            config,
            table,
            stats,
            gauges,
        })
    }

    pub async fn run(self) -> Result<()> {
        let (stop, stopped) = channel(false);
        let mut threads = Vec::with_capacity(self.stats.len());
        for index in 0..self.stats.len() {
            let listener = listen(self.config.listen)?;
            let worker = Worker::new(&self, index);
            let core = self.config.cores.as_ref().map(|cores| cores[index]);
            let stopped = stopped.clone();
            let thread = Builder::new()
                .name(format!("router-{index}"))
                .spawn(move || run(worker, listener, stopped, core));
            threads.push(thread.context("worker thread")?);
        }
        info(
            LoggerTitle::AppListening,
            Listening {
                address: self.config.listen.to_string(),
                workers: threads.len(),
            },
        );
        #[cfg(feature = "head")]
        if let (Some(head), Some(config)) = (self.head, &self.config.head) {
            tokio::spawn(head::geyser::run(head, config.geyser.clone()));
        }
        let mut terminate = signal(SignalKind::terminate()).context("terminate signal")?;
        tokio::select! {
            _ = ctrl_c() => {}
            _ = terminate.recv() => {}
        }
        info(LoggerTitle::AppStopping, None::<String>);
        stop.send(true).context("stop signal")?;
        for thread in threads {
            match thread.join() {
                Ok(result) => result?,
                Err(_) => bail!("worker thread panic"),
            }
        }
        Ok(())
    }
}

#[derive(Valuable)]
struct Listening {
    address: String,
    workers: usize,
}
