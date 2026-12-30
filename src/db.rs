//! All SQL lives here. Times are Unix seconds.

use std::{
    fs::{Permissions, set_permissions},
    os::unix::fs::PermissionsExt,
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use anyhow::{Context, Result};
use jiff::Timestamp;
use rusqlite::{
    Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::ai::Call;

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/1_feed.sql"),
    include_str!("migrations/2_feedback.sql"),
    include_str!("migrations/3_agent.sql"),
    include_str!("migrations/4_tags.sql"),
    include_str!("migrations/5_login.sql"),
];

/// One shared connection, so the service can never lock itself out of its own database.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        // It contains the ChatGPT login. Some network shares do not support permissions.
        if path != Path::new(":memory:")
            && let Err(error) = set_permissions(path, Permissions::from_mode(0o600))
        {
            tracing::warn!("other users of this computer may be able to read the database: {error}");
        }
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        migrate(&mut conn)?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    /// Runs `work` in one transaction that takes the write lock at its start.
    pub async fn call<T: Send + 'static>(
        &self,
        work: impl FnOnce(&Transaction) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T> {
        let conn = self.0.clone();
        tokio::task::spawn_blocking(move || {
            let mut conn = conn.lock().unwrap_or_else(PoisonError::into_inner);
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let result = work(&tx)?;
            tx.commit()?;
            Ok(result)
        })
        .await?
    }
}

fn migrate(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let done: u32 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let pending = MIGRATIONS
        .get(done as usize..)
        .context("the database was written by a newer version")?;
    for sql in pending {
        tx.execute_batch(sql)?;
    }
    tx.pragma_update(None, "user_version", MIGRATIONS.len() as u32)?;
    tx.commit()?;
    Ok(())
}

pub struct Login {
    pub host_id: String,
    pub client_id: Option<String>,
    /// `None` while signed out.
    pub session: Option<Session>,
}

pub struct Session {
    pub access: String,
    pub refresh: String,
    pub expires_at: i64,
}

pub fn login(tx: &Transaction) -> rusqlite::Result<Login> {
    let host_id = format!("urn:uuid:{}", Uuid::new_v4());
    tx.execute("INSERT OR IGNORE INTO login (id, host_id) VALUES (1, ?1)", [host_id])?;
    tx.query_row(
        "SELECT host_id, client_id, access, refresh, expires_at FROM login",
        [],
        |row| {
            let session = match (row.get(2)?, row.get(3)?, row.get(4)?) {
                (Some(access), Some(refresh), Some(expires_at)) => Some(Session {
                    access,
                    refresh,
                    expires_at,
                }),
                _ => None,
            };
            Ok(Login {
                host_id: row.get(0)?,
                client_id: row.get(1)?,
                session,
            })
        },
    )
}

/// Without a `client_id` the stored one stays.
pub fn save_login(tx: &Transaction, client_id: Option<&str>, session: &Session) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE login SET client_id = coalesce(?1, client_id), access = ?2, refresh = ?3, expires_at = ?4",
        params![client_id, session.access, session.refresh, session.expires_at],
    )?;
    Ok(())
}

pub fn expire_login(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE login SET expires_at = 0 WHERE expires_at IS NOT NULL", [])?;
    Ok(())
}

pub fn end_login(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE login SET access = NULL, refresh = NULL, expires_at = NULL", [])?;
    Ok(())
}

const SHELF_LIFE: i64 = 7 * 24 * 60 * 60;

/// The other articles are retired. Saving one keeps its whole story, and so does a new article about it.
/// Counts from the collection, so that an article which arrives late still gets its full time.
fn is_current(now: i64) -> String {
    let since = now - SHELF_LIFE;
    format!(
        "EXISTS (SELECT 1 FROM articles o
                 WHERE o.story_id = a.story_id AND (o.saved_at IS NOT NULL OR o.collected_at > {since}))"
    )
}

pub struct DueSource {
    pub id: i64,
    pub name: String,
    pub url: String,
    /// Failed attempts since the last success.
    pub failures: u32,
}

