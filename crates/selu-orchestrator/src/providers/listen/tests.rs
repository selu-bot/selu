//! Listeners, end to end without Docker: a fixture skill that speaks up by
//! itself, its streams served by an in-process stand-in. Every name of the
//! fixture is read from its own files.

use std::time::{Duration as StdDuration, Instant};

use chrono::{Duration, Utc};
use serde_json::{Value, json};

use super::*;
use crate::proactive::test_support::{
    Fixture, TestApp, age_signals, install_fixture, set_local_hour, test_app,
};
use crate::proactive::watching::{self, NewNeed, Pace, SourceChange};
use crate::providers::watch;

/// The fixture and what its files call things.
struct Gate {
    fixture: Fixture,
    /// The watcher's tool and the tool of the listener that stands in for it.
    list_tool: String,
    live_tool: String,
    /// The two listeners that stand alone: one whose kind coalesces, one
    /// whose kind may interrupt.
    flapping_tool: String,
    urgent_tool: String,
    watcher: String,
    live: String,
    flapping: String,
    urgent: String,
}

impl Gate {
    async fn source(&self, app: &TestApp, decl_id: &str) -> String {
        self.fixture.source_id(app, decl_id).await.unwrap()
    }
}

/// What the tick does for listening: sources, pace, then the streams.
async fn tick(app: &TestApp, now: DateTime<Utc>) {
    watch::reconcile(&app.state).await.unwrap();
    watching::refresh(&app.state.db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();
    supervise(&app.state).await.unwrap();
}

async fn gate(app: &TestApp) -> Gate {
    let fixture = install_fixture(app, "speaks-up").await;
    let gate = Gate {
        list_tool: fixture.text("/watchers/0/tool"),
        watcher: fixture.text("/watchers/0/id"),
        live_tool: fixture.text("/listeners/0/tool"),
        live: fixture.text("/listeners/0/id"),
        flapping_tool: fixture.text("/listeners/1/tool"),
        flapping: fixture.text("/listeners/1/id"),
        urgent_tool: fixture.text("/listeners/2/tool"),
        urgent: fixture.text("/listeners/2/id"),
        fixture,
    };
    assert_eq!(gate.fixture.text("/listeners/0/instead_of"), gate.watcher);
    gate.fixture.set_up(app).await;
    gate.fixture
        .fake
        .respond(&gate.list_tool, json!({ "visits": [] }))
        .await;
    app.state.proactive.listeners.retry_quickly();
    gate
}

/// Something the user wants solved soon asks for the visits to be fast.
async fn ask_for_fast(app: &TestApp, gate: &Gate, until: Option<DateTime<Utc>>) {
    let source_id = gate.source(app, &gate.watcher).await;
    assert!(
        watching::add_need(
            &app.state.db,
            &app.user_id,
            &NewNeed {
                source_id: &source_id,
                pace: Pace::Fast,
                reason: "you are waiting for someone",
                reference: Some(json!({ "set_by": "test" })),
                until,
            },
        )
        .await
        .unwrap()
    );
}

/// Wait until something is true, at most `within`. Returns how long it took.
async fn until<F, Fut>(within: StdDuration, what: &str, mut check: F) -> StdDuration
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let started = Instant::now();
    loop {
        if check().await {
            return started.elapsed();
        }
        assert!(started.elapsed() < within, "not within {within:?}: {what}");
        tokio::time::sleep(StdDuration::from_millis(10)).await;
    }
}

const SOON: StdDuration = StdDuration::from_secs(5);

async fn opened(app: &TestApp, gate: &Gate, tool: &str, decl_id: &str) {
    let source_id = gate.source(app, decl_id).await;
    until(SOON, "the stream is open", || async {
        gate.fixture.fake.open_streams(tool).await == 1
            && listen_state(app, &source_id).await.as_deref() == Some(states::OPEN)
    })
    .await;
}

async fn listen_state(app: &TestApp, source_id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT listen_state FROM sources WHERE id = ?")
        .bind(source_id)
        .fetch_one(&app.state.db)
        .await
        .unwrap()
}

