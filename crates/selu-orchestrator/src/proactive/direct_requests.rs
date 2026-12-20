//! A person writes to the user and asks for something: the whole way from
//! a skill's open stream to the user's phone, and what stays out.
//!
//! The skill is a fixture core has never heard of; every name of it is read
//! from its own files. Its kind for a note to the user alone says, as a real
//! messenger skill does, that the user's phone has shown it already and that
//! repeating it is not useful. Its kind for a board many read says that such
//! a note names the user; that is all core knows about where it was written.

use std::time::{Duration as StdDuration, Instant};

use chrono::Utc;
use serde_json::{Value, json};

use crate::llm::provider::LlmResponse;
use crate::notifications::outbox::tests::pair_phone;
use crate::notifications::relay::tests::RecordingRelay;
use crate::proactive::test_support::{
    Fixture, TestApp, age_signals, install_fixture, set_local_hour, test_app,
};
use crate::proactive::tools::PROPOSE_CARD;
use crate::proactive::{DEBOUNCE_SECONDS, deliberate, triage, watching};
use crate::providers::{listen, watch};

struct Notes {
    fixture: Fixture,
    /// The stream of notes to the user alone, of mentions on a board many
    /// read, and of first notes from unknown numbers.
    direct_tool: String,
    board_tool: String,
    stranger_tool: String,
}

impl Notes {
    fn direct(&self) -> String {
        self.fixture.kind(0)
    }
    fn board(&self) -> String {
        self.fixture.kind(1)
    }
    fn stranger(&self) -> String {
        self.fixture.kind(2)
    }
}

/// The skill is set up and core listens to all it reports by itself.
async fn listening(app: &TestApp) -> Notes {
    let fixture = install_fixture(app, "writes-to-you").await;
    let notes = Notes {
        direct_tool: fixture.text("/listeners/0/tool"),
        board_tool: fixture.text("/listeners/1/tool"),
        stranger_tool: fixture.text("/listeners/2/tool"),
        fixture,
    };
    notes.fixture.set_up(app).await;
    app.state.proactive.listeners.retry_quickly();
    watch::reconcile(&app.state).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap();
    listen::supervise(&app.state).await.unwrap();
    for tool in [&notes.direct_tool, &notes.board_tool, &notes.stranger_tool] {
        until("the stream is open", || async {
            notes.fixture.fake.open_streams(tool).await == 1
        })
        .await;
    }
    notes
}

async fn until<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    while !check().await {
        assert!(
            started.elapsed() < StdDuration::from_secs(5),
            "not in time: {what}"
        );
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
}

fn note(id: &str, from_name: &str, from_number: &str, excerpt: &str) -> Value {
    json!({
        "id": id, "thread": format!("thread-{from_number}"), "at": "2026-12-19T16:57:00Z",
        "from_name": from_name, "from_number": from_number, "excerpt": excerpt,
    })
}

/// Send items on one stream and wait until they are signals.
async fn arrive(app: &TestApp, notes: &Notes, tool: &str, items: Vec<Value>) {
    let before = count(app, "SELECT COUNT(*) FROM signals").await;
    let expected = before + items.len() as i64;
    assert_eq!(
        notes
            .fixture
            .fake
            .send(tool, json!({ "items": items, "cursor": "c" }))
            .await,
        1
    );
    until("what was sent is a signal", || async {
        count(app, "SELECT COUNT(*) FROM signals").await == expected
    })
    .await;
}

