//! What was quoted from a skill's items goes when the items do, and at
//! once when a person parts with the skill — with a fixture skill that
//! reports what somebody wrote and can answer it. Every name of the
//! fixture is read from its own files.

use std::sync::Arc;
use std::time::Duration as StdDuration;

use axum::body::Body;
use axum::http::StatusCode;
use chrono::{Duration, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::activity::Entry;
use crate::activity::undo::{self, UndoError};
use crate::capabilities::manifest::{CapabilityManifest, ToolDefinition};
use crate::llm::provider::LlmResponse;
use crate::permissions::approvals;
use crate::permissions::tool_policy;
use crate::proactive::cards::{self, Proposal};
use crate::proactive::deliberate::run_for_user;
use crate::proactive::test_support::{
    Fixture, TestApp, install_fixture, set_independence, set_local_hour_for, test_app,
};
use crate::proactive::tools::PROPOSE_CARD;
use crate::providers::ingest::{SignalEnvelope, write_core_signal};
use crate::services::skills::Viewer;

/// The time of day where the people in a test are. In the daytime the Selu
/// tells its person what came in; in their quiet hours it keeps it for the
/// morning. What is removed afterwards is the same, and every test here
/// runs at both, so none depends on the hour the suite is run at.
#[derive(Clone, Copy)]
enum When {
    Day,
    Night,
}

impl When {
    async fn is_it_for(self, app: &TestApp, user_id: &str) {
        let hour = match self {
            When::Day => 12,
            When::Night => 23,
        };
        set_local_hour_for(app, user_id, hour).await;
    }

    /// How "What I did" files what came in: told, or kept for the morning.
    fn kind(self) -> &'static str {
        match self {
            When::Day => TOLD,
            When::Night => HELD,
        }
    }

    /// What is left of that line once its text is gone.
    fn stripped(self) -> &'static str {
        match self {
            When::Day => "Told you something",
            When::Night => "Kept something for your next briefing",
        }
    }
}

/// A test app whose user is at that time of day.
async fn test_app_at(when: When) -> TestApp {
    let app = test_app().await;
    when.is_it_for(&app, &app.user_id).await;
    app
}

/// Run each scenario in the daytime and in the quiet hours.
macro_rules! by_day_and_at_night {
    ($($scenario:ident),* $(,)?) => {
        $(
            mod $scenario {
                use super::When;

                #[tokio::test]
                async fn by_day() {
                    super::$scenario(When::Day).await;
                }

                #[tokio::test]
                async fn at_night() {
                    super::$scenario(When::Night).await;
                }
            }
        )*
    };
}

by_day_and_at_night!(
    after_the_period_what_was_quoted_is_gone_and_what_was_done_is_still_on_record,
    taking_back_still_works_until_the_text_goes_and_reads_right_afterwards,
    disconnecting_takes_what_the_skill_left_behind_at_once_and_only_that_persons,
    losing_the_skill_takes_it_too,
    a_skill_that_is_uninstalled_leaves_nothing_of_its_content_with_anybody,
    a_person_removes_their_own_card_or_entry_and_nobody_elses,
    removing_a_card_that_still_asks_closes_its_question_unanswered,
    what_a_person_answered_to_a_card_stays_when_the_card_goes,
);

struct Post {
    fixture: Fixture,
    manifest: CapabilityManifest,
    /// The tool that sends an answer: its text may be changed.
    send: ToolDefinition,
    /// A tool the skill names as the way to take something back.
    take_back: ToolDefinition,
}

async fn post(app: &TestApp) -> Post {
    let fixture = install_fixture(app, "keeps-a-link").await;
    let manifest = app
        .state
        .skills
        .load()
        .get(&fixture.skill_id)
        .unwrap()
        .capability_manifests[&fixture.capability_id]
        .clone();
    tool_policy::set_global_policies(&app.state.db, &fixture.recommended())
        .await
        .unwrap();
    set_independence(app, "balanced").await;
    let send = manifest
        .tools
        .iter()
        .find(|tool| tool.draft.is_some())
        .expect("the fixture has a tool with a draft")
        .clone();
    let take_back = manifest
        .tools
        .iter()
        .find(|tool| tool.risk.as_deref() == Some("destructive"))
        .expect("the fixture has a tool to take something back with")
        .clone();
    Post {
        fixture,
        manifest,
        send,
        take_back,
    }
}

impl Post {
    fn provider_id(&self) -> &str {
        &self.fixture.provider_id
    }

