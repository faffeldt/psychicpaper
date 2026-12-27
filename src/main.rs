mod agent;
mod ai;
mod collect;
mod config;
mod db;
mod feed;
mod login;
mod rank;
mod web;

use std::{
    future::pending,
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
    let login = login::Login::new(db.clone(), config.listen.port())?;
    let uses_login = matches!(&config.ai, Some(ai) if matches!(ai.key, config::Key::ChatGpt));
    let (ranker, agent) = match config.ai {
        Some(config) => {
            let ai = ai::Ai::new(&config, login.clone())?;
            let ranker = config.ranking_model.map(|model| rank::Ranker {
                db: db.clone(),
                ai: ai.clone(),
                model,
                ranking: rank::Ranking::default(),
            });
            let agent = config
                .chat_model
                .map(|model| {
                    let ranking = ranker.as_ref().map(|ranker| ranker.ranking.clone());
                    agent::Agent::new(db.clone(), ai, model, wake.clone(), ranking)
                })
                .transpose()?;
            (ranker, agent)
        }
        None => (None, None),
    };
    let app = web::App {
        db: db.clone(),
        timezone: config.timezone,
        wake: wake.clone(),
        ranking: ranker.as_ref().map(|ranker| ranker.ranking.clone()),
        agent,
        login: uses_login.then_some(login),
    };
    let ranking = async {
        match ranker {
            Some(ranker) => ranker.run().await,
            None => pending().await,
        }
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
        () = ranking => {}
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