async fn count(app: &TestApp, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// (status, tier, reason) of the signal with this title.
async fn became(app: &TestApp, title: &str) -> (String, Option<i64>, Option<String>) {
    sqlx::query_as("SELECT status, tier, reason FROM signals WHERE title = ?")
        .bind(title)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// What the cheap model answers, one entry per signal in the order given.
fn cheap_reply(entries: &[(&str, bool, &str)]) -> LlmResponse {
    let results: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(index, (decision, asks, reason))| {
            json!({
                "id": format!("s{}", index + 1), "score": 30, "decision": decision,
                "reason": reason, "loop": null, "asks": asks,
            })
        })
        .collect();
    LlmResponse::Text(json!({ "results": results }).to_string())
}

const PICK_UP: &str = "Could you collect the bread maker on Monday at 16:00?";
const QUESTION: &str = "Do you know how I get my photos back from the cloud?";

/// The two messages of 19 December, as the database showed them, on a
/// balanced Selu in the afternoon with a phone. One person asks the user to
/// collect something two days from now; the cheap model kept it (score 55)
/// because the user's contacts know her by name only. Another asks a
/// question with no date; it had arrived hours before, while the server was
/// down, and was kept too (score 40). With the cheap model answering just
/// as it did — and saying of both that someone asks — both are passed on,
/// looked at, told on a card each and reach the phone the same day without
/// a sound, whatever importance and urgency the look puts on them.
#[tokio::test]
async fn a_named_person_who_asks_for_something_is_on_the_phone_within_minutes() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 14).await;
    assert_eq!(
        crate::persona::load_or_default(&app.state.db, &app.user_id)
            .await
            .proactivity,
        "balanced"
    );
    let notes = listening(&app).await;
    let db = &app.state.db;
    // The user's contacts know a Mira, without the number she writes from.
    sqlx::query(
        "INSERT INTO people (id, user_id, kind, name, importance, identifiers_json, source)
         VALUES ('p-mira', ?, 'person', 'Mira', 1, '[]', 'user')",
    )
    .bind(&app.user_id)
    .execute(db)
    .await
    .unwrap();

    let mut replayed = note("n-2", "Jorun", "+4915550002", QUESTION);
    replayed["at"] = json!((Utc::now() - chrono::Duration::hours(5)).to_rfc3339());
    arrive(
        &app,
        &notes,
        &notes.direct_tool,
        vec![note("n-1", "Mira", "+4915550001", PICK_UP), replayed],
    )
    .await;
    let pick_up = format!("Mira: {PICK_UP}");
    let question = format!("Jorun: {QUESTION}");
    let matched: String = sqlx::query_scalar(
        "SELECT json_extract(people_json, '$[0].match') FROM signals WHERE title = ?",
    )
    .bind(&pick_up)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(matched, "name");

    // No rule of core's decides about a note: the cheap tier is asked.
    triage::run_tier0(db, Utc::now()).await.unwrap();
    assert_eq!(became(&app, &pick_up).await, ("new".into(), Some(0), None));
    assert_eq!(became(&app, &question).await, ("new".into(), Some(0), None));

    age_signals(&app).await;
    app.model
        .push(LlmResponse::Text(
            json!({ "results": [
                { "id": "s1", "score": 55, "decision": "hold", "loop": null, "asks": true,
                  "reason": "Request to collect something Monday; name match unconfirmed." },
                { "id": "s2", "score": 40, "decision": "hold", "loop": null, "asks": true,
                  "reason": "asks for help, no date; name-only match, unanswered" }
            ]})
            .to_string(),
        ))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.escalated, report.held, report.dropped), (2, 0, 0));
    for title in [&pick_up, &question] {
        assert_eq!(
            became(&app, title).await,
            (
                "escalated".into(),
                Some(1),
                Some(triage::ASKED_DIRECTLY.to_string())
            )
        );
    }
    // The cheap model was shown the skill's own sentence and core's rule
    // about it, and neither writer as a doubtful name.
    let calls = app.model.calls().await;
    let asked = calls[0].text();
    assert!(asked.contains("repeating that is not useful"));
    assert!(asked.contains("people: Mira (known, 1)\n"), "{asked}");
    assert!(asked.contains("Jorun (known to its source, not in the person's contacts)"));
    assert!(!asked.contains("— looks like"));
    assert!(
        calls[0].messages[0]
            .content
            .as_text()
            .contains("also when the kind's description says the person was already notified")
    );

    // Something else waits for a look as well; it is not part of this one.
    sqlx::query(
        "INSERT INTO signals (id, user_id, provider_id, kind, dedup_key, title, status, tier, reason,
                              payload_json, occurred_at, received_at)
         VALUES ('other', ?, ?, ?, 'other', 'Something else', 'escalated', 1, 'tied to tomorrow', '{}',
                 '2000-01-01T00:00:00.000Z', '2000-01-01T00:00:00.000Z')",
    )
    .bind(&app.user_id)
    .bind(&notes.fixture.provider_id)
    .bind(notes.board())
    .execute(db)
    .await
    .unwrap();

    // The look: it is told what a request is worth and how to read the
    // note in full, and proposes a card for each. It rates them no higher
    // than the cheap model did, and the one without a date as "whenever".
    age_signals(&app).await;
    for (title, body, topic, importance, urgency) in [
        (
            "Mira asks you to collect the bread maker on Monday",
            "Mira asks whether you could collect the bread maker on Monday at 16:00.",
            "note:n-1",
            55,
            "today",
        ),
        (
            "Jorun has a question about her photos",
            "Jorun asks how she gets her photos back from the cloud.",
            "note:n-2",
            40,
            "whenever",
        ),
    ] {
        app.model
            .push_tool_call(
                PROPOSE_CARD,
                json!({
                    "title": title, "body_md": body, "why": "They ask you for something.",
                    "topic_key": topic, "importance": importance, "urgency": urgency
                }),
            )
            .await;
    }
    deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;

    let calls = app.model.calls().await;
    let look = calls[1].text();
    for part in [
        "the user in particular has to do, decide or answer something concrete",
        "what does the writer want, from whom, and does anything depend on it",
        "Judge the sense of the message yourself, whatever a first check made of it",
        "A message whose sense is only contact or politeness wants nothing",
        "who asks, what they ask for, and by when if they said",
        "whether what is asked is due today, on a later day or has no date",
        "That the user's phone showed them the message already is no reason to stay quiet",
        &format!(
            "to read the whole item: call {}__{} with {{\"note\":\"n-1\"}}",
            notes.fixture.capability_id,
            notes.fixture.text("/signals/0/detail/tool")
        ),
        &format!("passed on because: {}", triage::ASKED_DIRECTLY),
    ] {
        assert!(look.contains(part), "the look is shown: {part}");
    }
    assert!(!look.contains("Something else"));
    assert_eq!(became(&app, "Something else").await.0, "escalated");

    // Two cards, both told now and without a sound, both on the phone.
    let cards: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT title, decision, decision_note FROM cards ORDER BY title")
            .fetch_all(db)
            .await
            .unwrap();
    let quietly = Some("delivered without a sound: someone asks you for something".into());
    assert_eq!(
        cards,
        [
            (
                "Jorun has a question about her photos".to_string(),
                "notify".to_string(),
                quietly.clone()
            ),
            (
                "Mira asks you to collect the bread maker on Monday".to_string(),
                "notify".to_string(),
                quietly
            ),
        ]
    );
    let pushes: Vec<String> = sqlx::query_scalar(
        "SELECT interruption FROM notification_outbox WHERE card_id IS NOT NULL",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(pushes, ["passive", "passive"]);
    assert_eq!(relay.all.lock().await.len(), 2);

    // Within minutes: a note waits at most the two debounces and a tick
    // or two of 30 seconds, never for a briefing.
    assert!(triage::TIER1_DEBOUNCE_SECONDS + DEBOUNCE_SECONDS + 2 * 30 <= 180);
}

