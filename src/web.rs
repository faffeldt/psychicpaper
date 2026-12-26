use std::sync::Arc;

use anyhow::Result;
use askama::Template;
use axum::{
    Form, Json, Router,
    extract::{Path, Query, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode,
        header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, ORIGIN},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, patch, post},
};
use jiff::{Timestamp, ZonedDateTime, civil::Date, tz::TimeZone};
use serde::Deserialize;
use tokio::sync::Notify;
use url::Url;

use crate::db::{self, Article, Db, Feedback, List, Rating, Source};

const PAGE_SIZE: u32 = 200;
const SECURITY_POLICY: HeaderValue = HeaderValue::from_static(
    "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; connect-src 'self'; \
     form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
);

#[derive(Clone)]
pub struct App {
    pub db: Db,
    pub timezone: TimeZone,
    /// Asks the collector to check for due sources without waiting for its next round.
    pub wake: Arc<Notify>,
}

impl App {
    fn now(&self) -> ZonedDateTime {
        Timestamp::now().to_zoned_datetime(self.timezone.clone())
    }
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(unread))
        .route("/saved", get(saved))
        .route("/history", get(history))
        .route("/articles", patch(change_articles))
        .route("/rules", get(rules).post(save_rules))
        .route("/sources", get(sources).post(add_source))
        .route("/sources/{id}/remove", post(remove_source))
        .route("/assets/style.css", get(style))
        .route("/assets/app.js", get(script))
        .route("/assets/favicon.svg", get(favicon))
        .route("/health", get(health))
        .fallback(not_found)
        .layer(middleware::from_fn(protect))
        .with_state(app)
}

/// There is no login, so other websites must not be able to send changes through the user's browser.
async fn protect(request: Request, next: Next) -> Response {
    let changes_data = !matches!(*request.method(), Method::GET | Method::HEAD);
    let mut response = if changes_data && is_cross_site(request.headers()) {
        (
            StatusCode::FORBIDDEN,
            "Changes are only accepted from psychicpaper itself.",
        )
            .into_response()
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.insert(CONTENT_SECURITY_POLICY, SECURITY_POLICY);
    // Otherwise the back button can bring back a page from before the last change.
    headers
        .entry(CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    response
}

fn is_cross_site(headers: &HeaderMap) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return site != "same-origin" && site != "none";
    }
    // Browsers leave out Sec-Fetch-Site on plain http, which is normal in a private network.
    let host = headers
        .get(HOST)
        .and_then(|host| host.to_str().ok())
        .unwrap_or_default();
    headers
        .get(ORIGIN)
        .is_some_and(|origin| *origin != format!("http://{host}") && *origin != format!("https://{host}"))
}

struct Failure(anyhow::Error);

impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self(error.into())
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        tracing::error!("request failed: {:#}", self.0);
        let message = "Something went wrong. The server log has the details.";
        (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
    }
}

#[derive(Deserialize)]
struct View {
    source: Option<i64>,
    #[serde(default = "page_size")]
    limit: u32,
}

fn page_size() -> u32 {
    PAGE_SIZE
}

#[derive(Template)]
#[template(path = "articles.html")]
struct ArticlesPage {
    path: &'static str,
    title: &'static str,
    list: List,
    sources: Vec<Source>,
    failing: usize,
    unread: u32,
    days: Vec<Day>,
    shown: usize,
    more: Option<More>,
}

struct Day {
    date: Date,
    name: String,
    articles: Vec<ListedArticle>,
}

struct ListedArticle {
    article: Article,
    published: Moment,
}

struct Moment {
    at: Timestamp,
    text: String,
}

struct More {
    limit: u32,
    last_id: i64,
}

async fn unread(State(app): State<App>, Query(view): Query<View>) -> Result<Html<String>, Failure> {
    let list = List::Unread { source: view.source };
    articles_page(app, "/", "Unread", list, view.limit).await
}

async fn saved(State(app): State<App>, Query(view): Query<View>) -> Result<Html<String>, Failure> {
    articles_page(app, "/saved", "Saved", List::Saved, view.limit).await
}

async fn history(State(app): State<App>, Query(view): Query<View>) -> Result<Html<String>, Failure> {
    articles_page(app, "/history", "History", List::History, view.limit).await
}

