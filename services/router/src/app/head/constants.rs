use std::time::Duration;

pub const RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
pub const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
pub const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(5);
pub const MAX_MESSAGE_BYTES: usize = 1 << 30;
pub const FILTER: &str = "head";
pub const THREAD_NAME: &str = "router-head";
pub const TOKEN_VARIABLE: &str = "GEYSER_X_TOKEN";

pub const SIGNATURES_PER_SLOT: usize = 4096;
pub const POSITION_BITS: u32 = 16;
pub const INDEX_SEED: u64 = 0;
pub const MEGABYTE: u64 = 1 << 20;

pub const PARAMS_KEY: &[u8] = b"params";
pub const RESULT_PREFIX: &[u8] = br#"{"jsonrpc":"2.0","result":"#;
pub const ID_PREFIX: &[u8] = br#","id":"#;
pub const CLOSE: &[u8] = b"}";