/// What does not make it to the phone: a first note from an unknown number
/// without its text, a mention on a board that only tells the user
/// something, a request from a bare number, a note
/// that only tells something — and any note once the user said they want
/// those in briefings only.
#[tokio::test]
async fn board_talk_strangers_and_what_only_tells_something_stay_out() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 14).await;
    let notes = listening(&app).await;
    let db = &app.state.db;

    arrive(
        &app,
        &notes,
        &notes.stranger_tool,
        vec![json!({ "id": "new-1", "who": "+4915559999", "number": "+4915559999", "at": "2026-12-19T16:00:00Z" })],
    )
    .await;
    let mut on_board = note(
        "b-1",
        "Bertil",
        "+4915550003",
        "@you the hall is booked for Friday",
    );
    on_board["board"] = json!("Choir");
    arrive(&app, &notes, &notes.board_tool, vec![on_board]).await;
    arrive(
        &app,
        &notes,
        &notes.direct_tool,
        vec![
            note(
                "n-3",
                "+4915550004",
                "+4915550004",
                "Can you call me back today?",
            ),
            note("n-4", "Mira", "+4915550001", "Thanks, got home fine!"),
        ],
    )
    .await;
    triage::run_tier0(db, Utc::now()).await.unwrap();

    // The stranger is let go by rule: its source marked it unimportant,
    // and no model is asked about it.
    assert_eq!(
        became(&app, "+4915559999").await,
        (
            "dropped".into(),
            Some(0),
            Some("its source marked it as unimportant".into())
        )
    );
    assert!(app.model.calls().await.is_empty());

    age_signals(&app).await;
    // In the order they arrived: the board, the bare number, the thanks.
    // Even a model that calls all three a request cannot push the bare
    // number through; the other two it judges as what they are.
    app.model
        .push(cheap_reply(&[
            ("hold", false, "a mention that only tells something"),
            ("hold", true, "asks for a call"),
            ("drop", false, "only says thanks"),
        ]))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.escalated, report.held, report.dropped), (0, 2, 1));
    let shown = app.model.calls().await[0].text();
    assert!(shown.contains("+4915550004 (a number or address without a name)"));
    assert_eq!(
        became(&app, "Bertil (Choir): @you the hall is booked for Friday")
            .await
            .0,
        "held"
    );
    assert_eq!(
        became(&app, "+4915550004: Can you call me back today?")
            .await
            .0,
        "held"
    );
    assert_eq!(
        became(&app, "Mira: Thanks, got home fine!").await.0,
        "dropped"
    );

    // How the user turns it down: "only in briefings" for this kind is a
    // rule, and from then on a request is kept without any model.
    sqlx::query(
        "INSERT INTO attention_rules (id, user_id, effect, rule_text, topic_key, origin)
         VALUES ('r-1', ?, 'digest_only', 'Notes only in my briefings.', ?, 'stated')",
    )
    .bind(&app.user_id)
    .bind(notes.direct())
    .execute(db)
    .await
    .unwrap();
    arrive(
        &app,
        &notes,
        &notes.direct_tool,
        vec![note("n-5", "Mira", "+4915550001", PICK_UP)],
    )
    .await;
    triage::run_tier0(db, Utc::now()).await.unwrap();
    assert_eq!(
        became(&app, &format!("Mira: {PICK_UP}")).await,
        (
            "held".into(),
            Some(0),
            Some("you asked to hear about this only in briefings".into())
        )
    );
    assert_eq!(app.model.calls().await.len(), 1);

    // Nothing was looked at, nothing became a card, nothing was pushed.
    age_signals(&app).await;
    assert!(
        deliberate::run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_none()
    );
    crate::notifications::outbox::drain(&app.state).await;
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cards").await, 0);
    assert!(relay.all.lock().await.is_empty());
    assert_eq!(
        (notes.board().is_empty(), notes.stranger().is_empty()),
        (false, false)
    );
}

