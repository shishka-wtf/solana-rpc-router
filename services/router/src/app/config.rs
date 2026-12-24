use crate::app::types::Backend;
use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::net::SocketAddr;

#[derive(Deserialize)]
pub struct Config {
    pub listen: SocketAddr,
    pub workers: Option<usize>,
    pub cores: Option<Vec<usize>>,
    pub backends: Backends,
    pub fallback: Backend,
    #[serde(default)]
    pub routes: BTreeMap<String, Backend>,
    pub compress: Option<bool>,
    pub head: Option<HeadConfig>,
}

#[derive(Deserialize)]
pub struct HeadConfig {
    pub geyser: String,
    pub slots: usize,
    pub threads: usize,
    pub memo_megabytes: u64,
}

#[derive(Deserialize)]
pub struct Backends {
    pub agave: String,
    pub cloudbreak: String,
    pub superbank: String,
}

impl Config {
    pub fn load() -> Result<Self> {
        let path =
            std::env::var("CONFIG_PATH").unwrap_or_else(|_| "configs/router.yaml".to_string());
        serde_norway::from_str(&std::fs::read_to_string(&path).context("config file")?)
            .context("config yaml")
    }
}

impl Backends {
    pub fn address(&self, backend: Backend) -> &str {
        match backend {
            Backend::Agave => &self.agave,
            Backend::Cloudbreak => &self.cloudbreak,
            Backend::Superbank => &self.superbank,
        }
    }
}