async fn articles_page(
    app: App,
    path: &'static str,
    title: &'static str,
    list: List,
    limit: u32,
) -> Result<Html<String>, Failure> {
    let limit = limit.max(1);
    let one_extra = limit.saturating_add(1);
    let (sources, mut articles) = app
        .db
        .call(move |tx| Ok((db::sources(tx)?, db::articles(tx, list, one_extra)?)))
        .await?;
    let has_more = articles.len() > limit as usize;
    articles.truncate(limit as usize);
    let more = articles.last().filter(|_| has_more).map(|last| More {
        limit: limit.saturating_add(PAGE_SIZE),
        last_id: last.id,
    });
    let page = ArticlesPage {
        path,
        title,
        list,
        failing: failing(&sources),
        unread: sources.iter().map(|source| source.unread).sum(),
        sources,
        shown: articles.len(),
        days: by_day(articles, &app.now())?,
        more,
    };
    Ok(Html(page.render()?))
}

fn failing(sources: &[Source]) -> usize {
    sources.iter().filter(|source| source.last_error.is_some()).count()
}

fn by_day(articles: Vec<Article>, now: &ZonedDateTime) -> Result<Vec<Day>> {
    let mut days: Vec<Day> = Vec::new();
    for article in articles {
        let date = local(article.listed_at, now)?.date();
        let published = local(article.published_at, now)?;
        let text = if published.date() == date {
            published.strftime("%H:%M").to_string()
        } else {
            day_and_time(&published, now)
        };
        let at = published.timestamp();
        let article = ListedArticle {
            article,
            published: Moment { at, text },
        };
        match days.last_mut() {
            Some(day) if day.date == date => day.articles.push(article),
            _ => days.push(Day {
                date,
                name: day_name(date, now.date()),
                articles: vec![article],
            }),
        }
    }
    Ok(days)
}

fn local(seconds: i64, now: &ZonedDateTime) -> Result<ZonedDateTime> {
    Ok(Timestamp::from_second(seconds)?.to_zoned_datetime(now.time_zone().clone()))
}

fn moment(seconds: i64, now: &ZonedDateTime) -> Result<Moment> {
    let time = local(seconds, now)?;
    Ok(Moment {
        at: time.timestamp(),
        text: day_and_time(&time, now),
    })
}

fn day_and_time(time: &ZonedDateTime, now: &ZonedDateTime) -> String {
    format!("{}, {}", day_name(time.date(), now.date()), time.strftime("%H:%M"))
}

fn day_name(date: Date, today: Date) -> String {
    if date == today {
        "Today".into()
    } else if today.yesterday().is_ok_and(|yesterday| date == yesterday) {
        "Yesterday".into()
    } else if date.year() == today.year() {
        date.strftime("%A, %-d %B").to_string()
    } else {
        date.strftime("%A, %-d %B %Y").to_string()
    }
}

