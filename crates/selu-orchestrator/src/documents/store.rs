//! A document as Selu read it, kept beside its file: how many pages, the
//! text of each, the bookmarks, and an index to search the text by words.
//!
//! Reading happens once per file. Everything after — a question in a later
//! turn, a search, a restart — works from what is kept here.

use std::sync::Arc;

use anyhow::{Context, Result};
use sqlx::SqlitePool;

use super::pdf::{self, OutlineEntry, Problem};
use crate::agents::artifacts::{self, ArtifactStore};

pub const PDF_MIME: &str = "application/pdf";

/// What became of reading a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ready,
    Locked,
    Unreadable,
    TooManyPages,
}

impl Status {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Locked => "locked",
            Self::Unreadable => "unreadable",
            Self::TooManyPages => "too_many_pages",
        }
    }

    fn parse(value: &str) -> Self {
        match value {
            "ready" => Self::Ready,
            "locked" => Self::Locked,
            "too_many_pages" => Self::TooManyPages,
            _ => Self::Unreadable,
        }
    }

    fn of(problem: Problem) -> Self {
        match problem {
            Problem::Locked => Self::Locked,
            Problem::TooManyPages => Self::TooManyPages,
            Problem::NotPdf | Problem::Unreadable => Self::Unreadable,
        }
    }

    /// Why a document that is not ready cannot be worked with, in words
    /// for the model to pass on.
    pub fn why_not(self) -> &'static str {
        match self {
            Self::Ready => "",
            Self::Locked => {
                "The file is protected with a password, so it cannot be opened. Ask the person \
                 for a copy without the password."
            }
            Self::Unreadable => {
                "The file is damaged or not a real PDF, so it cannot be opened. Say so and ask \
                 for another copy."
            }
            Self::TooManyPages => {
                "The file has more pages than can be read. Ask for the part that matters as a \
                 smaller file."
            }
        }
    }
}

/// A document as it is kept.
#[derive(Debug, Clone)]
pub struct Document {
    pub artifact_id: String,
    pub status: Status,
    pub pages: u32,
    /// Pages with text that can be read and searched.
    pub text_pages: u32,
    pub text_chars: u64,
    pub outline: Vec<OutlineEntry>,
}

/// One place a search found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub page: u32,
    pub snippet: String,
}

pub async fn get(db: &SqlitePool, artifact_id: &str) -> Result<Option<Document>> {
    let row: Option<(String, i64, i64, i64, String)> = sqlx::query_as(
        "SELECT status, pages, text_pages, text_chars, outline_json \
         FROM artifact_documents WHERE artifact_id = ?",
    )
    .bind(artifact_id)
    .fetch_optional(db)
    .await
    .context("load a kept document")?;
    Ok(row.map(
        |(status, pages, text_pages, text_chars, outline)| Document {
            artifact_id: artifact_id.to_string(),
            status: Status::parse(&status),
            pages: pages.max(0) as u32,
            text_pages: text_pages.max(0) as u32,
            text_chars: text_chars.max(0) as u64,
            outline: serde_json::from_str(&outline).unwrap_or_default(),
        },
    ))
}

/// Read a file and keep what was read. The reading runs off the async
/// threads; a file that cannot be read is kept as such, so it is not tried
/// again with every question.
pub async fn read_and_keep(
    db: &SqlitePool,
    artifact_id: &str,
    user_id: &str,
    data: Arc<Vec<u8>>,
) -> Result<Document> {
    let read = tokio::task::spawn_blocking(move || pdf::read(data))
        .await
        .unwrap_or(Err(Problem::Unreadable));
    keep(db, artifact_id, user_id, read).await
}

