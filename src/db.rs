//! All SQL lives here. Times are Unix seconds.

use std::{
    path::Path,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};

use anyhow::{Context, Result};
use rusqlite::{
    Connection, Transaction, TransactionBehavior, params,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use serde::Deserialize;

const MIGRATIONS: &[&str] = &[
    include_str!("migrations/1_feed.sql"),
    include_str!("migrations/2_feedback.sql"),
];

/// One shared connection, so the service can never lock itself out of its own database.
#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let mut conn = Connection::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(5))?;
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

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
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

#[derive(Deserialize)]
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
    pub published_at: i64,
    pub read: bool,
    pub saved: bool,
    pub rating: Option<Rating>,
    pub note: Option<String>,
    /// The time this list is sorted by: published, saved or read.
    pub listed_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum List {
    Unread { source: Option<i64> },
    Saved,
    History,
}

pub fn sources(tx: &Transaction) -> rusqlite::Result<Vec<Source>> {
    tx.prepare(
        "SELECT id, name, url, last_error, last_success_at, next_fetch_at,
                (SELECT count(*) FROM articles WHERE source_id = sources.id AND read_at IS NULL)
         FROM sources WHERE removed_at IS NULL ORDER BY name COLLATE NOCASE",
    )?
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
pub fn add_source(tx: &Transaction, name: &str, url: &str) -> rusqlite::Result<()> {
    tx.execute(
        "INSERT INTO sources (name, url) VALUES (?1, ?2)
         ON CONFLICT (url) DO UPDATE SET
             name = excluded.name, failures = 0, last_error = NULL, next_fetch_at = 0, removed_at = NULL",
        params![name, url],
    )?;
    Ok(())
}

/// Keeps the row, so its saved and read articles stay available.
pub fn remove_source(tx: &Transaction, id: i64, now: i64) -> rusqlite::Result<()> {
    tx.execute("UPDATE sources SET removed_at = ?2 WHERE id = ?1", params![id, now])?;
    Ok(())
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

pub fn articles(tx: &Transaction, list: List, limit: u32) -> rusqlite::Result<Vec<Article>> {
    let (listed_at, filter, source) = match list {
        List::Unread { source } => (
            "published_at",
            "a.read_at IS NULL AND s.removed_at IS NULL AND (?1 IS NULL OR s.id = ?1)",
            source,
        ),
        List::Saved => ("saved_at", "a.saved_at IS NOT NULL AND ?1 IS NULL", None),
        List::History => ("read_at", "a.read_at IS NOT NULL AND ?1 IS NULL", None),
    };
    tx.prepare(&format!(
        "SELECT a.id, a.url, a.title, a.teaser, s.name, a.published_at, a.read_at IS NOT NULL,
                a.saved_at IS NOT NULL, a.{listed_at}, f.rating, f.note, s.id
         FROM articles a JOIN sources s ON s.id = a.source_id LEFT JOIN feedback f ON f.article_id = a.id
         WHERE {filter}
         ORDER BY a.{listed_at} DESC, a.published_at DESC, a.id DESC
         LIMIT ?2"
    ))?
    .query_map(params![source, limit], |row| {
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
        })
    })?
    .collect()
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

pub fn rated_count(tx: &Transaction) -> rusqlite::Result<u32> {
    tx.query_row("SELECT count(*) FROM feedback", [], |row| row.get(0))
}

pub fn rules(tx: &Transaction) -> rusqlite::Result<String> {
    tx.query_row("SELECT text FROM rules", [], |row| row.get(0))
}

pub fn set_rules(tx: &Transaction, text: &str) -> rusqlite::Result<()> {
    tx.execute("UPDATE rules SET text = ?1", [text])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLEM: i64 = 4;
    const UNREAD: List = List::Unread { source: None };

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
        let articles = db.call(move |tx| articles(tx, list, 100)).await.unwrap();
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
        assert_eq!(titles(&db, List::History).await, ["Old, edited"]);
    }

    #[tokio::test]
    async fn read_and_saved_are_independent() {
        let db = db_with_two_articles().await;
        db.call(|tx| set_saved(tx, &[1], true, 110)).await.unwrap();
        db.call(|tx| set_read(tx, &[1, 2], true, 120)).await.unwrap();
        assert_eq!(titles(&db, List::Saved).await, ["Old"]);

        db.call(|tx| set_read(tx, &[1, 2], false, 130)).await.unwrap();
        assert_eq!(titles(&db, UNREAD).await, ["New", "Old"]);
        assert_eq!(titles(&db, List::Saved).await, ["Old"]);
    }

    #[tokio::test]
    async fn removed_sources_leave_the_daily_page_but_keep_saved_articles() {
        let db = db_with_two_articles().await;
        db.call(|tx| set_saved(tx, &[1], true, 110)).await.unwrap();
        db.call(|tx| remove_source(tx, GOLEM, 120)).await.unwrap();

        assert!(titles(&db, UNREAD).await.is_empty());
        assert_eq!(titles(&db, List::Saved).await, ["Old"]);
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
                let article = articles(tx, UNREAD, 100)?.pop().unwrap();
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
        assert_eq!(titles(&db, List::Saved).await, ["Kept"]);
        assert_eq!(db.call(sources).await.unwrap().len(), 5);
    }
}
