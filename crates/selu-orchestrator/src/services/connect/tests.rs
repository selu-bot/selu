//! The connect step, a link that ends and disconnecting — with a fixture
//! skill that keeps a link per person, answered by an in-process stand-in.
//! Every name of the fixture is read from its own files.

use std::time::Duration;

use chrono::Utc;
use serde_json::{Value, json};

use super::*;
use crate::capabilities::runner::store_volume_name;
use crate::permissions::{connection, resolve_credentials, skill_store};
use crate::proactive::test_support::{Fixture, TestApp, install_fixture, test_app};
use crate::providers::{listen, watch};

struct Linking {
    fixture: Fixture,
    manifest: CapabilityManifest,
    /// The tool the skill drives its connect step with.
    tool: String,
    list_tool: String,
    live_tool: String,
}

async fn linking(app: &TestApp) -> Linking {
    let fixture = install_fixture(app, "keeps-a-link").await;
    let manifest = app
        .state
        .skills
        .load()
        .get(&fixture.skill_id)
        .unwrap()
        .capability_manifests[&fixture.capability_id]
        .clone();
    crate::permissions::tool_policy::set_global_policies(&app.state.db, &fixture.recommended())
        .await
        .unwrap();
    let linking = Linking {
        tool: manifest.connect.as_ref().unwrap().tool.clone(),
        list_tool: fixture.text("/watchers/0/tool"),
        live_tool: fixture.text("/listeners/0/tool"),
        manifest,
        fixture,
    };
    linking
        .fixture
        .fake
        .respond(&linking.list_tool, json!({ "letters": [] }))
        .await;
    linking
}

async fn person(app: &TestApp, id: &str, language: &str) -> String {
    sqlx::query(
        "INSERT INTO users (id, username, display_name, password_hash, language, timezone)
         VALUES (?, ?, ?, 'x', ?, 'UTC')",
    )
    .bind(id)
    .bind(id)
    .bind(id)
    .bind(language)
    .execute(&app.state.db)
    .await
    .unwrap();
    id.to_string()
}

fn viewer<'a>(user_id: &'a str, language: &'a str) -> Viewer<'a> {
    Viewer {
        user_id,
        language,
        is_admin: false,
    }
}

impl Linking {
    /// The calls of the connect tool, as the stand-in received them.
    async fn asked(&self) -> Vec<Value> {
        self.fixture
            .fake
            .calls_of(&self.tool)
            .await
            .into_iter()
            .map(|call| call.args)
            .collect()
    }

    /// Go through the connect step the short way: the skill says at once
    /// that it is linked.
    async fn connect(&self, app: &TestApp, user_id: &str) {
        self.fixture
            .fake
            .respond_once(&self.tool, json!({ "state": "done", "account": user_id }))
            .await;
        let step = start(
            &app.state,
            viewer(user_id, "en"),
            &self.fixture.skill_id,
            None,
        )
        .await
        .unwrap();
        assert_eq!(step.step.state, "done");
        assert!(
            connection::is_connected(&app.state.db, user_id, &self.manifest.id)
                .await
                .unwrap()
        );
    }