pub struct Source {
    pub id: i64,
    pub name: String,
    pub url: String,
    pub unread: u32,
    pub last_error: Option<String>,
    pub last_success_at: Option<i64>,
    pub next_fetch_at: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NewArticle {
    pub external_id: String,
    pub url: String,
    pub title: String,
    pub teaser: Option<String>,
    pub published_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rating {
    Interested,
    WeakArticle,
    NotInterested,
}

impl Rating {
    pub const ALL: [Self; 3] = [Self::Interested, Self::WeakArticle, Self::NotInterested];

    pub fn key(self) -> &'static str {
        match self {
            Self::Interested => "interested",
            Self::WeakArticle => "weak_article",
            Self::NotInterested => "not_interested",
        }
    }
}

impl FromSql for Rating {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let key = value.as_str()?;
        Self::ALL
            .into_iter()
            .find(|rating| rating.key() == key)
            .ok_or(FromSqlError::InvalidType)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Feedback {
    pub rating: Rating,
    pub note: Option<String>,
}

pub struct Article {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub teaser: Option<String>,
    pub source_id: i64,
    pub source: String,
    pub source_removed: bool,
    pub published_at: i64,
    pub read: bool,
    pub saved: bool,
    pub rating: Option<Rating>,
    pub note: Option<String>,
    /// The time this list is sorted by: published, saved, read or rated.
    pub listed_at: i64,
    /// Articles with the same number tell the same story.
    pub story_id: i64,
    /// Whether an article of this story was read already.
    pub story_read: bool,
    /// Nobody read it in time.
    pub retired: bool,
    pub verdict: Option<Verdict>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Verdict {
    /// 0 to 100, higher is better.
    pub score: u8,
    pub reason: String,
    /// The topics of the article.
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum List {
    Unread {
        oldest_first: bool,
    },
    ToRate,
    Rated {
        saved: bool,
        rating: Option<Rating>,
        unrated: bool,
    },
}

pub fn sources(tx: &Transaction, now: i64) -> rusqlite::Result<Vec<Source>> {
    tx.prepare(&format!(
        "SELECT id, name, url, last_error, last_success_at, next_fetch_at,
                (SELECT count(*) FROM articles a WHERE source_id = sources.id AND read_at IS NULL AND {})
         FROM sources WHERE removed_at IS NULL ORDER BY name COLLATE NOCASE",
        is_current(now)
    ))?
    .query_map([], |row| {
        Ok(Source {
            id: row.get(0)?,
            name: row.get(1)?,
            url: row.get(2)?,
            last_error: row.get(3)?,
            last_success_at: row.get(4)?,
            next_fetch_at: row.get(5)?,
            unread: row.get(6)?,
        })
    })?
    .collect()
}

/// Adding a known address again renames it, brings it back if it was removed, and collects it right away.
pub fn add_source(tx: &Transaction, name: &str, url: &str) -> rusqlite::Result<i64> {
    tx.query_row(
        "INSERT INTO sources (name, url) VALUES (?1, ?2)
         ON CONFLICT (url) DO UPDATE SET
             name = excluded.name, failures = 0, last_error = NULL, next_fetch_at = 0, removed_at = NULL
         RETURNING id",
        params![name, url],
        |row| row.get(0),
    )
}

/// Keeps the row, so its saved and read articles stay available.
pub fn remove_source(tx: &Transaction, id: i64, now: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE sources SET removed_at = ?2 WHERE id = ?1", params![id, now])?;
    Ok(())
}

pub fn restore_source(tx: &Transaction, id: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE sources SET removed_at = NULL, failures = 0, last_error = NULL, next_fetch_at = 0 WHERE id = ?1",
        [id],
    )?;
    Ok(())
}

/// Makes every source due. Failing ones keep their count, so their next pause is still a long one.
pub fn check_sources(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE sources SET next_fetch_at = 0", [])?;
    Ok(())
}

/// Grows by one with each new article.
pub fn newest_article(tx: &Transaction) -> rusqlite::Result<i64> {
    tx.query_row("SELECT coalesce(max(id), 0) FROM articles", [], |row| row.get(0))
}

pub fn due_sources(tx: &Transaction, now: i64) -> rusqlite::Result<Vec<DueSource>> {
    tx.prepare("SELECT id, name, url, failures FROM sources WHERE removed_at IS NULL AND next_fetch_at <= ?1")?
        .query_map([now], |row| {
            Ok(DueSource {
                id: row.get(0)?,
                name: row.get(1)?,
                url: row.get(2)?,
                failures: row.get(3)?,
            })
        })?
        .collect()
}

/// Returns how many of the articles are new. Known ones get their title, link and teaser refreshed.
/// A new article joins the story of an article from another source that has the same link.
pub fn record_success(
    tx: &Transaction,
    source: i64,
    articles: &[NewArticle],
    now: i64,
    next_fetch_at: i64,
) -> rusqlite::Result<u32> {
    let mut upsert = tx.prepare(
        "INSERT INTO articles (source_id, external_id, url, title, teaser, published_at, collected_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (source_id, external_id) DO UPDATE SET
             url = excluded.url, title = excluded.title, teaser = excluded.teaser",
    )?;
    for article in articles {
        upsert.execute(params![
            source,
            article.external_id,
            article.url,
            article.title,
            article.teaser,
            article.published_at,
            now
        ])?;
    }
    tx.execute(
        "UPDATE articles AS a SET story_id = coalesce(
             (SELECT o.story_id FROM articles o
              WHERE rtrim(o.url, '/') = rtrim(a.url, '/') AND o.source_id <> a.source_id AND o.story_id IS NOT NULL
              ORDER BY o.id LIMIT 1),
             a.id)
         WHERE story_id IS NULL",
        [],
    )?;
    tx.execute(
        "UPDATE sources SET failures = 0, last_error = NULL, last_success_at = ?2, next_fetch_at = ?3 WHERE id = ?1",
        params![source, now, next_fetch_at],
    )?;
    tx.query_row(
        "SELECT count(*) FROM articles WHERE source_id = ?1 AND collected_at = ?2",
        params![source, now],
        |row| row.get(0),
    )
}

pub fn record_failure(tx: &Transaction, source: i64, error: &str, next_fetch_at: i64) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE sources SET failures = failures + 1, last_error = ?2, next_fetch_at = ?3 WHERE id = ?1",
        params![source, error, next_fetch_at],
    )?;
    Ok(())
}

