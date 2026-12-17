//! Recall and who a signal names, driven through a fixture skill that core
//! has never heard of: its items arrive by a poll, exactly as in use.

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::llm::provider::LlmResponse;
use crate::proactive::cards::{self, Proposal};
use crate::proactive::open_loops::{self, NewLoop};
use crate::proactive::test_support::{Fixture, TestApp, age_signals, install_fixture, test_app};
use crate::proactive::triage::{self, KEPT_PRIVATE};
use crate::proactive::{digest, watching};
use crate::providers::watch;

struct Ledger {
    fixture: Fixture,
    source_id: String,
    tool: String,
}

async fn ledger(app: &TestApp) -> Ledger {
    let fixture = install_fixture(app, "ledger").await;
    fixture.set_up(app).await;
    fixture.looked_before(app).await;
    let source_id = fixture
        .source_id(app, &fixture.text("/watchers/0/id"))
        .await
        .unwrap();
    let tool = fixture.text("/watchers/0/tool");
    Ledger {
        fixture,
        source_id,
        tool,
    }
}

fn booking(id: &str, text: &str, name: &str, email: &str) -> Value {
    json!({
        "booking_id": id,
        "text": text,
        "category": "household",
        "booked_at": "2026-12-01T08:00:00Z",
        "invoice_no": format!("INV-{id}"),
        "counterparty": { "name": name, "email": email },
    })
}

/// Let one item arrive through a poll; returns the signal it became.
async fn arrive(app: &TestApp, ledger: &Ledger, item: Value) -> String {
    ledger
        .fixture
        .fake
        .respond_once(&ledger.tool, json!({ "bookings": [item] }))
        .await;
    let report = watch::poll(&app.state, &ledger.source_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.new, report.error), (1, None));
    sqlx::query_scalar(
        "SELECT id FROM signals WHERE source_id = ? ORDER BY received_at DESC, rowid DESC LIMIT 1",
    )
    .bind(&ledger.source_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap()
}

async fn judged(app: &TestApp, signal_id: &str) -> (String, Option<i64>, Option<String>, Value) {
    triage::run_tier0(&app.state.db, Utc::now()).await.unwrap();
    let (status, tier, reason, recall): (String, Option<i64>, Option<String>, Option<String>) =
        sqlx::query_as("SELECT status, tier, reason, recall_json FROM signals WHERE id = ?")
            .bind(signal_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    let recall = recall
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null);
    (status, tier, reason, recall)
}

async fn people_of(app: &TestApp, signal_id: &str) -> Value {
    let raw: String = sqlx::query_scalar("SELECT people_json FROM signals WHERE id = ?")
        .bind(signal_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    serde_json::from_str(&raw).unwrap()
}

async fn add_person(app: &TestApp, name: &str, importance: i64, identifiers: Value) -> String {
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO people (id, user_id, name, importance, identifiers_json, source)
         VALUES (?, ?, ?, ?, ?, 'user')",
    )
    .bind(&id)
    .bind(&app.user_id)
    .bind(name)
    .bind(importance)
    .bind(identifiers.to_string())
    .execute(&app.state.db)
    .await
    .unwrap();
    id
}

async fn open_loop(
    app: &TestApp,
    kind: &str,
    title: &str,
    people: &[&str],
    refs: &[&str],
) -> String {
    open_loops::add(
        &app.state.db,
        &app.user_id,
        &NewLoop {
            kind: kind.into(),
            title: title.into(),
            people: people.iter().map(|name| name.to_string()).collect(),
            refs: refs.iter().map(|reference| reference.to_string()).collect(),
            created_by: "user".into(),
            ..NewLoop::default()
        },
    )
    .await
    .unwrap()
    .0
}

#[test]
fn the_words_worth_looking_up_leave_out_prefixes_stop_words_and_repeats() {
    assert_eq!(
        terms("Re: AW: Das Angebot für die Dachsanierung — Angebot 4711"),
        vec!["angebot", "dachsanierung", "4711"]
    );
    assert_eq!(terms("Fwd: the offer for your roof"), vec!["offer", "roof"]);
    // Accents and case do not matter; at most twelve.
    assert_eq!(terms("Über MÜLLER"), vec!["muller"]);
    let many = (0..30)
        .map(|n| format!("word{n}"))
        .collect::<Vec<_>>()
        .join(" ");
    assert_eq!(terms(&many).len(), 12);
}

