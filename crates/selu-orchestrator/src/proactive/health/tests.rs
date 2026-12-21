use super::*;
use crate::proactive::test_support::{TestApp, test_app};
use chrono::TimeZone;

/// Midday, well outside anybody's quiet hours.
fn noon() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 3, 5, 12, 0, 0).unwrap()
}

fn ago(hours: i64) -> String {
    to_rfc3339_utc(noon() - Duration::hours(hours))
}

async fn provider(app: &TestApp) {
    sqlx::query(
        "INSERT OR IGNORE INTO providers (id, origin, contract, declaration_json, declaration_hash)
         VALUES ('skill:post', 'skill', 1, '{}', 'h')",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn watch(app: &TestApp, id: &str, name: &str, set: &str) {
    provider(app).await;
    sqlx::query(
        "INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name)
         VALUES (?, ?, 'skill:post', ?, 'watch', ?)",
    )
    .bind(id)
    .bind(&app.user_id)
    .bind(id)
    .bind(name)
    .execute(&app.state.db)
    .await
    .unwrap();
    if !set.is_empty() {
        // Test fixture: `set` is written out in this file.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE sources SET {set} WHERE id = ?"
        )))
        .bind(id)
        .execute(&app.state.db)
        .await
        .unwrap();
    }
}

async fn health_cards(app: &TestApp) -> Vec<(String, String, String, String)> {
    sqlx::query_as(
        "SELECT topic_key, title, decision, status FROM cards
         WHERE user_id = ? AND topic_key LIKE 'health:%' ORDER BY created_at, topic_key",
    )
    .bind(&app.user_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

#[tokio::test]
async fn nothing_is_wrong_while_everything_is_read_on_time() {
    let app = test_app().await;
    watch(
        &app,
        "inbox",
        "Your inbox",
        &format!("last_ok_at = '{}', next_poll_at = '{}'", ago(0), ago(-1)),
    )
    .await;
    beat(&app.state.db, noon()).await;
    assert!(
        find(&app.state.db, &app.user_id, noon())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(run(&app.state, noon()).await.unwrap(), Report::default());
    assert!(health_cards(&app).await.is_empty());
}

#[tokio::test]
async fn what_cannot_be_read_for_hours_is_told_once_and_put_away_when_it_works_again() {
    let app = test_app().await;
    // Failing for an hour is the ordinary retrying; for seven it is told.
    watch(
        &app,
        "new",
        "School letters",
        &format!("first_failed_at = '{}', failures = 1", ago(1)),
    )
    .await;
    watch(
        &app,
        "old",
        "Your inbox",
        &format!("first_failed_at = '{}', failures = 3", ago(7)),
    )
    .await;
    // What the person stopped themselves is none of this.
    watch(
        &app,
        "stopped",
        "Stopped",
        &format!("first_failed_at = '{}', stopped_by_user = 1", ago(30)),
    )
    .await;
    assert_eq!(
        find(&app.state.db, &app.user_id, noon()).await.unwrap(),
        [Trouble::CannotRead {
            source_id: "old".to_string(),
            name: "Your inbox".to_string()
        }]
    );

    assert_eq!(run(&app.state, noon()).await.unwrap().told, 1);
    let cards = health_cards(&app).await;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].0, "health:read:old");
    assert_eq!(cards[0].1, "I can't read “Your inbox” at the moment");
    assert_eq!(cards[0].2, "notify");

    // The card is written at the real moment; this test's clock is another.
    sqlx::query("UPDATE cards SET created_at = ? WHERE topic_key = 'health:read:old'")
        .bind(to_rfc3339_utc(noon()))
        .execute(&app.state.db)
        .await
        .unwrap();
    // Dismissed by the person, still failing ten minutes and a day later:
    // said once.
    sqlx::query("UPDATE cards SET status = 'dismissed' WHERE topic_key = 'health:read:old'")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        run(&app.state, noon() + Duration::minutes(10))
            .await
            .unwrap()
            .told,
        0
    );
    // A day later the other watch has been failing long enough as well:
    // that one is new, the old one stays said once.
    assert_eq!(
        run(&app.state, noon() + Duration::hours(24))
            .await
            .unwrap()
            .told,
        1
    );
    let topics: Vec<String> = health_cards(&app)
        .await
        .into_iter()
        .map(|card| card.0)
        .collect();
    assert_eq!(topics.len(), 2);
    assert!(topics.contains(&"health:read:new".to_string()));
    sqlx::query("DELETE FROM cards WHERE topic_key = 'health:read:new'")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM sources WHERE id = 'new'")
        .execute(&app.state.db)
        .await
        .unwrap();

    // It works again: the card has nothing left to say.
    sqlx::query("UPDATE sources SET first_failed_at = NULL, failures = 0 WHERE id = 'old'")
        .execute(&app.state.db)
        .await
        .unwrap();
    sqlx::query("UPDATE cards SET status = 'delivered' WHERE topic_key = 'health:read:old'")
        .execute(&app.state.db)
        .await
        .unwrap();
    let report = run(&app.state, noon() + Duration::hours(25)).await.unwrap();
    assert_eq!(
        report,
        Report {
            told: 0,
            put_away: 1
        }
    );
    assert_eq!(health_cards(&app).await[0].3, "acted");
    // And when it breaks again more than a week later, it is told again.
    sqlx::query("UPDATE sources SET first_failed_at = ? WHERE id = 'old'")
        .bind(to_rfc3339_utc(noon() + Duration::days(9)))
        .execute(&app.state.db)
        .await
        .unwrap();
    let later = noon() + Duration::days(9) + Duration::hours(7);
    assert_eq!(run(&app.state, later).await.unwrap().told, 1);
}