    async fn sources(&self, app: &TestApp, user_id: &str) -> Vec<(String, String, i64)> {
        sqlx::query_as(
            "SELECT decl_id, id, enabled FROM sources WHERE user_id = ? AND provider_id = ? ORDER BY decl_id",
        )
        .bind(user_id)
        .bind(&self.fixture.provider_id)
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    async fn watch_source(&self, app: &TestApp, user_id: &str) -> String {
        let watcher = self.fixture.text("/watchers/0/id");
        self.sources(app, user_id)
            .await
            .into_iter()
            .find(|(decl_id, _, _)| *decl_id == watcher)
            .map(|(_, id, _)| id)
            .expect("the watch exists")
    }

    async fn cards(&self, app: &TestApp, user_id: &str) -> Vec<(String, String, String, String)> {
        sqlx::query_as(
            "SELECT title, body_md, actions_json, status FROM cards WHERE user_id = ? AND topic_key = ? ORDER BY created_at",
        )
        .bind(user_id)
        .bind(format!("connection:{}", self.manifest.id))
        .fetch_all(&app.state.db)
        .await
        .unwrap()
    }

    async fn view(&self, app: &TestApp, user_id: &str, language: &str) -> SkillView {
        skills::get(
            &app.state,
            viewer(user_id, language),
            &self.fixture.skill_id,
        )
        .await
        .unwrap()
    }
}

async fn eventually<F, Fut>(what: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..200 {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("never happened: {what}");
}

// ── Reading a step ───────────────────────────────────────────────────────────

#[test]
fn a_step_is_read_strictly_and_only_what_fits_is_shown() {
    let png = B64.encode([0x89, b'P', b'N', b'G']);
    let step = read_step(
        &json!({
            "state": "show",
            "title": { "en": "Enter this code", "de": "Gib diesen Code ein" },
            "text": "Open the app, then type the code.",
            "code": "ABCD-EFGH",
            "image": { "media_type": "image/png", "data": png },
            "link": { "url": "https://example.org/login?x=1", "label": "Open the page" },
            "expires_at": "2030-01-01T10:00:00+01:00",
            "poll_after_s": 500,
            "can_refresh": true,
            "account": "not shown before it is done",
        }),
        "de",
    )
    .unwrap();
    assert_eq!(step.state, "show");
    assert_eq!(step.title.as_deref(), Some("Gib diesen Code ein"));
    assert_eq!(step.code.as_deref(), Some("ABCD-EFGH"));
    assert_eq!(step.image.as_ref().unwrap().media_type, "image/png");
    assert_eq!(
        step.link.as_ref().unwrap().url,
        "https://example.org/login?x=1"
    );
    assert_eq!(step.expires_at.as_deref(), Some("2030-01-01T09:00:00.000Z"));
    assert_eq!(step.poll_after, Duration::from_secs(30));
    assert!(step.can_refresh && step.account.is_none() && step.fields.is_empty());

    let input = read_step(
        &json!({ "state": "input", "fields": [
            { "name": "phone", "type": "phone", "label": { "en": "Your number", "de": "Deine Nummer" }, "hint": "With country code" },
            { "name": "pin", "type": "secret", "label": "PIN", "required": false },
        ] }),
        "en",
    )
    .unwrap();
    assert_eq!(input.fields.len(), 2);
    assert_eq!(
        (
            input.fields[0].label.as_str(),
            input.fields[0].kind.as_str(),
            input.fields[0].required
        ),
        ("Your number", "phone", true)
    );
    assert!(!input.fields[1].required);

    let done = read_step(&json!({ "state": "done", "account": "+00 123" }), "en").unwrap();
    assert_eq!(
        (done.state, done.account.as_deref()),
        ("done", Some("+00 123"))
    );
    let failed = read_step(
        &json!({ "state": "failed", "reason": "Too many tries.", "retry": false }),
        "en",
    )
    .unwrap();
    assert_eq!(
        (failed.text.as_deref(), failed.can_retry),
        (Some("Too many tries."), false)
    );

    // What does not fit is refused as a whole, with a word for the log.
    let refused = |answer: Value| read_step(&answer, "en").unwrap_err();
    assert_eq!(refused(json!({ "state": "thinking" })), "unknown_state");
    assert_eq!(refused(json!({ "state": "input" })), "fields_missing");
    assert_eq!(
        refused(json!({ "state": "input", "fields": [] })),
        "fields_count"
    );
    assert_eq!(
        refused(json!({ "state": "input", "fields": [{ "name": "Phone Number", "label": "x" }] })),
        "field_name"
    );
    assert_eq!(
        refused(
            json!({ "state": "input", "fields": [{ "name": "a", "label": "x", "type": "file" }] })
        ),
        "field_type"
    );
    assert_eq!(
        refused(
            json!({ "state": "input", "fields": [{ "name": "a", "label": "x" }, { "name": "a", "label": "y" }] })
        ),
        "field_twice"
    );
    assert_eq!(
        refused(json!({ "state": "show", "link": { "url": "http://example.org" } })),
        "link_url"
    );
    assert_eq!(
        refused(json!({ "state": "show", "link": { "url": "javascript:alert(1)" } })),
        "link_url"
    );
    assert_eq!(
        refused(
            json!({ "state": "show", "image": { "media_type": "image/svg+xml", "data": "AAAA" } })
        ),
        "image_type"
    );
    assert_eq!(
        refused(
            json!({ "state": "show", "image": { "media_type": "image/png", "data": B64.encode(vec![0u8; MAX_IMAGE_BYTES + 1]) } })
        ),
        "image_too_large"
    );
    assert_eq!(
        refused(
            json!({ "state": "show", "image": { "media_type": "image/png", "data": "not base64!" } })
        ),
        "image_data"
    );
    assert_eq!(
        refused(json!({ "state": "show", "expires_at": "soon" })),
        "expires_at"
    );
}

// ── The step ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_person_is_led_through_the_steps_the_skill_decides_on() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "de").await;
    let ben = person(&app, "ben", "en").await;
    let fake = &linking.fixture.fake;
    let skill_id = linking.fixture.skill_id.clone();

    // Not connected: it needs her, nothing is watched, nothing can be called.
    let view = linking.view(&app, &anna, "de").await;
    assert_eq!(view.status, "needs_you");
    assert_eq!(view.connections.len(), 1);
    assert_eq!(view.connections[0].state, "not_connected");
    assert!(view.connections[0].can_connect && !view.connections[0].can_disconnect);
    watch::reconcile(&app.state).await.unwrap();
    assert!(linking.sources(&app, &anna).await.is_empty());
    assert!(
        resolve_credentials(&app.state.credentials, &linking.manifest, &anna)
            .await
            .is_err()
    );

    // She starts: the skill asks for something.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "input", "title": { "en": "Your address", "de": "Deine Adresse" },
                "fields": [{ "name": "address", "type": "phone", "label": { "en": "Address", "de": "Adresse" } }] }),
    )
    .await;
    let first = start(&app.state, viewer(&anna, "de"), &skill_id, None)
        .await
        .unwrap();
    assert_eq!((first.rev, first.step.state), (1, "input"));
    assert_eq!(first.step.title.as_deref(), Some("Deine Adresse"));
    assert_eq!(first.capability_id, linking.manifest.id);
    let asked = linking.asked().await;
    assert_eq!(asked[0]["action"], "start");
    assert_eq!(asked[0]["language"], "de");
    assert_eq!(asked[0]["session"], first.session.as_str());
    // It runs in her own container, with the key of her own store.
    let call = fake.calls_of(&linking.tool).await.pop().unwrap();
    let her_store = skill_store::get(&app.state.db, &anna, &linking.manifest.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        call.context["store"]["key"],
        skill_store::key(&app.state.credentials, &her_store)
            .unwrap()
            .as_str()
    );

    // Nobody else can read or steer her session.
    for outcome in [
        current(
            &app.state,
            viewer(&ben, "en"),
            &skill_id,
            &first.session,
            None,
            Duration::ZERO,
        )
        .await,
        submit(
            &app.state,
            viewer(&ben, "en"),
            &skill_id,
            &first.session,
            &serde_json::Map::new(),
        )
        .await,
        cancel(&app.state, viewer(&ben, "en"), &skill_id, &first.session).await,
    ] {
        assert!(matches!(outcome, Err(ConnectError::NotFound)));
    }

    // What does not fit the step never reaches the skill.
    let wrong = json!({ "address": "x", "extra": "y" });
    assert!(matches!(
        submit(
            &app.state,
            viewer(&anna, "de"),
            &skill_id,
            &first.session,
            wrong.as_object().unwrap()
        )
        .await,
        Err(ConnectError::BadValues)
    ));
    assert!(matches!(
        submit(
            &app.state,
            viewer(&anna, "de"),
            &skill_id,
            &first.session,
            &serde_json::Map::new()
        )
        .await,
        Err(ConnectError::BadValues)
    ));
    assert!(matches!(
        refresh(&app.state, viewer(&anna, "de"), &skill_id, &first.session).await,
        Err(ConnectError::NotExpected)
    ));
    assert_eq!(linking.asked().await.len(), 1);

    // She answers: the skill shows a code and waits for the other side.
    let shown = json!({ "state": "show", "code": "AAAA-1111", "text": "Type this where your letters are.",
                        "expires_at": "2099-01-01T00:00:00Z", "can_refresh": true, "poll_after_s": 1 });
    fake.respond_once(&linking.tool, shown.clone()).await;
    // Every poll until it is linked answers with the same step.
    fake.respond(&linking.tool, shown).await;
    let values = json!({ "address": " 12 Lane " });
    let second = submit(
        &app.state,
        viewer(&anna, "de"),
        &skill_id,
        &first.session,
        values.as_object().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!((second.rev, second.step.state), (2, "show"));
    assert_eq!(second.step.code.as_deref(), Some("AAAA-1111"));
    let asked = linking.asked().await;
    assert_eq!(asked[1]["action"], "submit");
    assert_eq!(asked[1]["values"], json!({ "address": "12 Lane" }));

    // A fresh code when she asks for one.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "BBBB-2222", "can_refresh": true, "poll_after_s": 1 }),
    )
    .await;
    fake.respond(
        &linking.tool,
        json!({ "state": "show", "code": "BBBB-2222", "can_refresh": true, "poll_after_s": 1 }),
    )
    .await;
    let third = refresh(&app.state, viewer(&anna, "de"), &skill_id, &first.session)
        .await
        .unwrap();
    assert_eq!(third.step.code.as_deref(), Some("BBBB-2222"));
    assert!(third.rev > second.rev);

    // Polls that bring nothing new change nothing for whoever follows.
    let same = current(
        &app.state,
        viewer(&anna, "de"),
        &skill_id,
        &first.session,
        Some(third.rev),
        Duration::from_millis(1300),
    )
    .await
    .unwrap();
    assert_eq!(same.rev, third.rev);
    assert!(
        linking
            .asked()
            .await
            .iter()
            .any(|args| args["action"] == "poll")
    );
    assert!(
        !connection::is_connected(&app.state.db, &anna, &linking.manifest.id)
            .await
            .unwrap()
    );

    // The other side did its part: the next poll says so, and whoever
    // waits hears it.
    fake.respond(
        &linking.tool,
        json!({ "state": "done", "account": "12 Lane" }),
    )
    .await;
    let done = current(
        &app.state,
        viewer(&anna, "de"),
        &skill_id,
        &first.session,
        Some(third.rev),
        MAX_WAIT,
    )
    .await
    .unwrap();
    assert_eq!(
        (done.step.state, done.step.account.as_deref()),
        ("done", Some("12 Lane"))
    );

    // She is connected and nobody else is; what the skill lets the Selu
    // watch starts for her alone.
    assert!(
        connection::is_connected(&app.state.db, &anna, &linking.manifest.id)
            .await
            .unwrap()
    );
    assert!(
        !connection::is_connected(&app.state.db, &ben, &linking.manifest.id)
            .await
            .unwrap()
    );
    let view = linking.view(&app, &anna, "de").await;
    assert_eq!(view.status, "connected");
    assert_eq!(view.connections[0].state, "connected");
    assert_eq!(view.connections[0].account.as_deref(), Some("12 Lane"));
    assert!(view.connections[0].can_disconnect && !view.connections[0].can_connect);
    assert_eq!(linking.sources(&app, &anna).await.len(), 2);
    assert!(linking.sources(&app, &ben).await.is_empty());
    assert_eq!(linking.view(&app, &ben, "en").await.status, "needs_you");

    // Over is over.
    assert!(matches!(
        refresh(&app.state, viewer(&anna, "de"), &skill_id, &first.session).await,
        Err(ConnectError::NotExpected)
    ));
}