/// (title, status, sensitivity, source id) of every signal of a kind.
async fn signals(app: &TestApp, kind: &str) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT title, status, sensitivity, source_id FROM signals WHERE user_id = ? AND kind = ? ORDER BY title",
    )
    .bind(&app.user_id)
    .bind(kind)
    .fetch_all(&app.state.db)
    .await
    .unwrap()
}

fn visit(id: &str, who: &str) -> Value {
    json!({ "visit_id": id, "who": who, "at": "2026-12-14T08:00:00Z" })
}

async fn change(app: &TestApp, source_id: &str, change: SourceChange) {
    watching::change_source(&app.state.db, &app.user_id, source_id, change, Utc::now())
        .await
        .unwrap()
        .unwrap();
}

async fn stop(app: &TestApp, source_id: &str) {
    change(
        app,
        source_id,
        SourceChange {
            stopped: Some(true),
            ..SourceChange::default()
        },
    )
    .await;
}

/// The row of one source in "What I watch".
async fn row(app: &TestApp, source_id: &str) -> Value {
    watching::item(&app.state.db, source_id, "en", Utc::now())
        .await
        .unwrap()
        .unwrap()
}

/// Before the skill is set up, "What I watch" names what it could watch:
/// the watcher and the listeners that stand alone. The stream that stands in
/// for the watcher is the watcher arriving sooner, not a second thing.
#[tokio::test]
async fn what_a_skill_could_watch_names_its_listeners_but_not_a_stand_in() {
    let app = test_app().await;
    let fixture = install_fixture(&app, "speaks-up").await;
    watch::reconcile(&app.state).await.unwrap();
    let listed = watching::list(&app.state.db, &app.user_id, Utc::now())
        .await
        .unwrap();
    let provider = &listed["watching"][0]["provider"];
    assert_eq!(provider["id"], fixture.provider_id);
    assert_eq!(provider["problem"]["code"], "not_set_up");
    assert_eq!(
        fixture.text("/listeners/0/instead_of"),
        fixture.text("/watchers/0/id")
    );
    assert_eq!(
        provider["declared"],
        json!([
            { "id": fixture.text("/watchers/0/id"), "name": fixture.text("/watchers/0/label/en") },
            { "id": fixture.text("/listeners/1/id"), "name": fixture.text("/listeners/1/label/en") },
            { "id": fixture.text("/listeners/2/id"), "name": fixture.text("/listeners/2/label/en") },
        ])
    );
}