#[tokio::test]
async fn the_same_reference_ties_a_signal_to_what_is_awaited_without_a_model() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let awaited = open_loop(
        &app,
        "waiting_on",
        "the deposit coming back",
        &[],
        &["INV-b-7"],
    )
    .await;
    open_loop(
        &app,
        "waiting_on",
        "something else entirely",
        &[],
        &["INV-b-8"],
    )
    .await;

    let signal = arrive(
        &app,
        &ledger,
        booking(
            "b-7",
            "Kaution",
            "Hausverwaltung Nord",
            "office@nord.example",
        ),
    )
    .await;
    let (status, tier, reason, recall) = judged(&app, &signal).await;
    assert_eq!(recall.as_array().unwrap().len(), 1, "{recall}");
    assert_eq!(recall[0]["type"], "open_loop");
    assert_eq!(recall[0]["id"], awaited.as_str());
    assert_eq!(recall[0]["strength"], "exact");
    assert_eq!(recall[0]["loop_kind"], "waiting_on");
    assert!(
        recall[0]["line"]
            .as_str()
            .unwrap()
            .starts_with("open loop · the deposit coming back · since "),
        "{recall}"
    );
    // Escalated by rule: no model was asked.
    assert_eq!((status.as_str(), tier), ("escalated", Some(0)));
    assert_eq!(
        reason.as_deref(),
        Some("it belongs to something you are waiting for")
    );
    assert!(app.model.calls().await.is_empty());
}

#[tokio::test]
async fn a_confirmed_address_is_the_person_and_a_name_only_looks_like_them() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let mira = add_person(
        &app,
        "Mira Okafor",
        3,
        json!([{ "type": "email", "value": "mira@example.org", "provider_id": "device:x", "confirmed": true }]),
    )
    .await;
    let awaited = open_loop(
        &app,
        "waiting_on",
        "her share of the rent",
        &["Mira Okafor"],
        &[],
    )
    .await;

    // From her confirmed address: a firm match, whatever name is written.
    let real = arrive(
        &app,
        &ledger,
        booking("b-1", "Miete", "M. O.", "Mira@Example.org"),
    )
    .await;
    let people = people_of(&app, &real).await;
    assert_eq!(people[0]["person_id"], mira.as_str());
    assert_eq!(people[0]["match"], "identifier");
    assert_eq!(people[0]["name"], "Mira Okafor");
    assert_eq!(people[0]["role"], "from");
    let (status, tier, _, recall) = judged(&app, &real).await;
    assert_eq!(recall[0]["id"], awaited.as_str());
    assert_eq!(recall[0]["strength"], "person");
    assert_eq!((status.as_str(), tier), ("escalated", Some(0)));

    // Someone else writes her name into the field: it looks like her, the
    // rules do not act on it, and the address is not taken for hers.
    let borrowed = arrive(
        &app,
        &ledger,
        booking("b-2", "Miete", "Mira Okafor", "someone@elsewhere.example"),
    )
    .await;
    let people = people_of(&app, &borrowed).await;
    assert_eq!(people[0]["person_id"], mira.as_str());
    assert_eq!(people[0]["match"], "name");
    let (status, tier, reason, recall) = judged(&app, &borrowed).await;
    assert_eq!(recall[0]["id"], awaited.as_str());
    assert_eq!(recall[0]["strength"], "person_name");
    // Left to the cheap model: a name alone never skips a tier.
    assert_eq!((status.as_str(), tier, reason), ("new", Some(0), None));
    let identifiers: String =
        sqlx::query_scalar("SELECT identifiers_json FROM people WHERE id = ?")
            .bind(&mira)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert!(!identifiers.contains("elsewhere"));
    let again = arrive(
        &app,
        &ledger,
        booking("b-3", "Miete", "Mira Okafor", "someone@elsewhere.example"),
    )
    .await;
    assert_eq!(people_of(&app, &again).await[0]["match"], "name");
    let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE user_id = ?")
        .bind(&app.user_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(known, 1);
}