async fn keep(
    db: &SqlitePool,
    artifact_id: &str,
    user_id: &str,
    read: Result<pdf::Read, Problem>,
) -> Result<Document> {
    let document = match &read {
        Ok(read) => Document {
            artifact_id: artifact_id.to_string(),
            status: Status::Ready,
            pages: read.pages.len() as u32,
            text_pages: read.text_pages() as u32,
            text_chars: read
                .pages
                .iter()
                .map(|text| text.chars().count() as u64)
                .sum(),
            outline: read.outline.clone(),
        },
        Err(problem) => Document {
            artifact_id: artifact_id.to_string(),
            status: Status::of(*problem),
            pages: 0,
            text_pages: 0,
            text_chars: 0,
            outline: Vec::new(),
        },
    };

    let mut tx = db.begin().await.context("begin keeping a document")?;
    forget_in(&mut tx, artifact_id).await?;
    sqlx::query(
        "INSERT INTO artifact_documents \
         (artifact_id, user_id, status, pages, text_pages, text_chars, outline_json) \
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(artifact_id)
    .bind(user_id)
    .bind(document.status.as_str())
    .bind(document.pages as i64)
    .bind(document.text_pages as i64)
    .bind(document.text_chars as i64)
    .bind(serde_json::to_string(&document.outline).unwrap_or_else(|_| "[]".into()))
    .execute(&mut *tx)
    .await
    .context("keep a document")?;
    if let Ok(read) = &read {
        for (index, text) in read.pages.iter().enumerate() {
            let page = index as i64 + 1;
            sqlx::query(
                "INSERT INTO artifact_document_pages (artifact_id, page, text) VALUES (?, ?, ?)",
            )
            .bind(artifact_id)
            .bind(page)
            .bind(text)
            .execute(&mut *tx)
            .await
            .context("keep a page")?;
            if pdf::has_text(text) {
                sqlx::query(
                    "INSERT INTO artifact_document_search (text, artifact_id, page) VALUES (?, ?, ?)",
                )
                .bind(text)
                .bind(artifact_id)
                .bind(page)
                .execute(&mut *tx)
                .await
                .context("index a page")?;
            }
        }
    }
    tx.commit().await.context("finish keeping a document")?;
    Ok(document)
}

async fn forget_in(tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>, artifact_id: &str) -> Result<()> {
    for statement in [
        "DELETE FROM artifact_document_search WHERE artifact_id = ?",
        "DELETE FROM artifact_document_pages WHERE artifact_id = ?",
        "DELETE FROM artifact_documents WHERE artifact_id = ?",
    ] {
        sqlx::query(statement)
            .bind(artifact_id)
            .execute(&mut **tx)
            .await
            .with_context(|| format!("forget a document: {statement}"))?;
    }
    Ok(())
}

/// Forget what was read of these files (their conversation is deleted, or
/// the file was taken back before it was sent).
pub async fn forget(db: &SqlitePool, artifact_ids: &[String]) -> Result<()> {
    if artifact_ids.is_empty() {
        return Ok(());
    }
    let mut tx = db.begin().await?;
    for artifact_id in artifact_ids {
        forget_in(&mut tx, artifact_id).await?;
    }
    tx.commit().await?;
    Ok(())
}

/// The document of a file of this person's conversations, read now if it
/// has not been (a PDF a skill made, or one from before documents were
/// read). `None`: there is no such file, or it is not a PDF.
pub async fn ensure(
    db: &SqlitePool,
    store: &ArtifactStore,
    artifact_id: &str,
    user_id: &str,
) -> Result<Option<(Document, String)>> {
    // Whose file it is comes first: what is kept says nothing to a stranger.
    let Some(file) = artifacts::find_for_user(store, db, artifact_id, user_id).await else {
        return Ok(None);
    };
    if let Some(document) = get(db, artifact_id).await? {
        return Ok(Some((document, file.filename)));
    }
    if !pdf::is_pdf(&file.data) {
        return Ok(None);
    }
    let document = read_and_keep(db, artifact_id, user_id, Arc::new(file.data)).await?;
    Ok(Some((document, file.filename)))
}

/// The text of the pages `from..=to` (1 is the first), in order.
pub async fn page_texts(
    db: &SqlitePool,
    artifact_id: &str,
    from: u32,
    to: u32,
) -> Result<Vec<(u32, String)>> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT page, text FROM artifact_document_pages \
         WHERE artifact_id = ? AND page BETWEEN ? AND ? ORDER BY page",
    )
    .bind(artifact_id)
    .bind(from as i64)
    .bind(to as i64)
    .fetch_all(db)
    .await
    .context("read pages of a document")?;
    Ok(rows
        .into_iter()
        .map(|(page, text)| (page as u32, text))
        .collect())
}