#[tokio::test]
async fn something_on_an_open_stream_is_a_signal_within_two_seconds() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    tick(&app, now).await;
    let watcher_source = gate.source(&app, &gate.watcher).await;
    let live_source = gate.source(&app, &gate.live).await;

    // Nothing asks for the visits to be fast: the timer is enough, and the
    // stream that would bring them sooner is not opened.
    assert_eq!(gate.fixture.fake.open_streams(&gate.live_tool).await, 0);
    assert_eq!(listen_state(&app, &live_source).await, None);
    assert_eq!(row(&app, &watcher_source).await["live"], Value::Null);

    ask_for_fast(&app, &gate, None).await;
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;

    // The stream was opened as the user: with what they set the skill up
    // with, and from the start, since nothing was heard before.
    let calls = gate.fixture.fake.calls_of(&gate.live_tool).await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].args, json!({}));
    assert!(calls[0].config.to_string().contains("fixture-secret"));

    assert_eq!(
        gate.fixture
            .fake
            .send(
                &gate.live_tool,
                json!({ "visits": [visit("v-1", "Mira")], "newest": "v-1" })
            )
            .await,
        1
    );
    let kind = gate.fixture.kind(0);
    let took = until(
        StdDuration::from_secs(2),
        "the visit is a signal",
        || async { signals(&app, &kind).await.len() == 1 },
    )
    .await;
    assert!(took < StdDuration::from_secs(2));
    // It belongs to the thing that is watched, not to a second one.
    let found = signals(&app, &kind).await;
    assert_eq!(found[0].0, "Mira was at the gate");
    assert_eq!(found[0].3.as_deref(), Some(watcher_source.as_str()));

    // "What I watch" shows one row for the visits, and that they arrive at
    // once; the stream is not a row of its own.
    let listed = watching::list(&app.state.db, &app.user_id, Utc::now())
        .await
        .unwrap();
    let items = listed["watching"][0]["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 3);
    assert!(items.iter().all(|item| item["id"] != live_source.as_str()));
    let visits = row(&app, &watcher_source).await;
    assert_eq!(visits["live"], "listening");
    assert_eq!(visits["arrives"], "polled");
    assert_eq!(visits["how_often"], "the moment something happens");
    assert_eq!(visits["every_seconds"], Value::Null);
    let german = watching::item(&app.state.db, &watcher_source, "de", Utc::now())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(german["how_often"], "sofort, wenn etwas passiert");
    // One that stands alone is its own row.
    let bell = row(&app, &gate.source(&app, &gate.urgent).await).await;
    assert_eq!(bell["arrives"], "live");
    assert_eq!(bell["state"], "watching");

    // While the stream is open the watcher rests: it looked once when the
    // stream opened, for what happened before, and is not due after that.
    until(SOON, "the watcher looked once", || async {
        gate.fixture.fake.calls_of(&gate.list_tool).await.len() == 1
    })
    .await;
    assert_eq!(
        watch::poll_due(&app.state, now + Duration::days(1))
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn a_need_for_fast_opens_the_stream_and_its_end_closes_it() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    tick(&app, now).await;
    // Only the visits matter here.
    stop(&app, &gate.source(&app, &gate.flapping).await).await;
    stop(&app, &gate.source(&app, &gate.urgent).await).await;
    tick(&app, now).await;
    assert!(
        app.state
            .capabilities
            .listened_containers()
            .await
            .is_empty()
    );

    ask_for_fast(&app, &gate, Some(now + Duration::hours(1))).await;
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;
    // The container is held for as long as core listens.
    assert_eq!(app.state.capabilities.listened_containers().await.len(), 1);
    assert_eq!(gate.fixture.fake.open_streams(&gate.live_tool).await, 1);

    // The need ends: the stream is closed and the container let go.
    tick(&app, now + Duration::hours(2)).await;
    assert_eq!(gate.fixture.fake.open_streams(&gate.live_tool).await, 0);
    assert!(
        app.state
            .capabilities
            .listened_containers()
            .await
            .is_empty()
    );
    assert!(app.state.proactive.listeners.running().await.is_empty());
    let live_source = gate.source(&app, &gate.live).await;
    assert_eq!(listen_state(&app, &live_source).await, None);
    let visits = row(&app, &gate.source(&app, &gate.watcher).await).await;
    assert_eq!(visits["live"], Value::Null);
    assert_ne!(visits["how_often"], "the moment something happens");
}

#[tokio::test]
async fn a_broken_stream_comes_back_without_losing_or_doubling_anything() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    tick(&app, now).await;
    ask_for_fast(&app, &gate, None).await;
    // The last run of the server left "open" behind; nothing is.
    sqlx::query("UPDATE sources SET listen_state = 'open' WHERE mode = 'listen'")
        .execute(&app.state.db)
        .await
        .unwrap();
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;
    let fake = &gate.fixture.fake;
    let kind = gate.fixture.kind(0);

    fake.send(
        &gate.live_tool,
        json!({ "visits": [visit("v-1", "Mira")], "newest": "v-1" }),
    )
    .await;
    until(SOON, "the first visit arrived", || async {
        signals(&app, &kind).await.len() == 1
    })
    .await;

    // The stream dies. What happened meanwhile is sent when it is opened
    // again — together with something that was already reported — and the
    // skill refuses the first two attempts.
    fake.on_next_open(
        &gate.live_tool,
        vec![json!({ "visits": [visit("v-1", "Mira"), visit("v-2", "Jonas")], "newest": "v-2" })],
    )
    .await;
    fake.refuse_streams(&gate.live_tool, 2).await;
    fake.kill_streams(&gate.live_tool).await;
    until(SOON, "the missed visit arrived", || async {
        signals(&app, &kind).await.len() == 2
    })
    .await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;

    // Listened to again from where the last stream stopped.
    let calls = fake.calls_of(&gate.live_tool).await;
    assert_eq!(calls.last().unwrap().args, json!({ "after": "v-1" }));
    // And it goes on.
    fake.send(
        &gate.live_tool,
        json!({ "visits": [visit("v-3", "Aylin")], "newest": "v-3" }),
    )
    .await;
    until(SOON, "the next visit arrived", || async {
        signals(&app, &kind).await.len() == 3
    })
    .await;
    let titles: Vec<String> = signals(&app, &kind)
        .await
        .into_iter()
        .map(|signal| signal.0)
        .collect();
    assert_eq!(
        titles,
        [
            "Aylin was at the gate",
            "Jonas was at the gate",
            "Mira was at the gate"
        ]
    );
    let live_source = gate.source(&app, &gate.live).await;
    let cursor: Option<String> = sqlx::query_scalar("SELECT cursor_json FROM sources WHERE id = ?")
        .bind(&live_source)
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&cursor.unwrap()).unwrap(),
        json!({ "after": "v-3" })
    );
    // Nothing is held twice for the one stream.
    assert_eq!(app.state.capabilities.listened_containers().await.len(), 1);
}