/// Retired articles come last in Unread.
pub fn articles(
    tx: &Transaction,
    list: List,
    source: Option<i64>,
    limit: u32,
    now: i64,
) -> rusqlite::Result<Vec<Article>> {
    let is_current = is_current(now);
    let (listed_at, filter, order, rating) = match list {
        List::Unread { oldest_first } => (
            "a.published_at",
            "a.read_at IS NULL AND s.removed_at IS NULL",
            if oldest_first {
                "retired, a.published_at,"
            } else {
                "retired,"
            },
            None,
        ),
        List::ToRate => ("a.read_at", "a.read_at IS NOT NULL AND f.rating IS NULL", "", None),
        List::Rated { saved, rating, unrated } => (
            "coalesce(a.saved_at, f.rated_at)",
            if saved {
                "a.saved_at IS NOT NULL"
            } else {
                "(a.saved_at IS NOT NULL OR (a.read_at IS NOT NULL AND f.rating IS NOT NULL))"
            },
            "a.saved_at IS NOT NULL DESC,",
            if unrated {
                Some("unrated")
            } else {
                rating.map(Rating::key)
            },
        ),
    };
    tx.prepare(&format!(
        "SELECT a.id, a.url, a.title, a.teaser, s.name, a.published_at, a.read_at IS NOT NULL,
                a.saved_at IS NOT NULL, {listed_at}, f.rating, f.note, s.id,
                s.removed_at IS NOT NULL, a.story_id,
                EXISTS (SELECT 1 FROM articles o WHERE o.story_id = a.story_id AND o.read_at IS NOT NULL),
                v.score, v.reason, v.tags, NOT {is_current} AS retired
         FROM articles a JOIN sources s ON s.id = a.source_id
             LEFT JOIN feedback f ON f.article_id = a.id
             LEFT JOIN verdicts v ON v.article_id = a.id
         WHERE {filter} AND (?1 IS NULL OR s.id = ?1)
           AND (?3 IS NULL OR coalesce(f.rating, 'unrated') = ?3)
         ORDER BY {order} {listed_at} DESC, a.published_at DESC, a.id DESC
         LIMIT ?2"
    ))?
    .query_map(params![source, limit, rating], |row| {
        Ok(Article {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            teaser: row.get(3)?,
            source: row.get(4)?,
            published_at: row.get(5)?,
            read: row.get(6)?,
            saved: row.get(7)?,
            listed_at: row.get(8)?,
            rating: row.get(9)?,
            note: row.get(10)?,
            source_id: row.get(11)?,
            source_removed: row.get(12)?,
            story_id: row.get(13)?,
            story_read: row.get(14)?,
            verdict: verdict(row, 15)?,
            retired: row.get(18)?,
        })
    })?
    .collect()
}