/// A message that only keeps in touch wants nothing, whoever wrote it. A
/// named person says hello and asks how the user is; the first check reads
/// both as wanting nothing and keeps them at a low score. They stay kept:
/// no look, no card, nothing on the phone. The same person then writes a
/// message that greets and asks for something, and a plain small request;
/// the first check keeps those at the same low score but says of both that
/// she asks, and they are passed on and told as before.
#[tokio::test]
async fn a_message_that_only_keeps_in_touch_stays_kept_and_one_that_wants_something_is_told() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 14).await;
    let notes = listening(&app).await;
    let db = &app.state.db;

    const HELLO: &str = "Hallo!";
    const HOW_ARE_YOU: &str = "Na, wie geht's dir?";
    const BOTH: &str = "Hi, wie geht's? Kannst du Montag die Fritteuse abholen?";
    const MILK: &str = "Bringst du Milch mit?";
    let title = |text: &str| format!("Mira: {text}");

    arrive(
        &app,
        &notes,
        &notes.direct_tool,
        vec![
            note("n-1", "Mira", "+4915550001", HELLO),
            note("n-2", "Mira", "+4915550001", HOW_ARE_YOU),
        ],
    )
    .await;
    triage::run_tier0(db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push(cheap_reply(&[
            ("hold", false, "only says hello"),
            ("hold", false, "keeps in touch, nothing depends on it"),
        ]))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.escalated, report.held, report.dropped), (0, 2, 0));
    // The first check was asked what the writer wants and what depends on
    // it, and was shown her as a person writing: it is the sense of the
    // message that keeps it, not who wrote it.
    let calls = app.model.calls().await;
    let system = calls[0].messages[0].content.as_text();
    assert!(system.contains("what does the writer want, from whom"));
    assert!(system.contains("does anything depend on it"));
    assert!(
        calls[0]
            .text()
            .contains("Mira (known to its source, not in the person's contacts)")
    );
    for (text, reason) in [
        (HELLO, "only says hello"),
        (HOW_ARE_YOU, "keeps in touch, nothing depends on it"),
    ] {
        assert_eq!(
            became(&app, &title(text)).await,
            ("held".into(), Some(1), Some(reason.to_string()))
        );
    }
    // Nothing is looked at, nothing becomes a card, nothing is pushed.
    age_signals(&app).await;
    assert!(
        deliberate::run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_none()
    );
    crate::notifications::outbox::drain(&app.state).await;
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cards").await, 0);
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM notification_outbox").await,
        0
    );
    assert!(relay.all.lock().await.is_empty());

    // The same person, the same low score, but now she wants something.
    arrive(
        &app,
        &notes,
        &notes.direct_tool,
        vec![
            note("n-3", "Mira", "+4915550001", BOTH),
            note("n-4", "Mira", "+4915550001", MILK),
        ],
    )
    .await;
    triage::run_tier0(db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push(cheap_reply(&[
            ("hold", true, "greets and asks to collect something Monday"),
            ("hold", true, "small request, the phone showed it"),
        ]))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.escalated, report.held, report.dropped), (2, 0, 0));
    for text in [BOTH, MILK] {
        assert_eq!(
            became(&app, &title(text)).await,
            (
                "escalated".into(),
                Some(1),
                Some(triage::ASKED_DIRECTLY.to_string())
            )
        );
    }

    age_signals(&app).await;
    for (card, body, topic) in [
        (
            "Mira asks you to collect the fryer on Monday",
            "Mira asks whether you can collect the fryer on Monday.",
            "note:n-3",
        ),
        (
            "Mira asks you to bring milk",
            "Mira asks whether you bring milk.",
            "note:n-4",
        ),
    ] {
        app.model
            .push_tool_call(
                PROPOSE_CARD,
                json!({
                    "title": card, "body_md": body, "why": "She asks you for something.",
                    "topic_key": topic, "importance": 30, "urgency": "today"
                }),
            )
            .await;
    }
    deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;

    // The look saw the two requests and neither of the kept messages.
    let calls = app.model.calls().await;
    let look = calls[2].text();
    assert!(look.contains(BOTH) && look.contains(MILK), "{look}");
    assert!(
        !look.contains(HELLO) && !look.contains(HOW_ARE_YOU),
        "{look}"
    );
    assert_eq!(count(&app, "SELECT COUNT(*) FROM cards").await, 2);
    let pushes: Vec<String> = sqlx::query_scalar(
        "SELECT interruption FROM notification_outbox WHERE card_id IS NOT NULL",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(pushes, ["passive", "passive"]);
    assert_eq!(relay.all.lock().await.len(), 2);
    for text in [HELLO, HOW_ARE_YOU] {
        assert_eq!(became(&app, &title(text)).await.0, "held");
    }
}