#[derive(Deserialize)]
struct Change {
    ids: Vec<i64>,
    #[serde(flatten)]
    mark: Mark,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mark {
    Read(bool),
    Saved(bool),
    Feedback(Option<Feedback>),
}

async fn change_articles(State(app): State<App>, Json(change): Json<Change>) -> Result<StatusCode, Failure> {
    let now = Timestamp::now().as_second();
    app.db
        .call(move |tx| match change.mark {
            Mark::Read(read) => db::set_read(tx, &change.ids, read, now),
            Mark::Saved(saved) => db::set_saved(tx, &change.ids, saved, now),
            Mark::Feedback(feedback) => db::set_feedback(tx, &change.ids, feedback.as_ref(), now),
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Template)]
#[template(path = "rules.html")]
struct RulesPage {
    path: &'static str,
    failing: usize,
    rules: String,
    rated: u32,
    saved: bool,
}

#[derive(Deserialize)]
struct RulesForm {
    rules: String,
}

async fn rules(State(app): State<App>) -> Result<Html<String>, Failure> {
    rules_page(&app, false).await
}

async fn save_rules(State(app): State<App>, Form(form): Form<RulesForm>) -> Result<Html<String>, Failure> {
    // Browsers send line breaks in forms as CRLF.
    let rules = form.rules.replace("\r\n", "\n");
    app.db.call(move |tx| db::set_rules(tx, &rules)).await?;
    rules_page(&app, true).await
}

async fn rules_page(app: &App, saved: bool) -> Result<Html<String>, Failure> {
    let (sources, rules, rated) = app
        .db
        .call(|tx| Ok((db::sources(tx)?, db::rules(tx)?, db::rated_count(tx)?)))
        .await?;
    let page = RulesPage {
        path: "/rules",
        failing: failing(&sources),
        rules,
        rated,
        saved,
    };
    Ok(Html(page.render()?))
}

#[derive(Template)]
#[template(path = "sources.html")]
struct SourcesPage {
    path: &'static str,
    failing: usize,
    sources: Vec<SourceStatus>,
    form: SourceForm,
    error: Option<FormError>,
}

struct SourceStatus {
    id: i64,
    name: String,
    host: String,
    last_success: Option<Moment>,
    last_error: Option<String>,
    /// Empty when the source is already due.
    next_check: Option<Moment>,
}

#[derive(Default, Deserialize)]
struct SourceForm {
    name: String,
    url: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum FormError {
    Name,
    Url,
}

async fn sources(State(app): State<App>) -> Result<Html<String>, Failure> {
    sources_page(&app, SourceForm::default(), None).await
}

async fn sources_page(app: &App, form: SourceForm, error: Option<FormError>) -> Result<Html<String>, Failure> {
    let sources = app.db.call(db::sources).await?;
    let now = app.now();
    let page = SourcesPage {
        path: "/sources",
        failing: failing(&sources),
        sources: sources
            .into_iter()
            .map(|source| source_status(source, &now))
            .collect::<Result<_>>()?,
        form,
        error,
    };
    Ok(Html(page.render()?))
}

fn source_status(source: Source, now: &ZonedDateTime) -> Result<SourceStatus> {
    let is_waiting = source.next_fetch_at > now.timestamp().as_second();
    Ok(SourceStatus {
        id: source.id,
        name: source.name,
        // The full address can contain a secret, so it never reaches the page.
        host: Url::parse(&source.url)
            .ok()
            .and_then(|url| url.host_str().map(String::from))
            .unwrap_or_else(|| "unknown address".into()),
        last_success: source.last_success_at.map(|at| moment(at, now)).transpose()?,
        last_error: source.last_error,
        next_check: is_waiting.then(|| moment(source.next_fetch_at, now)).transpose()?,
    })
}

async fn add_source(State(app): State<App>, Form(form): Form<SourceForm>) -> Result<Response, Failure> {
    let (name, url) = match check_source(&form) {
        Ok(source) => source,
        Err(error) => {
            let page = sources_page(&app, form, Some(error)).await?;
            return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
        }
    };
    app.db.call(move |tx| db::add_source(tx, &name, &url)).await?;
    app.wake.notify_one();
    Ok(Redirect::to("/sources").into_response())
}

fn check_source(form: &SourceForm) -> Result<(String, String), FormError> {
    let name = form.name.trim();
    if name.is_empty() {
        return Err(FormError::Name);
    }
    let url = Url::parse(form.url.trim()).map_err(|_| FormError::Url)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(FormError::Url);
    }
    Ok((name.into(), url.into()))
}

async fn remove_source(State(app): State<App>, Path(id): Path<i64>) -> Result<Redirect, Failure> {
    let now = Timestamp::now().as_second();
    app.db.call(move |tx| db::remove_source(tx, id, now)).await?;
    Ok(Redirect::to("/sources"))
}

async fn style() -> impl IntoResponse {
    asset("text/css; charset=utf-8", include_str!("../assets/style.css"))
}

async fn script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_str!("../assets/app.js"))
}

async fn favicon() -> impl IntoResponse {
    asset("image/svg+xml", include_str!("../assets/favicon.svg"))
}

fn asset(content_type: &'static str, content: &'static str) -> impl IntoResponse {
    ([(CONTENT_TYPE, content_type), (CACHE_CONTROL, "no-cache")], content)
}

