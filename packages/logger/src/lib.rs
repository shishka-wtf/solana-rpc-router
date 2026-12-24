use std::fmt::Display;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::time::ChronoUtc;

pub fn setup() {
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_timer(ChronoUtc::new("%Y-%m-%d(%H:%M:%S)".to_owned()))
        .with_target(false)
        .init();
}

pub fn info(title: impl Display, message: impl valuable::Valuable) {
    tracing::info!(
        title = %title,
        message = tracing::field::valuable(&message)
    );
}

pub fn warn(title: impl Display, message: impl valuable::Valuable) {
    tracing::warn!(
        title = %title,
        message = tracing::field::valuable(&message)
    );
}

pub fn error(title: impl Display, message: impl valuable::Valuable) {
    tracing::error!(
        title = %title,
        message = tracing::field::valuable(&message)
    );
}