/// At night nothing of this reaches the phone, and a quiet Selu keeps it
/// for the briefing: quiet hours and the one knob stay what they were.
#[tokio::test]
async fn a_request_at_night_or_on_a_quiet_selu_waits_for_the_briefing() {
    for (hour, proactivity) in [(2, "balanced"), (14, "quiet")] {
        let mut app = test_app().await;
        let relay = RecordingRelay::failing(0);
        app.state.push_relay = relay.clone();
        pair_phone(&app, "push-token").await;
        set_local_hour(&app, hour).await;
        let notes = listening(&app).await;
        crate::persona::update(
            &app.state.db,
            &app.user_id,
            &json!({ "proactivity": proactivity }),
            crate::persona::Scope::Settings,
        )
        .await
        .unwrap();
        arrive(
            &app,
            &notes,
            &notes.direct_tool,
            vec![note("n-1", "Mira", "+4915550001", PICK_UP)],
        )
        .await;
        triage::run_tier0(&app.state.db, Utc::now()).await.unwrap();
        age_signals(&app).await;
        app.model
            .push(cheap_reply(&[("hold", true, "the phone showed it")]))
            .await;
        triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
            .await
            .unwrap();
        age_signals(&app).await;
        app.model
            .push_tool_call(
                PROPOSE_CARD,
                json!({
                    "title": "Mira asks you to pick up a parcel today",
                    "body_md": "Mira asks whether you can pick up the parcel today.",
                    "why": "She asks you for something.",
                    "topic_key": "note:n-1", "importance": 70, "urgency": "today"
                }),
            )
            .await;
        deliberate::run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .unwrap();
        crate::notifications::outbox::drain(&app.state).await;
        let decision: String = sqlx::query_scalar("SELECT decision FROM cards")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        assert_eq!(decision, "digest", "{proactivity} at {hour}");
        assert!(relay.all.lock().await.is_empty(), "{proactivity} at {hour}");
    }
}