#[tokio::test]
async fn a_kind_that_coalesces_becomes_one_signal_however_often_it_fires() {
    let app = test_app().await;
    let gate = gate(&app).await;
    tick(&app, Utc::now()).await;
    // A listener that stands alone is listened to without anyone asking.
    opened(&app, &gate, &gate.flapping_tool, &gate.flapping).await;
    let window = gate.fixture.declared["signals"][1]["coalesce_s"]
        .as_i64()
        .unwrap();
    assert_eq!(window, 60);
    // Stay inside one window, whenever this runs.
    while Utc::now().timestamp() % window >= window - 3 {
        tokio::time::sleep(StdDuration::from_millis(200)).await;
    }

    for _ in 0..10 {
        gate.fixture
            .fake
            .send(
                &gate.flapping_tool,
                json!({ "items": [{ "zone": "hedge" }] }),
            )
            .await;
    }
    // Something else, so all ten are known to have been taken.
    gate.fixture
        .fake
        .send(
            &gate.flapping_tool,
            json!({ "items": [{ "zone": "drive" }] }),
        )
        .await;
    let kind = gate.fixture.kind(1);
    until(SOON, "the last one arrived", || async {
        signals(&app, &kind)
            .await
            .iter()
            .any(|signal| signal.0 == "Movement at the drive")
    })
    .await;
    let titles: Vec<String> = signals(&app, &kind)
        .await
        .into_iter()
        .map(|signal| signal.0)
        .collect();
    assert_eq!(titles, ["Movement at the drive", "Movement at the hedge"]);
}

#[tokio::test]
async fn a_kind_that_may_interrupt_is_looked_at_at_once_but_does_not_wake_the_user() {
    use crate::notifications::outbox::tests::pair_phone;
    use crate::notifications::relay::tests::RecordingRelay;
    use crate::proactive::tools::PROPOSE_CARD;

    let mut app = test_app().await;
    let relay = RecordingRelay::failing(0);
    app.state.push_relay = relay.clone();
    pair_phone(&app, "push-token").await;
    // It is two in the night for the user.
    set_local_hour(&app, 2).await;
    let gate = gate(&app).await;
    assert_eq!(gate.fixture.declared["signals"][2]["may_interrupt"], true);
    tick(&app, Utc::now()).await;
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;

    gate.fixture
        .fake
        .send(
            &gate.urgent_tool,
            json!({ "items": [{ "ring_id": "r-1", "who": "A courier" }] }),
        )
        .await;
    let kind = gate.fixture.kind(2);
    until(SOON, "the ring arrived", || async {
        signals(&app, &kind).await.len() == 1
    })
    .await;

    // The rules pass it on: the cheap model is not waited for, nor asked.
    crate::proactive::triage::run_tier0(&app.state.db, Utc::now())
        .await
        .unwrap();
    assert_eq!(signals(&app, &kind).await[0].1, "escalated");
    assert!(app.model.calls().await.is_empty());

    // The Selu thinks about it at once and finds it worth telling now. That
    // the skill said "may interrupt" does not get it past quiet hours:
    // whether to wake the user stays core's decision.
    age_signals(&app).await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({
                "title": "Someone is at the gate",
                "body_md": "A courier rings at the gate.",
                "why": "They are there right now.",
                "topic_key": "gate:ring",
                "importance": 80, "urgency": "now"
            }),
        )
        .await;
    crate::proactive::deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .unwrap();
    crate::notifications::outbox::drain(&app.state).await;
    let calls = app.model.calls().await;
    assert!(calls[0].text().contains("A courier rings at the gate"));
    let cards: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT decision, decision_note FROM cards")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        cards,
        [("digest".to_string(), Some("held: quiet hours".to_string()))]
    );
    assert!(relay.sent.lock().await.is_empty());
}