async fn not_found() -> (StatusCode, &'static str) {
    (StatusCode::NOT_FOUND, "This page does not exist.")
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

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use tower::ServiceExt;

    use super::*;
    use crate::db::NewArticle;

    const HACKER_NEWS: i64 = 3;
    const GOLEM: i64 = 4;

    fn app() -> App {
        App {
            db: Db::open(std::path::Path::new(":memory:")).unwrap(),
            timezone: TimeZone::get("Europe/Berlin").unwrap(),
            wake: Arc::default(),
        }
    }

    async fn collect(app: &App, source: i64, titles: &[&str]) {
        let articles: Vec<_> = titles
            .iter()
            .map(|title| NewArticle {
                external_id: title.to_string(),
                url: "https://example.com/article".into(),
                title: title.to_string(),
                teaser: None,
                published_at: 1_000_000,
            })
            .collect();
        app.db
            .call(move |tx| db::record_success(tx, source, &articles, 2_000_000, 3_000_000))
            .await
            .unwrap();
    }

    async fn send(app: &App, request: Request) -> (StatusCode, String) {
        let response = router(app.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }

    async fn page(app: &App, path: &str) -> String {
        let (status, body) = send(app, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{path}");
        body
    }

    async fn change(app: &App, json: &'static str, headers: &[(&str, &str)]) -> StatusCode {
        let mut request = Request::patch("/articles").header(CONTENT_TYPE, "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        send(app, request.body(json.into()).unwrap()).await.0
    }

    async fn add(app: &App, form: &'static str) -> (StatusCode, String) {
        let request = Request::post("/sources").header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        send(app, request.body(form.into()).unwrap()).await
    }

    #[test]
    fn days_follow_the_time_zone() {
        let at = |time: &str| time.parse::<Timestamp>().unwrap().as_second();
        let article = |listed_at| Article {
            id: 1,
            url: String::new(),
            title: String::new(),
            teaser: None,
            source_id: GOLEM,
            source: String::new(),
            source_removed: false,
            published_at: at("2026-12-21T22:59:00Z"),
            read: false,
            saved: false,
            rating: None,
            note: None,
            listed_at,
        };
        let listed = [
            "2026-12-23T08:00:00Z",
            "2026-12-22T23:00:00Z",
            "2026-12-22T22:59:00Z",
            "2026-12-21T22:59:00Z",
            "2025-12-21T12:00:00Z",
        ];
        let now = local(at("2026-12-23T09:00:00Z"), &app().now()).unwrap();

        let days = by_day(listed.map(|time| article(at(time))).into(), &now).unwrap();

        let days: Vec<_> = days
            .iter()
            .map(|day| {
                (
                    day.name.as_str(),
                    day.articles.len(),
                    day.articles[0].published.text.as_str(),
                )
            })
            .collect();
        assert_eq!(
            days,
            [
                ("Today", 2, "Monday, 21 December, 23:59"),
                ("Yesterday", 1, "Monday, 21 December, 23:59"),
                ("Monday, 21 December", 1, "23:59"),
                ("Sunday, 21 December 2025", 1, "Monday, 21 December, 23:59"),
            ]
        );
    }

    #[tokio::test]
    async fn the_daily_page_filters_by_source_and_counts_unread() {
        let app = app();
        collect(&app, HACKER_NEWS, &["Rust 2.0"]).await;
        collect(&app, GOLEM, &["Neue CPU", "Neue GPU"]).await;

        let all = page(&app, "/").await;
        assert!(all.contains("Rust 2.0") && all.contains("Neue CPU"));
        assert!(all.contains("<span data-unread>3</span>"));
        assert!(all.contains(r#"<span data-unread="4">2</span>"#));

        let golem = page(&app, "/?source=4").await;
        assert!(!golem.contains("Rust 2.0") && golem.contains("Neue CPU"));
        assert!(golem.contains("<span data-unread>3</span>"));
    }

    #[tokio::test]
    async fn changes_move_articles_between_the_pages() {
        let app = app();
        collect(&app, GOLEM, &["First", "Second"]).await;

        assert_eq!(
            change(&app, r#"{"ids": [1], "read": true}"#, &[]).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            change(&app, r#"{"ids": [1, 2], "saved": true}"#, &[]).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            change(&app, r#"{"ids": [2], "saved": false}"#, &[]).await,
            StatusCode::NO_CONTENT
        );

        let titles = async |path| {
            let page = page(&app, path).await;
            [page.contains("First"), page.contains("Second")]
        };
        assert_eq!(titles("/").await, [false, true]);
        assert_eq!(titles("/history").await, [true, false]);
        assert_eq!(titles("/saved").await, [true, false]);
    }

    #[tokio::test]
    async fn feedback_is_shown_until_it_is_taken_back() {
        let app = app();
        collect(&app, GOLEM, &["First"]).await;
        let rate = async |json| {
            assert_eq!(change(&app, json, &[]).await, StatusCode::NO_CONTENT);
            page(&app, "/").await
        };

        let rated = rate(r#"{"ids": [1], "feedback": {"rating": "weak_article", "note": "Only a teaser"}}"#).await;
        assert!(rated.contains(r#"data-rating="weak_article""#) && rated.contains(r#"value="Only a teaser""#));
        assert!(page(&app, "/rules").await.contains("1 article rated"));

        let unrated = rate(r#"{"ids": [1], "feedback": null}"#).await;
        assert!(unrated.contains(r#"data-rating="""#) && !unrated.contains("Only a teaser"));
    }

    #[tokio::test]
    async fn rules_start_with_the_vision_and_can_be_rewritten() {
        let app = app();
        assert!(
            page(&app, "/rules")
                .await
                .contains("Likes: tech, IT, AI and science news.")
        );

        let request = Request::post("/rules").header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let (status, _) = send(&app, request.body("rules=No+sports%0D%0AMore+Rust".into()).unwrap()).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(app.db.call(db::rules).await.unwrap(), "No sports\nMore Rust");
    }

    #[tokio::test]
    async fn articles_of_removed_sources_can_only_move_to_a_page_that_shows_them() {
        let app = app();
        collect(&app, GOLEM, &["Read", "Saved"]).await;
        change(&app, r#"{"ids": [1], "read": true}"#, &[]).await;
        change(&app, r#"{"ids": [2], "saved": true}"#, &[]).await;
        let can_change_read = async |path| page(&app, path).await.contains(r#"data-mark="read""#);
        assert!(can_change_read("/history").await);

        app.db.call(|tx| db::remove_source(tx, GOLEM, 1)).await.unwrap();
        assert!(!can_change_read("/history").await);
        assert!(can_change_read("/saved").await);
    }

    #[tokio::test]
    async fn text_from_feeds_is_escaped() {
        let app = app();
        collect(&app, GOLEM, &["<script>alert(1)</script>"]).await;
        let page = page(&app, "/").await;
        assert!(!page.contains("<script>alert"));
        assert!(page.contains("alert(1)"));
    }

    #[tokio::test]
    async fn show_more_appears_only_when_there_is_more() {
        let app = app();
        let titles: Vec<_> = (1..=201).map(|n| format!("Article no. {n}.")).collect();
        collect(&app, GOLEM, &titles.iter().map(String::as_str).collect::<Vec<_>>()).await;

        let first = page(&app, "/?source=4").await;
        assert_eq!(first.matches("Article no.").count(), 200);
        assert!(first.contains("/?source=4&amp;limit=400#article-2\""));

        let all = page(&app, "/?source=4&limit=400").await;
        assert_eq!(all.matches("Article no.").count(), 201);
        assert!(!all.contains("Show more"));
    }

    #[tokio::test]
    async fn sources_are_added_without_ever_showing_their_address() {
        let app = app();
        let (status, _) = add(
            &app,
            "name=Private&url=https%3A%2F%2Ffeeds.example.com%2Fnews%3Ftoken%3Dhunter2",
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        tokio::time::timeout(std::time::Duration::from_secs(1), app.wake.notified())
            .await
            .expect("the collector is asked to check the new source");

        let page = page(&app, "/sources").await;
        assert!(page.contains("Private") && page.contains("feeds.example.com"));
        assert!(!page.contains("hunter2") && !page.contains("/news"));
    }

    #[tokio::test]
    async fn bad_sources_are_refused_and_the_input_is_kept() {
        let app = app();
        for (form, message, kept) in [
            (
                "name=Mine&url=ftp%3A%2F%2Fexample.com",
                "starts with http://",
                "ftp://example.com",
            ),
            ("name=Mine&url=javascript%3Aalert", "starts with http://", "Mine"),
            ("name=Mine&url=example.com", "starts with http://", "example.com"),
            (
                "name=+&url=https%3A%2F%2Fexample.com",
                "Enter a name.",
                "https://example.com",
            ),
        ] {
            let (status, page) = add(&app, form).await;
            assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{form}");
            assert!(
                page.contains(message) && page.contains(&format!("value=\"{kept}\"")),
                "{form}"
            );
        }
        assert_eq!(app.db.call(db::sources).await.unwrap().len(), 6);
    }

    #[tokio::test]
    async fn other_websites_cannot_change_anything() {
        let app = app();
        collect(&app, GOLEM, &["First"]).await;
        let host = ("host", "news.lan:8080");

        for headers in [
            &[host, ("sec-fetch-site", "cross-site")][..],
            &[host, ("sec-fetch-site", "same-site")],
            &[host, ("origin", "http://evil.example")],
            &[host, ("origin", "http://news.lan:9090")],
            &[host, ("origin", "null")],
        ] {
            let status = change(&app, r#"{"ids": [1], "read": true}"#, headers).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{headers:?}");
        }
        assert!(page(&app, "/").await.contains("First"));

        for headers in [
            &[host, ("sec-fetch-site", "same-origin")][..],
            &[host, ("origin", "http://news.lan:8080")],
        ] {
            let status = change(&app, r#"{"ids": [1], "read": true}"#, headers).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{headers:?}");
        }
    }
}
