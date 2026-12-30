use std::{cmp::Reverse, mem::replace, sync::Arc};

use anyhow::Result;
use askama::Template;
use axum::{
    Form, Json, Router,
    extract::{Path, Query, Request, State},
    http::{
        HeaderMap, HeaderValue, Method, StatusCode, Uri,
        header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, ORIGIN},
    },
    middleware::{self, Next},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, patch, post},
};
use jiff::{Timestamp, ZonedDateTime, civil::Date, tz::TimeZone};
use rusqlite::Transaction;
use serde::Deserialize;
use tokio::sync::Notify;
use url::Url;

use crate::{
    agent::{self, Agent},
    db::{self, Article, Candidate, ChatEntry, ChatKind, Db, Feedback, List, Rating, Source},
    login::{CALLBACK_PATH, Login},
    rank::Ranking,
};

const PAGE_SIZE: u32 = 200;
const CHAT_SIZE: u32 = 200;
const TOP_SCORE: u8 = 75;
const LOW_SCORE: u8 = 40;
const LESS_RELEVANT: &str = "Less relevant";
/// One in this many low articles is shown anyway, so that mistakes of the ranking come to light.
const CHECKED_SHARE: i64 = 10;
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
    /// `None` when ranking is switched off.
    pub ranking: Option<Ranking>,
    /// `None` when the agent is switched off.
    pub agent: Option<Agent>,
    /// `None` when the AI does not use a ChatGPT login.
    pub login: Option<Login>,
}

impl App {
    fn now(&self) -> ZonedDateTime {
        Timestamp::now().to_zoned_datetime(self.timezone.clone())
    }

    async fn needs_login(&self) -> Result<bool> {
        match &self.login {
            Some(login) => Ok(!login.is_signed_in().await?),
            None => Ok(false),
        }
    }
}

pub fn router(app: App) -> Router {
    Router::new()
        .route("/", get(board))
        .route("/saved", get(|| async { Redirect::to("/?saved=true#rated") }))
        .route("/history", get(|| async { Redirect::to("/#to-rate") }))
        .route("/articles", patch(change_articles))
        .route("/articles/{id}/split", post(split_article))
        .route("/rank", post(rank_again))
        .route("/rank/cancel", post(cancel_ranking))
        .route("/agent", get(chat).post(send_message))
        .route("/agent/{id}/undo", post(undo_change))
        .route("/login", get(login).post(finish_login))
        .route("/login/remove", post(sign_out))
        .route(CALLBACK_PATH, get(login_callback))
        .route("/rules", get(rules).post(save_rules))
        .route("/sources", get(sources).post(add_source))
        .route("/sources/check", post(check_sources))
        .route("/sources/{id}/remove", post(remove_source))
        .route("/assets/style.css", get(style))
        .route("/assets/app.js", get(script))
        .route("/assets/theme.js", get(theme_script))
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

/// The order of the unread articles.
#[derive(Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Sort {
    #[default]
    Best,
    Worst,
    Newest,
    Oldest,
}

impl Sort {
    const BY_RANK: [Self; 2] = [Self::Best, Self::Worst];
    const BY_AGE: [Self; 2] = [Self::Newest, Self::Oldest];