#[tokio::test]
async fn what_the_user_stopped_is_not_listened_to_and_has_no_container() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    tick(&app, now).await;
    ask_for_fast(&app, &gate, None).await;
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;
    let fake = &gate.fixture.fake;

    // The user stops everything from the gate.
    for decl_id in [&gate.watcher, &gate.flapping, &gate.urgent] {
        stop(&app, &gate.source(&app, decl_id).await).await;
    }
    tick(&app, now).await;
    for tool in [&gate.live_tool, &gate.flapping_tool, &gate.urgent_tool] {
        assert_eq!(fake.open_streams(tool).await, 0);
    }
    assert!(
        app.state
            .capabilities
            .listened_containers()
            .await
            .is_empty()
    );
    assert!(app.state.proactive.listeners.running().await.is_empty());
    // Nothing reaches core from there, and nothing asks it to.
    assert_eq!(
        fake.send(
            &gate.urgent_tool,
            json!({ "items": [{ "ring_id": "r-9", "who": "Nobody" }] })
        )
        .await,
        0
    );
    let calls_before = fake.calls().await.len();
    tick(&app, now + Duration::days(1)).await;
    watch::poll_due(&app.state, now + Duration::days(1))
        .await
        .unwrap();
    tokio::time::sleep(StdDuration::from_millis(100)).await;
    assert_eq!(fake.calls().await.len(), calls_before);
    let bell = row(&app, &gate.source(&app, &gate.urgent).await).await;
    assert_eq!(bell["state"], "stopped");
    assert_eq!(bell["live"], Value::Null);

    // Started again by the user, it is listened to again.
    change(
        &app,
        &gate.source(&app, &gate.urgent).await,
        SourceChange {
            stopped: Some(false),
            ..SourceChange::default()
        },
    )
    .await;
    tick(&app, now).await;
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;
    assert_eq!(fake.open_streams(&gate.live_tool).await, 0);
}

#[tokio::test]
async fn what_is_marked_only_on_my_machine_never_reaches_a_hosted_model() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    tick(&app, now).await;
    // The model of this test runs on someone else's servers.
    assert!(!crate::proactive::triage::private_readable(&app.state.db).await);
    let private = SourceChange {
        only_on_my_machine: Some(true),
        ..SourceChange::default()
    };
    change(&app, &gate.source(&app, &gate.watcher).await, private).await;
    change(&app, &gate.source(&app, &gate.urgent).await, private).await;
    ask_for_fast(&app, &gate, None).await;
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;

    gate.fixture
        .fake
        .send(
            &gate.live_tool,
            json!({ "visits": [visit("v-1", "Mira")], "newest": "v-1" }),
        )
        .await;
    gate.fixture
        .fake
        .send(
            &gate.urgent_tool,
            json!({ "items": [{ "ring_id": "r-1", "who": "A courier" }] }),
        )
        .await;
    let (visits, rings) = (gate.fixture.kind(0), gate.fixture.kind(2));
    until(SOON, "both arrived", || async {
        signals(&app, &visits).await.len() == 1 && signals(&app, &rings).await.len() == 1
    })
    .await;

    // Kept, unread — also the one whose kind may interrupt.
    crate::proactive::triage::run_tier0(&app.state.db, Utc::now())
        .await
        .unwrap();
    for kind in [&visits, &rings] {
        let found = signals(&app, kind).await;
        assert_eq!(found[0].2, "private");
        assert_eq!(found[0].1, "held");
    }
    age_signals(&app).await;
    assert!(
        crate::proactive::triage::users_ready_for_tier1(&app.state.db, Utc::now())
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        crate::proactive::deliberate::run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(app.model.calls().await.is_empty());
}