/// Reads the score, reason and tags from neighboring columns, which are empty until an article is ranked.
fn verdict(row: &Row, score: usize) -> rusqlite::Result<Option<Verdict>> {
    let Some(value) = row.get(score)? else {
        return Ok(None);
    };
    let tags: String = row.get(score + 2)?;
    Ok(Some(Verdict {
        score: value,
        reason: row.get(score + 1)?,
        tags: tags.split_terminator(',').map(String::from).collect(),
    }))
}

pub fn set_opened(tx: &Transaction, articles: &[i64], opened: bool, now: i64) -> rusqlite::Result<()> {
    set_mark(tx, "opened_at", articles, opened, now)
}

pub fn set_read(tx: &Transaction, articles: &[i64], read: bool, now: i64) -> rusqlite::Result<()> {
    set_mark(tx, "read_at", articles, read, now)
}

pub fn set_saved(tx: &Transaction, articles: &[i64], saved: bool, now: i64) -> rusqlite::Result<()> {
    set_mark(tx, "saved_at", articles, saved, now)
}

fn set_mark(tx: &Transaction, column: &str, articles: &[i64], on: bool, now: i64) -> rusqlite::Result<()> {
    let mut update = tx.prepare(&format!(
        "UPDATE articles SET {column} = CASE WHEN ?2 THEN coalesce({column}, ?3) END WHERE id = ?1"
    ))?;
    for id in articles {
        update.execute(params![id, on, now])?;
    }
    Ok(())
}

/// `None` takes the feedback back, including its note.
pub fn set_feedback(tx: &Transaction, articles: &[i64], feedback: Option<&Feedback>, now: i64) -> rusqlite::Result<()> {
    for id in articles {
        match feedback {
            Some(Feedback { rating, note }) => tx.execute(
                "INSERT INTO feedback (article_id, rating, note, rated_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (article_id) DO UPDATE SET
                     rating = excluded.rating, note = excluded.note, rated_at = excluded.rated_at",
                params![id, rating.key(), note, now],
            )?,
            None => tx.execute("DELETE FROM feedback WHERE article_id = ?1", [id])?,
        };
    }
    Ok(())
}

pub fn set_note(tx: &Transaction, articles: &[i64], note: Option<&str>) -> rusqlite::Result<()> {
    for id in articles {
        tx.execute("UPDATE feedback SET note = ?1 WHERE article_id = ?2", params![note, id])?;
    }
    Ok(())
}

pub fn rated_count(tx: &Transaction) -> rusqlite::Result<u32> {
    tx.query_row("SELECT count(*) FROM feedback", [], |row| row.get(0))
}

pub fn rules(tx: &Transaction) -> rusqlite::Result<String> {
    tx.query_row("SELECT text FROM rules", [], |row| row.get(0))
}

/// A new version makes the unread articles due for ranking again.
pub fn set_rules(tx: &Transaction, text: &str) -> rusqlite::Result<()> {
    tx.execute(
        "UPDATE rules SET text = ?1, version = version + 1 WHERE text <> ?1",
        [text],
    )?;
    Ok(())
}

/// Makes the article a story of its own, for good.
pub fn split_from_story(tx: &Transaction, article: i64, now: i64) -> rusqlite::Result<()> {
    let rest: Option<i64> = tx.query_row(
        "SELECT min(o.id) FROM articles a JOIN articles o ON o.story_id = a.story_id AND o.id <> a.id WHERE a.id = ?1",
        [article],
        |row| row.get(0),
    )?;
    tx.execute(
        "UPDATE articles SET story_id = ?2
         WHERE story_id = (SELECT story_id FROM articles WHERE id = ?1) AND ?2 IS NOT NULL",
        params![article, rest],
    )?;
    tx.execute(
        "UPDATE articles SET story_id = id, split_at = ?2 WHERE id = ?1",
        params![article, now],
    )?;
    Ok(())
}