#[tokio::test]
async fn someone_nobody_knows_is_remembered_as_reported_and_matters_to_nobody() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let first = arrive(
        &app,
        &ledger,
        booking(
            "b-1",
            "Strom",
            "Stadtwerke Süd",
            "billing@stadtwerke.example",
        ),
    )
    .await;
    let people = people_of(&app, &first).await;
    assert_eq!(people[0]["match"], "unconfirmed");
    let person_id = people[0]["person_id"].as_str().unwrap().to_string();
    let (name, importance, identifiers, source): (String, i64, String, String) = sqlx::query_as(
        "SELECT name, importance, identifiers_json, source FROM people WHERE id = ?",
    )
    .bind(&person_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap();
    assert_eq!((name.as_str(), importance), ("Stadtwerke Süd", 0));
    assert_eq!(source, ledger.fixture.provider_id);
    let identifiers: Value = serde_json::from_str(&identifiers).unwrap();
    assert_eq!(identifiers[0]["value"], "billing@stadtwerke.example");
    assert_eq!(identifiers[0]["confirmed"], false);

    // The same address again is the same entry — and still not a firm match.
    let second = arrive(
        &app,
        &ledger,
        booking("b-2", "Strom", "SWS", "billing@stadtwerke.example"),
    )
    .await;
    let people = people_of(&app, &second).await;
    assert_eq!(people[0]["person_id"], person_id.as_str());
    assert_eq!(people[0]["match"], "unconfirmed");
    assert_eq!(people[0]["stated_name"], "SWS");
    // Importance 0 speaks for nothing: the rules leave it to the cheap model.
    let (status, tier, _, _) = judged(&app, &second).await;
    assert_eq!((status.as_str(), tier), ("new", Some(0)));

    // A field declared to name an organisation creates one.
    let named = crate::providers::people::named::resolve(
        &app.state.db,
        &app.user_id,
        &ledger.fixture.provider_id,
        &json!([{ "type": "org", "value": "Dachdeckerei Brandt" }, { "type": "phone", "value": "" }]),
    )
    .await
    .unwrap();
    assert_eq!(named.as_array().unwrap().len(), 1);
    let kind: String = sqlx::query_scalar("SELECT kind FROM people WHERE id = ?")
        .bind(named[0]["person_id"].as_str().unwrap())
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(kind, "org");
}

#[tokio::test]
async fn words_in_common_need_two_and_the_index_follows_what_exists() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let db = &app.state.db;
    let roof = open_loop(
        &app,
        "follow_up",
        "Compare the offers for the roof repair",
        &[],
        &[],
    )
    .await;
    open_loop(&app, "follow_up", "Book the repair of the bike", &[], &[]).await;
    sqlx::query(
        "INSERT INTO agent_memories (id, agent_id, user_id, memory_text, tags, source, origin_json)
         VALUES ('n1', 'selu', ?, 'Brandt quoted 8,400 for the roof repair', 'roof', 'observed', ?)",
    )
    .bind(&app.user_id)
    .bind(json!({ "label_en": "your mail", "seen_at": "2026-12-09T10:00:00Z" }).to_string())
    .execute(db)
    .await
    .unwrap();

    let signal = arrive(
        &app,
        &ledger,
        booking(
            "b-1",
            "Deposit roof repair",
            "Brandt GmbH",
            "pay@brandt.example",
        ),
    )
    .await;
    let (status, _, _, recall) = judged(&app, &signal).await;
    let found: Vec<(&str, &str, &str)> = recall
        .as_array()
        .unwrap()
        .iter()
        .map(|hit| {
            (
                hit["type"].as_str().unwrap(),
                hit["id"].as_str().unwrap(),
                hit["strength"].as_str().unwrap(),
            )
        })
        .collect();
    // "repair" alone ties nothing to the bike.
    assert_eq!(found.len(), 2, "{recall}");
    assert!(found.contains(&("open_loop", roof.as_str(), "text")));
    assert!(found.contains(&("note", "n1", "text")));
    let note = recall
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["type"] == "note")
        .unwrap();
    assert_eq!(
        note["line"],
        "something you noticed · Brandt quoted 8,400 for the roof repair · seen in your mail on 9 Dec"
    );
    // Words are not a firm link: the cheap model decides.
    assert_eq!(status, "new");

    // Closed and deleted things leave the index with the next look.
    open_loops::close(db, &app.user_id, &roof, "done")
        .await
        .unwrap();
    sqlx::query("DELETE FROM agent_memories WHERE id = 'n1'")
        .execute(db)
        .await
        .unwrap();
    let later = arrive(
        &app,
        &ledger,
        booking(
            "b-2",
            "Second deposit roof repair",
            "Brandt GmbH",
            "pay@brandt.example",
        ),
    )
    .await;
    let (_, _, _, recall) = judged(&app, &later).await;
    assert_eq!(recall, json!([]));
    let indexed: Vec<String> = sqlx::query_scalar(
        "SELECT item_type FROM recall_index WHERE user_id = ? ORDER BY item_type",
    )
    .bind(&app.user_id)
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(indexed, vec!["open_loop"]);
}