#[tokio::test]
async fn when_as_many_as_allowed_are_open_the_rest_wait_and_the_timer_covers() {
    let app = test_app().await;
    let gate = gate(&app).await;
    let now = Utc::now();
    assert_eq!(ceiling(&app.state).await, DEFAULT_CEILING);
    assert_eq!(app.state.proactive.listeners.ceiling_reached(), None);
    sqlx::query("INSERT OR REPLACE INTO instance_meta (key, value) VALUES (?, '0')")
        .bind(MAX_HELD_SETTING)
        .execute(&app.state.db)
        .await
        .unwrap();
    tick(&app, now).await;
    ask_for_fast(&app, &gate, None).await;
    tick(&app, now).await;

    // Wanted, but nothing may be held: it waits, and says so.
    let live_source = gate.source(&app, &gate.live).await;
    assert_eq!(
        listen_state(&app, &live_source).await.as_deref(),
        Some(states::WAITING)
    );
    assert_eq!(gate.fixture.fake.open_streams(&gate.live_tool).await, 0);
    assert!(
        app.state
            .capabilities
            .listened_containers()
            .await
            .is_empty()
    );
    // It is the ceiling that stops it, and that is what is said: one
    // container was wanted, none may be held.
    assert_eq!(
        app.state.proactive.listeners.ceiling_reached(),
        Some((1, 0))
    );
    let watcher_source = gate.source(&app, &gate.watcher).await;
    let visits = row(&app, &watcher_source).await;
    assert_eq!(visits["live"], "waiting");
    assert_eq!(visits["pace"], "fast");
    assert_eq!(visits["every_seconds"], 120);
    // The watcher keeps looking on its timer.
    assert_eq!(watch::poll_due(&app.state, now).await.unwrap(), 1);

    // Room again: opened with the next pass.
    sqlx::query("UPDATE instance_meta SET value = '1' WHERE key = ?")
        .bind(MAX_HELD_SETTING)
        .execute(&app.state.db)
        .await
        .unwrap();
    tick(&app, now).await;
    opened(&app, &gate, &gate.live_tool, &gate.live).await;
    // All three share the user's one container of this skill.
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;
    assert_eq!(app.state.capabilities.listened_containers().await.len(), 1);
    assert_eq!(app.state.proactive.listeners.ceiling_reached(), None);
}

#[tokio::test]
async fn as_many_containers_are_held_as_people_and_skills_want_up_to_the_ceiling() {
    let app = test_app().await;
    // Nothing set anywhere: the ceiling is the default, far above the old
    // fixed eight.
    assert_eq!(ceiling(&app.state).await, 32);
    // What the settings file says is used …
    let mut configured = app.state.clone();
    let mut config = (*configured.config).clone();
    config.listeners_max = Some(12);
    configured.config = std::sync::Arc::new(config);
    assert_eq!(ceiling(&configured).await, 12);
    // … unless this instance was told otherwise.
    sqlx::query("INSERT OR REPLACE INTO instance_meta (key, value) VALUES (?, '20')")
        .bind(MAX_HELD_SETTING)
        .execute(&app.state.db)
        .await
        .unwrap();
    assert_eq!(ceiling(&configured).await, 20);

    // Six people with two skills each want twelve containers, and get them.
    let want = |source: usize, container: String| Wanted {
        source_id: format!("source-{source}"),
        container,
    };
    let wanted: Vec<Wanted> = (0..6)
        .flat_map(|person| {
            ["mail", "chat"]
                .into_iter()
                .enumerate()
                .map(move |(skill, name)| {
                    want(person * 2 + skill, format!("skill:{name}|person-{person}"))
                })
        })
        .collect();
    assert_eq!(containers_needed(&wanted), 12);
    let (open, waiting) = admit(wanted.clone(), ceiling(&configured).await);
    assert_eq!(open.len(), 12);
    assert!(waiting.is_empty());
    // Under a ceiling of eight, four of them wait.
    let (open, waiting) = admit(wanted, 8);
    assert_eq!((open.len(), waiting.len()), (8, 4));
}

