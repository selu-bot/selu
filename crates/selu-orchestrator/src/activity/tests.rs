use super::*;
use crate::proactive::deliberate::run_for_user;
use crate::proactive::loop_tools::{self, SCHEDULE_WAKEUP};
use crate::proactive::test_support::{TestApp, set_local_hour, test_app};
use crate::proactive::tools::{PROPOSE_CARD, STAY_QUIET};
use serde_json::json;

async fn entries(app: &TestApp) -> Vec<Entry> {
    let mut entries = list(&app.state.db, &app.user_id, None, MAX_PAGE)
        .await
        .unwrap();
    entries.reverse();
    entries
}

/// A signal that waits for a closer look, old enough to be picked up.
async fn waiting_signal(app: &TestApp, id: &str, title: &str) {
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, received_at, status, tier)
         VALUES (?, ?, 'skill:ledger', 'skill:ledger.entry', ?, ?, '{}',
                 '2026-01-01T00:00:00.000Z', '2026-01-01T00:00:00.000Z', 'escalated', 1)",
    )
    .bind(id)
    .bind(&app.user_id)
    .bind(id)
    .bind(title)
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn propose(app: &TestApp, title: &str, importance: i64, urgency: &str) {
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": title, "body_md": "Details.", "why": "It is due this week.",
                    "importance": importance, "urgency": urgency }),
        )
        .await;
}

