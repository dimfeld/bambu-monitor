use anyhow::{Context, Result};
use bambu_monitor::{config::Args, run};
use clap::Parser;
use tokio::{
    net::TcpListener,
    signal::{
        ctrl_c,
        unix::{SignalKind, signal},
    },
};
use tokio_util::sync::CancellationToken;
use tracing::level_filters::LevelFilter;
use tracing_subscriber::{Layer, filter::Targets, layer::SubscriberExt, util::SubscriberInitExt};

#[tokio::main]
async fn main() -> Result<()> {
    let settings = Args::parse().load()?;
    let level: LevelFilter = settings
        .config
        .logging
        .level
        .parse()
        .context("Invalid log level")?;
    // Do not enable third-party HTTP or MQTT wire logs, even at trace level.
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_filter(Targets::new().with_target("bambu_monitor", level)),
        )
        .init();
    let listener = TcpListener::bind(settings.config.server.listen)
        .await
        .context("Cannot bind HTTP listener")?;
    let stop = CancellationToken::new();
    let mut term = signal(SignalKind::terminate())?;
    let monitor = run(listener, settings, stop.clone());
    tokio::pin!(monitor);
    tokio::select! {
        result = &mut monitor => return result,
        signal = ctrl_c() => signal?,
        _ = term.recv() => {},
    }
    stop.cancel();
    monitor.await
}