#[test]
fn listeners_are_admitted_in_order_until_the_containers_are_used_up() {
    let want = |source: &str, container: &str| Wanted {
        source_id: source.to_string(),
        container: container.to_string(),
    };
    let wanted = vec![
        want("a", "one"),
        want("b", "two"),
        want("c", "three"),
        // Shares a container that is already held: costs nothing more.
        want("d", "one"),
    ];
    let (open, waiting) = admit(wanted.clone(), 2);
    assert_eq!(open, ["a", "b", "d"]);
    assert_eq!(waiting, ["c"]);
    let (open, waiting) = admit(wanted, 0);
    assert!(open.is_empty());
    assert_eq!(waiting.len(), 4);
}

#[test]
fn the_pause_between_attempts_grows_and_stops_growing() {
    let listeners = Listeners::default();
    assert_eq!(listeners.pause(1), StdDuration::from_secs(1));
    assert_eq!(listeners.pause(2), StdDuration::from_secs(2));
    assert_eq!(listeners.pause(5), StdDuration::from_secs(16));
    assert_eq!(listeners.pause(12), MAX_PAUSE);
    assert_eq!(listeners.pause(400), MAX_PAUSE);
}

/// The containers Docker runs from an image right now.
fn running_containers(image: &str) -> Vec<String> {
    let listed = std::process::Command::new("docker")
        .args(["ps", "-q", "--filter"])
        .arg(format!("ancestor={image}"))
        .output()
        .expect("docker ps");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn copy_dir(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// Record the package and its image as a finished installation would, so
/// the runner starts its container.
async fn register_package(app: &TestApp, skill_id: &str, package: &str, image: &str) {
    let inspected = std::process::Command::new("docker")
        .args(["image", "inspect", image, "--format", "{{.Id}} {{.Size}}"])
        .output()
        .expect("docker image inspect");
    assert!(
        inspected.status.success(),
        "the image is not on this machine"
    );
    let text = String::from_utf8_lossy(&inspected.stdout)
        .trim()
        .to_string();
    let (image_id, size) = text.split_once(' ').unwrap();
    let db = &app.state.db;
    // The active package is the copy among the installed ones.
    let active = std::path::Path::new(&app.state.config.installed_agents_dir).join(skill_id);
    copy_dir(std::path::Path::new(package), &active);
    sqlx::query(
        "INSERT INTO agent_package_revisions (id, agent_id, version, package_path, state)
         VALUES ('check-rev', ?, '0.0.0', ?, 'current')",
    )
    .bind(skill_id)
    .bind(active.to_string_lossy().to_string())
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT OR REPLACE INTO managed_docker_images (image_id, size_bytes, display_name) VALUES (?, ?, ?)",
    )
    .bind(image_id)
    .bind(size.parse::<i64>().unwrap())
    .bind(image)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO managed_docker_image_refs (id, agent_revision_id, image_id, image_ref)
         VALUES ('check-ref', 'check-rev', ?, ?)",
    )
    .bind(image_id)
    .bind(image)
    .execute(db)
    .await
    .unwrap();
}