#[tokio::test]
async fn every_look_leaves_one_entry_that_says_what_happened_and_why() {
    let app = test_app().await;
    set_local_hour(&app, 12).await;

    // A look that ends in silence.
    waiting_signal(&app, "s1", "Standing order paid").await;
    waiting_signal(&app, "s2", "Card payment").await;
    app.model
        .push_tool_call(STAY_QUIET, json!({ "reason": "Both are routine." }))
        .await;
    let quiet_run = run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();

    // A look that tells the user.
    waiting_signal(&app, "s3", "Invoice due").await;
    propose(&app, "Invoice due on Friday", 85, "now").await;
    let told_run = run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();

    // Something that can wait is kept for the briefing.
    waiting_signal(&app, "s4", "Newsletter").await;
    propose(&app, "A sale at the garden centre", 50, "whenever").await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();

    // Something not worth a card at all.
    waiting_signal(&app, "s5", "Noise").await;
    propose(&app, "A receipt arrived", 5, "whenever").await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();

    let log = entries(&app).await;
    let told: Vec<(&str, &str, Option<&str>)> = log
        .iter()
        .map(|entry| {
            (
                entry.kind.as_str(),
                entry.summary.as_str(),
                entry.why.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        told,
        vec![
            (
                "stayed_quiet",
                "Looked at “Standing order paid” and 1 more — nothing you need to hear about.",
                Some("Both are routine.")
            ),
            (
                "told",
                "Told you: Invoice due on Friday",
                Some("It is due this week.")
            ),
            (
                "held",
                "Kept for your next briefing: A sale at the garden centre",
                Some("It is due this week. It can wait until your next briefing.")
            ),
            (
                "stayed_quiet",
                "Not passed on: A receipt arrived",
                Some("It was not important enough to bother you with.")
            ),
        ]
    );
    // Each entry leads back to its look, and to its card when there is one.
    assert_eq!(log[0].run_id.as_deref(), Some(quiet_run.as_str()));
    assert_eq!(log[0].card_id, None);
    assert_eq!(log[1].run_id.as_deref(), Some(told_run.as_str()));
    let card_id: String =
        sqlx::query_scalar("SELECT id FROM cards WHERE title = 'Invoice due on Friday'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(log[1].card_id.as_deref(), Some(card_id.as_str()));
}

#[tokio::test]
async fn at_night_the_entry_says_it_was_held_for_quiet_time_and_a_reminder_is_still_told() {
    let app = test_app().await;
    set_local_hour(&app, 3).await;
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    waiting_signal(&app, "s1", "Rechnung").await;
    propose(&app, "Rechnung fällig", 80, "now").await;
    run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();

    loop_tools::dispatch(
        &app.state,
        &app.user_id,
        "thread",
        false,
        SCHEDULE_WAKEUP,
        &json!({ "in_minutes": 1, "reason": "Dehnen", "remind_user": true }),
    )
    .await
    .unwrap()
    .unwrap();
    crate::proactive::wakeups::deliver_due_reminders(&app.state, Utc::now() + Duration::minutes(2))
        .await
        .unwrap();

    let log = entries(&app).await;
    assert_eq!(log.len(), 2);
    assert_eq!(
        (
            log[0].kind.as_str(),
            log[0].summary.as_str(),
            log[0].why.as_deref()
        ),
        (
            "held",
            "Für deinen nächsten Überblick aufgehoben: Rechnung fällig",
            Some("It is due this week. Es ist gerade Ruhezeit.")
        )
    );
    assert_eq!(
        (
            log[1].kind.as_str(),
            log[1].summary.as_str(),
            log[1].why.as_deref()
        ),
        (
            "told",
            "Dir Bescheid gegeben: Dehnen",
            Some("Du hast mich gebeten, dich daran zu erinnern.")
        )
    );
    assert_eq!(log[1].run_id, None);
}

async fn judged_signal(
    app: &TestApp,
    id: &str,
    status: &str,
    tier: i64,
    received_at: &str,
    provider: &str,
) {
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json,
                              occurred_at, received_at, status, tier)
         VALUES (?, ?, ?, 'thing.changed', ?, 'Something', '{}', ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(&app.user_id)
    .bind(provider)
    .bind(id)
    .bind(received_at)
    .bind(received_at)
    .bind(status)
    .bind(tier)
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn what_came_in_today_is_one_entry_that_is_kept_up_to_date() {
    let app = test_app().await;
    let tz = chrono_tz::UTC;
    let now = Utc.with_ymd_and_hms(2030, 5, 6, 15, 0, 0).unwrap();
    // Nothing came in: nothing to say.
    assert!(
        !note_looked(&app.state, &app.user_id, tz, now)
            .await
            .unwrap()
    );

    let today = "2030-05-06T09:00:00.000Z";
    judged_signal(&app, "a", "dropped", 0, today, "skill:ledger").await;
    judged_signal(&app, "b", "dropped", 1, today, "skill:ledger").await;
    judged_signal(&app, "c", "held", 1, today, "skill:ledger").await;
    judged_signal(&app, "d", "handled", 2, today, "skill:ledger").await;
    // Not counted: yesterday's, what core raised itself, what still waits.
    judged_signal(
        &app,
        "e",
        "dropped",
        0,
        "2030-05-05T23:00:00.000Z",
        "skill:ledger",
    )
    .await;
    judged_signal(&app, "f", "handled", 2, today, "core:time").await;
    judged_signal(&app, "g", "new", 0, today, "skill:ledger").await;

    assert!(
        note_looked(&app.state, &app.user_id, tz, now)
            .await
            .unwrap()
    );
    let log = entries(&app).await;
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].kind, "looked");
    assert_eq!(
        log[0].summary,
        "Looked through 4 new things today: 1 looked at more closely, 1 kept for later, 2 not for you."
    );
    let first_at = log[0].created_at.clone();

    // Nothing changed: the entry is left alone.
    note_looked(&app.state, &app.user_id, tz, now + Duration::minutes(5))
        .await
        .unwrap();
    assert_eq!(entries(&app).await[0].created_at, first_at);
    // More came in: the same entry says so, and moves up.
    judged_signal(
        &app,
        "h",
        "held",
        1,
        "2030-05-06T15:10:00.000Z",
        "skill:ledger",
    )
    .await;
    note_looked_for_all(&app.state, now + Duration::minutes(20))
        .await
        .unwrap();
    let log = entries(&app).await;
    assert_eq!(log.len(), 1);
    assert_eq!(
        log[0].summary,
        "Looked through 5 new things today: 1 looked at more closely, 2 kept for later, 2 not for you."
    );
    assert_eq!(log[0].created_at, "2030-05-06T15:20:00.000Z");

    assert_eq!(
        looked_summary(true, 1, 0, 1, 0),
        "Heute 1 neue Sache durchgesehen: 1 für später aufgehoben."
    );
}

#[tokio::test]
async fn the_log_is_read_in_pages_newest_first_and_only_by_its_owner() {
    use crate::api::auth::ApiPrincipal;
    use crate::services::auth::SessionUser;
    use axum::extract::{Query, State};
    use http_body_util::BodyExt;

    let app = test_app().await;
    let db = &app.state.db;
    for n in 1..=5 {
        let id = write(
            db,
            &app.user_id,
            &NewEntry {
                kind: TOLD,
                summary: &format!("Entry   {n}\nwith a break"),
                why: Some("  "),
                ..NewEntry::default()
            },
        )
        .await
        .unwrap();
        sqlx::query("UPDATE activity_log SET created_at = ? WHERE id = ?")
            .bind(format!("2030-05-06T10:0{n}:00.000Z"))
            .bind(id)
            .execute(db)
            .await
            .unwrap();
    }
    let principal = |user_id: &str| {
        ApiPrincipal(SessionUser {
            user_id: user_id.to_string(),
            username: "u".into(),
            display_name: "U".into(),
            is_admin: false,
            language: "en".into(),
            timezone: "UTC".into(),
        })
    };
    let get = |user_id: String, query: &str| {
        let state = app.state.clone();
        let uri: axum::http::Uri = format!("/api/v1/activity?{query}").parse().unwrap();
        async move {
            let query = Query::try_from_uri(&uri).unwrap();
            let response =
                crate::api::activity::list(principal(&user_id), State(state), query).await;
            let status = response.status();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            (
                status,
                serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
            )
        }
    };

    let (status, first) = get(app.user_id.clone(), "limit=2").await;
    assert_eq!(status, 200);
    let summaries = |page: &serde_json::Value| -> Vec<String> {
        page["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry["summary"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(
        summaries(&first),
        vec!["Entry 5 with a break", "Entry 4 with a break"]
    );
    // An empty reason is no reason.
    assert!(first["entries"][0]["why"].is_null());
    assert_eq!(first["next_before"], "2030-05-06T10:04:00.000Z");
    let keys: Vec<&String> = first["entries"][0].as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "approval_id",
            "can_undo",
            "card_id",
            "command_id",
            "created_at",
            "id",
            "kind",
            "run_id",
            "summary",
            "text_removed",
            "undo",
            "undone_at",
            "why"
        ]
    );
    assert_eq!(first["entries"][0]["can_undo"], false);
    assert!(first["entries"][0]["undo"].is_null());
    // Where the stream goes on after this list.
    assert!(first["event_cursor"].is_i64());

    let (_, second) = get(
        app.user_id.clone(),
        "limit=3&before=2030-05-06T10:04:00.000Z",
    )
    .await;
    assert_eq!(summaries(&second).len(), 3);
    assert_eq!(summaries(&second)[2], "Entry 1 with a break");
    assert!(second["next_before"].is_null(), "that was the last page");

    let (_, other) = get("someone-else".into(), "").await;
    assert!(summaries(&other).is_empty());
    let (status, refused) = get(app.user_id.clone(), "before=yesterday").await;
    assert_eq!(status, 422);
    assert_eq!(refused["error"]["code"], "activity.before_invalid");
}

#[tokio::test]
async fn old_signals_and_removed_items_go_but_nothing_unjudged_does() {
    use crate::activity::retention::{Purged, purge};
    let app = test_app().await;
    let db = &app.state.db;
    let now = Utc.with_ymd_and_hms(2030, 5, 6, 12, 0, 0).unwrap();
    let old = "2030-04-01T00:00:00.000Z";
    let recent = "2030-04-20T00:00:00.000Z";
    judged_signal(&app, "old-dropped", "dropped", 0, old, "skill:ledger").await;
    judged_signal(&app, "old-held", "held", 1, old, "skill:ledger").await;
    judged_signal(&app, "old-handled", "handled", 2, old, "skill:ledger").await;
    judged_signal(&app, "old-new", "new", 0, old, "skill:ledger").await;
    judged_signal(&app, "old-escalated", "escalated", 1, old, "skill:ledger").await;
    judged_signal(&app, "recent", "dropped", 0, recent, "skill:ledger").await;

    sqlx::query("INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash) VALUES ('skill:ledger', 'skill', 1, '{}', 'h')")
        .execute(db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sources (id, user_id, provider_id, decl_id, mode, name) VALUES ('src', ?, 'skill:ledger', 'entries', 'watch', 'Ledger')")
        .bind(&app.user_id)
        .execute(db)
        .await
        .unwrap();
    for (external, deleted, observed) in [
        ("gone-long-ago", 1, "2030-05-01T00:00:00.000Z"),
        ("gone-just-now", 1, "2030-05-06T11:00:00.000Z"),
        ("still-there", 0, "2030-01-01T00:00:00.000Z"),
    ] {
        sqlx::query(
            "INSERT INTO context_items (user_id, source_id, concept, external_id, title, data_json,
                                        content_hash, observed_at, deleted)
             VALUES (?, 'src', 'thing', ?, 'A thing', '{}', 'h', ?, ?)",
        )
        .bind(&app.user_id)
        .bind(external)
        .bind(observed)
        .bind(deleted)
        .execute(db)
        .await
        .unwrap();
    }

    assert_eq!(
        purge(db, now, crate::activity::retention::DEFAULT_DAYS)
            .await
            .unwrap(),
        Purged {
            signals: 3,
            context_items: 1
        }
    );
    let left: Vec<String> = sqlx::query_scalar("SELECT id FROM signals ORDER BY id")
        .fetch_all(db)
        .await
        .unwrap();
    assert_eq!(left, vec!["old-escalated", "old-new", "recent"]);
    let items: Vec<String> =
        sqlx::query_scalar("SELECT external_id FROM context_items ORDER BY external_id")
            .fetch_all(db)
            .await
            .unwrap();
    assert_eq!(items, vec!["gone-just-now", "still-there"]);
    // A second pass finds nothing.
    assert_eq!(
        purge(db, now, crate::activity::retention::DEFAULT_DAYS)
            .await
            .unwrap(),
        Purged::default()
    );
}

#[test]
fn an_entry_about_an_action_is_a_sentence_in_both_languages() {
    // Done is said by the sentence itself; nothing is put in front of it.
    assert_eq!(
        entry_line(DID, true, "Nanoleaf eingeschaltet"),
        "Nanoleaf eingeschaltet"
    );
    assert_eq!(
        entry_line(DID, false, "Switched on Nanoleaf"),
        "Switched on Nanoleaf"
    );
    // The other kinds say what became of what was to be done.
    assert_eq!(
        entry_line(FAILED, true, "Nanoleaf einschalten"),
        "Hat nicht geklappt: Nanoleaf einschalten"
    );
    assert_eq!(
        entry_line(ASKED, false, "Add the reminder “Gift for Sarah”"),
        "Asked you: Add the reminder “Gift for Sarah”"
    );
    // Taken back: the entry that said it was done, as it reads.
    assert_eq!(
        entry_line(UNDONE, true, "Erinnerung „Geschenk Sarah“ angelegt"),
        "Rückgängig gemacht: Erinnerung „Geschenk Sarah“ angelegt"
    );
    assert_eq!(
        entry_line(UNDONE, false, "Started the scene “Evening”"),
        "Taken back: Started the scene “Evening”"
    );
    // An entry written when "Done:" still stood in front loses that, not
    // more, when it is taken back.
    assert_eq!(
        entry_line(UNDONE, true, "Erledigt: Schalten: Nanoleaf"),
        "Rückgängig gemacht: Schalten: Nanoleaf"
    );
}

#[tokio::test]
async fn what_could_not_be_taken_back_says_so_in_one_piece() {
    let app = test_app().await;
    take_back_failed(
        &app.state,
        &app.user_id,
        "Switched on Nanoleaf",
        About::default(),
    )
    .await
    .unwrap();
    sqlx::query("UPDATE users SET language = 'de' WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    take_back_failed(
        &app.state,
        &app.user_id,
        "Nanoleaf eingeschaltet",
        About::default(),
    )
    .await
    .unwrap();
    let log = entries(&app).await;
    assert_eq!(
        log.iter()
            .map(|entry| (entry.kind.as_str(), entry.summary.as_str()))
            .collect::<Vec<_>>(),
        [
            ("failed", "Couldn't take back: Switched on Nanoleaf"),
            (
                "failed",
                "Ließ sich nicht rückgängig machen: Nanoleaf eingeschaltet"
            ),
        ]
    );
}
