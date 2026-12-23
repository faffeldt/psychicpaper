use std::sync::Arc;

use axum::{Router, extract::State, http::StatusCode, routing::get};
use jiff::tz::TimeZone;
use tokio::sync::Notify;

use crate::db::Db;

#[derive(Clone)]
pub struct App {
    pub db: Db,
    pub timezone: TimeZone,
    /// Asks the collector to check for due sources right away.
    pub wake: Arc<Notify>,
}

pub fn router(app: App) -> Router {
    Router::new().route("/health", get(health)).with_state(app)
}

async fn health(State(app): State<App>) -> (StatusCode, &'static str) {
    match app.db.call(|tx| tx.query_row("SELECT 1", [], |_| Ok(()))).await {
        Ok(()) => (StatusCode::OK, "ok"),
        Err(error) => {
            tracing::error!("health check failed: {error:#}");
            (StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
        }
    }
}
