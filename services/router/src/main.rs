use anyhow::Result;
use logger_base::{info, setup};
use solana_rpc_router::app::App;
use solana_rpc_router::app::config::Config;
use solana_rpc_router::logger::LoggerTitle;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let app = init()?;
    info(LoggerTitle::AppStarting, None::<String>);
    app.run().await
}

fn init() -> Result<App> {
    setup();
    let config = Config::load()?;
    App::new(config)
}
