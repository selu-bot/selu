//! What a voice conversation used: how long it lasted and what the voice
//! service counted. One row per conversation in `voice_sessions`; this is
//! where "voice minutes" under usage come from.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::Serialize;
use sqlx::SqlitePool;

use super::link::Used;

pub struct Opened<'a> {
    pub id: &'a str,
    pub user_id: &'a str,
    pub thread_id: &'a str,
    pub kind: &'a str,
    pub provider_id: &'a str,
    pub model_id: &'a str,
}

pub async fn opened(db: &SqlitePool, session: &Opened<'_>) -> Result<()> {
    sqlx::query!(
        "INSERT INTO voice_sessions (id, user_id, thread_id, kind, provider_id, model_id)
         VALUES (?, ?, ?, ?, ?, ?)",
        session.id,
        session.user_id,
        session.thread_id,
        session.kind,
        session.provider_id,
        session.model_id
    )
    .execute(db)
    .await
    .context("record the voice conversation")?;
    Ok(())
}

/// Write down where the conversation stands. Called while it runs, so a
/// conversation that ends with the server still counts, and at its end.
pub async fn update(
    db: &SqlitePool,
    id: &str,
    seconds: i64,
    renewals: i64,
    used: &Used,
    ended: Option<&str>,
) {
    let result = sqlx::query!(
        "UPDATE voice_sessions
         SET seconds = ?, renewals = ?, input_audio_tokens = ?, output_audio_tokens = ?,
             input_text_tokens = ?, output_text_tokens = ?, cached_input_tokens = ?,
             end_reason = COALESCE(?, end_reason),
             ended_at = CASE WHEN ? IS NULL THEN ended_at
                             ELSE strftime('%Y-%m-%dT%H:%M:%fZ', 'now') END
         WHERE id = ?",
        seconds,
        renewals,
        used.input_audio_tokens,
        used.output_audio_tokens,
        used.input_text_tokens,
        used.output_text_tokens,
        used.cached_input_tokens,
        ended,
        ended,
        id
    )
    .execute(db)
    .await;
    if let Err(error) = result {
        tracing::warn!("Could not record what a voice conversation used: {error}");
    }
}

/// Voice conversations with one service and model, added up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceUsage {
    pub kind: String,
    pub provider_id: String,
    pub model_id: String,
    pub conversations: i64,
    /// How long they lasted together. Shown as minutes.
    pub seconds: i64,
    pub input_audio_tokens: i64,
    pub output_audio_tokens: i64,
    pub input_text_tokens: i64,
    pub output_text_tokens: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct VoicePeriod {
    pub conversations: i64,
    pub seconds: i64,
    pub by_model: Vec<VoiceUsage>,
}

/// Voice usage since `since`, for everyone on this Selu.
pub async fn period(db: &SqlitePool, since: DateTime<Utc>) -> Result<VoicePeriod> {
    let since = since.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let rows = sqlx::query!(
        r#"SELECT kind, provider_id, model_id,
                  COUNT(*) AS "conversations!: i64",
                  COALESCE(SUM(seconds), 0) AS "seconds!: i64",
                  COALESCE(SUM(input_audio_tokens), 0) AS "input_audio_tokens!: i64",
                  COALESCE(SUM(output_audio_tokens), 0) AS "output_audio_tokens!: i64",
                  COALESCE(SUM(input_text_tokens), 0) AS "input_text_tokens!: i64",
                  COALESCE(SUM(output_text_tokens), 0) AS "output_text_tokens!: i64"
           FROM voice_sessions
           WHERE started_at >= ?
           GROUP BY kind, provider_id, model_id
           ORDER BY 5 DESC"#,
        since
    )
    .fetch_all(db)
    .await
    .context("read voice usage")?;
    let by_model: Vec<VoiceUsage> = rows
        .into_iter()
        .map(|row| VoiceUsage {
            kind: row.kind,
            provider_id: row.provider_id,
            model_id: row.model_id,
            conversations: row.conversations,
            seconds: row.seconds,
            input_audio_tokens: row.input_audio_tokens,
            output_audio_tokens: row.output_audio_tokens,
            input_text_tokens: row.input_text_tokens,
            output_text_tokens: row.output_text_tokens,
        })
        .collect();
    let seconds = by_model.iter().map(|usage| usage.seconds).sum();
    Ok(VoicePeriod {
        conversations: by_model.iter().map(|usage| usage.conversations).sum(),
        seconds,
        by_model,
    })
}
