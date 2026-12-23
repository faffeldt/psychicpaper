mod collect;
mod config;
mod db;
mod feed;
mod web;

use std::{
    io::{IsTerminal, stdout},
    sync::Arc,
};

use anyhow::{Context, Result};
use tokio::{
    net::TcpListener,
    signal::unix::{SignalKind, signal},
    sync::Notify,
};

#[tokio::main]
async fn main() -> Result<()> {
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
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let shutdown = async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
        tracing::info!("shutting down");
    };

    tracing::info!("listening on http://{}", config.listen);
    tokio::select! {
        result = axum::serve(listener, web::router(app)).with_graceful_shutdown(shutdown) => result?,
        result = collect::run(db, config.interval, wake) => result?,
    }
    Ok(())
}