#[tokio::test]
async fn a_step_that_fails_or_is_given_up_connects_nothing() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "en").await;
    let fake = &linking.fixture.fake;
    let skill_id = linking.fixture.skill_id.clone();
    let me = viewer(&anna, "en");

    // A skill that is not one of hers, a skill without a step.
    assert!(matches!(
        start(&app.state, me, "nothing-like-it", None).await,
        Err(ConnectError::NotFound)
    ));
    assert!(matches!(
        start(&app.state, me, &skill_id, Some("not-a-capability")).await,
        Err(ConnectError::NoConnectStep)
    ));

    // The skill says plainly that it did not work.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "failed", "reason": "That address does not exist." }),
    )
    .await;
    let failed = start(&app.state, me, &skill_id, None).await.unwrap();
    assert_eq!(failed.step.state, "failed");
    assert_eq!(
        failed.step.text.as_deref(),
        Some("That address does not exist.")
    );
    assert!(failed.step.can_retry);

    // The skill answers nonsense, or not at all: a plain sentence, nothing
    // of what it said.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "link": { "url": "http://insecure.example" } }),
    )
    .await;
    let nonsense = start(&app.state, me, &skill_id, None).await.unwrap();
    assert_eq!(nonsense.step.state, "failed");
    assert_eq!(
        nonsense.step.text.as_deref(),
        Some("That didn't work just now. Please try again.")
    );
    // The skill is told to let go of whatever it began for that attempt.
    let last = linking.asked().await.pop().unwrap();
    assert_eq!(
        (last["action"].as_str(), last["session"].as_str()),
        (Some("cancel"), Some(nonsense.session.as_str()))
    );
    fake.fail_next(&linking.tool, 1).await;
    let broken = start(&app.state, me, &skill_id, None).await.unwrap();
    assert_eq!(broken.step.state, "failed");

    // She gives up half-way: the skill hears it.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "CCCC", "poll_after_s": 30 }),
    )
    .await;
    fake.respond(&linking.tool, json!({ "state": "failed" }))
        .await;
    let shown = start(&app.state, me, &skill_id, None).await.unwrap();
    let given_up = cancel(&app.state, me, &skill_id, &shown.session)
        .await
        .unwrap();
    assert_eq!(given_up.step.state, "failed");
    assert_eq!(
        given_up.step.text.as_deref(),
        Some("Stopped. Nothing was connected.")
    );
    let asked = linking.asked().await;
    let last = asked.last().unwrap();
    assert_eq!(
        (last["action"].as_str(), last["session"].as_str()),
        (Some("cancel"), Some(shown.session.as_str()))
    );

    // Starting again gives up the one that was under way.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "DDDD", "poll_after_s": 30 }),
    )
    .await;
    let old = start(&app.state, me, &skill_id, None).await.unwrap();
    fake.respond_once(&linking.tool, json!({ "state": "failed" }))
        .await; // the old one's cancel
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "EEEE", "poll_after_s": 30 }),
    )
    .await;
    let new = start(&app.state, me, &skill_id, None).await.unwrap();
    assert_eq!(new.step.code.as_deref(), Some("EEEE"));
    assert!(matches!(
        current(
            &app.state,
            me,
            &skill_id,
            &old.session,
            None,
            Duration::ZERO
        )
        .await,
        Err(ConnectError::NotFound)
    ));

    assert!(
        !connection::is_connected(&app.state.db, &anna, &linking.manifest.id)
            .await
            .unwrap()
    );
    assert!(linking.cards(&app, &anna).await.is_empty());
}

