use super::*;
use crate::proactive::test_support::{ScriptedModel, test_app};

fn new_loop(kind: &str, title: &str) -> NewLoop {
    NewLoop {
        kind: kind.to_string(),
        title: title.to_string(),
        created_by: "user".to_string(),
        ..NewLoop::default()
    }
}

#[tokio::test]
async fn a_loop_is_opened_once_names_who_it_is_about_and_closes_with_what_was_planned() {
    let app = test_app().await;
    let db = &app.state.db;
    sqlx::query(
        "INSERT INTO people (id, user_id, name, importance) VALUES ('p-dave', ?, 'Dave Hollis', 2)",
    )
    .bind(&app.user_id)
    .execute(db)
    .await
    .unwrap();

    let (id, opened) = add(
        db,
        &app.user_id,
        &NewLoop {
            people: vec!["dave hollis".into(), "A Stranger".into(), "  ".into()],
            keywords: Some("roof  quote flat roof".into()),
            refs: vec!["thread:42".into()],
            ..new_loop("waiting_on", "  Quote from   the roofer ")
        },
    )
    .await
    .unwrap();
    assert!(opened);
    let (title, people, refs, keywords): (String, String, String, Option<String>) = sqlx::query_as(
        "SELECT title, people_json, refs_json, keywords FROM open_loops WHERE id = ?",
    )
    .bind(&id)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(title, "Quote from the roofer");
    assert_eq!(
        serde_json::from_str::<Value>(&people).unwrap(),
        json!([{ "person_id": "p-dave", "name": "dave hollis" }, { "name": "A Stranger" }])
    );
    assert_eq!(refs, r#"["thread:42"]"#);
    assert_eq!(keywords.as_deref(), Some("roof quote flat roof"));

    // The same thing again is the same loop.
    let (again, opened) = add(
        db,
        &app.user_id,
        &new_loop("watch", "quote FROM the roofer"),
    )
    .await
    .unwrap();
    assert_eq!((again.as_str(), opened), (id.as_str(), false));
    // A kind nobody knows is a follow-up; no title is no loop.
    let (odd, _) = add(db, &app.user_id, &new_loop("mystery", "Something"))
        .await
        .unwrap();
    let kind: String = sqlx::query_scalar("SELECT kind FROM open_loops WHERE id = ?")
        .bind(&odd)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(kind, "follow_up");
    assert!(
        add(db, &app.user_id, &new_loop("watch", "   "))
            .await
            .is_err()
    );

    // Closing calls off the look that was planned for it.
    crate::proactive::wakeups::schedule(
        db,
        &app.user_id,
        &crate::proactive::wakeups::NewWakeup {
            due: Utc::now() + chrono::Duration::hours(1),
            reason: "Check on the quote",
            kind: crate::proactive::wakeups::KIND_RECHECK,
            recurrence: None,
            created_by: "selu",
            loop_id: Some(&id),
            detail: None,
        },
    )
    .await
    .unwrap();
    assert!(close(db, &app.user_id, &id, "done").await.unwrap());
    assert!(
        !close(db, &app.user_id, &id, "done").await.unwrap(),
        "only once"
    );
    let status: String = sqlx::query_scalar("SELECT status FROM wakeups")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(status, "cancelled");
    let open: Vec<String> = list(db, &app.user_id, 30)
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.title)
        .collect();
    assert_eq!(open, vec!["Something"]);
    // Nobody closes somebody else's loop.
    assert!(!close(db, "someone-else", &odd, "done").await.unwrap());
}