/// The first words of each page in `from..=to` that has text: what a
/// document without bookmarks has for a table of contents.
pub async fn page_openings(
    db: &SqlitePool,
    artifact_id: &str,
    from: u32,
    to: u32,
) -> Result<Vec<(u32, String)>> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT page, substr(text, 1, 400) FROM artifact_document_pages \
         WHERE artifact_id = ? AND page BETWEEN ? AND ? AND length(text) > 0 ORDER BY page",
    )
    .bind(artifact_id)
    .bind(from as i64)
    .bind(to as i64)
    .fetch_all(db)
    .await
    .context("read page openings of a document")?;
    Ok(rows
        .into_iter()
        .filter_map(|(page, text)| {
            let line = text
                .lines()
                .map(str::trim)
                .find(|line| line.chars().filter(|c| c.is_alphabetic()).count() >= 3)?;
            Some((page as u32, line.chars().take(80).collect()))
        })
        .collect())
}

/// The pages in `from..=to` that have no text to read (scans, pictures).
pub async fn pages_without_text(
    db: &SqlitePool,
    artifact_id: &str,
    from: u32,
    to: u32,
) -> Result<Vec<u32>> {
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT page, substr(text, 1, 400) FROM artifact_document_pages \
         WHERE artifact_id = ? AND page BETWEEN ? AND ? ORDER BY page",
    )
    .bind(artifact_id)
    .bind(from as i64)
    .bind(to as i64)
    .fetch_all(db)
    .await
    .context("find pages without text")?;
    Ok(rows
        .into_iter()
        .filter(|(_, text)| !pdf::has_text(text))
        .map(|(page, _)| page as u32)
        .collect())
}

/// What to ask the index for: every word of the question, any of them may
/// match (the best pages have most of them), longer words also as the
/// beginning of a word (`Kündigung` finds `Kündigungsfrist`). Nothing of
/// the question is read as the index's own syntax.
pub fn search_expression(query: &str) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|word| word.chars().count() >= 2)
        .map(|word| word.to_lowercase())
        .filter(|word| seen.insert(word.clone()))
        .take(16)
        .map(|word| {
            if word.chars().count() >= 5 {
                format!("\"{word}\"*")
            } else {
                format!("\"{word}\"")
            }
        })
        .collect();
    (!words.is_empty()).then(|| words.join(" OR "))
}