// ── What is written down when nothing was connected ─────────────────────────

/// What was written down with this sentence, in order.
fn noted(app: &TestApp, what: &str) -> Vec<Noted> {
    app.state
        .connects
        .noted()
        .into_iter()
        .filter(|noted| noted.what == what)
        .collect()
}

#[test]
fn a_failed_steps_code_is_kept_only_when_it_can_be_nothing_a_person_typed() {
    let code = |answer: Value| read_step(&answer, "en").unwrap().failure_code;
    // Whatever word the skill chose passes as it is; none is known here.
    assert_eq!(
        code(json!({ "state": "failed", "reason_code": "passkey_required" })).as_deref(),
        Some("passkey_required")
    );
    assert_eq!(
        code(json!({ "state": "failed", "code": "a_word_nobody_here_knows_2" })).as_deref(),
        Some("a_word_nobody_here_knows_2")
    );
    // `reason_code` first; a `code` that is no such word is not taken for it.
    assert_eq!(
        code(json!({ "state": "failed", "reason_code": "rate_limited", "code": "ABCD-EFGH" }))
            .as_deref(),
        Some("rate_limited")
    );
    // A number, a pairing code, a sentence, something long: not kept.
    for typed in [
        json!("4917012345678"),
        json!("ABCD-EFGH"),
        json!("abcd-efgh"),
        json!("that number has no account"),
        json!("Rate_limited"),
        json!(""),
        json!(429),
        json!({ "en": "rate_limited" }),
        json!("x".repeat(65)),
    ] {
        assert_eq!(
            code(json!({ "state": "failed", "reason_code": typed.clone() })),
            None,
            "{typed}"
        );
    }
    // Only a failed step has one: what a step shows is not a reason.
    assert_eq!(
        code(json!({ "state": "show", "code": "abcd", "reason_code": "rate_limited" })),
        None
    );
}

