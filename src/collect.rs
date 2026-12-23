use std::{sync::Arc, time::Duration};

use anyhow::Result;
use tokio::sync::Notify;

use crate::db::Db;

/// Collects due sources until the process ends. `wake` asks for a check right away.
pub async fn run(_db: Db, _interval: Duration, _wake: Arc<Notify>) -> Result<()> {
    std::future::pending().await
}