/// Search a document's text by words. The best pages first.
pub async fn search(
    db: &SqlitePool,
    artifact_id: &str,
    query: &str,
    limit: u32,
) -> Result<Vec<Hit>> {
    let Some(expression) = search_expression(query) else {
        return Ok(Vec::new());
    };
    let rows: Vec<(i64, String)> = sqlx::query_as(
        "SELECT page, snippet(artifact_document_search, 0, '', '', ' … ', 48) \
         FROM artifact_document_search \
         WHERE artifact_document_search MATCH ? AND artifact_id = ? \
         ORDER BY bm25(artifact_document_search) LIMIT ?",
    )
    .bind(expression)
    .bind(artifact_id)
    .bind(limit as i64)
    .fetch_all(db)
    .await
    .context("search a document")?;
    Ok(rows
        .into_iter()
        .map(|(page, snippet)| Hit {
            page: page as u32,
            snippet: snippet.split_whitespace().collect::<Vec<_>>().join(" "),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::documents::pdf::fixtures;
    use crate::proactive::test_support::test_app;

    async fn kept(
        app: &crate::proactive::test_support::TestApp,
        name: &str,
        data: Vec<u8>,
    ) -> String {
        let file = artifacts::store_inbound_attachment(
            &app.state.artifacts,
            &app.user_id,
            "thread-1",
            name,
            PDF_MIME,
            data,
        )
        .await
        .unwrap();
        file.artifact_id
    }

    #[tokio::test]
    async fn a_large_document_is_read_once_and_then_searched_and_read_from_what_is_kept() {
        let app = test_app().await;
        let id = kept(&app, "manual.pdf", fixtures::long_pdf(420)).await;
        let (document, name) = ensure(&app.state.db, &app.state.artifacts, &id, &app.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(name, "manual.pdf");
        assert_eq!(document.status, Status::Ready);
        assert_eq!((document.pages, document.text_pages), (420, 420));
        assert_eq!(document.outline.len(), 9);

        // The file itself is gone from memory and was never put on disk:
        // what was read is enough for every question that follows.
        app.state.artifacts.write().await.clear();
        let again = get(&app.state.db, &id).await.unwrap().unwrap();
        assert_eq!(again.pages, 420);

        let hits = search(&app.state.db, &id, "where is REF0317?", 5)
            .await
            .unwrap();
        assert_eq!(hits[0].page, 317);
        assert!(hits[0].snippet.contains("REF0317"));
        // The beginning of a longer word finds the word.
        let hits = search(&app.state.db, &id, "refer", 3).await.unwrap();
        assert_eq!(hits.len(), 3);
        assert!(
            search(&app.state.db, &id, "zebra", 5)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(
            search(&app.state.db, &id, "\" OR * (", 5)
                .await
                .unwrap()
                .is_empty()
        );

        let pages = page_texts(&app.state.db, &id, 100, 102).await.unwrap();
        assert_eq!(pages.len(), 3);
        assert!(pages[2].1.contains("Chapter 102"));
        let openings = page_openings(&app.state.db, &id, 1, 3).await.unwrap();
        assert_eq!(openings[0], (1, "Chapter 1".to_string()));
    }

    #[tokio::test]
    async fn a_scan_a_locked_file_and_a_strangers_file() {
        let app = test_app().await;
        let scan = kept(&app, "scan.pdf", fixtures::pdf(&[None, None])).await;
        let (document, _) = ensure(&app.state.db, &app.state.artifacts, &scan, &app.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((document.pages, document.text_pages), (2, 0));
        assert_eq!(
            pages_without_text(&app.state.db, &scan, 1, 2)
                .await
                .unwrap(),
            vec![1, 2]
        );
        assert!(
            search(&app.state.db, &scan, "anything", 5)
                .await
                .unwrap()
                .is_empty()
        );

        let plain = fixtures::pdf(&[Some("The household's private matters".into())]);
        let locked = kept(&app, "locked.pdf", fixtures::locked(&plain, "secret")).await;
        let (document, _) = ensure(&app.state.db, &app.state.artifacts, &locked, &app.user_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(document.status, Status::Locked);
        assert!(document.status.why_not().contains("password"));

        // Someone else's id says nothing, and a file that is no PDF is no document.
        assert!(
            ensure(&app.state.db, &app.state.artifacts, &scan, "someone-else")
                .await
                .unwrap()
                .is_none()
        );
        let text = artifacts::store_inbound_attachment(
            &app.state.artifacts,
            &app.user_id,
            "thread-1",
            "notes.pdf",
            PDF_MIME,
            b"just words in a file called pdf".to_vec(),
        )
        .await
        .unwrap();
        assert!(
            ensure(
                &app.state.db,
                &app.state.artifacts,
                &text.artifact_id,
                &app.user_id
            )
            .await
            .unwrap()
            .is_none()
        );

        forget(&app.state.db, &[scan.clone()]).await.unwrap();
        assert!(get(&app.state.db, &scan).await.unwrap().is_none());
    }

    #[test]
    fn a_question_becomes_words_to_look_for() {
        assert_eq!(
            search_expression("Wie lang ist die Kündigungsfrist?").unwrap(),
            "\"wie\" OR \"lang\" OR \"ist\" OR \"die\" OR \"kündigungsfrist\"*"
        );
        assert_eq!(search_expression("a ? !"), None);
        assert_eq!(
            search_expression("NEAR(x y) \"quoted\"").unwrap(),
            "\"near\" OR \"quoted\"*"
        );
    }
}