#[tokio::test]
async fn a_session_that_ends_without_connecting_is_written_down_with_why_and_nothing_typed() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "de").await;
    let fake = &linking.fixture.fake;
    let skill_id = linking.fixture.skill_id.clone();
    let capability = linking.manifest.id.clone();
    let me = viewer(&anna, "de");
    let number = "+49 170 5550123";

    // The skill's own failure after the number was typed, shaped as the
    // WhatsApp skill answers one: words per language, `retry`, and a code.
    fake.respond_once(
        &linking.tool,
        json!({
            "state": "input",
            "fields": [{ "name": "phone", "type": "phone", "label": "Number" }],
        }),
    )
    .await;
    let first = start(&app.state, me, &skill_id, None).await.unwrap();
    assert!(app.state.connects.noted().is_empty());
    fake.respond_once(
        &linking.tool,
        json!({
            "state": "failed",
            "reason": {
                "en": "WhatsApp says too many codes were asked for. Wait a while before trying again.",
                "de": "WhatsApp meldet, dass zu viele Codes angefragt wurden. Warte eine Weile, bevor du es noch einmal versuchst.",
            },
            "retry": true,
            "reason_code": "too_many_codes",
        }),
    )
    .await;
    let failed = submit(
        &app.state,
        me,
        &skill_id,
        &first.session,
        json!({ "phone": number }).as_object().unwrap(),
    )
    .await
    .unwrap();
    // She reads the skill's sentence …
    assert_eq!(
        failed.step.text.as_deref(),
        Some(
            "WhatsApp meldet, dass zu viele Codes angefragt wurden. Warte eine Weile, bevor du es noch einmal versuchst."
        )
    );
    // … and what is written down says which one it was, by its code.
    assert_eq!(
        noted(&app, SKILL_FAILED),
        [Noted {
            what: SKILL_FAILED,
            capability: capability.clone(),
            user_id: anna.clone(),
            session: first.session.clone(),
            at: "submit",
            reason: "skill_failed",
            code: "too_many_codes".into(),
            retry: true,
        }]
    );
    assert_eq!(
        noted(&app, ENDED),
        [Noted {
            what: ENDED,
            capability: capability.clone(),
            user_id: anna.clone(),
            session: first.session.clone(),
            at: "input",
            reason: "skill_failed",
            code: "too_many_codes".into(),
            retry: false,
        }]
    );

    // A failure without a code, as the skill answers today, at the start.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "failed", "reason": { "en": "No.", "de": "Nein." }, "retry": false }),
    )
    .await;
    start(&app.state, me, &skill_id, None).await.unwrap();
    let said = noted(&app, SKILL_FAILED);
    assert_eq!(
        (said[1].at, said[1].code.as_str(), said[1].retry),
        ("start", "none", false)
    );
    let ended = noted(&app, ENDED);
    assert_eq!(
        (ended[1].at, ended[1].reason, ended[1].code.as_str()),
        ("start", "skill_failed", "none")
    );

    // A code is shown and she gives up.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "QRST-VWXY", "poll_after_s": 30 }),
    )
    .await;
    fake.respond(&linking.tool, json!({ "state": "failed" }))
        .await;
    let shown = start(&app.state, me, &skill_id, None).await.unwrap();
    cancel(&app.state, me, &skill_id, &shown.session)
        .await
        .unwrap();
    let ended = noted(&app, ENDED);
    assert_eq!(ended.len(), 3, "{ended:#?}");
    assert_eq!(
        (
            ended[2].session.as_str(),
            ended[2].at,
            ended[2].reason,
            ended[2].code.as_str()
        ),
        (
            shown.session.as_str(),
            "show",
            "cancelled_by_person",
            "none"
        )
    );
    // The skill's answer to being told is not a failure of its own.
    assert_eq!(noted(&app, SKILL_FAILED).len(), 2);

    // A code is shown and she starts again: the one under way gives way.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "QRST-VWXY", "poll_after_s": 30 }),
    )
    .await;
    let old = start(&app.state, me, &skill_id, None).await.unwrap();
    fake.respond_once(&linking.tool, json!({ "state": "failed" }))
        .await; // the old one's cancel
    // The skill finds while it is asked that the code was refused.
    fake.respond_once(
        &linking.tool,
        json!({ "state": "show", "code": "QRST-VWXY", "poll_after_s": 1 }),
    )
    .await;
    fake.respond(
        &linking.tool,
        json!({ "state": "failed", "reason": "It was refused.", "code": "pair_failed" }),
    )
    .await;
    let polled = start(&app.state, me, &skill_id, None).await.unwrap();
    let ended = noted(&app, ENDED);
    assert_eq!(
        (ended[3].session.as_str(), ended[3].at, ended[3].reason),
        (old.session.as_str(), "show", "replaced_by_new_attempt")
    );
    eventually("the poll's failure is written down", async || {
        noted(&app, ENDED).len() == 5
    })
    .await;
    let ended = noted(&app, ENDED);
    assert_eq!(
        (
            ended[4].session.as_str(),
            ended[4].at,
            ended[4].reason,
            ended[4].code.as_str()
        ),
        (
            polled.session.as_str(),
            "show",
            "skill_failed",
            "pair_failed"
        )
    );
    assert_eq!(noted(&app, SKILL_FAILED)[2].at, "poll");

    // The skill cannot be asked at all.
    fake.fail_next(&linking.tool, 1).await;
    let broken = start(&app.state, me, &skill_id, None).await.unwrap();
    let ended = noted(&app, ENDED);
    assert_eq!(ended.len(), 6, "{ended:#?}");
    assert_eq!(
        (
            ended[5].session.as_str(),
            ended[5].at,
            ended[5].reason,
            ended[5].code.as_str()
        ),
        (
            broken.session.as_str(),
            "start",
            "call_failed",
            "call_failed"
        )
    );

    // Connecting writes no such line.
    linking.connect(&app, &anna).await;
    assert_eq!(noted(&app, ENDED).len(), 6);

    // Nothing she typed or was shown, and none of the skill's sentences.
    let all = format!("{:#?}", app.state.connects.noted());
    for private in [
        number,
        "5550123",
        "QRST",
        "VWXY",
        "zu viele Codes",
        "too many codes",
        "It was refused",
        "Nein.",
    ] {
        assert!(!all.contains(private), "{private} is written down:\n{all}");
    }
}