    fn key(self) -> &'static str {
        match self {
            Self::Best => "best",
            Self::Worst => "worst",
            Self::Newest => "newest",
            Self::Oldest => "oldest",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Best => "Best first",
            Self::Worst => "Worst first",
            Self::Newest => "Newest first",
            Self::Oldest => "Oldest first",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
struct View {
    source: Option<i64>,
    #[serde(default)]
    saved: bool,
    rating: Option<Rating>,
    #[serde(default)]
    unrated: bool,
    #[serde(default)]
    sort: Sort,
    #[serde(default = "page_size")]
    limit: u32,
}

impl View {
    fn url(self) -> String {
        let mut query = url::form_urlencoded::Serializer::new(String::new());
        if let Some(id) = self.source {
            query.append_pair("source", &id.to_string());
        }
        if self.saved {
            query.append_pair("saved", "true");
        }
        if self.unrated {
            query.append_pair("unrated", "true");
        } else if let Some(rating) = self.rating {
            query.append_pair("rating", rating.key());
        }
        if self.sort != Sort::default() {
            query.append_pair("sort", self.sort.key());
        }
        if self.limit != PAGE_SIZE {
            query.append_pair("limit", &self.limit.to_string());
        }
        let params = query.finish();
        if params.is_empty() {
            "/".into()
        } else {
            format!("/?{params}")
        }
    }

    fn source_url(self, source: Option<i64>) -> String {
        Self {
            source,
            limit: PAGE_SIZE,
            ..self
        }
        .url()
    }

    fn sort_url(self, sort: Sort) -> String {
        Self { sort, ..self }.url()
    }

    fn more_url(self, limit: u32) -> String {
        Self { limit, ..self }.url()
    }

    fn saved_url(self) -> String {
        Self {
            saved: !self.saved,
            ..self
        }
        .url()
    }

    fn rating_url(self, rating: Option<Rating>) -> String {
        Self {
            rating: rating.filter(|value| self.rating != Some(*value)),
            unrated: rating.is_none() && !self.unrated,
            ..self
        }
        .url()
    }
}

fn page_size() -> u32 {
    PAGE_SIZE
}

#[derive(Template)]
#[template(path = "articles.html")]
struct ArticlesPage {
    path: &'static str,
    view: View,
    sort: Sort,
    sorts: Vec<Sort>,
    sources: Vec<Source>,
    failing: usize,
    unread: u32,
    lanes: Vec<Lane>,
    /// How many sources are being checked right now.
    due: usize,
    newest: i64,
    /// `None` where the page has no ranking.
    queue: Option<Queue>,
    ranking_problem: Option<String>,
    needs_login: bool,
    has_unread: bool,
}

struct Queue {
    is_running: bool,
    can_cancel: bool,
    /// Scored since the current run started.
    done: usize,
    /// With the AI right now.
    active: Vec<Candidate>,
    waiting: Vec<Candidate>,
}

impl Queue {
    fn load(tx: &Transaction, ranking: &Ranking, now: i64) -> rusqlite::Result<Self> {
        let run = ranking.current();
        let done = match &run {
            Some(run) => db::ranked_count(tx, run.started_at)? as usize,
            None => 0,
        };
        let is_running = run.is_some();
        let batch = run.map(|run| run.batch).unwrap_or_default();
        let (active, waiting) = db::unranked(tx, now, &[], u32::MAX)?
            .into_iter()
            .partition(|article| batch.contains(&article.id));
        Ok(Self {
            is_running,
            can_cancel: db::can_cancel_ranking(tx, now)?,
            done,
            active,
            waiting,
        })
    }

    fn left(&self) -> usize {
        self.active.len() + self.waiting.len()
    }
}

struct Lane {
    key: &'static str,
    name: &'static str,
    sections: Vec<Section>,
    /// Without the retired articles.
    count: usize,
    more: Option<More>,
}

struct Section {
    name: String,
    collapsed: bool,
    rating: Option<Rating>,
    articles: Vec<ListedArticle>,
}

struct ListedArticle {
    article: Article,
    published: Moment,
    /// Why it is listed where it is.
    reason: Option<String>,
    /// More articles that tell the same story.
    same_story: Vec<Article>,
}

struct Moment {
    at: Timestamp,
    text: String,
}

struct More {
    limit: u32,
    last_id: i64,
}

async fn board(State(app): State<App>, Query(view): Query<View>) -> Result<Html<String>, Failure> {
    let limit = view.limit.max(1);
    let now = app.now();
    let needs_login = app.ranking.is_some() && app.needs_login().await?;
    let ranking = app.ranking;
    let (queued_at, queue_ranking) = (now.timestamp().as_second(), ranking.clone());
    let rated = List::Rated {
        saved: view.saved,
        rating: view.rating,
        unrated: view.unrated,
    };
    let is_ranked = ranking.is_some();
    let mut sorts = Sort::BY_AGE.to_vec();
    if is_ranked {
        sorts.splice(0..0, Sort::BY_RANK);
    }
    let sort = if sorts.contains(&view.sort) {
        view.sort
    } else {
        Sort::Newest
    };
    let unread = List::Unread {
        oldest_first: sort == Sort::Oldest,
    };
    let (sources, lists, newest, queue) = app
        .db
        .call(move |tx| {
            let lists = [
                (unread, "unread", "Unread"),
                (List::ToRate, "to-rate", "To rate"),
                (rated, "rated", "Rated"),
            ]
            .into_iter()
            .map(|(list, key, name)| {
                let articles = db::articles(tx, list, view.source, limit.saturating_add(1), queued_at)?;
                Ok((list, key, name, articles))
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok((
                db::sources(tx, queued_at)?,
                lists,
                db::newest_article(tx)?,
                queue_ranking
                    .map(|ranking| Queue::load(tx, &ranking, queued_at))
                    .transpose()?,
            ))
        })
        .await?;
    let mut lanes = Vec::new();
    for (list, key, name, mut articles) in lists {
        let has_more = articles.len() > limit as usize;
        articles.truncate(limit as usize);
        let more = articles.last().filter(|_| has_more).map(|last| More {
            limit: limit.saturating_add(PAGE_SIZE),
            last_id: last.id,
        });
        let mut retired = vec![];
        let mut sections = match list {
            List::Unread { .. } => {
                let mut stories = by_story(articles);
                match sort {
                    Sort::Best => stories.sort_by_key(|(article, _)| Reverse(score(article))),
                    Sort::Worst => stories.sort_by_key(|(article, _)| score(article)),
                    Sort::Newest => stories.sort_by_key(|(article, _)| Reverse(article.published_at)),
                    Sort::Oldest => stories.sort_by_key(|(article, _)| article.published_at),
                }
                let mut unread = Vec::new();
                for (article, same_story) in stories {
                    let mut item = listed(article, same_story, &now)?;
                    item.reason = reason(&item.article).filter(|_| is_ranked);
                    let part = if item.article.retired {
                        &mut retired
                    } else {
                        &mut unread
                    };
                    part.push(item);
                }
                match sort {
                    Sort::Best => by_score(unread),
                    Sort::Worst => by_score(unread).into_iter().rev().collect(),
                    _ if is_ranked => by_age(unread, &now)?,
                    _ => by_day(unread, &now)?,
                }
            }
            List::Rated { .. } => by_rating(articles, &now)?,
            List::ToRate => {
                let articles = articles.into_iter().map(|article| listed(article, vec![], &now));
                by_day(articles.collect::<Result<_>>()?, &now)?
            }
        };
        let count = sections.iter().map(|section| section.articles.len()).sum();
        if !retired.is_empty() {
            sections.push(Section {
                name: "Retired".into(),
                collapsed: true,
                rating: None,
                articles: retired,
            });
        }
        lanes.push(Lane {
            key,
            name,
            sections,
            count,
            more,
        });
    }
    let page = ArticlesPage {
        path: "/",
        view,
        sort,
        sorts,
        failing: failing(&sources),
        due: sources
            .iter()
            .filter(|source| source.next_fetch_at <= queued_at)
            .count(),
        newest,
        unread: sources.iter().map(|source| source.unread).sum(),
        sources,
        has_unread: lanes[0].count > 0,
        lanes,
        needs_login,
        ranking_problem: ranking.as_ref().and_then(Ranking::problem),
        queue,
    };
    Ok(Html(page.render()?))
}

fn failing(sources: &[Source]) -> usize {
    sources.iter().filter(|source| source.last_error.is_some()).count()
}

type Story = (Article, Vec<Article>);

/// Puts the best article of each story first, or the one that came first when they are equal.
fn by_story(articles: Vec<Article>) -> Vec<Story> {
    let mut stories: Vec<Story> = Vec::new();
    for article in articles {
        let known = stories.iter_mut().find(|(first, _)| first.story_id == article.story_id);
        let Some((first, others)) = known else {
            stories.push((article, vec![]));
            continue;
        };
        let rank = |article: &Article| (score(article), Reverse(article.published_at));
        if rank(&article) > rank(first) {
            others.push(replace(first, article));
        } else {
            others.push(article);
        }
    }
    stories
}

fn score(article: &Article) -> Option<u8> {
    article.verdict.as_ref().map(|verdict| verdict.score)
}

fn listed(article: Article, same_story: Vec<Article>, now: &ZonedDateTime) -> Result<ListedArticle> {
    Ok(ListedArticle {
        published: moment(article.published_at, now)?,
        article,
        reason: None,
        same_story,
    })
}

/// Expects the articles in the order of the days.
fn by_day(articles: Vec<ListedArticle>, now: &ZonedDateTime) -> Result<Vec<Section>> {
    let mut days: Vec<Section> = Vec::new();
    let mut last_date = None;
    for mut item in articles {
        let date = local(item.article.listed_at, now)?.date();
        let published = local(item.article.published_at, now)?;
        if published.date() == date {
            item.published.text = published.strftime("%H:%M").to_string();
        }
        match days.last_mut() {
            Some(day) if last_date == Some(date) => day.articles.push(item),
            _ => days.push(Section {
                name: day_name(date, now.date()),
                collapsed: false,
                rating: None,
                articles: vec![item],
            }),
        }
        last_date = Some(date);
    }
    Ok(days)
}

fn by_rating(articles: Vec<Article>, now: &ZonedDateTime) -> Result<Vec<Section>> {
    let mut sections = Vec::new();
    let mut articles = articles.into_iter().peekable();
    let mut saved = Vec::new();
    while let Some(article) = articles.next_if(|article| article.saved) {
        saved.push(listed(article, vec![], now)?);
    }
    if !saved.is_empty() {
        sections.push(Section {
            name: "Saved".into(),
            rating: None,
            collapsed: false,
            articles: saved,
        });
    }
    let articles = articles.map(|article| listed(article, vec![], now));
    for day in by_day(articles.collect::<Result<_>>()?, now)? {
        let mut groups = Rating::ALL.map(|rating| Section {
            name: format!("{} · {}", day.name, rating.label()),
            rating: Some(rating),
            collapsed: false,
            articles: vec![],
        });
        for item in day.articles {
            let group = groups
                .iter_mut()
                .find(|group| group.rating == item.article.rating)
                .unwrap();
            group.articles.push(item);
        }
        sections.extend(groups.into_iter().filter(|group| !group.articles.is_empty()));
    }
    Ok(sections)
}

impl Rating {
    fn label(self) -> &'static str {
        match self {
            Self::Interested => "Interested",
            Self::WeakArticle => "Weak article",
            Self::NotInterested => "Not interested",
        }
    }
}

fn by_score(articles: Vec<ListedArticle>) -> Vec<Section> {
    let [mut top, mut unranked, mut middle, mut low] = [
        ("Top picks", false),
        ("Not ranked yet", false),
        ("Worth a look", false),
        (LESS_RELEVANT, true),
    ]
    .map(|(name, collapsed)| Section {
        name: name.into(),
        collapsed,
        rating: None,
        articles: vec![],
    });
    for item in articles {
        let section = match score(&item.article) {
            _ if is_low(&item.article) => &mut low,
            None => &mut unranked,
            Some(TOP_SCORE..) => &mut top,
            Some(_) => &mut middle,
        };
        section.articles.push(item);
    }
    let mut sections = vec![top, unranked, middle, low];
    sections.retain(|section| !section.articles.is_empty());
    sections
}

/// Like `by_day`, but the less relevant ones stay collapsed.
fn by_age(articles: Vec<ListedArticle>, now: &ZonedDateTime) -> Result<Vec<Section>> {
    let (low, shown): (Vec<_>, Vec<_>) = articles.into_iter().partition(|item| is_low(&item.article));
    let mut sections = by_day(shown, now)?;
    if !low.is_empty() {
        sections.push(Section {
            name: LESS_RELEVANT.into(),
            collapsed: true,
            rating: None,
            articles: low,
        });
    }
    Ok(sections)
}

fn is_low(article: &Article) -> bool {
    article.story_read || score(article).is_some_and(|score| score < LOW_SCORE) && !is_check(article)
}

fn is_check(article: &Article) -> bool {
    article.id % CHECKED_SHARE == 0
}

/// Why a ranked article is listed where it is.
fn reason(article: &Article) -> Option<String> {
    if article.story_read && !article.retired {
        return Some("You already read about this.".into());
    }
    let verdict = article.verdict.as_ref()?;
    let reason = format!("{} · {}", verdict.score, verdict.reason);
    if verdict.score < LOW_SCORE && is_check(article) && !article.retired {
        return Some(format!("Shown to check the ranking: {reason}"));
    }
    Some(reason)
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
    Opened(bool),
    Read(bool),
    Saved(bool),
    Feedback(Option<Feedback>),
    Note(Option<String>),
}

async fn change_articles(State(app): State<App>, Json(change): Json<Change>) -> Result<StatusCode, Failure> {
    let now = Timestamp::now().as_second();
    app.db
        .call(move |tx| match change.mark {
            Mark::Opened(opened) => db::set_opened(tx, &change.ids, opened, now),
            Mark::Read(read) => db::set_read(tx, &change.ids, read, now),
            Mark::Saved(saved) => db::set_saved(tx, &change.ids, saved, now),
            Mark::Note(note) => db::set_note(tx, &change.ids, note.as_deref()),
            Mark::Feedback(feedback) => {
                if feedback.is_some() {
                    db::set_read(tx, &change.ids, true, now)?;
                }
                db::set_feedback(tx, &change.ids, feedback.as_ref(), now)
            }
        })
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn split_article(State(app): State<App>, Path(id): Path<i64>) -> Result<StatusCode, Failure> {
    let now = Timestamp::now().as_second();
    app.db.call(move |tx| db::split_from_story(tx, id, now)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rank_again(State(app): State<App>) -> Result<Response, Failure> {
    let Some(ranking) = &app.ranking else {
        return Ok((StatusCode::CONFLICT, "Ranking is switched off.").into_response());
    };
    app.db.call(db::rank_again).await?;
    ranking.wake();
    Ok(Redirect::to("/").into_response())
}

async fn cancel_ranking(State(app): State<App>) -> Result<Redirect, Failure> {
    app.db.call(db::cancel_ranking).await?;
    if let Some(ranking) = &app.ranking {
        ranking.cancel();
    }
    Ok(Redirect::to("/"))
}

#[derive(Template)]
#[template(path = "agent.html")]
struct AgentPage {
    path: &'static str,
    failing: usize,
    is_on: bool,
    has_login: bool,
    needs_login: bool,
    is_busy: bool,
    /// The service stopped before it could answer.
    is_unanswered: bool,
    chat: Vec<ChatEntry>,
}

async fn chat(State(app): State<App>) -> Result<Html<String>, Failure> {
    // Asked first, so that an answer which arrives in between is never reported as missing.
    let is_busy = app.agent.as_ref().is_some_and(Agent::is_busy);
    let now = Timestamp::now().as_second();
    let (sources, mut chat) = app
        .db
        .call(move |tx| Ok((db::sources(tx, now)?, db::chat(tx, CHAT_SIZE)?)))
        .await?;
    let last = chat.last().map(|entry| entry.kind);
    chat.retain(|entry| entry.kind != ChatKind::Tool || entry.change.is_some());
    let page = AgentPage {
        path: "/agent",
        failing: failing(&sources),
        is_on: app.agent.is_some(),
        has_login: app.login.is_some(),
        needs_login: app.needs_login().await?,
        is_busy,
        is_unanswered: !is_busy && matches!(last, Some(ChatKind::User | ChatKind::Tool)),
        chat,
    };
    Ok(Html(page.render()?))
}

#[derive(Deserialize)]
struct Message {
    message: String,
}

async fn send_message(State(app): State<App>, Form(form): Form<Message>) -> Result<Response, Failure> {
    let Some(agent) = &app.agent else {
        return Ok((StatusCode::CONFLICT, "The agent is switched off.").into_response());
    };
    // Browsers send line breaks in forms as CRLF.
    let message = form.message.replace("\r\n", "\n");
    let message = message.trim();
    if !message.is_empty() && !agent.receive(message.into()).await? {
        let text = "The agent is still busy with your last message. Go back and try again in a moment.";
        return Ok((StatusCode::CONFLICT, text).into_response());
    }
    Ok(Redirect::to("/agent#latest").into_response())
}

async fn undo_change(State(app): State<App>, Path(id): Path<i64>) -> Result<Redirect, Failure> {
    let now = Timestamp::now().as_second();
    app.db.call(move |tx| agent::undo(tx, id, now)).await?;
    // The change can be the return of a source, which is then due.
    app.wake.notify_one();
    Ok(Redirect::to("/agent#latest"))
}

#[derive(Template)]
#[template(path = "login.html")]
struct LoginPage {
    path: &'static str,
    failing: usize,
    /// `None` when signed in.
    address: Option<String>,
    callback: String,
    error: Option<String>,
}

#[derive(Deserialize)]
struct LoginForm {
    address: String,
}

async fn login(State(app): State<App>) -> Result<Response, Failure> {
    login_page(&app, None).await
}

async fn login_page(app: &App, error: Option<String>) -> Result<Response, Failure> {
    let Some(login) = &app.login else {
        return Ok(not_found().await.into_response());
    };
    let now = Timestamp::now().as_second();
    let sources = app.db.call(move |tx| db::sources(tx, now)).await?;
    let page = LoginPage {
        path: "/login",
        failing: failing(&sources),
        address: match login.is_signed_in().await? {
            true => None,
            false => Some(login.address().await?),
        },
        callback: login.callback().into(),
        error,
    };
    Ok(Html(page.render()?).into_response())
}

async fn finish_login(State(app): State<App>, Form(form): Form<LoginForm>) -> Result<Response, Failure> {
    let Some(login) = &app.login else {
        return Ok(not_found().await.into_response());
    };
    if let Err(error) = login.finish(&form.address).await {
        tracing::warn!("ChatGPT login: {error:#}");
        let page = login_page(&app, Some(error.to_string())).await?;
        return Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response());
    }
    if let Some(ranking) = &app.ranking {
        ranking.wake();
    }
    Ok(Redirect::to("/login").into_response())
}

/// OpenAI sends the browser here. Only an answer to our own request is accepted, which `finish` checks.
async fn login_callback(state: State<App>, uri: Uri) -> Result<Response, Failure> {
    let address = format!("http://127.0.0.1{uri}");
    finish_login(state, Form(LoginForm { address })).await
}

async fn sign_out(State(app): State<App>) -> Result<Redirect, Failure> {
    if let Some(login) = &app.login {
        login.sign_out().await?;
    }
    Ok(Redirect::to("/login"))
}

#[derive(Template)]
#[template(path = "rules.html")]
struct RulesPage {
    path: &'static str,
    failing: usize,
    rules: String,
    rated: u32,
    saved: bool,
    is_ranking: bool,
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
    let now = Timestamp::now().as_second();
    let (sources, rules, rated) = app
        .db
        .call(move |tx| Ok((db::sources(tx, now)?, db::rules(tx)?, db::rated_count(tx)?)))
        .await?;
    let page = RulesPage {
        path: "/rules",
        failing: failing(&sources),
        rules,
        rated,
        saved,
        is_ranking: app.ranking.is_some(),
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
    let now = app.now();
    let seconds = now.timestamp().as_second();
    let sources = app.db.call(move |tx| db::sources(tx, seconds)).await?;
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

async fn check_sources(State(app): State<App>) -> Result<StatusCode, Failure> {
    app.db.call(db::check_sources).await?;
    app.wake.notify_one();
    Ok(StatusCode::NO_CONTENT)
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

async fn theme_script() -> impl IntoResponse {
    asset("text/javascript; charset=utf-8", include_str!("../assets/theme.js"))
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
    use crate::{db::NewArticle, login::fake};

    const HACKER_NEWS: i64 = 3;
    const GOLEM: i64 = 4;

    fn app() -> App {
        App {
            db: Db::open(std::path::Path::new(":memory:")).unwrap(),
            timezone: TimeZone::get("Europe/Berlin").unwrap(),
            wake: Arc::default(),
            ranking: None,
            agent: None,
            login: None,
        }
    }

    async fn collect(app: &App, source: i64, titles: &[&str]) {
        let articles: Vec<_> = titles
            .iter()
            .map(|title| NewArticle {
                external_id: title.to_string(),
                url: format!("https://example.com/{}", title.replace(' ', "-")),
                title: title.to_string(),
                teaser: None,
                published_at: 1_000_000,
            })
            .collect();
        let now = Timestamp::now().as_second();
        app.db
            .call(move |tx| db::record_success(tx, source, &articles, now, now))
            .await
            .unwrap();
    }

    async fn collected_days_ago(app: &App, article: i64, days: i64) {
        let at = Timestamp::now().as_second() - days * 24 * 60 * 60;
        app.db
            .call(move |tx| tx.execute("UPDATE articles SET collected_at = ?2 WHERE id = ?1", [article, at]))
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

    fn lane<'a>(page: &'a str, key: &str) -> &'a str {
        page.split_once(&format!(r#"data-lane="{key}""#))
            .unwrap()
            .1
            .split_once("</section>")
            .unwrap()
            .0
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
            story_id: 1,
            story_read: false,
            retired: false,
            verdict: None,
        };
        let listed = [
            "2026-12-23T08:00:00Z",
            "2026-12-22T23:00:00Z",
            "2026-12-22T22:59:00Z",
            "2026-12-21T22:59:00Z",
            "2025-12-21T12:00:00Z",
        ];
        let now = local(at("2026-12-23T09:00:00Z"), &app().now()).unwrap();

        let days = by_day(
            listed
                .map(|time| super::listed(article(at(time)), vec![], &now).unwrap())
                .into(),
            &now,
        )
        .unwrap();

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
    async fn the_ai_waits_for_the_chatgpt_login() {
        let mut app = app();
        assert_eq!(
            send(&app, Request::get("/login").body(Body::empty()).unwrap()).await.0,
            404
        );
        let (login, _) = fake::login(60 * 60).await;
        app.ranking = Some(Ranking::default());
        app.login = Some(login.clone());
        assert!(page(&app, "/").await.contains("sign in to ChatGPT"));

        let form = Request::post("/login").header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        let (status, body) = send(&app, form.body("address=nonsense".into()).unwrap()).await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
        assert!(body.contains("not a full address"));

        let answer = fake::answer(&login).await;
        let path = answer.strip_prefix("http://127.0.0.1:8080").unwrap();
        let (status, _) = send(&app, Request::get(path).body(Body::empty()).unwrap()).await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert!(page(&app, "/login").await.contains("Signed in"));
        assert!(!page(&app, "/").await.contains("sign in to ChatGPT"));
    }

    #[tokio::test]
    async fn unread_articles_can_be_ranked_again_while_ranking_is_on() {
        let mut app = app();
        let now = Timestamp::now().as_second();
        let article = NewArticle {
            external_id: "a".into(),
            url: "https://example.com/a".into(),
            title: "Neue CPU".into(),
            teaser: None,
            published_at: now,
        };
        let verdict = db::Verdict {
            score: 50,
            reason: "Because".into(),
            tags: vec![],
        };
        app.db
            .call(move |tx| {
                db::record_success(tx, GOLEM, &[article], now, now)?;
                let rules_version = db::profile(tx, 0, 0)?.rules_version;
                db::record_verdict(tx, 1, &verdict, None, "small", rules_version, now)
            })
            .await
            .unwrap();
        let rank_again = || Request::post("/rank").body(Body::empty()).unwrap();
        assert!(!page(&app, "/").await.contains("Rank again"));
        assert_eq!(send(&app, rank_again()).await.0, StatusCode::CONFLICT);

        app.ranking = Some(Ranking::default());
        assert!(!page(&app, "/").await.contains("waiting to be ranked"));
        assert_eq!(send(&app, rank_again()).await.0, StatusCode::SEE_OTHER);
        let unread = page(&app, "/").await;
        assert!(unread.contains(r#"data-left="1" data-running="false""#));
        assert!(unread.contains("1 article waiting to be ranked") && unread.contains("50 · Because"));
        assert!(unread.contains("Up next (1)") && unread.contains("<li>Neue CPU <span>Golem</span></li>"));

        let cancel = Request::post("/rank/cancel").body(Body::empty()).unwrap();
        assert_eq!(send(&app, cancel).await.0, StatusCode::SEE_OTHER);
        let unread = page(&app, "/").await;
        assert!(!unread.contains("waiting to be ranked") && unread.contains("50 · Because"));
    }

    #[tokio::test]
    async fn all_sources_can_be_checked_right_away() {
        let app = app();
        let next_check = Timestamp::now().as_second() + 1000;
        let postpone = move |tx: &Transaction| tx.execute("UPDATE sources SET next_fetch_at = ?1", [next_check]);
        app.db.call(postpone).await.unwrap();
        assert!(page(&app, "/").await.contains(r#"data-due="0" data-newest="0""#));

        let request = Request::post("/sources/check").body(Body::empty()).unwrap();
        assert_eq!(send(&app, request).await.0, StatusCode::NO_CONTENT);
        tokio::time::timeout(std::time::Duration::from_secs(1), app.wake.notified())
            .await
            .expect("the collector is asked to start");
        assert!(page(&app, "/").await.contains(r#"data-due="6""#));

        collect(&app, GOLEM, &["Neue CPU", "Neue GPU"]).await;
        app.db.call(postpone).await.unwrap();
        assert!(page(&app, "/").await.contains(r#"data-due="0" data-newest="2""#));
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

    /// Ranks articles and says which ones tell the same story.
    async fn rank(app: &App, verdicts: &'static [(i64, u8, Option<i64>)]) {
        app.db
            .call(move |tx| {
                for (id, score, same_story_as) in verdicts {
                    let verdict = db::Verdict {
                        score: *score,
                        reason: format!("Reason {id}"),
                        tags: vec![format!("Tag {id}")],
                    };
                    db::record_verdict(tx, *id, &verdict, *same_story_as, "small", 1, 1)?;
                }
                Ok(())
            })
            .await
            .unwrap();
    }

    /// Checks that these texts are on the page, in this order.
    fn assert_order(page: &str, texts: &[&str]) {
        let mut rest = page;
        for text in texts {
            let at = rest
                .find(text)
                .unwrap_or_else(|| panic!("{text} is missing or out of order"));
            rest = &rest[at + text.len()..];
        }
    }

    #[tokio::test]
    async fn the_best_articles_come_first_and_low_ones_are_collapsed() {
        let mut app = app();
        let titles = ["T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8", "T9", "T10"].map(|title| format!("{title}."));
        collect(&app, GOLEM, &titles.each_ref().map(String::as_str)).await;
        rank(
            &app,
            &[
                (1, 10, None),
                (2, 40, None),
                (3, 74, None),
                (4, 75, None),
                (5, 99, None),
                (10, 5, None),
            ],
        )
        .await;

        let unranked = page(&app, "/").await;
        assert!(!unranked.contains("Top picks") && !unranked.contains("Reason"));

        app.ranking = Some(Ranking::default());
        let ranked = page(&app, "/").await;
        assert!(ranked.contains(r#"data-section="Top picks" open>"#));
        assert!(ranked.contains(r#"data-section="Less relevant">"#));
        assert_order(
            &ranked,
            &[
                "Top picks",
                "T5.",
                "T4.",
                "Not ranked yet",
                "T9.",
                "T6.",
                "Worth a look",
                "T3.",
                "T2.",
            ],
        );
        assert_order(
            &ranked,
            &[
                "T10.",
                "Shown to check the ranking: 5 · Reason 10",
                "<details",
                "Less relevant",
                "T1.",
            ],
        );
    }

    #[tokio::test]
    async fn unread_articles_retire_after_a_week_unless_their_story_goes_on() {
        let mut app = app();
        collect(&app, GOLEM, &["Fresh", "Expired", "Saved", "Continued"]).await;
        collect(&app, HACKER_NEWS, &["Continued"]).await;
        for article in 2..=4 {
            collected_days_ago(&app, article, 8).await;
        }
        collected_days_ago(&app, 1, 6).await;
        change(&app, r#"{"ids": [3], "saved": true}"#, &[]).await;

        for ranking in [None, Some(Ranking::default())] {
            app.ranking = ranking;
            let board = page(&app, "/").await;
            let (current, retired) = lane(&board, "unread").split_once("Retired (1)").unwrap();
            assert!(
                ["Fresh", "Saved", "Continued"]
                    .iter()
                    .all(|title| current.contains(title))
            );
            assert!(retired.contains("Expired") && !current.contains("Expired"));
            assert!(current.contains("<h2>Unread <span>3</span></h2>"));
            assert!(board.contains("<span data-unread>4</span>"));
        }
        assert!(
            page(&app, "/").await.contains(r#"data-left="4""#),
            "retired ones are not ranked"
        );

        change(&app, r#"{"ids": [1, 3, 4, 5], "read": true}"#, &[]).await;
        let board = page(&app, "/").await;
        assert_order(lane(&board, "unread"), &["You are all caught up.", "Retired (1)"]);

        change(&app, r#"{"ids": [2], "saved": true}"#, &[]).await;
        assert!(!page(&app, "/").await.contains("Retired"));
    }

    #[tokio::test]
    async fn unread_articles_can_be_sorted_by_rank_and_age_in_both_directions() {
        let mut app = app();
        collect(&app, GOLEM, &["T1.", "T2.", "T3.", "T4.", "T5.", "T6."]).await;
        rank(
            &app,
            &[
                (1, 99, None),
                (2, 50, None),
                (3, 10, None),
                (5, 90, None),
                (6, 30, None),
            ],
        )
        .await;
        app.db
            .call(|tx| tx.execute("UPDATE articles SET published_at = 1000000 + id * 86400", []))
            .await
            .unwrap();
        collected_days_ago(&app, 5, 8).await;
        collected_days_ago(&app, 6, 8).await;
        let board = page(&app, "/?sort=worst").await;
        assert!(
            board.contains("Oldest first") && !board.contains("Worst first"),
            "no rank without ranking"
        );
        assert_order(&board, &["T4.", "T3.", "T2.", "T1.", "Retired", "T6.", "T5."]);

        app.ranking = Some(Ranking::default());
        let board = page(&app, "/").await;
        assert_order(
            &board,
            &["T1.", "T4.", "T2.", "Less relevant", "T3.", "Retired", "T5.", "T6."],
        );

        let board = page(&app, "/?sort=newest&source=4").await;
        assert_order(
            &board,
            &[
                "T4.",
                "T2.",
                "50 · Reason 2",
                "T1.",
                "Less relevant",
                "T3.",
                "Retired",
                "T6.",
                "T5.",
            ],
        );
        assert!(!board.contains("Top picks"));

        let board = page(&app, "/?sort=worst").await;
        assert_order(
            &board,
            &["Less relevant", "T3.", "T2.", "T4.", "T1.", "Retired", "T6.", "T5."],
        );

        let board = page(&app, "/?sort=oldest").await;
        assert_order(
            &board,
            &["T1.", "T2.", "T4.", "Less relevant", "T3.", "Retired", "T5.", "T6."],
        );
        let first = page(&app, "/?sort=oldest&limit=1").await;
        assert!(lane(&first, "unread").contains("T1.") && !lane(&first, "unread").contains("T4."));
    }

    #[tokio::test]
    async fn tags_are_shown_on_every_list() {
        let app = app();
        collect(&app, GOLEM, &["First"]).await;
        rank(&app, &[(1, 50, None)]).await;
        assert!(page(&app, "/").await.contains("Tag 1"));

        change(&app, r#"{"ids": [1], "saved": true}"#, &[]).await;
        change(&app, r#"{"ids": [1], "read": true}"#, &[]).await;
        let board = page(&app, "/").await;
        assert!(lane(&board, "rated").contains("Tag 1"));
        assert!(lane(&board, "to-rate").contains("Tag 1"));
    }

    #[tokio::test]
    async fn a_story_is_listed_once_with_all_its_sources() {
        let mut app = app();
        app.ranking = Some(Ranking::default());
        collect(&app, GOLEM, &["First", "Second"]).await;
        collect(&app, HACKER_NEWS, &["Third"]).await;
        rank(&app, &[(1, 50, None), (2, 80, Some(1)), (3, 60, Some(1))]).await;
        let count = async |text: &str| page(&app, "/").await.matches(text).count();

        assert_eq!((count("<article").await, count("data-split").await), (1, 2));
        assert_order(&page(&app, "/").await, &["Second", "Also in", "Third", "First"]);

        let split = Request::post("/articles/3/split").body(Body::empty()).unwrap();
        assert_eq!(send(&app, split).await.0, StatusCode::NO_CONTENT);
        assert_eq!((count("<article").await, count("data-split").await), (2, 1));

        change(&app, r#"{"ids": [1], "read": true}"#, &[]).await;
        assert_order(
            &page(&app, "/").await,
            &["Third", "Less relevant", "Second", "You already read about this."],
        );
    }

    #[tokio::test]
    async fn the_same_link_in_two_sources_is_one_story_even_without_ai() {
        let app = app();
        collect(&app, GOLEM, &["Same"]).await;
        collect(&app, HACKER_NEWS, &["Same", "Other"]).await;
        let page = page(&app, "/").await;
        assert_eq!(page.matches("<article").count(), 2);
        assert_order(&page, &["Same", "Also in", "Same"]);
    }

    #[tokio::test]
    async fn changes_by_the_agent_are_shown_and_can_be_undone() {
        let app = app();
        assert!(page(&app, "/agent").await.contains("The agent is switched off"));

        let call = |name: &str| crate::ai::Call {
            name: name.into(),
            arguments: "{}".into(),
        };
        let undo = r#"{"rules":{"before":"Old rules","after":"New rules"}}"#;
        let (search, set_rules) = (call("search_articles"), call("set_rules"));
        app.db
            .call(move |tx| {
                db::set_rules(tx, "New rules")?;
                db::say(tx, ChatKind::User, "<b>Hello</b>", 1)?;
                db::record_call(tx, &search, "internal", None, 1)?;
                db::record_call(tx, &set_rules, "Done.", Some(("Changed your rules", undo)), 1)
            })
            .await
            .unwrap();
        let chat = page(&app, "/agent").await;
        assert!(chat.contains("Changed your rules") && chat.contains("No answer arrived"));
        assert!(!chat.contains("internal") && !chat.contains("<b>Hello"));
        assert!(chat.contains(r#"action="/agent/3/undo""#));

        for _ in 0..2 {
            let undo = Request::post("/agent/3/undo").body(Body::empty()).unwrap();
            assert_eq!(send(&app, undo).await.0, StatusCode::SEE_OTHER);
            assert_eq!(app.db.call(db::rules).await.unwrap(), "Old rules");
        }
        let chat = page(&app, "/agent").await;
        assert!(chat.contains("Undone") && !chat.contains("/agent/3/undo"));
    }

    #[tokio::test]
    async fn bookmarks_follow_articles_across_reading_stages() {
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

        let board = page(&app, "/").await;
        let titles = |key| {
            let cards = lane(&board, key);
            [cards.contains("First"), cards.contains("Second")]
        };
        assert_eq!(titles("unread"), [false, true]);
        assert_eq!(titles("to-rate"), [true, false]);
        assert_eq!(titles("rated"), [true, false]);
    }

    #[tokio::test]
    async fn saved_articles_lead_rated_once_and_filters_apply_before_pagination() {
        let app = app();
        collect(&app, GOLEM, &["Bookmarked", "Both", "Liked", "Weak"]).await;
        change(&app, r#"{"ids":[1,2],"saved":true}"#, &[]).await;
        change(&app, r#"{"ids":[2,3],"feedback":{"rating":"interested"}}"#, &[]).await;
        change(&app, r#"{"ids":[4],"feedback":{"rating":"weak_article"}}"#, &[]).await;

        let board = page(&app, "/").await;
        assert_order(
            &board,
            &[
                r#"data-lane="unread""#,
                r#"data-lane="to-rate""#,
                r#"data-lane="rated""#,
            ],
        );
        let rated = lane(&board, "rated");
        assert_eq!(rated.matches("<article").count(), 4);
        assert!(rated.find("Both").unwrap() < rated.find("Liked").unwrap());
        assert!(rated.find("Bookmarked").unwrap() < rated.find("Liked").unwrap());

        for (query, expected) in [
            ("saved=true&rating=interested", "Both"),
            ("unrated=true", "Bookmarked"),
            ("rating=weak_article&limit=1", "Weak</a>"),
        ] {
            let board = page(&app, &format!("/?{query}")).await;
            let rated = lane(&board, "rated");
            assert_eq!(rated.matches("<article").count(), 1);
            assert!(rated.contains(expected));
            assert!(lane(&board, "unread").contains("Bookmarked"));
        }
    }

    #[tokio::test]
    async fn ratings_are_grouped_by_day_then_rating_and_comments_keep_their_place() {
        let app = app();
        collect(&app, GOLEM, &["Older", "Latest", "Recent", "Weak"]).await;
        app.db
            .call(|tx| {
                db::set_read(tx, &[1, 2, 3, 4], true, 1)?;
                for (id, rating, time) in [
                    (1, Rating::Interested, 1),
                    (2, Rating::Interested, 90020),
                    (3, Rating::Interested, 90010),
                    (4, Rating::WeakArticle, 90030),
                ] {
                    db::set_feedback(tx, &[id], Some(&Feedback { rating, note: None }), time)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        change(&app, r#"{"ids":[1],"note":"Still useful"}"#, &[]).await;
        let board = page(&app, "/").await;
        assert_order(
            lane(&board, "rated"),
            &[
                "2 January 1970 · Interested",
                "Latest",
                "Recent",
                "2 January 1970 · Weak article",
                "Weak</a>",
                "1 January 1970 · Interested",
                "Older",
                "Still useful",
            ],
        );
        assert!(!lane(&board, "to-rate").contains("<article"));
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
        assert!(lane(&rated, "rated").contains(r#"data-rating="weak_article""#));
        assert!(lane(&rated, "rated").contains(r#"value="Only a teaser""#));
        assert!(!lane(&rated, "unread").contains("First"));
        assert!(page(&app, "/rules").await.contains("1 article rated"));

        let unrated = rate(r#"{"ids": [1], "feedback": null}"#).await;
        assert!(lane(&unrated, "to-rate").contains("First") && !unrated.contains("Only a teaser"));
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
        let can_change_read = async |key| lane(&page(&app, "/").await, key).contains(r#"data-mark="read""#);
        assert!(can_change_read("to-rate").await);

        app.db.call(|tx| db::remove_source(tx, GOLEM, 1)).await.unwrap();
        assert!(!can_change_read("to-rate").await);
        assert!(can_change_read("rated").await);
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
        let first = first.replace("&#38;", "&").replace("&amp;", "&");
        assert!(first.contains("/?source=4&limit=400#unread-2\""));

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
        assert_eq!(app.db.call(|tx| db::sources(tx, 0)).await.unwrap().len(), 6);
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
        assert!(lane(&page(&app, "/").await, "unread").contains("First"));

        for headers in [
            &[host, ("sec-fetch-site", "same-origin")][..],
            &[host, ("origin", "http://news.lan:8080")],
        ] {
            let status = change(&app, r#"{"ids": [1], "read": true}"#, headers).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{headers:?}");
        }
    }
}