    async fn link(&self, app: &TestApp, user_id: &str) {
        crate::permissions::connection::mark_connected(
            &app.state.db,
            user_id,
            &self.manifest.id,
            None,
        )
        .await
        .unwrap();
    }

    /// The answer the Selu drafts, with what it answers.
    fn answer(&self, secret: &str) -> Value {
        let (draft, recipient) = (
            self.send.draft.as_ref().unwrap(),
            self.send.recipient.as_ref().unwrap(),
        );
        let mut args = serde_json::Map::new();
        args.insert(recipient.key.clone(), json!("mara"));
        args.insert(recipient.name.clone().unwrap(), json!("Mara"));
        args.insert(draft.field.clone(), json!(format!("Yes — {secret}")));
        args.insert(
            draft.answers.clone().unwrap(),
            json!(format!("She asked: {secret}")),
        );
        Value::Object(args)
    }
}

/// Somebody else in the house, with a Selu chat of their own.
async fn person(app: &TestApp, id: &str, when: When) -> String {
    sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
         VALUES (?, ?, ?, 'x', 'en', 'UTC')",
    )
    .bind(id)
    .bind(id)
    .bind(id)
    .execute(&app.state.db)
    .await
    .unwrap();
    crate::services::pipes::ensure_web_pipe(&app.state.db, id, "Test").await;
    when.is_it_for(app, id).await;
    id.to_string()
}

/// Something the skill reported for one person, ready to be looked at.
async fn somebody_wrote(app: &TestApp, provider_id: &str, kind: &str, user_id: &str, secret: &str) {
    write_core_signal(
        &app.state.db,
        user_id,
        provider_id,
        &SignalEnvelope {
            kind: kind.to_string(),
            dedup_key: uuid::Uuid::new_v4().to_string(),
            title: format!("Mara wrote ({secret})"),
            people: json!([]),
            refs: json!([]),
            topic: None,
            hint_importance: None,
            hint_urgency: None,
            payload: json!({ "text": format!("Are you coming? {secret}") }),
            occurred_at: Utc::now(),
            expires_at: None,
        },
    )
    .await
    .unwrap()
    .unwrap();
    sqlx::query(
        "UPDATE signals SET status = 'escalated', tier = 1,
                            received_at = '2000-01-01T00:00:00.000Z'
         WHERE user_id = ? AND status IN ('new', 'escalated')",
    )
    .bind(user_id)
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn newest_card(app: &TestApp, user_id: &str) -> String {
    sqlx::query_scalar(
        "SELECT id FROM cards WHERE user_id = ? ORDER BY created_at DESC, rowid DESC LIMIT 1",
    )
    .bind(user_id)
    .fetch_one(&app.state.db)
    .await
    .unwrap()
}

/// The skill reported that somebody wrote, and the Selu told its person —
/// or, in their quiet hours, kept it for the morning. Returns the card.
async fn told_about_a_letter(app: &TestApp, post: &Post, user_id: &str, secret: &str) -> String {
    let kind = post.fixture.text("/signals/0/kind");
    somebody_wrote(app, post.provider_id(), &kind, user_id, secret).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": format!("Mara asks ({secret})"),
                    "body_md": format!("She wrote: are you coming? {secret}"),
                    "why": format!("She is waiting ({secret})."),
                    "importance": 85, "urgency": "now" }),
        )
        .await;
    run_for_user(&app.state, user_id).await.unwrap().unwrap();
    newest_card(app, user_id).await
}