// ── A link that ends ─────────────────────────────────────────────────────────

#[tokio::test]
async fn a_skill_that_says_the_link_is_gone_is_left_alone_and_the_person_gets_one_card() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "de").await;
    let ben = person(&app, "ben", "en").await;
    linking.connect(&app, &anna).await;
    linking.connect(&app, &ben).await;
    let fake = &linking.fixture.fake;
    let source = linking.watch_source(&app, &anna).await;
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 1)
    );

    // A poll comes back with it.
    let gone = json!({ "needs_connecting": {
        "reason": "removed",
        "text": { "en": "The link was removed in the other app.", "de": "Die Verbindung wurde in der anderen App entfernt." },
    } });
    fake.respond(&linking.list_tool, gone.clone()).await;
    let report = watch::poll(&app.state, &source, Utc::now()).await.unwrap();
    assert_eq!(report.error, Some(watch::errors::NOT_SET_UP));
    assert_eq!(
        report.cause.as_deref(),
        Some(watch::causes::NEEDS_CONNECTING)
    );

    // Written down, with the skill's own words in her language.
    let ended = connection::get(&app.state.db, &anna, &linking.manifest.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ended.state, connection::NEEDS_CONNECTING);
    assert_eq!(ended.reason.as_deref(), Some("removed"));
    assert_eq!(
        ended.reason_text.as_deref(),
        Some("Die Verbindung wurde in der anderen App entfernt.")
    );

    // Nothing of it is looked at or listened to any more — not after three
    // strikes and a rest: at once, and not again by itself.
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );
    let polls = fake.calls_of(&linking.list_tool).await.len();
    sqlx::query("UPDATE sources SET next_poll_at = '2000-01-01T00:00:00Z' WHERE user_id = ?")
        .bind(&anna)
        .execute(&app.state.db)
        .await
        .unwrap();
    // (Ben's own look is not due.)
    sqlx::query("UPDATE sources SET next_poll_at = '2999-01-01T00:00:00Z' WHERE user_id = ?")
        .bind(&ben)
        .execute(&app.state.db)
        .await
        .unwrap();
    watch::reconcile(&app.state).await.unwrap();
    listen::supervise(&app.state).await.unwrap();
    assert_eq!(watch::poll_due(&app.state, Utc::now()).await.unwrap(), 0);
    assert_eq!(
        watch::poll(&app.state, &source, Utc::now()).await.unwrap(),
        watch::PollReport::default()
    );
    assert_eq!(fake.calls_of(&linking.list_tool).await.len(), polls);
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );
    // And nothing can be called for her, from anywhere.
    assert!(
        resolve_credentials(&app.state.credentials, &linking.manifest, &anna)
            .await
            .is_err()
    );

    // One card, in plain words, that leads to the connect step.
    let cards = linking.cards(&app, &anna).await;
    assert_eq!(cards.len(), 1);
    let (title, body, actions, _) = &cards[0];
    let name = app
        .state
        .skills
        .load()
        .get(&linking.fixture.skill_id)
        .unwrap()
        .localized_name("de");
    assert_eq!(title, &format!("{name} muss neu verbunden werden"));
    assert_eq!(body, "Die Verbindung wurde in der anderen App entfernt.");
    let actions: Value = serde_json::from_str(actions).unwrap();
    assert_eq!(actions[0]["kind"], "connect");
    assert_eq!(actions[0]["skill_id"], linking.fixture.skill_id.as_str());
    assert_eq!(actions[0]["capability_id"], linking.manifest.id.as_str());
    assert_eq!(actions[0]["label"], "Neu verbinden");

    // Said again, it is not news: still one card.
    let notice = crate::providers::connection::notice_in(&gone).unwrap();
    assert!(
        !crate::providers::connection::ended(&app.state, &anna, &linking.manifest.id, &notice)
            .await
            .unwrap()
    );
    assert_eq!(linking.cards(&app, &anna).await.len(), 1);

    // Her skill says what is the matter; Ben's is untouched.
    let view = linking.view(&app, &anna, "de").await;
    assert_eq!(view.status, "needs_you");
    assert_eq!(view.connections[0].state, "needs_connecting");
    assert_eq!(
        view.connections[0].message.as_deref(),
        Some("Die Verbindung wurde in der anderen App entfernt.")
    );
    assert!(view.connections[0].can_connect);
    assert!(
        connection::is_connected(&app.state.db, &ben, &linking.manifest.id)
            .await
            .unwrap()
    );
    assert!(
        linking
            .sources(&app, &ben)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 1)
    );
    assert!(linking.cards(&app, &ben).await.is_empty());

    // She links it again: the card is put away and looking starts again.
    fake.respond(&linking.list_tool, json!({ "letters": [] }))
        .await;
    linking.connect(&app, &anna).await;
    assert_eq!(linking.cards(&app, &anna).await[0].3, "acted");
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 1)
    );
    let report = watch::poll(&app.state, &source, Utc::now()).await.unwrap();
    assert_eq!(report.error, None);
}