/// What the ranking knows about me.
#[derive(Serialize)]
pub struct Profile {
    pub rules: String,
    #[serde(skip)]
    pub rules_version: i64,
    pub feedback: Vec<Rated>,
    pub opened_or_saved: Vec<Headline>,
}

#[derive(Serialize)]
pub struct Rated {
    #[serde(flatten)]
    pub headline: Headline,
    pub rating: Rating,
    pub note: Option<String>,
}

#[derive(Serialize)]
pub struct Headline {
    pub source: String,
    pub title: String,
}

pub fn profile(tx: &Transaction, max_feedback: u32, max_history: u32) -> rusqlite::Result<Profile> {
    let (rules, rules_version) = tx.query_row("SELECT text, version FROM rules", [], |row| {
        Ok((row.get(0)?, row.get(1)?))
    })?;
    let feedback = tx
        .prepare(&format!(
            "SELECT s.name, {SHORT_TITLE}, f.rating, f.note
             FROM feedback f JOIN articles a ON a.id = f.article_id JOIN sources s ON s.id = a.source_id
             ORDER BY f.rated_at DESC, a.id DESC LIMIT ?1"
        ))?
        .query_map([max_feedback], |row| {
            Ok(Rated {
                headline: headline(row)?,
                rating: row.get(2)?,
                note: row.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let opened_or_saved = tx
        .prepare(&format!(
            "SELECT s.name, {SHORT_TITLE}
             FROM articles a JOIN sources s ON s.id = a.source_id
             WHERE (a.opened_at IS NOT NULL OR a.saved_at IS NOT NULL)
                 AND a.id NOT IN (SELECT article_id FROM feedback)
             ORDER BY max(coalesce(a.opened_at, 0), coalesce(a.saved_at, 0)) DESC, a.id DESC LIMIT ?1"
        ))?
        .query_map([max_history], headline)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Profile {
        rules,
        rules_version,
        feedback,
        opened_or_saved,
    })
}

/// A feed can send titles of any length, and the AI is paid by length.
const SHORT_TITLE: &str = "substr(a.title, 1, 200)";

fn headline(row: &Row) -> rusqlite::Result<Headline> {
    Ok(Headline {
        source: row.get(0)?,
        title: row.get(1)?,
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct Candidate {
    pub id: i64,
    pub source: String,
    pub title: String,
    pub teaser: Option<String>,
}

/// Makes the unread articles due for ranking again, for example to take new ratings into account.
pub fn rank_again(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE rules SET version = version + 1", [])?;
    Ok(())
}

/// Keeps the verdicts there are, as if they were made for the current rules.
/// Articles without any verdict are still due.
pub fn cancel_ranking(tx: &Transaction) -> rusqlite::Result<()> {
    tx.execute("UPDATE verdicts SET rules_version = (SELECT version FROM rules)", [])?;
    Ok(())
}

/// Unread articles without a verdict for the current rules. Retired ones keep the verdict they have.
fn from_unranked(now: i64) -> String {
    format!(
        "FROM articles a JOIN sources s ON s.id = a.source_id LEFT JOIN verdicts v ON v.article_id = a.id
         WHERE a.read_at IS NULL AND s.removed_at IS NULL AND {}
             AND (v.rules_version IS NULL OR v.rules_version <> (SELECT version FROM rules))",
        is_current(now)
    )
}

pub fn unranked_count(tx: &Transaction, now: i64) -> rusqlite::Result<u32> {
    tx.query_row(&format!("SELECT count(*) {}", from_unranked(now)), [], |row| row.get(0))
}

/// Whether an article that is due has an older verdict to fall back to.
pub fn can_cancel_ranking(tx: &Transaction, now: i64) -> rusqlite::Result<bool> {
    let sql = format!(
        "SELECT EXISTS (SELECT 1 {} AND v.article_id IS NOT NULL)",
        from_unranked(now)
    );
    tx.query_row(&sql, [], |row| row.get(0))
}

/// How many articles got a verdict for the current rules since then.
pub fn ranked_count(tx: &Transaction, since: i64) -> rusqlite::Result<u32> {
    tx.query_row(
        "SELECT count(*) FROM verdicts WHERE ranked_at >= ?1 AND rules_version = (SELECT version FROM rules)",
        [since],
        |row| row.get(0),
    )
}

/// The newest ones come first.
pub fn unranked(tx: &Transaction, now: i64, skip: &[i64], limit: u32) -> rusqlite::Result<Vec<Candidate>> {
    tx.prepare(&format!(
        "SELECT a.id, s.name, {SHORT_TITLE}, a.teaser
         {}
             AND a.id NOT IN (SELECT value FROM json_each(?1))
         ORDER BY a.published_at DESC, a.id DESC LIMIT ?2",
        from_unranked(now)
    ))?
    .query_map(params![json_ids(skip), limit], candidate)?
    .collect()
}

/// Recent articles that new ones can share a story with.
pub fn recent(tx: &Transaction, since: i64, except: &[i64], limit: u32) -> rusqlite::Result<Vec<Candidate>> {
    tx.prepare(&format!(
        "SELECT a.id, s.name, {SHORT_TITLE}, NULL
         FROM articles a JOIN sources s ON s.id = a.source_id
         WHERE a.published_at >= ?1 AND a.id NOT IN (SELECT value FROM json_each(?2))
         ORDER BY a.published_at DESC, a.id DESC LIMIT ?3"
    ))?
    .query_map(params![since, json_ids(except), limit], candidate)?
    .collect()
}

fn candidate(row: &Row) -> rusqlite::Result<Candidate> {
    Ok(Candidate {
        id: row.get(0)?,
        source: row.get(1)?,
        title: row.get(2)?,
        teaser: row.get(3)?,
    })
}

fn json_ids(ids: &[i64]) -> String {
    serde_json::json!(ids).to_string()
}

/// Only the first verdict of an article can add it to a story, and never one I took it out of.
pub fn record_verdict(
    tx: &Transaction,
    article: i64,
    verdict: &Verdict,
    same_story_as: Option<i64>,
    model: &str,
    rules_version: i64,
    now: i64,
) -> rusqlite::Result<()> {
    if let Some(other) = same_story_as {
        tx.execute(
            "UPDATE articles SET story_id = (SELECT story_id FROM articles WHERE id = ?2)
             WHERE story_id = (SELECT story_id FROM articles WHERE id = ?1 AND split_at IS NULL)
                 AND NOT EXISTS (SELECT 1 FROM verdicts WHERE article_id = ?1)",
            params![article, other],
        )?;
    }
    tx.execute(
        "INSERT INTO verdicts (article_id, score, reason, tags, model, rules_version, ranked_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (article_id) DO UPDATE SET
             score = excluded.score, reason = excluded.reason, tags = excluded.tags, model = excluded.model,
             rules_version = excluded.rules_version, ranked_at = excluded.ranked_at",
        params![
            article,
            verdict.score,
            verdict.reason,
            verdict.tags.join(","),
            model,
            rules_version,
            now
        ],
    )?;
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Found {
    #[serde(flatten)]
    pub article: Candidate,
    pub published_at: Option<Timestamp>,
    pub read: bool,
    pub saved: bool,
    pub verdict: Option<Verdict>,
    pub feedback: Option<Feedback>,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    Newest,
    BestScore,
    LowestScore,
}

/// Articles that contain every word in their title, teaser or source.
pub fn search(tx: &Transaction, words: &str, order: Order, limit: u32) -> rusqlite::Result<Vec<Found>> {
    let order = match order {
        Order::Newest => "",
        Order::BestScore => "v.score DESC NULLS LAST,",
        Order::LowestScore => "v.score ASC NULLS LAST,",
    };
    let words: Vec<_> = words.split_whitespace().map(str::to_ascii_lowercase).collect();
    tx.prepare(&format!(
        "SELECT a.id, s.name, {SHORT_TITLE}, a.teaser, a.published_at, a.read_at IS NOT NULL,
                a.saved_at IS NOT NULL, v.score, v.reason, v.tags
         FROM articles a JOIN sources s ON s.id = a.source_id
             LEFT JOIN verdicts v ON v.article_id = a.id
         WHERE NOT EXISTS (
             SELECT 1 FROM json_each(?1) w
             WHERE instr(lower(concat_ws(' ', a.title, a.teaser, s.name)), w.value) = 0)
         ORDER BY {order} a.published_at DESC, a.id DESC LIMIT ?2"
    ))?
    .query_map(params![serde_json::json!(words).to_string(), limit], |row| {
        let article = candidate(row)?;
        Ok(Found {
            feedback: feedback(tx, article.id)?,
            article,
            published_at: Timestamp::from_second(row.get(4)?).ok(),
            read: row.get(5)?,
            saved: row.get(6)?,
            verdict: verdict(row, 7)?,
        })
    })?
    .collect()
}

pub fn feedback(tx: &Transaction, article: i64) -> rusqlite::Result<Option<Feedback>> {
    tx.query_row(
        "SELECT rating, note FROM feedback WHERE article_id = ?1",
        [article],
        |row| {
            Ok(Feedback {
                rating: row.get(0)?,
                note: row.get(1)?,
            })
        },
    )
    .optional()
}

pub fn title(tx: &Transaction, article: i64) -> rusqlite::Result<Option<String>> {
    tx.query_row("SELECT title FROM articles WHERE id = ?1", [article], |row| row.get(0))
        .optional()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChatKind {
    User,
    Agent,
    Tool,
    Error,
}

impl ChatKind {
    const ALL: [Self; 4] = [Self::User, Self::Agent, Self::Tool, Self::Error];

    pub fn key(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Agent => "agent",
            Self::Tool => "tool",
            Self::Error => "error",
        }
    }
}

impl FromSql for ChatKind {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let key = value.as_str()?;
        Self::ALL
            .into_iter()
            .find(|kind| kind.key() == key)
            .ok_or(FromSqlError::InvalidType)
    }
}

pub struct ChatEntry {
    pub id: i64,
    pub kind: ChatKind,
    /// What was said, or what the tool answered.
    pub text: String,
    pub call: Option<Call>,
    /// What the tool changed, in words for me.
    pub change: Option<String>,
    pub undone: bool,
}

pub fn say(tx: &Transaction, kind: ChatKind, text: &str, now: i64) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO chat (kind, text, created_at) VALUES (?1, ?2, ?3)",
        params![kind.key(), text, now],
    )?;
    Ok(())
}

/// `change` describes what was changed, and holds what is needed to undo it.
pub fn record_call(
    tx: &Transaction,
    call: &Call,
    output: &str,
    change: Option<(&str, &str)>,
    now: i64,
) -> rusqlite::Result<()> {
    let (change, undo) = change.unzip();
    tx.execute(
        "INSERT INTO chat (kind, text, tool, arguments, change, undo, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            ChatKind::Tool.key(),
            output,
            call.name,
            call.arguments,
            change,
            undo,
            now
        ],
    )?;
    Ok(())
}

/// The latest entries, oldest first.
pub fn chat(tx: &Transaction, limit: u32) -> rusqlite::Result<Vec<ChatEntry>> {
    tx.prepare(
        "SELECT * FROM (
             SELECT id, kind, text, tool, arguments, change, undone_at IS NOT NULL FROM chat ORDER BY id DESC LIMIT ?1
         ) ORDER BY id",
    )?
    .query_map([limit], |row| {
        let name: Option<String> = row.get(3)?;
        let arguments: Option<String> = row.get(4)?;
        Ok(ChatEntry {
            id: row.get(0)?,
            kind: row.get(1)?,
            text: row.get(2)?,
            call: name.zip(arguments).map(|(name, arguments)| Call { name, arguments }),
            change: row.get(5)?,
            undone: row.get(6)?,
        })
    })?
    .collect()
}

/// How to undo a change, unless that happened already.
pub fn pending_undo(tx: &Transaction, entry: i64) -> rusqlite::Result<Option<String>> {
    tx.query_row(
        "SELECT undo FROM chat WHERE id = ?1 AND undo IS NOT NULL AND undone_at IS NULL",
        [entry],
        |row| row.get(0),
    )
    .optional()
}

pub fn set_undone(tx: &Transaction, entry: i64, now: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE chat SET undone_at = ?2 WHERE id = ?1", params![entry, now])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLEM: i64 = 4;
    const UNREAD: List = List::Unread { oldest_first: false };
    const SAVED: List = List::Rated {
        saved: true,
        rating: None,
        unrated: false,
    };

    fn article(external_id: &str, title: &str, published_at: i64) -> NewArticle {
        NewArticle {
            external_id: external_id.into(),
            url: format!("https://example.com/{external_id}"),
            title: title.into(),
            teaser: None,
            published_at,
        }
    }

    async fn titles(db: &Db, list: List) -> Vec<String> {
        let articles = db.call(move |tx| articles(tx, list, None, 100, 0)).await.unwrap();
        articles.into_iter().map(|article| article.title).collect()
    }

    async fn db_with_two_articles() -> Db {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let new = [article("a", "Old", 10), article("b", "New", 20)];
        let added = db
            .call(move |tx| record_success(tx, GOLEM, &new, 100, 200))
            .await
            .unwrap();
        assert_eq!(added, 2);
        db
    }

    #[tokio::test]
    async fn collecting_again_updates_the_title_and_keeps_the_marks() {
        let db = db_with_two_articles().await;
        db.call(|tx| set_read(tx, &[1], true, 110)).await.unwrap();

        let edited = [article("a", "Old, edited", 99), article("b", "New", 20)];
        let added = db
            .call(move |tx| record_success(tx, GOLEM, &edited, 300, 400))
            .await
            .unwrap();

        assert_eq!(added, 0);
        assert_eq!(titles(&db, UNREAD).await, ["New"]);
        assert_eq!(titles(&db, List::ToRate).await, ["Old, edited"]);
    }

    #[tokio::test]
    async fn read_and_saved_are_independent() {
        let db = db_with_two_articles().await;
        db.call(|tx| set_saved(tx, &[1], true, 110)).await.unwrap();
        db.call(|tx| set_read(tx, &[1, 2], true, 120)).await.unwrap();
        assert_eq!(titles(&db, SAVED).await, ["Old"]);

        db.call(|tx| set_read(tx, &[1, 2], false, 130)).await.unwrap();
        assert_eq!(titles(&db, UNREAD).await, ["New", "Old"]);
        assert_eq!(titles(&db, SAVED).await, ["Old"]);
    }

    #[tokio::test]
    async fn removed_sources_leave_the_daily_page_but_keep_saved_articles() {
        let db = db_with_two_articles().await;
        db.call(|tx| set_saved(tx, &[1], true, 110)).await.unwrap();
        db.call(|tx| remove_source(tx, GOLEM, 120)).await.unwrap();

        assert!(titles(&db, UNREAD).await.is_empty());
        assert_eq!(titles(&db, SAVED).await, ["Old"]);
        let due = db.call(|tx| due_sources(tx, 1000)).await.unwrap();
        assert!(due.iter().all(|source| source.id != GOLEM));

        db.call(|tx| add_source(tx, "Golem.de", "https://rss.golem.de/rss.php?feed=ATOM1.0"))
            .await
            .unwrap();
        assert_eq!(titles(&db, UNREAD).await, ["New", "Old"]);
    }

    #[tokio::test]
    async fn feedback_can_be_changed_and_taken_back() {
        let db = db_with_two_articles().await;
        let rate = async |feedback: Option<Feedback>| {
            db.call(move |tx| {
                set_feedback(tx, &[1], feedback.as_ref(), 110)?;
                let article = articles(tx, UNREAD, None, 100, 0)?.pop().unwrap();
                Ok((rated_count(tx)?, article.rating, article.note))
            })
            .await
            .unwrap()
        };

        for rating in Rating::ALL {
            let note = Some("why".to_string());
            let feedback = Feedback {
                rating,
                note: note.clone(),
            };
            assert_eq!(rate(Some(feedback)).await, (1, Some(rating), note));
        }
        assert_eq!(rate(None).await, (0, None, None));
    }

    #[tokio::test]
    async fn a_restart_loses_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("news.db");
        let db = Db::open(&path).unwrap();
        db.call(|tx| record_success(tx, GOLEM, &[article("a", "Kept", 10)], 100, 200))
            .await
            .unwrap();
        db.call(|tx| set_saved(tx, &[1], true, 110)).await.unwrap();
        db.call(|tx| remove_source(tx, 1, 120)).await.unwrap();
        drop(db);

        let db = Db::open(&path).unwrap();
        assert_eq!(titles(&db, SAVED).await, ["Kept"]);
        assert_eq!(db.call(|tx| sources(tx, 0)).await.unwrap().len(), 5);
    }
}
