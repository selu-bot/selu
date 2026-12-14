//! Tier 0: rules over every new signal, without a model.
//!
//! Duplicates never get this far — the same thing twice has the same
//! `dedup_key` and is not written a second time. What is left for the rules:
//! drop what is not watched or already over, and pass on the rest. No kind is
//! written into these rules. Until the cheap model tier exists, everything
//! that is not dropped goes to deliberation.

use anyhow::Result;
use chrono::{DateTime, Utc};
use serde_json::Value;
use sqlx::{Row, SqlitePool};

use crate::services::timestamps::to_rfc3339_utc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Dropped(&'static str),
    Escalated(&'static str),
}

/// What tier 0 looks at. Only the envelope — never a provider's kind.
#[derive(Debug, Clone, Default)]
pub struct SignalFacts {
    /// The signal has a source and that source is not being watched.
    pub source_unwatched: bool,
    pub expires_at: Option<String>,
    /// The provider said there is nothing behind this signal to look at.
    pub nothing_to_look_at: bool,
}

pub fn tier0(facts: &SignalFacts, now: DateTime<Utc>) -> Verdict {
    if facts.source_unwatched {
        return Verdict::Dropped("its source is not being watched");
    }
    let now_text = to_rfc3339_utc(now);
    if facts
        .expires_at
        .as_deref()
        .is_some_and(|expires_at| expires_at <= now_text.as_str())
    {
        return Verdict::Dropped("it was already over");
    }
    if facts.nothing_to_look_at {
        return Verdict::Dropped("there was nothing to look at");
    }
    Verdict::Escalated("no cheaper tier yet")
}

/// Run tier 0 over every new signal.
pub async fn run_tier0(db: &SqlitePool, now: DateTime<Utc>) -> Result<usize> {
    let rows = sqlx::query(
        "SELECT g.id, g.expires_at, g.payload_json, g.source_id,
                (g.source_id IS NOT NULL AND (s.id IS NULL OR s.enabled = 0 OR s.stopped_by_user = 1)) AS unwatched
         FROM signals g LEFT JOIN sources s ON s.id = g.source_id
         WHERE g.status = 'new' ORDER BY g.received_at LIMIT 500",
    )
    .fetch_all(db)
    .await?;
    let mut judged = 0;
    for row in rows {
        let payload: Value =
            serde_json::from_str(&row.try_get::<String, _>("payload_json")?).unwrap_or(Value::Null);
        let facts = SignalFacts {
            source_unwatched: row.try_get::<i64, _>("unwatched")? != 0,
            expires_at: row.try_get("expires_at")?,
            nothing_to_look_at: payload.get("nothing_to_look_at").and_then(Value::as_bool)
                == Some(true),
        };
        let (status, reason) = match tier0(&facts, now) {
            Verdict::Dropped(reason) => ("dropped", reason),
            Verdict::Escalated(reason) => ("escalated", reason),
        };
        sqlx::query(
            "UPDATE signals SET status = ?, tier = 0, reason = ? WHERE id = ? AND status = 'new'",
        )
        .bind(status)
        .bind(reason)
        .bind(row.try_get::<String, _>("id")?)
        .execute(db)
        .await?;
        judged += 1;
    }
    Ok(judged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;
    use crate::proactive::context_store::tests::ingest;
    use crate::providers::contract::tests::phone_descriptor;
    use crate::providers::ingest::tests::seeded_source;
    use chrono::TimeZone;
    use serde_json::json;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 5, 6, 6, 0, 0).unwrap()
    }

    #[test]
    fn rules_drop_what_is_unwatched_or_over_and_pass_on_the_rest() {
        assert_eq!(
            tier0(
                &SignalFacts {
                    source_unwatched: true,
                    ..Default::default()
                },
                now()
            ),
            Verdict::Dropped("its source is not being watched")
        );
        assert_eq!(
            tier0(
                &SignalFacts {
                    expires_at: Some("2030-05-06T05:00:00.000Z".into()),
                    ..Default::default()
                },
                now()
            ),
            Verdict::Dropped("it was already over")
        );
        assert_eq!(
            tier0(
                &SignalFacts {
                    nothing_to_look_at: true,
                    ..Default::default()
                },
                now()
            ),
            Verdict::Dropped("there was nothing to look at")
        );
        assert!(matches!(
            tier0(
                &SignalFacts {
                    expires_at: Some("2030-05-06T09:00:00.000Z".into()),
                    ..Default::default()
                },
                now()
            ),
            Verdict::Escalated(_)
        ));
        assert!(matches!(
            tier0(&SignalFacts::default(), now()),
            Verdict::Escalated(_)
        ));
    }

    #[tokio::test]
    async fn new_signals_are_judged_once() {
        let db = fixtures::test_db().await;
        let source = seeded_source(&db, &phone_descriptor()).await;
        ingest(&db, &source, &phone_descriptor(), &[
            json!({ "id": "1", "title": "Yesterday", "start": "2030-05-05T09:00:00Z", "end": "2030-05-05T10:00:00Z" }),
            json!({ "id": "2", "title": "Later today", "start": "2030-05-06T09:00:00Z", "end": "2030-05-06T10:00:00Z" }),
        ]).await;
        assert_eq!(run_tier0(&db, now()).await.unwrap(), 2);
        assert_eq!(run_tier0(&db, now()).await.unwrap(), 0);
        let rows: Vec<(String, String, i64, String)> =
            sqlx::query_as("SELECT title, status, tier, reason FROM signals ORDER BY title")
                .fetch_all(&db)
                .await
                .unwrap();
        assert_eq!(
            rows[0],
            (
                "Later today".into(),
                "escalated".into(),
                0,
                "no cheaper tier yet".into()
            )
        );
        assert_eq!(
            rows[1],
            (
                "Yesterday".into(),
                "dropped".into(),
                0,
                "it was already over".into()
            )
        );

        // The user stops the source: what it reports afterwards is dropped.
        sqlx::query("UPDATE sources SET stopped_by_user = 1")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("UPDATE signals SET status = 'new' WHERE title = 'Later today'")
            .execute(&db)
            .await
            .unwrap();
        run_tier0(&db, now()).await.unwrap();
        let status: String =
            sqlx::query_scalar("SELECT status FROM signals WHERE title = 'Later today'")
                .fetch_one(&db)
                .await
                .unwrap();
        assert_eq!(status, "dropped");
    }
}