#[tokio::test]
async fn a_stream_that_says_the_link_is_gone_is_closed_and_not_opened_again() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "en").await;
    linking.connect(&app, &anna).await;
    let fake = &linking.fixture.fake;
    sqlx::query("UPDATE sources SET pace = 'fast' WHERE user_id = ? AND mode = 'listen'")
        .bind(&anna)
        .execute(&app.state.db)
        .await
        .unwrap();
    listen::supervise(&app.state).await.unwrap();
    eventually("the stream opens", || async {
        fake.open_streams(&linking.live_tool).await == 1
    })
    .await;

    // No text of its own: core has a plain sentence for every reason.
    fake.send(
        &linking.live_tool,
        json!({ "needs_connecting": { "reason": "logged_out" } }),
    )
    .await;
    eventually("the link is written down as ended", || async {
        !connection::is_connected(&app.state.db, &anna, &linking.manifest.id)
            .await
            .unwrap()
    })
    .await;
    eventually("the listener is closed", || async {
        app.state.proactive.listeners.running().await.is_empty()
    })
    .await;
    let opened = fake.calls_of(&linking.live_tool).await.len();
    listen::supervise(&app.state).await.unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(fake.calls_of(&linking.live_tool).await.len(), opened);
    assert!(app.state.proactive.listeners.running().await.is_empty());

    let cards = linking.cards(&app, &anna).await;
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0].1, "You were signed out there.");
}

#[tokio::test]
async fn a_pause_with_an_end_asks_nothing_of_the_person_and_is_over_by_itself() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "en").await;
    linking.connect(&app, &anna).await;
    let fake = &linking.fixture.fake;
    let source = linking.watch_source(&app, &anna).await;
    let until = Utc::now() + chrono::Duration::hours(6);

    fake.respond(
        &linking.list_tool,
        json!({ "needs_connecting": { "reason": "temporarily_banned", "until": until.to_rfc3339(),
                                      "text": "Too much was sent. The other side blocks this for a while." } }),
    )
    .await;
    watch::poll(&app.state, &source, Utc::now()).await.unwrap();

    // Paused: nothing is looked at, and connecting again is not offered.
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );
    let view = linking.view(&app, &anna, "en").await;
    assert_eq!(view.status, "paused");
    assert_eq!(view.connections[0].state, "paused");
    assert!(!view.connections[0].can_connect && view.connections[0].until.is_some());
    assert!(matches!(
        start(
            &app.state,
            viewer(&anna, "en"),
            &linking.fixture.skill_id,
            None
        )
        .await,
        Err(ConnectError::Resting)
    ));
    let cards = linking.cards(&app, &anna).await;
    assert_eq!(cards.len(), 1);
    assert!(cards[0].0.ends_with("is paused for now"));
    assert!(cards[0].1.starts_with("Too much was sent."));
    assert_eq!(cards[0].2, "[]");
    watch::reconcile(&app.state).await.unwrap();
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );

    // The moment has passed: it goes on as if nothing had happened.
    fake.respond(&linking.list_tool, json!({ "letters": [] }))
        .await;
    sqlx::query("UPDATE skill_connections SET until = '2000-01-01T00:00:00Z' WHERE user_id = ?")
        .bind(&anna)
        .execute(&app.state.db)
        .await
        .unwrap();
    watch::reconcile(&app.state).await.unwrap();
    assert!(
        connection::is_connected(&app.state.db, &anna, &linking.manifest.id)
            .await
            .unwrap()
    );
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 1)
    );
    assert_eq!(linking.view(&app, &anna, "en").await.status, "connected");
    assert_eq!(linking.cards(&app, &anna).await[0].3, "acted");
    assert_eq!(
        watch::poll(&app.state, &source, Utc::now())
            .await
            .unwrap()
            .error,
        None
    );
}

// ── Disconnecting ────────────────────────────────────────────────────────────

fn wiped(app: &TestApp) -> Vec<String> {
    app.state.capabilities.probe(|probe| probe.wiped.clone())
}

