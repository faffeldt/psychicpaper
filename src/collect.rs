use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use jiff::Timestamp;
use reqwest::Client;
use tokio::{sync::Notify, task::JoinSet, time::timeout};
use url::Url;

use crate::{
    db::{self, Db, DueSource, NewArticle},
    feed,
};

const CHECK_EVERY: Duration = Duration::from_secs(30);
const FIRST_PAUSE: i64 = 5 * 60;
const MAX_PAUSE: i64 = 24 * 60 * 60;
const MAX_FEED_SIZE: usize = 10 * 1024 * 1024;

/// Collects due sources until the process ends. `wake` asks for a check as soon as the current one is done.
pub async fn run(db: Db, interval: Duration, wake: Arc<Notify>) -> Result<()> {
    let client = client()?;
    loop {
        if let Err(error) = collect_due(&db, &client, interval, Timestamp::now().as_second()).await {
            tracing::error!("cannot look up due sources: {error:#}");
        }
        let _ = timeout(CHECK_EVERY, wake.notified()).await;
    }
}

/// Finds the feed at an address, which can also be the web page that announces it.
pub async fn find_feed(client: &Client, url: &str, now: i64) -> Result<String> {
    let (body, address) = load(client, url).await?;
    let page = address.clone();
    let (is_feed, announced) = tokio::task::spawn_blocking(move || {
        let is_feed = feed::parse(&body, &page, now).is_ok();
        (is_feed, feed::announced_by(&body, &page))
    })
    .await
    .context("reading the page failed unexpectedly")?;
    if is_feed {
        return Ok(url.into());
    }
    let feed = String::from(announced.context("there is no feed at this address, and the page announces none")?);
    fetch(client, &feed, now).await?;
    Ok(feed)
}