/// A note on a board many read, addressed to the user.
fn on_board(id: &str, from_name: &str, from_number: &str, board: &str, excerpt: &str) -> Value {
    let mut item = note(id, from_name, from_number, excerpt);
    item["board"] = json!(board);
    item
}

/// Where a request was written does not decide: what does is whether the
/// user in particular is the one asked. Four notes arrive on boards many
/// read, all of a kind whose description says they name the user. A named
/// person asks the user to bring something on Friday; the first check
/// keeps it at a low score but says the user is asked, and it is passed on
/// by rule, looked at alone, told on a card that says who asks, what, by
/// when and on which board, and reaches the phone without a sound. A
/// question put to everyone, talk among the others and the same kind of
/// request from a bare number stay kept — the last one even though the
/// first check says of it, too, that the user is asked.
#[tokio::test]
async fn a_named_persons_request_on_a_board_is_told_and_what_asks_everyone_stays_kept() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 14).await;
    let notes = listening(&app).await;
    let db = &app.state.db;

    const BRING: &str = "@you kannst du am Freitag die Noten mitbringen?";
    const GRILL: &str = "Wer bringt den Grill mit?";
    const TALK: &str = "@you hatte recht, der Saal ist viel zu klein, haha";
    const CALL: &str = "@you can you call the caretaker today?";
    arrive(
        &app,
        &notes,
        &notes.board_tool,
        vec![
            on_board("b-1", "Bertil", "+4915550003", "Choir", BRING),
            on_board("b-2", "Bertil", "+4915550003", "Choir", GRILL),
            on_board("b-3", "Solveig", "+4915550005", "Choir", TALK),
            on_board("b-4", "+4915550006", "+4915550006", "Choir", CALL),
        ],
    )
    .await;
    let title = |who: &str, text: &str| format!("{who} (Choir): {text}");
    triage::run_tier0(db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push(cheap_reply(&[
            ("hold", true, "asks him to bring the sheet music Friday"),
            ("hold", false, "question to everyone on the board"),
            (
                "hold",
                false,
                "talk among the others, tells him nothing to do",
            ),
            ("hold", true, "asks him to call someone today"),
        ]))
        .await;
    let report = triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    assert_eq!((report.escalated, report.held, report.dropped), (1, 3, 0));

    // The first check saw the kind in its source's own words, each writer
    // as what they are, and was asked who in particular is asked.
    let calls = app.model.calls().await;
    let system = calls[0].messages[0].content.as_text();
    assert!(
        system.contains("this person in particular is the one who has to do, decide or answer")
    );
    assert!(system.contains("not everyone who reads it"));
    let shown = calls[0].text();
    assert!(shown.contains("A note on a board that many people read, which names the user."));
    assert!(shown.contains("Bertil (known to its source, not in the person's contacts)"));
    assert!(shown.contains("+4915550006 (a number or address without a name)"));

    assert_eq!(
        became(&app, &title("Bertil", BRING)).await,
        (
            "escalated".into(),
            Some(1),
            Some(triage::ASKED_DIRECTLY.to_string())
        )
    );
    for (who, text, reason) in [
        ("Bertil", GRILL, "question to everyone on the board"),
        (
            "Solveig",
            TALK,
            "talk among the others, tells him nothing to do",
        ),
        ("+4915550006", CALL, "asks him to call someone today"),
    ] {
        assert_eq!(
            became(&app, &title(who, text)).await,
            ("held".into(), Some(1), Some(reason.to_string()))
        );
    }

    // The look: only the request, with the board it was asked on, and
    // told to say where.
    age_signals(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({
                "title": "Bertil asks you to bring the sheet music on Friday",
                "body_md": "In Choir, Bertil asks whether you can bring the sheet music on Friday.",
                "why": "He asks you for something.",
                "topic_key": "note:b-1", "importance": 30, "urgency": "today"
            }),
        )
        .await;
    deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;

    let calls = app.model.calls().await;
    let look = calls[1].text();
    for part in [
        "the user is the one asked only when it is addressed to them in particular",
        "not everyone who reads it, are to do, decide or answer the thing",
        "A question put to everyone, talk among the others and a mention that only tells the user something want nothing from them",
        "also say where it was asked, by the name the item gives for that place, so the user knows where to answer",
        "what this kind is: A note on a board that many people read, which names the user.",
        "Bertil (Choir)",
        BRING,
        &format!("passed on because: {}", triage::ASKED_DIRECTLY),
    ] {
        assert!(look.contains(part), "the look is shown: {part}\n{look}");
    }
    assert!(!look.contains("group talk"));
    for kept in [GRILL, TALK, CALL] {
        assert!(!look.contains(kept), "{look}");
    }

    // One card, told now and without a sound, on the phone.
    let cards: Vec<(String, String, String, Option<String>)> =
        sqlx::query_as("SELECT title, body_md, decision, decision_note FROM cards")
            .fetch_all(db)
            .await
            .unwrap();
    assert_eq!(
        cards,
        [(
            "Bertil asks you to bring the sheet music on Friday".to_string(),
            "In Choir, Bertil asks whether you can bring the sheet music on Friday.".to_string(),
            "notify".to_string(),
            Some("delivered without a sound: someone asks you for something".to_string()),
        )]
    );
    let pushes: Vec<String> = sqlx::query_scalar(
        "SELECT interruption FROM notification_outbox WHERE card_id IS NOT NULL",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(pushes, ["passive"]);
    assert_eq!(relay.all.lock().await.len(), 1);
    for (who, text) in [("Bertil", GRILL), ("Solveig", TALK), ("+4915550006", CALL)] {
        assert_eq!(became(&app, &title(who, text)).await.0, "held");
    }
}

/// On a board, too, quiet hours hold: at night the card waits for the
/// morning and nothing reaches the phone.
#[tokio::test]
async fn a_request_on_a_board_at_night_waits_for_the_morning() {
    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    set_local_hour(&app, 2).await;
    let notes = listening(&app).await;
    arrive(
        &app,
        &notes,
        &notes.board_tool,
        vec![on_board(
            "b-1",
            "Bertil",
            "+4915550003",
            "Choir",
            "@you can you bring the sheet music on Friday?",
        )],
    )
    .await;
    triage::run_tier0(&app.state.db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push(cheap_reply(&[(
            "hold",
            true,
            "asks him to bring something",
        )]))
        .await;
    triage::run_tier1_for_user(&app.state, &app.user_id, Utc::now())
        .await
        .unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({
                "title": "Bertil asks you to bring the sheet music on Friday",
                "body_md": "In Choir, Bertil asks whether you can bring the sheet music on Friday.",
                "why": "He asks you for something.",
                "topic_key": "note:b-1", "importance": 30, "urgency": "today"
            }),
        )
        .await;
    deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;
    let (decision, note): (String, Option<String>) =
        sqlx::query_as("SELECT decision, decision_note FROM cards")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(decision, "digest");
    assert_eq!(
        note.as_deref(),
        Some(crate::proactive::delivery::ASKED_HELD)
    );
    assert!(relay.all.lock().await.is_empty());
}