#[tokio::test]
async fn disconnecting_lets_the_skill_undo_the_link_and_then_wipes_what_it_kept() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "en").await;
    let ben = person(&app, "ben", "en").await;
    linking.connect(&app, &anna).await;
    linking.connect(&app, &ben).await;
    let fake = &linking.fixture.fake;
    let capability = linking.manifest.id.clone();
    let her_key = skill_store::key(
        &app.state.credentials,
        &skill_store::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert!(wiped(&app).is_empty());

    fake.respond(&linking.tool, json!({ "state": "done" }))
        .await;
    let view = disconnect(
        &app.state,
        viewer(&anna, "en"),
        &linking.fixture.skill_id,
        None,
    )
    .await
    .unwrap();

    // The skill was asked to undo the link while it still had her store.
    let last = fake.calls_of(&linking.tool).await.pop().unwrap();
    assert_eq!(last.args["action"], "disconnect");
    assert_eq!(last.context["store"]["key"], her_key.as_str());
    // Then everything of hers went: the link, the store, the container,
    // what was watched.
    assert_eq!(wiped(&app), [store_volume_name(&anna, &capability)]);
    assert!(
        skill_store::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        connection::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        linking
            .sources(&app, &anna)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );
    assert!(
        !app.state
            .capabilities
            .probe(|probe| probe.running.clone())
            .contains(&crate::capabilities::person_key(&anna, &capability))
    );
    assert_eq!(view.status, "needs_you");
    assert_eq!(view.connections[0].state, "not_connected");
    assert!(
        resolve_credentials(&app.state.credentials, &linking.manifest, &anna)
            .await
            .is_err()
    );

    // Ben's is untouched.
    assert!(
        connection::is_connected(&app.state.db, &ben, &capability)
            .await
            .unwrap()
    );
    assert!(
        skill_store::get(&app.state.db, &ben, &capability)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        linking
            .sources(&app, &ben)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 1)
    );

    // A skill that cannot be reached does not keep him from leaving.
    fake.fail_next(&linking.tool, 1).await;
    disconnect(
        &app.state,
        viewer(&ben, "en"),
        &linking.fixture.skill_id,
        Some(&capability),
    )
    .await
    .unwrap();
    assert_eq!(
        wiped(&app),
        [
            store_volume_name(&anna, &capability),
            store_volume_name(&ben, &capability)
        ]
    );
    assert!(
        connection::get(&app.state.db, &ben, &capability)
            .await
            .unwrap()
            .is_none()
    );

    // Connecting again starts with a new store and a new key.
    linking.connect(&app, &anna).await;
    let new_key = skill_store::key(
        &app.state.credentials,
        &skill_store::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_ne!(new_key, her_key);
}

#[tokio::test]
async fn losing_the_skill_undoes_the_link_too() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let anna = person(&app, "anna", "en").await;
    linking.connect(&app, &anna).await;
    let fake = &linking.fixture.fake;
    let capability = linking.manifest.id.clone();
    let skill = app
        .state
        .skills
        .load()
        .get(&linking.fixture.skill_id)
        .unwrap()
        .clone();

    let change = crate::agents::access::set_for_person(
        &app.state.db,
        &linking.fixture.skill_id,
        &anna,
        false,
    )
    .await
    .unwrap();
    crate::agents::access::follow(&app.state, &skill, &change)
        .await
        .unwrap();

    let last = fake.calls_of(&linking.tool).await.pop().unwrap();
    assert_eq!(last.args["action"], "disconnect");
    assert_eq!(wiped(&app), [store_volume_name(&anna, &capability)]);
    assert!(
        connection::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .is_none()
    );
    // And she cannot start the step for a skill she does not have.
    assert!(matches!(
        start(
            &app.state,
            viewer(&anna, "en"),
            &linking.fixture.skill_id,
            None
        )
        .await,
        Err(ConnectError::NotFound)
    ));
}

#[tokio::test]
async fn a_tool_call_in_a_chat_that_says_the_link_is_gone_ends_it_too() {
    let app = test_app().await;
    let linking = linking(&app).await;
    let me = app.user_id.clone();
    linking.connect(&app, &me).await;
    let fake = &linking.fixture.fake;
    fake.respond(
        &linking.list_tool,
        json!({ "needs_connecting": { "reason": "expired", "text": "The sign-in ran out after a year." } }),
    )
    .await;

    app.model
        .push_tool_call(
            &format!("{}__{}", linking.manifest.id, linking.list_tool),
            json!({}),
        )
        .await;
    app.model
        .push(crate::llm::provider::LlmResponse::Text(
            "It has to be linked again.".into(),
        ))
        .await;
    crate::proactive::test_support::chat(&app, "Any letters?").await;

    // The Selu read the skill's answer as it is, and core acted on it.
    let shown = app.model.calls().await.last().unwrap().text();
    assert!(shown.contains("The sign-in ran out after a year."));
    let ended = connection::get(&app.state.db, &me, &linking.manifest.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (ended.state.as_str(), ended.reason.as_deref()),
        (connection::NEEDS_CONNECTING, Some("expired"))
    );
    assert_eq!(linking.cards(&app, &me).await.len(), 1);
    assert!(
        linking
            .sources(&app, &me)
            .await
            .iter()
            .all(|(_, _, enabled)| *enabled == 0)
    );

    // The next call does not reach the skill: the Selu is told to send the
    // person to the connect step.
    let calls = fake.calls_of(&linking.list_tool).await.len();
    app.model
        .push_tool_call(
            &format!("{}__{}", linking.manifest.id, linking.list_tool),
            json!({}),
        )
        .await;
    app.model
        .push(crate::llm::provider::LlmResponse::Text(
            "Please link it again.".into(),
        ))
        .await;
    crate::proactive::test_support::chat(&app, "And now?").await;
    assert_eq!(fake.calls_of(&linking.list_tool).await.len(), calls);
    let told = app.model.calls().await.last().unwrap().text();
    assert!(told.contains("is not connected for this person"));
}