pub fn client() -> Result<Client> {
    Client::builder()
        .user_agent(concat!("psychicpaper/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        // A redirect must not pass a secret in the feed address on to another site.
        .referer(false)
        .build()
        .context("cannot create the HTTP client")
}

async fn collect_due(db: &Db, client: &Client, interval: Duration, now: i64) -> Result<()> {
    let mut tasks = JoinSet::new();
    for source in db.call(move |tx| db::due_sources(tx, now)).await? {
        tasks.spawn(collect(db.clone(), client.clone(), source, interval, now));
    }
    while tasks.join_next().await.is_some() {}
    Ok(())
}

async fn collect(db: Db, client: Client, source: DueSource, interval: Duration, now: i64) {
    let DueSource {
        id,
        name,
        url,
        failures,
    } = source;
    let stored = async {
        let articles = fetch(&client, &url, now).await?;
        let next = now + interval.as_secs() as i64;
        db.call(move |tx| db::record_success(tx, id, &articles, now, next))
            .await
            .context("cannot store the articles")
    };
    let error = match stored.await {
        Ok(new) => return tracing::info!("{name}: {new} new articles"),
        Err(error) => error,
    };

    tracing::warn!("{name}: {error:#}");
    let message = error.to_string();
    let next = now + pause_after(failures, interval);
    if let Err(error) = db.call(move |tx| db::record_failure(tx, id, &message, next)).await {
        tracing::error!("{name}: cannot store the failure: {error:#}");
    }
}

/// Starts short, so a network that is down for a moment does not cost hours of news.
fn pause_after(earlier_failures: u32, interval: Duration) -> i64 {
    let pause = FIRST_PAUSE.saturating_mul(2_i64.saturating_pow(earlier_failures));
    pause.min(MAX_PAUSE.max(interval.as_secs() as i64))
}

async fn fetch(client: &Client, url: &str, now: i64) -> Result<Vec<NewArticle>> {
    let (body, address) = load(client, url).await?;
    tokio::task::spawn_blocking(move || feed::parse(&body, &address, now))
        .await
        .context("reading the feed failed unexpectedly")?
}

/// Returns the content, and its address after all redirects.
async fn load(client: &Client, url: &str) -> Result<(Vec<u8>, Url)> {
    let mut response = client.get(url).send().await.map_err(explain)?;
    ensure!(response.status().is_success(), "HTTP {}", response.status());

    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(explain)? {
        ensure!(
            body.len() + chunk.len() <= MAX_FEED_SIZE,
            "the feed is larger than 10 MB"
        );
        body.extend_from_slice(&chunk);
    }

    Ok((body, response.url().clone()))
}

/// Names the cause in words that can be shown and logged, without the address.
fn explain(error: reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        return anyhow!("the site took too long to answer");
    }
    let error = anyhow::Error::from(error.without_url());
    anyhow!("cannot load the feed: {}", error.root_cause())
}

#[cfg(test)]
mod tests {
    use std::{
        path::Path,
        sync::atomic::{AtomicU32, Ordering},
    };

    use axum::{Router, http::StatusCode, response::Redirect, routing::get};
    use tokio::net::TcpListener;

    use super::*;
    use crate::db::{List, Source};

    const FEED: &str = "<rss><channel><item><title>News</title><link>/news</link></item></channel></rss>";
    const MINUTE: i64 = 60;
    const HOUR: i64 = 60 * MINUTE;
    const INTERVAL: Duration = Duration::from_secs(HOUR as u64);

    async fn serve(router: Router) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, router).await });
        format!("http://{address}")
    }

    async fn db_with(sources: &[(&str, String)]) -> Db {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let sources: Vec<_> = sources
            .iter()
            .map(|(name, url)| (name.to_string(), url.clone()))
            .collect();
        db.call(move |tx| {
            tx.execute("DELETE FROM sources", [])?;
            sources
                .iter()
                .try_for_each(|(name, url)| db::add_source(tx, name, url).map(drop))
        })
        .await
        .unwrap();
        db
    }

    async fn source(db: &Db, name: &str) -> Source {
        let sources = db.call(|tx| db::sources(tx, 0)).await.unwrap();
        sources.into_iter().find(|source| source.name == name).unwrap()
    }

    #[tokio::test]
    async fn a_broken_source_pauses_longer_each_time_and_leaves_the_others_alone() {
        let requests = Arc::new(AtomicU32::new(0));
        let counter = requests.clone();
        let broken = move || async move {
            counter.fetch_add(1, Ordering::Relaxed);
            StatusCode::NOT_FOUND
        };
        let site = serve(
            Router::new()
                .route("/broken", get(broken))
                .route("/good", get(|| async { FEED })),
        )
        .await;
        let db = db_with(&[("Broken", format!("{site}/broken")), ("Good", format!("{site}/good"))]).await;
        let client = client().unwrap();

        for (now, expected_requests, next_fetch_at) in [
            (0, 1, 5 * MINUTE),
            (5 * MINUTE - 1, 1, 5 * MINUTE),
            (5 * MINUTE, 2, 15 * MINUTE),
            (15 * MINUTE - 1, 2, 15 * MINUTE),
        ] {
            collect_due(&db, &client, INTERVAL, now).await.unwrap();
            assert_eq!(requests.load(Ordering::Relaxed), expected_requests, "at {now}");
            let broken = source(&db, "Broken").await;
            assert_eq!(broken.next_fetch_at, next_fetch_at);
            assert_eq!(broken.last_error.as_deref(), Some("HTTP 404 Not Found"));
        }

        let good = source(&db, "Good").await;
        assert_eq!((good.last_error, good.unread), (None, 1));
        assert_eq!(good.next_fetch_at, HOUR);
        let list = List::Unread { oldest_first: false };
        let articles = db.call(move |tx| db::articles(tx, list, None, 10, 0)).await.unwrap();
        assert_eq!(articles[0].url, format!("{site}/news"));
    }

    #[tokio::test]
    async fn a_silent_source_does_not_delay_the_others() {
        let site = serve(
            Router::new()
                .route("/silent", get(std::future::pending::<()>))
                .route("/good", get(|| async { FEED })),
        )
        .await;
        let db = db_with(&[("Silent", format!("{site}/silent")), ("Good", format!("{site}/good"))]).await;
        let client = client().unwrap();

        let good_is_stored = async {
            while source(&db, "Good").await.unread == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = collect_due(&db, &client, INTERVAL, 0) => panic!("the silent source answered"),
            result = timeout(Duration::from_secs(10), good_is_stored) => result.unwrap(),
        }
    }

    #[tokio::test]
    async fn a_new_source_does_not_wait_for_the_next_check() {
        let site = serve(Router::new().route("/good", get(|| async { FEED }))).await;
        let db = db_with(&[]).await;
        let wake = Arc::new(Notify::new());
        let add_and_wait = async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let url = format!("{site}/good");
            db.call(move |tx| db::add_source(tx, "Good", &url)).await.unwrap();
            wake.notify_one();
            while source(&db, "Good").await.unread == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        tokio::select! {
            _ = run(db.clone(), INTERVAL, wake.clone()) => panic!("the collector stopped"),
            result = timeout(CHECK_EVERY / 3, add_and_wait) => result.unwrap(),
        }
    }

    #[tokio::test]
    async fn errors_name_the_cause_but_never_the_address() {
        let too_large = || async { vec![b' '; MAX_FEED_SIZE + 1] };
        let site = serve(
            Router::new()
                .route("/page", get(|| async { "<html></html>" }))
                .route("/large", get(too_large))
                .route("/loop", get(|| async { Redirect::to("/loop?token=secret") }))
                .route("/ftp", get(|| async { Redirect::to("ftp://127.0.0.1/?token=secret") })),
        )
        .await;
        let client = client().unwrap();
        for (address, expected) in [
            (format!("{site}/page"), "not a valid feed"),
            (format!("{site}/large"), "the feed is larger than 10 MB"),
            (format!("{site}/loop"), "too many redirects"),
            (format!("{site}/ftp"), "URL scheme is not allowed"),
            ("http://127.0.0.1:1/feed".into(), "Connection refused"),
            ("no-address".into(), "relative URL without a base"),
        ] {
            let db = db_with(&[("Broken", format!("{address}?token=secret"))]).await;
            collect_due(&db, &client, INTERVAL, 0).await.unwrap();
            let error = source(&db, "Broken").await.last_error.unwrap();
            assert!(error.contains(expected), "{error}");
            assert!(!error.contains("secret"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_feed_is_found_directly_or_through_its_web_page() {
        let page = r#"<html><link rel="alternate" type="application/rss+xml" href="/feed"></html>"#;
        let broken = r#"<html><link rel="alternate" type="application/rss+xml" href="/gone"></html>"#;
        let site = serve(
            Router::new()
                .route("/feed", get(|| async { FEED }))
                .route("/page", get(move || async move { page }))
                .route("/broken", get(move || async move { broken }))
                .route("/plain", get(|| async { "<html></html>" })),
        )
        .await;
        let client = client().unwrap();
        let find = async |path: &str| find_feed(&client, &format!("{site}{path}"), 0).await;

        assert_eq!(find("/feed").await.unwrap(), format!("{site}/feed"));
        assert_eq!(find("/page").await.unwrap(), format!("{site}/feed"));
        assert!(find("/plain").await.unwrap_err().to_string().contains("no feed"));
        assert!(find("/broken").await.unwrap_err().to_string().contains("HTTP 404"));
    }

    #[test]
    fn pauses_are_capped() {
        assert_eq!(pause_after(8, INTERVAL), 1280 * MINUTE);
        assert_eq!(pause_after(9, INTERVAL), 24 * HOUR);
        assert_eq!(pause_after(u32::MAX, INTERVAL), 24 * HOUR);
        assert_eq!(pause_after(u32::MAX, 48 * INTERVAL), 48 * HOUR);
    }
}