/// The skill reported that somebody wrote, the Selu drafted an answer and
/// asked, and its person said yes: the answer went out. Returns the card
/// that asked.
async fn answered_a_letter(app: &TestApp, post: &Post, user_id: &str, secret: &str) -> String {
    let kind = post.fixture.text("/signals/0/kind");
    // The skill says how to take the answer back, with what it handed over.
    post.fixture
        .fake
        .respond(
            &post.send.name,
            json!({ "ok": true, "undo": { "tool": post.take_back.name, "args": { "to": "mara", "quote": secret } } }),
        )
        .await;
    post.fixture
        .fake
        .respond(&post.take_back.name, json!({ "ok": true }))
        .await;
    somebody_wrote(app, post.provider_id(), &kind, user_id, secret).await;
    app.model
        .push_tool_call(
            &format!("{}__{}", post.manifest.id, post.send.name),
            post.answer(secret),
        )
        .await;
    app.model
        .push(LlmResponse::Text("I have asked.".into()))
        .await;
    run_for_user(&app.state, user_id).await.unwrap().unwrap();
    let card_id = newest_card(app, user_id).await;
    let before = post.fixture.fake.calls_of(&post.send.name).await.len();
    crate::services::cards::perform_action_with(&app.state, user_id, &card_id, "a1", "web", &[])
        .await
        .map_err(|_| "the yes was refused")
        .unwrap();
    for _ in 0..250 {
        // Sent, written down, and what became of it reported back.
        let reported: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM signals WHERE user_id = ? AND json_extract(payload_json, '$.card_id') = ?",
        )
        .bind(user_id)
        .bind(&card_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
        if post.fixture.fake.calls_of(&post.send.name).await.len() > before
            && did(app, user_id).await.is_some()
            && reported > 0
        {
            // What became of it is reported; nothing here looks at that.
            settle_signals(app).await;
            return card_id;
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    panic!("the answer never went out");
}

/// Everything that came in has been looked at.
async fn settle_signals(app: &TestApp) {
    sqlx::query("UPDATE signals SET status = 'handled' WHERE status IN ('new', 'escalated')")
        .execute(&app.state.db)
        .await
        .unwrap();
}

async fn entries(app: &TestApp, user_id: &str) -> Vec<Entry> {
    crate::activity::list(&app.state.db, user_id, None, 100)
        .await
        .unwrap()
}

/// The entry that says the answer was sent.
async fn did(app: &TestApp, user_id: &str) -> Option<Entry> {
    entries(app, user_id)
        .await
        .into_iter()
        .find(|entry| entry.kind == DID)
}

/// Every place a text can still be read from, by table.
async fn still_says(app: &TestApp, secret: &str) -> Vec<&'static str> {
    let like = format!("%{secret}%");
    let mut found = Vec::new();
    for (table, query) in [
        (
            "cards",
            "SELECT COUNT(*) FROM cards WHERE title LIKE ?1 OR body_md LIKE ?1 OR why LIKE ?1 OR topic_key LIKE ?1 OR actions_json LIKE ?1",
        ),
        (
            "activity_log",
            "SELECT COUNT(*) FROM activity_log WHERE summary LIKE ?1 OR why LIKE ?1 OR undo_json LIKE ?1",
        ),
        (
            "approvals",
            "SELECT COUNT(*) FROM approvals WHERE args_json LIKE ?1 OR summary LIKE ?1 OR draft_answers LIKE ?1 OR result_json LIKE ?1",
        ),
        (
            "messages",
            "SELECT COUNT(*) FROM messages WHERE content LIKE ?1 OR tool_calls_json LIKE ?1",
        ),
        (
            "conversation_events",
            "SELECT COUNT(*) FROM conversation_events WHERE payload_json LIKE ?1",
        ),
        (
            "signals",
            "SELECT COUNT(*) FROM signals WHERE title LIKE ?1 OR payload_json LIKE ?1 OR reason LIKE ?1 OR recall_json LIKE ?1",
        ),
        (
            "recall_index",
            "SELECT COUNT(*) FROM recall_index WHERE text LIKE ?1",
        ),
        (
            "device_commands",
            "SELECT COUNT(*) FROM device_commands WHERE args_json LIKE ?1 OR summary LIKE ?1",
        ),
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .bind(&like)
            .fetch_one(&app.state.db)
            .await
            .unwrap();
        if count > 0 {
            found.push(table);
        }
    }
    found
}

/// A notification about a card that was sent, as the outbox keeps it.
async fn notified(app: &TestApp, user_id: &str, card_id: &str) {
    sqlx::query(
        "INSERT INTO notification_outbox (id, user_id, channel, card_id, collapse_id, payload_enc, status)
         VALUES (?, ?, 'apns_alert', ?, ?, 'sealed-text', 'sent')",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(card_id)
    .bind(card_id)
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn stored_notifications(app: &TestApp, user_id: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT payload_enc, status FROM notification_outbox WHERE user_id = ? ORDER BY id",
    )
    .bind(user_id)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

async fn cards_of(app: &TestApp, user_id: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT title FROM cards WHERE user_id = ? ORDER BY title")
        .bind(user_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
}

async fn events_of(app: &TestApp, user_id: &str, event_type: &str) -> Vec<Value> {
    sqlx::query_scalar::<_, String>(
        "SELECT payload_json FROM conversation_events WHERE user_id = ? AND event_type = ? ORDER BY id",
    )
    .bind(user_id)
    .bind(event_type)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
    .into_iter()
    .map(|payload| serde_json::from_str(&payload).unwrap())
    .collect()
}

/// A card in the person's own words: a reminder they asked for.
async fn own_reminder(app: &TestApp, user_id: &str) -> String {
    cards::insert(
        &app.state.db,
        user_id,
        &Proposal {
            kind: "heads_up".into(),
            title: "Call the dentist".into(),
            body_md: "You asked me to remind you.".into(),
            why: "You asked for it.".into(),
            topic_key: "reminder:dentist".into(),
            importance: 60,
            urgency: "today".into(),
            actions: Vec::new(),
        },
        "notify",
        None,
        None,
        &[],
    )
    .await
    .unwrap()
    .id
}

async fn after_the_period_what_was_quoted_is_gone_and_what_was_done_is_still_on_record(when: When) {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    post.link(&app, &me).await;
    let secret = "sesame-one";
    let told = told_about_a_letter(&app, &post, &me, secret).await;
    let asked = answered_a_letter(&app, &post, &me, secret).await;
    let reminder = own_reminder(&app, &me).await;
    notified(&app, &me, &told).await;
    let label = approvals::list(&app.state.db, &me, &[approvals::APPROVED])
        .await
        .unwrap()[0]
        .tool_label
        .clone();

    // It is all there, in many places.
    let before = still_says(&app, secret).await;
    for table in [
        "cards",
        "activity_log",
        "approvals",
        "messages",
        "conversation_events",
        "signals",
    ] {
        assert!(
            before.contains(&table),
            "{table} should quote it: {before:?}"
        );
    }
    let sent = did(&app, &me).await.unwrap();
    assert!(sent.can_undo && !sent.text_removed);

    // Within the period nothing goes.
    let now = Utc::now();
    assert_eq!(
        purge_derived(&app.state, now + Duration::days(29))
            .await
            .unwrap(),
        Removed::default()
    );
    assert_eq!(still_says(&app, secret).await, before);
    // The period is one setting: a longer one keeps it longer.
    let mut longer = app.state.clone();
    let mut config = (*longer.config).clone();
    config.retention_days = Some(60);
    longer.config = Arc::new(config);
    assert_eq!(days(&longer.config), 60);
    assert_eq!(
        purge_derived(&longer, now + Duration::days(40))
            .await
            .unwrap(),
        Removed::default()
    );
    config = (*app.state.config).clone();
    config.retention_days = Some(0);
    assert_eq!(days(&config), DEFAULT_DAYS, "nonsense is not a period");

    // After it, the items go and with them what was quoted from them.
    let later = now + Duration::days(31);
    purge(&app.state.db, later, days(&app.state.config))
        .await
        .unwrap();
    let removed = purge_derived(&app.state, later).await.unwrap();
    assert_eq!(
        removed.cards, 2,
        "the card that told and the card that asked"
    );
    assert_eq!(still_says(&app, secret).await, Vec::<&str>::new());

    // The cards are gone, and every client was told so. What the person
    // asked for in their own words stays.
    assert_eq!(cards_of(&app, &me).await, ["Call the dentist"]);
    assert!(
        cards::get(&app.state.db, &me, &reminder)
            .await
            .unwrap()
            .is_some()
    );
    let gone: Vec<String> = events_of(&app, &me, EVENT_CARD_REMOVED)
        .await
        .into_iter()
        .map(|payload| payload["card_id"].as_str().unwrap().to_string())
        .collect();
    assert!(
        gone.contains(&told) && gone.contains(&asked) && gone.len() == 2,
        "{gone:?}"
    );
    // What was stored to notify about it is not kept.
    assert_eq!(
        stored_notifications(&app, &me).await,
        [(String::new(), "sent".to_string())]
    );

    // "What I did" still says that something was told (or kept), asked and done —
    // the last two in the tool's own words — and nothing of what was said.
    let log = entries(&app, &me).await;
    let line = |kind: &str| {
        log.iter()
            .find(|entry| entry.kind == kind)
            .unwrap_or_else(|| panic!("no {kind} entry: {log:?}"))
    };
    assert_eq!(line(when.kind()).summary, when.stripped());
    assert_eq!(line(ASKED).summary, format!("Asked you: {label}"));
    assert_eq!(line(DID).summary, format!("Done: {label}"));
    for kind in [when.kind(), ASKED, DID] {
        assert!(
            line(kind).text_removed && line(kind).why.is_none(),
            "{kind}"
        );
    }
    // Taking it back is no longer offered, and asking for it anyway is
    // refused plainly; the skill is not called.
    assert!(!line(DID).can_undo);
    assert!(matches!(
        undo::start(&app.state, &me, &line(DID).id).await,
        Err(UndoError::NothingToUndo)
    ));
    assert!(
        post.fixture
            .fake
            .calls_of(&post.take_back.name)
            .await
            .is_empty()
    );

    // The question keeps who decided what and when, and loses the call.
    let question = &approvals::list(&app.state.db, &me, &[approvals::APPROVED])
        .await
        .unwrap()[0];
    assert_eq!(question.args, json!({}));
    assert_eq!(question.tool_label, label);
    assert!(question.decided_at.is_some() && question.executed_at.is_some());
    let view = question.view();
    assert!(view.draft.is_none() && view.recipient.is_none());

    // A second pass finds nothing left to do.
    assert_eq!(
        purge_derived(&app.state, later).await.unwrap(),
        Removed::default()
    );
}

async fn taking_back_still_works_until_the_text_goes_and_reads_right_afterwards(when: When) {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    post.link(&app, &me).await;
    answered_a_letter(&app, &post, &me, "sesame-two").await;
    let sent = did(&app, &me).await.unwrap();

    // Taken back while it can be: the skill's own way is used.
    let started = undo::start(&app.state, &me, &sent.id)
        .await
        .map_err(|_| "refused")
        .unwrap();
    assert_eq!(started.status, "done");
    assert_eq!(
        post.fixture.fake.calls_of(&post.take_back.name).await.len(),
        1
    );

    // Later both lines lose their text and still say what happened.
    let later = Utc::now() + Duration::days(31);
    purge(&app.state.db, later, DEFAULT_DAYS).await.unwrap();
    purge_derived(&app.state, later).await.unwrap();
    assert_eq!(still_says(&app, "sesame-two").await, Vec::<&str>::new());
    let log = entries(&app, &me).await;
    let undone = log.iter().find(|entry| entry.kind == UNDONE).unwrap();
    assert!(
        undone.summary.starts_with("Taken back: "),
        "{}",
        undone.summary
    );
    assert!(undone.text_removed);
    let sent = log.iter().find(|entry| entry.kind == DID).unwrap();
    assert!(sent.undone_at.is_some() && !sent.can_undo);
    assert!(matches!(
        undo::start(&app.state, &me, &sent.id).await,
        Err(UndoError::AlreadyUndone | UndoError::NothingToUndo)
    ));
    assert_eq!(
        post.fixture.fake.calls_of(&post.take_back.name).await.len(),
        1
    );
}

/// Two people with the same skill, and one of them with something from
/// another skill too.
struct House {
    app: TestApp,
    post: Post,
    me: String,
    ben: String,
    when: When,
}

async fn house(when: When) -> House {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    let ben = person(&app, "ben", when).await;
    for user_id in [&me, &ben] {
        post.link(&app, user_id).await;
    }
    told_about_a_letter(&app, &post, &me, "sesame-mine").await;
    answered_a_letter(&app, &post, &me, "sesame-mine").await;
    told_about_a_letter(&app, &post, &ben, "sesame-bens").await;
    // Something another skill reported for me.
    sqlx::query("INSERT INTO providers (id, origin, contract, declaration_json, declaration_hash) VALUES ('skill:ledger', 'skill', 1, '{}', 'h')")
        .execute(&app.state.db)
        .await
        .unwrap();
    somebody_wrote(&app, "skill:ledger", "entry", &me, "sesame-ledger").await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({ "title": "An invoice (sesame-ledger)", "body_md": "Due on Friday.",
                    "why": "It is due.", "importance": 85, "urgency": "now" }),
        )
        .await;
    run_for_user(&app.state, &me).await.unwrap().unwrap();
    settle_signals(&app).await;
    House {
        app,
        post,
        me,
        ben,
        when,
    }
}

impl House {
    fn skill(&self) -> Arc<crate::agents::loader::SkillDefinition> {
        self.app
            .state
            .skills
            .load()
            .get(&self.post.fixture.skill_id)
            .unwrap()
            .clone()
    }

    /// Nothing of mine from the skill is left; what was done is on record.
    async fn mine_is_gone(&self) {
        let House { app, me, when, .. } = self;
        assert_eq!(still_says(app, "sesame-mine").await, Vec::<&str>::new());
        assert_eq!(cards_of(app, me).await, ["An invoice (sesame-ledger)"]);
        let log = entries(app, me).await;
        assert!(
            log.iter()
                .any(|entry| entry.kind == DID && entry.text_removed && !entry.can_undo)
        );
        assert!(
            log.iter()
                .any(|entry| entry.kind == when.kind() && entry.summary == when.stripped())
        );
        // What another skill brought is as it was.
        assert!(log.iter().any(|entry| entry.kind == when.kind()
            && entry.summary.contains("sesame-ledger")
            && !entry.text_removed));
        assert!(still_says(app, "sesame-ledger").await.contains(&"cards"));
    }

    async fn bens_is_there(&self) {
        let found = still_says(&self.app, "sesame-bens").await;
        for table in [
            "cards",
            "activity_log",
            "messages",
            "conversation_events",
            "signals",
        ] {
            assert!(found.contains(&table), "{table}: {found:?}");
        }
        assert_eq!(
            cards_of(&self.app, &self.ben).await,
            ["Mara asks (sesame-bens)"]
        );
    }
}

async fn disconnecting_takes_what_the_skill_left_behind_at_once_and_only_that_persons(when: When) {
    let house = house(when).await;
    let House { app, post, me, .. } = &house;
    assert!(still_says(app, "sesame-mine").await.len() >= 6);

    crate::services::connect::disconnect(
        &app.state,
        Viewer {
            user_id: me,
            language: "en",
            is_admin: false,
        },
        &post.fixture.skill_id,
        None,
    )
    .await
    .map_err(|_| "could not disconnect")
    .unwrap();

    house.mine_is_gone().await;
    house.bens_is_there().await;
    // Every client heard that the cards are gone.
    assert_eq!(events_of(app, me, EVENT_CARD_REMOVED).await.len(), 2);
    assert!(
        events_of(app, &house.ben, EVENT_CARD_REMOVED)
            .await
            .is_empty()
    );
}

async fn losing_the_skill_takes_it_too(when: When) {
    let house = house(when).await;
    let House { app, post, ben, .. } = &house;
    let change =
        crate::agents::access::set_for_person(&app.state.db, &post.fixture.skill_id, ben, false)
            .await
            .unwrap();
    crate::agents::access::follow(&app.state, &house.skill(), &change)
        .await
        .unwrap();

    assert_eq!(still_says(app, "sesame-bens").await, Vec::<&str>::new());
    assert!(cards_of(app, ben).await.is_empty());
    // Ben still reads that he was told something, and that the skill went.
    let log = entries(app, ben).await;
    assert!(
        log.iter()
            .any(|entry| entry.kind == when.kind() && entry.text_removed)
    );
    // Mine is untouched.
    let mine = still_says(app, "sesame-mine").await;
    assert!(
        mine.contains(&"cards") && mine.contains(&"approvals"),
        "{mine:?}"
    );
}

async fn a_skill_that_is_uninstalled_leaves_nothing_of_its_content_with_anybody(when: When) {
    let house = house(when).await;
    let House {
        app, post, me, ben, ..
    } = &house;
    wipe_for_everyone(&app.state, post.provider_id())
        .await
        .unwrap();
    house.mine_is_gone().await;
    assert_eq!(still_says(app, "sesame-bens").await, Vec::<&str>::new());
    assert!(cards_of(app, ben).await.is_empty());
    // Once more changes nothing.
    assert_eq!(
        wipe(&app.state, me, post.provider_id()).await.unwrap(),
        Removed::default()
    );
}

async fn call(
    app: &TestApp,
    router: axum::Router<AppState>,
    method: &str,
    path: &str,
    user_id: Option<&str>,
) -> (StatusCode, Value) {
    use http_body_util::BodyExt;
    let mut builder = axum::http::Request::builder().method(method).uri(path);
    if let Some(user_id) = user_id {
        let session = crate::services::auth::create_session(&app.state.db, user_id)
            .await
            .unwrap();
        builder = builder.header(
            "cookie",
            format!("{}={session}", crate::services::auth::SESSION_COOKIE),
        );
    }
    let response = router
        .with_state(app.state.clone())
        .oneshot(builder.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A message about a card is the person's own: when the card goes — after
/// the period, or because they removed it — the message stays, still naming
/// the card it was about. Only the card's own place in the chat goes.
async fn what_a_person_answered_to_a_card_stays_when_the_card_goes(when: When) {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    post.link(&app, &me).await;
    let (pipe_id, thread_id) = crate::notifications::outbox::main_thread(&app.state.db, &me)
        .await
        .unwrap();
    let answer = |id: &'static str, card_id: String| {
        let (db, pipe_id, thread_id) = (app.state.db.clone(), pipe_id.clone(), thread_id.clone());
        async move {
            sqlx::query(
                "INSERT INTO messages (id, pipe_id, thread_id, role, content, about_card_id, about_card_title)
                 VALUES (?, ?, ?, 'user', 'Tell her yes', ?, 'Mara asks')",
            )
            .bind(id)
            .bind(pipe_id)
            .bind(thread_id)
            .bind(card_id)
            .execute(&db)
            .await
            .unwrap();
        }
    };
    let kept = |id: &'static str| {
        let db = app.state.db.clone();
        async move {
            sqlx::query_as::<_, (String, Option<String>, Option<String>)>(
                "SELECT content, about_card_id, about_card_title FROM messages WHERE id = ?",
            )
            .bind(id)
            .fetch_optional(&db)
            .await
            .unwrap()
        }
    };

    // After the period.
    let aged = told_about_a_letter(&app, &post, &me, "sesame-aged").await;
    settle_signals(&app).await;
    answer("answer-aged", aged.clone()).await;
    let later = Utc::now() + Duration::days(31);
    purge(&app.state.db, later, days(&app.state.config))
        .await
        .unwrap();
    assert_eq!(purge_derived(&app.state, later).await.unwrap().cards, 1);
    assert!(
        cards::get(&app.state.db, &me, &aged)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        kept("answer-aged").await,
        Some((
            "Tell her yes".to_string(),
            Some(aged.clone()),
            Some("Mara asks".to_string())
        ))
    );

    // Removed by the person.
    let removed = told_about_a_letter(&app, &post, &me, "sesame-removed").await;
    settle_signals(&app).await;
    answer("answer-removed", removed.clone()).await;
    assert!(remove_card(&app.state, &me, &removed).await.unwrap());
    assert_eq!(
        kept("answer-removed").await,
        Some((
            "Tell her yes".to_string(),
            Some(removed.clone()),
            Some("Mara asks".to_string())
        ))
    );
    // The card's own place in the chat is what went.
    let places: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE card_id IN (?, ?)")
        .bind(&aged)
        .bind(&removed)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(places, 0);
    // And the conversation still lists the answers, as they were.
    let listed = crate::services::conversations::list_messages(&app.state.db, &thread_id, 50)
        .await
        .unwrap();
    let about: Vec<Option<&str>> = listed
        .iter()
        .filter(|message| message.role == "user")
        .map(|message| message.about_card_id.as_deref())
        .collect();
    assert_eq!(about, [Some(aged.as_str()), Some(removed.as_str())]);
}

async fn a_person_removes_their_own_card_or_entry_and_nobody_elses(when: When) {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    let ben = person(&app, "ben", when).await;
    post.link(&app, &me).await;
    let card_id = told_about_a_letter(&app, &post, &me, "sesame-card").await;
    settle_signals(&app).await;
    let reminder = own_reminder(&app, &me).await;
    let told = entries(&app, &me)
        .await
        .into_iter()
        .find(|entry| entry.kind == when.kind())
        .unwrap();
    let cards = crate::api::cards::router;
    let activity = crate::api::activity::router;
    let card_path = format!("/api/v1/cards/{card_id}");
    let entry_path = format!("/api/v1/activity/{}", told.id);

    // Not without signing in, and not somebody else's.
    assert_eq!(
        call(&app, cards(), "DELETE", &card_path, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        call(&app, activity(), "DELETE", &entry_path, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, refused) = call(&app, cards(), "DELETE", &card_path, Some(&ben)).await;
    assert_eq!(
        (status, refused["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("card.not_found"))
    );
    let (status, refused) = call(&app, activity(), "DELETE", &entry_path, Some(&ben)).await;
    assert_eq!(
        (status, refused["error"]["code"].as_str()),
        (StatusCode::NOT_FOUND, Some("activity.not_found"))
    );
    assert_eq!(cards_of(&app, &me).await.len(), 2);
    assert!(
        !entries(&app, &me)
            .await
            .iter()
            .any(|entry| entry.text_removed)
    );

    // The card: gone from the list, the chat and the events; the entry
    // about it stays and no longer says what it was.
    assert_eq!(
        call(&app, cards(), "DELETE", &card_path, Some(&me)).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(cards_of(&app, &me).await, ["Call the dentist"]);
    assert_eq!(
        call(&app, cards(), "GET", &card_path, Some(&me)).await.0,
        StatusCode::NOT_FOUND
    );
    let left = still_says(&app, "sesame-card").await;
    assert!(
        !left.contains(&"cards")
            && !left.contains(&"activity_log")
            && !left.contains(&"conversation_events"),
        "{left:?}"
    );
    let in_chat: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM messages WHERE card_id = ?")
        .bind(&card_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(in_chat, 0);
    assert_eq!(
        events_of(&app, &me, EVENT_CARD_REMOVED).await,
        [json!({ "card_id": card_id })]
    );
    let entry = crate::activity::get(&app.state.db, &me, &told.id)
        .await
        .unwrap()
        .unwrap();
    assert!(entry.text_removed);
    assert_eq!(entry.summary, when.stripped());
    // A second time there is nothing to remove.
    assert_eq!(
        call(&app, cards(), "DELETE", &card_path, Some(&me)).await.0,
        StatusCode::NOT_FOUND
    );

    // The entry: gone for good.
    assert_eq!(
        call(&app, activity(), "DELETE", &entry_path, Some(&me))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert!(
        crate::activity::get(&app.state.db, &me, &told.id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        events_of(&app, &me, EVENT_ENTRY_REMOVED).await,
        [json!({ "entry_id": told.id })]
    );
    assert_eq!(
        call(&app, activity(), "DELETE", &entry_path, Some(&me))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    // A card in the person's own words can be removed just the same.
    assert_eq!(
        call(
            &app,
            cards(),
            "DELETE",
            &format!("/api/v1/cards/{reminder}"),
            Some(&me)
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert!(cards_of(&app, &me).await.is_empty());
}

async fn removing_a_card_that_still_asks_closes_its_question_unanswered(when: When) {
    let app = test_app_at(when).await;
    let post = post(&app).await;
    let me = app.user_id.clone();
    post.link(&app, &me).await;
    post.fixture
        .fake
        .respond(&post.send.name, json!({ "ok": true }))
        .await;
    let kind = post.fixture.text("/signals/0/kind");
    somebody_wrote(&app, post.provider_id(), &kind, &me, "sesame-open").await;
    app.model
        .push_tool_call(
            &format!("{}__{}", post.manifest.id, post.send.name),
            post.answer("sesame-open"),
        )
        .await;
    app.model
        .push(LlmResponse::Text("I have asked.".into()))
        .await;
    run_for_user(&app.state, &me).await.unwrap().unwrap();
    let card_id = newest_card(&app, &me).await;
    assert_eq!(
        approvals::list(&app.state.db, &me, &[approvals::PENDING])
            .await
            .unwrap()
            .len(),
        1
    );

    assert!(remove_card(&app.state, &me, &card_id).await.unwrap());
    // Nothing waits, nothing was sent, and the call is not kept.
    assert!(
        approvals::list(&app.state.db, &me, &[approvals::PENDING])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(post.fixture.fake.calls_of(&post.send.name).await.is_empty());
    let closed = approvals::list(&app.state.db, &me, &[approvals::EXPIRED])
        .await
        .unwrap();
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].args, json!({}));
    settle_signals(&app).await;
    let left = still_says(&app, "sesame-open").await;
    assert!(
        !left.contains(&"cards") && !left.contains(&"approvals") && !left.contains(&"activity_log"),
        "{left:?}"
    );
}

#[test]
fn what_is_left_of_an_entry_says_what_kind_of_thing_happened_in_both_languages() {
    assert_eq!(
        stripped(DID, Some("Send a letter"), false).unwrap(),
        "Done: Send a letter"
    );
    assert_eq!(stripped(DID, None, true).unwrap(), "Erledigt: etwas");
    assert_eq!(
        stripped(FAILED, Some("Brief senden"), true).unwrap(),
        "Hat nicht geklappt: Brief senden"
    );
    assert_eq!(
        stripped(HELD, Some("ignored"), false).unwrap(),
        "Kept something for your next briefing"
    );
    // Whatever is said about it later still finds the action in it.
    assert_eq!(
        crate::activity::action_of(&stripped(ASKED, Some("Send a letter"), false).unwrap()),
        "Send a letter"
    );
    // Core's own lines keep their words.
    assert_eq!(stripped("learned", None, false), None);
}