/// The same with a real container, run by hand:
///
/// ```text
/// SELU_LISTEN_CHECK_SKILL=<skill package> cargo test -p selu-orchestrator -- --ignored a_real_container
/// ```
///
/// The package's first listener must stand alone and report something
/// every few seconds without being set up. Everything else is read from it.
#[tokio::test]
#[ignore = "needs Docker and a skill package, named in SELU_LISTEN_CHECK_SKILL"]
async fn a_real_container_is_held_while_core_listens_and_stopped_afterwards() {
    let package = std::env::var("SELU_LISTEN_CHECK_SKILL").expect("SELU_LISTEN_CHECK_SKILL");
    let app = test_app().await;
    let fixture = install_fixture(&app, &package).await;
    app.state
        .capabilities
        .detach_stand_in(&fixture.capability_id)
        .await;
    fixture.set_up(&app).await;
    let image = app.state.skills.load()[&fixture.skill_id].capability_manifests
        [&fixture.capability_id]
        .image
        .clone();
    assert!(
        running_containers(&image).is_empty(),
        "start with none running"
    );
    register_package(&app, &fixture.skill_id, &package, &image).await;
    let listener = fixture.text("/listeners/0/id");
    let emits = fixture.text("/listeners/0/emits");
    let kind = format!("{}.{emits}", fixture.provider_id);
    let long = StdDuration::from_secs(90);

    let started = Instant::now();
    tick(&app, Utc::now()).await;
    let source_id = fixture.source_id(&app, &listener).await.unwrap();
    until(long, "the first thing arrived", || async {
        !signals(&app, &kind).await.is_empty()
    })
    .await;
    println!(
        "first signal after {:?} (container start included)",
        started.elapsed()
    );
    assert_eq!(
        listen_state(&app, &source_id).await.as_deref(),
        Some(states::OPEN)
    );
    let held = running_containers(&image);
    assert_eq!(held.len(), 1);
    assert_eq!(app.state.capabilities.listened_containers().await.len(), 1);

    // The container is killed: core starts another and listens again.
    let killed = std::process::Command::new("docker")
        .args(["kill", &held[0]])
        .output()
        .expect("docker kill");
    assert!(killed.status.success());
    let before = signals(&app, &kind).await.len();
    let broke = Instant::now();
    until(long, "listening again in a new container", || async {
        let now_running = running_containers(&image);
        now_running.len() == 1 && now_running != held && signals(&app, &kind).await.len() > before
    })
    .await;
    println!("back {:?} after the container was killed", broke.elapsed());

    // The user stops it: no stream, no container.
    stop(&app, &source_id).await;
    tick(&app, Utc::now()).await;
    assert!(
        app.state
            .capabilities
            .listened_containers()
            .await
            .is_empty()
    );
    until(long, "the container is gone", || async {
        running_containers(&image).is_empty()
    })
    .await;
    let settled = signals(&app, &kind).await.len();
    tokio::time::sleep(StdDuration::from_secs(5)).await;
    assert_eq!(signals(&app, &kind).await.len(), settled);
    println!("{settled} signals in all; nothing left running");
}

/// Whoever runs the server can read from its log that a stream is open,
/// that something arrived on it and how much — never what.
#[tokio::test]
async fn the_log_says_when_a_stream_opens_and_how_much_it_brought_never_what() {
    use crate::proactive::test_support::CapturedLog;

    let app = test_app().await;
    let gate = gate(&app).await;
    let (log, _guard) = CapturedLog::start();
    tick(&app, Utc::now()).await;
    opened(&app, &gate, &gate.urgent_tool, &gate.urgent).await;
    let source_id = gate.source(&app, &gate.urgent).await;
    let listener = format!("listener={}", gate.urgent);
    let open = log.lines_with(&["Listening: the stream is open", &source_id, &listener]);
    assert_eq!(open.len(), 1, "{}", log.text());
    assert!(open[0].contains(&format!("provider={}", gate.fixture.provider_id)));

    gate.fixture
        .fake
        .send(
            &gate.urgent_tool,
            json!({ "items": [
                { "ring_id": "r-1", "who": "Mirabelle Quince" },
                { "ring_id": "r-2", "who": "Zanzibar Couriers" }
            ]}),
        )
        .await;
    let kind = gate.fixture.kind(2);
    until(SOON, "both rings arrived", || async {
        signals(&app, &kind).await.len() == 2
    })
    .await;
    until(SOON, "the log says so", || async {
        !log.lines_with(&["Listening: something new arrived"])
            .is_empty()
    })
    .await;
    let arrived = log.lines_with(&["Listening: something new arrived", &source_id, &listener]);
    assert_eq!(arrived.len(), 1, "{}", log.text());
    assert!(arrived[0].contains("new=2"), "{}", arrived[0]);

    // A stream that breaks says why, as a code.
    gate.fixture.fake.kill_streams(&gate.urgent_tool).await;
    until(SOON, "the break is in the log", || async {
        !log.lines_with(&["Listening: the stream ended", &source_id, "stream_ended"])
            .is_empty()
    })
    .await;

    let text = log.text();
    for private in ["Mirabelle", "Quince", "Zanzibar"] {
        assert!(!text.contains(private), "{private} is in the log");
    }
}
