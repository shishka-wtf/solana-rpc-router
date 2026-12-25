use hyper::StatusCode;
use std::time::Duration;

pub const CACHE_LINE: usize = 64;
pub const SLOTS_PER_METHOD: usize = 4;
pub const SEED_ATTEMPTS: u64 = 1 << 24;
pub const HASH_MULTIPLIER: u64 = 0x9E37_79B9_7F4A_7C15;

pub const BACKLOG: i32 = 4096;
pub const IO_EVENTS_PER_TICK: usize = 4;
pub const MAX_REQUEST_BYTES: usize = 1 << 20;
pub const MAX_BATCH_REPLY_BYTES: usize = 1 << 28;
pub const MAX_IDLE: usize = 256;

pub const HEADER_TIMEOUT: Duration = Duration::from_secs(60);
pub const BODY_TIMEOUT: Duration = Duration::from_secs(30);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
pub const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);
pub const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);
pub const FAILURE_LOG_INTERVAL: Duration = Duration::from_secs(1);

pub const LATENCY_WINDOW: Duration = Duration::from_secs(1);
pub const LATENCY_STEP: Duration = Duration::from_millis(1);
pub const NODE_RETEST: Duration = Duration::from_secs(10);
pub const SEND_ATTEMPTS: usize = 3;

pub const LATENCY_BUCKETS: usize = 28;
pub const BUCKETS_PER_LINE: usize = CACHE_LINE / size_of::<u64>() - 1;
pub const NANOS_PER_MICRO: u64 = 1_000;
pub const MICROS_PER_SECOND: f64 = 1e6;
pub const NANOS_PER_SECOND: u64 = 1_000_000_000;
pub const KILOBYTE: u64 = 1 << 10;
pub const REJECTIONS: [StatusCode; 7] = [
    StatusCode::BAD_REQUEST,
    StatusCode::METHOD_NOT_ALLOWED,
    StatusCode::REQUEST_TIMEOUT,
    StatusCode::PAYLOAD_TOO_LARGE,
    StatusCode::UNSUPPORTED_MEDIA_TYPE,
    StatusCode::BAD_GATEWAY,
    StatusCode::GATEWAY_TIMEOUT,
];
pub const OTHER_METHOD: &str = "other";
pub const BATCH_METHOD: &str = "batch";
pub const TASKS: &str = "/proc/self/task";
pub const TASK_NAME: &str = "comm";
pub const TASK_SCHEDULE: &str = "schedstat";
pub const STATUS: &str = "/proc/self/status";
pub const RESIDENT_KEY: &str = "VmRSS:";
pub const DESCRIPTORS: &str = "/proc/self/fd";
pub const LIMITS: &str = "/proc/self/limits";
pub const OPEN_FILES_KEY: &str = "Max open files";

pub const METHOD_KEY: &[u8] = b"method";
pub const ID_KEY: &[u8] = b"id";
pub const HEALTH_PATH: &str = "/health";
pub const METRICS_PATH: &str = "/metrics";
pub const JSON: &str = "application/json";
pub const METRICS_TEXT: &str = "text/plain; version=0.0.4";

pub const GZIP: &str = "gzip";
pub const ZSTD: &str = "zstd";
pub const WEIGHT_PREFIX: &str = "q=";
pub const VARY_VALUE: &str = "accept-encoding";
pub const COMPRESS_MIN_BYTES: u64 = 1024;
pub const COMPRESS_STEP_BYTES: usize = 8 << 10;
pub const COMPRESS_FRAME_BYTES: usize = 16 << 10;
pub const MAX_IDLE_ENCODERS: usize = 16;
pub const GZIP_LEVEL: u32 = 1;
pub const ZSTD_LEVEL: i32 = 1;
pub const GZIP_STORED_LEVEL: u32 = 6;
pub const ZSTD_STORED_LEVEL: i32 = 3;
pub const GZIP_HEADER: [u8; 10] = [0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff];
pub const DEFLATE_STORED_LAST: u8 = 1;
pub const ZSTD_RAW_LAST: u32 = 1;
pub const ZSTD_BLOCK_SIZE_SHIFT: u32 = 3;
pub const ZSTD_BLOCK_HEADER_BYTES: usize = 3;

pub const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];