#[tokio::test]
async fn a_declared_time_finds_what_takes_place_then_and_a_person_what_lies_ahead_with_them() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let db = &app.state.db;
    let start = Utc::now() + Duration::days(2);
    let stamp = to_rfc3339_utc;
    for (id, title, people, from, hours) in [
        ("e1", "Handover of the flat", "[]", start, 2),
        (
            "e2",
            "Lunch",
            r#"[{"type":"name","value":"Jonas Brandt"}]"#,
            start + Duration::days(3),
            1,
        ),
    ] {
        sqlx::query(
            "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, people_json,
                                        data_json, starts_at, ends_at, content_hash, observed_at)
             VALUES (?, ?, 'event', ?, ?, ?, ?, '{}', ?, ?, 'h', ?)",
        )
        .bind(&app.user_id)
        .bind(&ledger.source_id)
        .bind(id)
        .bind(id)
        .bind(title)
        .bind(people)
        .bind(stamp(from))
        .bind(stamp(from + Duration::hours(hours)))
        .bind(stamp(Utc::now()))
        .execute(db)
        .await
        .unwrap();
    }
    let mut item = booking("b-1", "Kaution", "Jonas Brandt", "jonas@brandt.example");
    item["value_date"] = json!(stamp(start + Duration::minutes(30)));
    let signal = arrive(&app, &ledger, item).await;
    let (_, _, _, recall) = judged(&app, &signal).await;
    let by_id = |id: &str| {
        recall
            .as_array()
            .unwrap()
            .iter()
            .find(|hit| {
                hit["id"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("|event|{id}"))
            })
            .cloned()
            .unwrap_or_else(|| panic!("no hit for {id} in {recall}"))
    };
    assert_eq!(by_id("e1")["strength"], "time");
    assert_eq!(by_id("e1")["type"], "context_item");
    assert!(
        by_id("e1")["line"]
            .as_str()
            .unwrap()
            .starts_with("event · Handover of the flat · ")
    );
    // The event names him by name: that is all it can be.
    assert_eq!(by_id("e2")["strength"], "person_name");
    assert_eq!(recall.as_array().unwrap().len(), 2);
}

/// A German offer and an English note about the same job share no person,
/// no reference and no word: only the cheap model can tie them together.
#[tokio::test]
async fn what_shares_only_meaning_is_tied_to_its_loop_by_the_cheap_model() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let awaited = open_loop(&app, "waiting_on", "the roofer's offer", &[], &[]).await;

    let signal = arrive(
        &app,
        &ledger,
        booking(
            "b-1",
            "Angebot Dachsanierung",
            "Dachdeckerei Brandt",
            "buero@brandt.example",
        ),
    )
    .await;
    let (status, tier, _, recall) = judged(&app, &signal).await;
    assert_eq!(recall, json!([]));
    assert_eq!((status.as_str(), tier), ("new", Some(0)));

    age_signals(&app).await;
    app.model
        .push(LlmResponse::Text(
            json!({ "results": [
                { "id": "s1", "score": 85, "decision": "escalate", "reason": "the offer they are waiting for", "loop": "L1" }
            ]})
            .to_string(),
        ))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!(report.escalated, 1);
    // The cheap model was shown the loop next to the signal.
    let prompt = app.model.calls().await[0].text();
    assert!(prompt.contains("the roofer's offer"), "{prompt}");
    assert!(prompt.contains("Angebot Dachsanierung"));
    let (status, tier, recall): (String, i64, String) =
        sqlx::query_as("SELECT status, tier, recall_json FROM signals WHERE id = ?")
            .bind(&signal)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), tier), ("escalated", 1));
    let recall: Value = serde_json::from_str(&recall).unwrap();
    assert_eq!(recall[0]["id"], awaited.as_str());
    assert_eq!(recall[0]["strength"], "meaning");
}