#[tokio::test]
async fn an_exchange_is_read_for_what_stays_pending() {
    let app = test_app().await;
    let db = &app.state.db;
    let (old, _) = add(db, &app.user_id, &new_loop("commitment", "Book the MOT"))
        .await
        .unwrap();
    let model = ScriptedModel::default();
    model
        .push(LlmResponse::Text(format!(
            "```json\n{}\n```",
            json!({
                "open": [
                    { "kind": "waiting_on", "title": "Angebot vom Dachdecker", "detail": "Kommt per Mail.",
                      "keywords": "Dachdecker Angebot Flachdach", "people": ["Dave Hollis"], "due": "2999-03-04T17:00" },
                    { "kind": "reminder", "title": "Stretch" },
                    { "kind": "watch", "title": "" }
                ],
                "close": [ { "id": old, "outcome": "done" }, { "id": "not-on-the-list", "outcome": "done" } ]
            })
        )))
        .await;
    let noticed = notice_in_exchange(
        db,
        &model,
        &app.user_id,
        "thread-9",
        "Ich warte noch auf das Angebot vom Dachdecker. Den TÜV habe ich gebucht.",
        "Alles klar, ich behalte das Angebot im Blick.",
        Utc::now(),
    )
    .await
    .unwrap();
    assert_eq!(
        noticed,
        Noticed {
            opened: 1,
            closed: 1
        }
    );

    let (kind, keywords, origin, due, created_by): (String, Option<String>, Option<String>, Option<String>, String) =
        sqlx::query_as("SELECT kind, keywords, origin_json, due_at, created_by FROM open_loops WHERE status = 'open'")
            .fetch_one(db).await.unwrap();
    assert_eq!(kind, "waiting_on");
    assert_eq!(keywords.as_deref(), Some("Dachdecker Angebot Flachdach"));
    assert_eq!(origin.as_deref(), Some(r#"{"thread_id":"thread-9"}"#));
    assert_eq!(due.as_deref(), Some("2999-03-04T17:00:00.000Z"));
    assert_eq!(created_by, "user");
    let status: String = sqlx::query_scalar("SELECT status FROM open_loops WHERE id = ?")
        .bind(&old)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(status, "done");

    // The model was shown what is pending now and the exchange — nothing else.
    let call = &model.calls().await[0];
    assert!(
        call.text()
            .contains(&format!("- {old} · commitment · Book the MOT"))
    );
    assert!(call.text().contains("Person: Ich warte noch"));
    assert!(call.tool_names.is_empty());
}

#[tokio::test]
async fn an_answer_that_cannot_be_read_or_a_short_message_changes_nothing() {
    let app = test_app().await;
    let db = &app.state.db;
    let model = ScriptedModel::default();
    for garbage in ["Sure! Nothing to add.", "{\"open\": \"yes\"}", "} {"] {
        model.push(LlmResponse::Text(garbage.into())).await;
        let noticed = notice_in_exchange(
            db,
            &model,
            &app.user_id,
            "t",
            "A long enough message here.",
            "Fine.",
            Utc::now(),
        )
        .await
        .unwrap();
        assert_eq!(noticed, Noticed::default(), "{garbage}");
    }
    let calls_before = model.calls().await.len();
    notice_in_exchange(db, &model, &app.user_id, "t", "ok", "Fine.", Utc::now())
        .await
        .unwrap();
    assert_eq!(
        model.calls().await.len(),
        calls_before,
        "a short message asks no model"
    );
    assert!(list(db, &app.user_id, 30).await.unwrap().is_empty());
}

#[tokio::test]
async fn a_look_of_the_selus_own_is_shown_what_has_been_open_a_while_or_is_due_and_only_once() {
    let app = test_app().await;
    let db = &app.state.db;
    let now = Utc::now();
    let at = |hours: i64| to_rfc3339_utc(now + chrono::Duration::hours(hours));
    for (id, title, created, due) in [
        ("fresh", "Just talked about", at(-1), None),
        ("old", "Open since yesterday", at(-20), None),
        ("due", "Due tonight", at(-1), Some(at(5))),
        ("far", "Due next week", at(-1), Some(at(150))),
    ] {
        sqlx::query(
            "INSERT INTO open_loops (id, user_id, kind, title, created_by, created_at, due_at)
             VALUES (?, ?, 'follow_up', ?, 'user', ?, ?)",
        )
        .bind(id)
        .bind(&app.user_id)
        .bind(title)
        .bind(created)
        .bind(due)
        .execute(db)
        .await
        .unwrap();
    }
    let user_id = app.user_id.as_str();
    let shown = |now: DateTime<Utc>| async move {
        for_unprompted_look(db, user_id, now, MAX_LISTED)
            .await
            .unwrap()
            .into_iter()
            .map(|point| point.id)
            .collect::<Vec<_>>()
    };
    // What is due comes first; what was only just said is no reminder yet.
    assert_eq!(shown(now).await, ["due", "old"]);

    mark_considered(
        db,
        &app.user_id,
        &["old".to_string(), "due".to_string()],
        now,
    )
    .await
    .unwrap();
    assert!(shown(now).await.is_empty());
    // Later the ones that were fresh have their turn, once; the others do
    // not come back.
    let later = now + chrono::Duration::hours(UNPROMPTED_AFTER_HOURS);
    assert_eq!(shown(later).await, ["far", "fresh"]);
    // Nothing was closed by any of it.
    assert_eq!(list(db, &app.user_id, MAX_LISTED).await.unwrap().len(), 4);
}