#[tokio::test]
async fn a_watch_nobody_looks_at_any_more_and_things_nobody_judges_are_told() {
    let app = test_app().await;
    beat(&app.state.db, noon()).await;
    watch(
        &app,
        "late",
        "School letters",
        &format!("next_poll_at = '{}'", ago(4)),
    )
    .await;
    // Resting, paused and only a little late are as they should be.
    watch(
        &app,
        "rest",
        "Resting",
        &format!("next_poll_at = '{}', pace = 'rest'", ago(40)),
    )
    .await;
    watch(
        &app,
        "paused",
        "Paused",
        &format!("next_poll_at = '{}', paused_until = '{}'", ago(40), ago(-2)),
    )
    .await;
    watch(
        &app,
        "soon",
        "A little late",
        &format!("next_poll_at = '{}'", ago(1)),
    )
    .await;
    for (id, received) in [("fresh", ago(0)), ("waiting", ago(3))] {
        sqlx::query(
            "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at, received_at)
             VALUES (?, ?, 'skill:post', 'skill:post.letter', ?, 'A letter', '{}', ?, ?)",
        )
        .bind(id)
        .bind(&app.user_id)
        .bind(id)
        .bind(&received)
        .bind(&received)
        .execute(&app.state.db)
        .await
        .unwrap();
    }
    assert_eq!(
        find(&app.state.db, &app.user_id, noon()).await.unwrap(),
        [
            Trouble::NotLookedAt {
                source_id: "late".to_string(),
                name: "School letters".to_string()
            },
            Trouble::CannotJudge { waiting: 1 }
        ]
    );
    assert_eq!(run(&app.state, noon()).await.unwrap().told, 2);
    let titles: Vec<String> = health_cards(&app)
        .await
        .into_iter()
        .map(|card| card.1)
        .collect();
    assert!(titles.contains(&"I have fallen behind on “School letters”".to_string()));
    assert!(titles.contains(&"I can't go through what came in right now".to_string()));
}

#[tokio::test]
async fn an_engine_that_stopped_passing_is_one_sentence_and_waits_for_the_morning() {
    let app = test_app().await;
    watch(
        &app,
        "late",
        "School letters",
        &format!("next_poll_at = '{}'", ago(4)),
    )
    .await;
    // A server that has only just started has no beat yet: not a stop.
    assert!(
        !find(&app.state.db, &app.user_id, noon())
            .await
            .unwrap()
            .contains(&Trouble::Stopped)
    );
    beat(&app.state.db, noon() - Duration::minutes(40)).await;
    assert_eq!(
        find(&app.state.db, &app.user_id, noon()).await.unwrap(),
        [Trouble::Stopped]
    );

    // In the night nothing is told; the next day it is, in German to
    // someone who reads German.
    sqlx::query("UPDATE users SET language = 'de', timezone = 'UTC' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    let night = Utc.with_ymd_and_hms(2030, 3, 5, 3, 0, 0).unwrap();
    beat(&app.state.db, night - Duration::minutes(40)).await;
    assert_eq!(run(&app.state, night).await.unwrap().told, 0);
    assert_eq!(run(&app.state, noon()).await.unwrap().told, 1);
    let cards = health_cards(&app).await;
    assert_eq!(cards[0].0, "health:stopped");
    assert_eq!(cards[0].1, "Ich schaue gerade nicht mehr nach Neuem");
}

#[test]
fn every_trouble_is_said_in_both_languages_without_a_word_people_never_see() {
    let troubles = [
        Trouble::CannotRead {
            source_id: "s".into(),
            name: "Your inbox".into(),
        },
        Trouble::NotLookedAt {
            source_id: "s".into(),
            name: "Your inbox".into(),
        },
        Trouble::CannotJudge { waiting: 4 },
        Trouble::Stopped,
    ];
    for trouble in &troubles {
        for language in ["en", "de"] {
            let (title, body, why) = trouble.words(language);
            for text in [&title, &body, &why] {
                assert!(!text.is_empty() && !text.contains("health."), "{text}");
                assert!(!text.contains('{'), "{text}");
                let lower = text.to_lowercase();
                for word in [
                    "agent",
                    "trigger",
                    "schedule",
                    "source",
                    "connector",
                    "plugin",
                    "signal",
                    "quelle",
                    "auslöser",
                    "zeitplan",
                    "konnektor",
                ] {
                    assert!(!lower.contains(word), "{word} in {text}");
                }
            }
        }
    }
    assert!(
        Trouble::CannotJudge { waiting: 4 }
            .words("en")
            .1
            .starts_with("4 new things")
    );
}