#[tokio::test]
async fn what_is_private_gets_the_rules_only_while_no_model_runs_on_the_users_machine() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let db = &app.state.db;
    watching::change_source(
        db,
        &app.user_id,
        &ledger.source_id,
        watching::SourceChange {
            stopped: None,
            only_on_my_machine: Some(true),
        },
        Utc::now(),
    )
    .await
    .unwrap();
    // Even something awaited is not read by a model elsewhere.
    open_loop(&app, "waiting_on", "the deposit", &[], &["INV-b-1"]).await;

    let awaited = arrive(
        &app,
        &ledger,
        booking("b-1", "Kaution zurück", "Hausverwaltung", "a@b.example"),
    )
    .await;
    let plain = arrive(
        &app,
        &ledger,
        booking("b-2", "Sehr geheim", "Hausverwaltung", "a@b.example"),
    )
    .await;
    for signal in [&awaited, &plain] {
        let (status, tier, reason, _) = judged(&app, signal).await;
        assert_eq!((status.as_str(), tier), ("held", Some(0)));
        assert_eq!(reason.as_deref(), Some(KEPT_PRIVATE));
    }
    age_signals(&app).await;
    assert!(
        triage::users_ready_for_tier1(db, Utc::now())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(app.model.calls().await.is_empty());

    // The briefing counts them and says where from — never what they say.
    let material = digest::material(db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap();
    assert_eq!(material.held_signals.len(), 2);
    let shown = material.render();
    assert!(shown.contains("- 2 from "), "{shown}");
    assert!(
        !shown.contains("geheim") && !shown.contains("Kaution"),
        "{shown}"
    );

    // With the models on the user's own machine, private things are read.
    sqlx::query(
        "INSERT INTO llm_providers (id, display_name, base_url) VALUES ('scripted', 'Local', 'http://localhost:8090')",
    )
    .execute(db)
    .await
    .unwrap();
    assert!(triage::private_readable(db).await);
    let readable = arrive(
        &app,
        &ledger,
        booking("b-3", "Nebenkosten", "Hausverwaltung", "a@b.example"),
    )
    .await;
    let (status, tier, _, _) = judged(&app, &readable).await;
    assert_eq!((status.as_str(), tier), ("new", Some(0)));
    let shown = digest::material(db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap()
        .render();
    assert!(shown.contains("Sehr geheim"), "{shown}");
}

/// What a skill declares private is a wish for a model on the user's own
/// machine, not a ban: with none there, the usual model reads it. Only the
/// user's own "Only on my machine" keeps it from every model elsewhere.
#[tokio::test]
async fn what_a_skill_calls_private_is_read_by_the_usual_model_while_none_is_local() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let db = &app.state.db;
    let signal = arrive(
        &app,
        &ledger,
        booking(
            "b-1",
            "Arztrechnung",
            "Praxis Lindner",
            "praxis@lindner.example",
        ),
    )
    .await;
    sqlx::query("UPDATE signals SET sensitivity = ? WHERE id = ?")
        .bind(crate::providers::ingest::PREFERS_LOCAL)
        .bind(&signal)
        .execute(db)
        .await
        .unwrap();

    // No model runs on the user's machine: it is judged like anything else.
    assert!(!triage::private_readable(db).await);
    let (status, tier, reason, _) = judged(&app, &signal).await;
    assert_eq!((status.as_str(), tier), ("new", Some(0)));
    assert_ne!(reason.as_deref(), Some(KEPT_PRIVATE));
    assert_eq!(
        triage::triage_role(db, true).await,
        crate::agents::model::ModelRole::Utility
    );

    age_signals(&app).await;
    app.model
        .push(LlmResponse::Text(
            json!({ "results": [
                { "id": "s1", "score": 20, "decision": "hold", "reason": "a bill, nothing pressing" }
            ]})
            .to_string(),
        ))
        .await;
    triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    let calls = app.model.calls().await;
    assert_eq!(calls.len(), 1);
    assert!(calls[0].text().contains("Arztrechnung"));

    // With the cheap model on the user's own machine, that one reads it.
    sqlx::query(
        "INSERT INTO llm_providers (id, display_name, base_url) VALUES ('scripted', 'Local', 'http://localhost:8090')",
    )
    .execute(db)
    .await
    .unwrap();
    assert_eq!(
        triage::triage_role(db, true).await,
        crate::agents::model::ModelRole::Utility
    );
}

#[tokio::test]
async fn a_card_keeps_what_it_is_about_so_a_later_signal_finds_it() {
    let app = test_app().await;
    let ledger = ledger(&app).await;
    let db = &app.state.db;
    let mira = add_person(
        &app,
        "Mira Okafor",
        2,
        json!([{ "type": "email", "value": "mira@example.org", "confirmed": true }]),
    )
    .await;
    let first = arrive(
        &app,
        &ledger,
        booking("b-1", "Miete", "Mira Okafor", "mira@example.org"),
    )
    .await;
    // A signal about an item of a shared concept is referenced by concept.
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, payload_json, occurred_at)
         VALUES ('ctx', ?, 'core:context', 'event.added', 'ctx', 'Viewing', ?, '2026-01-01T00:00:00.000Z')",
    )
    .bind(&app.user_id)
    .bind(json!({ "concept": "event", "match_key": "uid-77", "item": {} }).to_string())
    .execute(db)
    .await
    .unwrap();
    let card = cards::insert(
        db,
        &app.user_id,
        &Proposal {
            kind: "heads_up".into(),
            title: "Mira paid her share".into(),
            body_md: "Body".into(),
            why: "Why".into(),
            topic_key: "rent".into(),
            importance: 60,
            urgency: "today".into(),
            actions: Vec::new(),
        },
        "notify",
        None,
        None,
        &[first, "ctx".to_string()],
    )
    .await
    .unwrap();
    let (refs, people): (String, String) =
        sqlx::query_as("SELECT refs_json, people_json FROM cards WHERE id = ?")
            .bind(&card.id)
            .fetch_one(db)
            .await
            .unwrap();
    let mut refs: Vec<String> = serde_json::from_str(&refs).unwrap();
    refs.sort();
    assert_eq!(
        refs,
        vec![
            "ctx:event:uid-77".to_string(),
            format!("{}:INV-b-1", ledger.fixture.provider_id)
        ]
    );
    let people: Value = serde_json::from_str(&people).unwrap();
    assert_eq!(people[0]["person_id"], mira.as_str());

    // The same invoice shows up again under another id: it finds the card.
    let mut again = booking("b-9", "Korrektur", "Mira Okafor", "mira@example.org");
    again["invoice_no"] = json!("INV-b-1");
    let signal = arrive(&app, &ledger, again).await;
    let (_, _, _, recall) = judged(&app, &signal).await;
    assert_eq!(recall[0]["type"], "card");
    assert_eq!(recall[0]["id"], card.id.as_str());
    assert_eq!(recall[0]["strength"], "exact");
    assert!(
        recall[0]["line"]
            .as_str()
            .unwrap()
            .starts_with("card · Mira paid her share · told on ")
    );
}

