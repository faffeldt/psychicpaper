mod collect;
mod config;
mod db;
mod feed;
mod web;

use std::{
    io::{IsTerminal, stdout},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use tokio::{
    net::TcpListener,
    runtime::Runtime,
    signal::unix::{SignalKind, signal},
    sync::Notify,
    time::sleep,
};

const SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

fn main() -> Result<()> {
    let runtime = Runtime::new()?;
    let result = runtime.block_on(run());
    // A DNS lookup that hangs would otherwise keep the process alive.
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

async fn run() -> Result<()> {
    tracing_subscriber::fmt().with_ansi(stdout().is_terminal()).init();

    let config = config::Config::from_env()?;
    let db = db::Db::open(&config.db)?;
    let wake = Arc::new(Notify::new());
    let app = web::App {
        db: db.clone(),
        timezone: config.timezone,
        wake: wake.clone(),
    };
    let listener = TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.listen))?;
    let shutdown = shutdown_requested()?;
    let too_late = shutdown_requested()?;

    tracing::info!("listening on http://{}", config.listen);
    tokio::select! {
        result = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown) => result?,
        result = collect::run(db, config.interval, wake) => result?,
        // One stuck connection must not keep the service from stopping.
        () = async { too_late.await; sleep(SHUTDOWN_LIMIT).await } => tracing::warn!("stopped with open connections"),
    }
    Ok(())
}

fn shutdown_requested() -> Result<impl Future<Output = ()> + Send + 'static> {
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}