#[tokio::test]
async fn the_recall_tool_is_the_same_look_up_on_demand() {
    let app = test_app().await;
    add_person(&app, "Mira Okafor", 2, json!([])).await;
    let awaited = open_loop(
        &app,
        "waiting_on",
        "her share of the rent",
        &["Mira Okafor"],
        &[],
    )
    .await;
    let roof = open_loop(
        &app,
        "follow_up",
        "Compare the offers for the roof repair",
        &[],
        &[],
    )
    .await;
    let db = &app.state.db;

    let empty = tool(db, &app.user_id, &json!({})).await.unwrap();
    assert!(empty["error"].is_string());
    let by_person = tool(db, &app.user_id, &json!({ "person": "mira okafor" }))
        .await
        .unwrap();
    assert_eq!(by_person["found"][0]["id"], awaited.as_str());
    assert_eq!(by_person["found"][0]["type"], "open_loop");
    let by_text = tool(db, &app.user_id, &json!({ "text": "roof repair offers" }))
        .await
        .unwrap();
    assert_eq!(by_text["found"][0]["id"], roof.as_str());
    assert_eq!(by_text["found"][0]["why"], "words in common");
    let nothing = tool(db, &app.user_id, &json!({ "text": "sailing holidays" }))
        .await
        .unwrap();
    assert_eq!(nothing["found"], json!([]));

    // It is offered in every run and answered through the engine's hook.
    assert!(
        crate::proactive::concept_tools::tool_specs()
            .iter()
            .any(|spec| spec.name == RECALL)
    );
    assert!(crate::proactive::concept_tools::is_concept_tool(RECALL));
}
