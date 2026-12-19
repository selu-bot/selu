//! One container per person and the private store, without Docker: a
//! fixture skill that keeps a link per person, answered by an in-process
//! stand-in. Where a real engine would start, stop or remove something in
//! Docker, the engine's probe says what it would have done. Every name of
//! the fixture is read from its own files.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use super::manifest::CapabilityManifest;
use super::runner::{person_container_name, store_volume_name};
use super::*;
use crate::proactive::test_support::{Fixture, TestApp, install_fixture, test_app};

struct Linked {
    fixture: Fixture,
    manifests: HashMap<String, CapabilityManifest>,
    list_tool: String,
    live_tool: String,
}

async fn linked(app: &TestApp) -> Linked {
    let fixture = install_fixture(app, "keeps-a-link").await;
    let manifest = app
        .state
        .skills
        .load()
        .get(&fixture.skill_id)
        .unwrap()
        .capability_manifests[&fixture.capability_id]
        .clone();
    assert!(manifest.is_per_person() && manifest.store.enabled);
    let linked = Linked {
        manifests: HashMap::from([(manifest.id.clone(), manifest)]),
        list_tool: fixture.text("/watchers/0/tool"),
        live_tool: fixture.text("/listeners/0/tool"),
        fixture,
    };
    linked
        .fixture
        .fake
        .respond(&linked.list_tool, json!({ "letters": [] }))
        .await;
    linked
}

async fn person(app: &TestApp, id: &str) -> String {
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
    link(app, id).await;
    id.to_string()
}

/// The person has gone through the connect step of everything installed
/// that has one.
async fn link(app: &TestApp, user_id: &str) {
    for skill in app.state.skills.load().values() {
        for manifest in skill.capability_manifests.values() {
            if manifest.connect.is_some() {
                crate::permissions::connection::mark_connected(
                    &app.state.db,
                    user_id,
                    &manifest.id,
                    None,
                )
                .await
                .unwrap();
            }
        }
    }
}

impl Linked {
    /// A call from a conversation.
    async fn in_chat(&self, app: &TestApp, user_id: &str, thread_id: &str) -> Result<String> {
        app.state
            .capabilities
            .invoke(
                &self.manifests,
                &format!("{}__{}", self.fixture.capability_id, self.list_tool),
                json!({}),
                thread_id,
                user_id,
                &self.fixture.skill_id,
                &app.state.credentials,
                &app.state.db,
            )
            .await
    }

    /// A poll core makes on its own.
    async fn poll(&self, app: &TestApp, user_id: &str, keep_warm: bool) -> Result<String> {
        app.state
            .capabilities
            .invoke_unattended(
                &self.manifests,
                &self.fixture.capability_id,
                &self.list_tool,
                json!({}),
                user_id,
                &self.fixture.skill_id,
                &app.state.credentials,
                &app.state.db,
                keep_warm,
            )
            .await
    }

    async fn listen(&self, app: &TestApp, user_id: &str) -> OpenListener {
        app.state
            .capabilities
            .open_listener(
                &self.manifests,
                &self.fixture.capability_id,
                &self.live_tool,
                json!({}),
                user_id,
                &self.fixture.skill_id,
                &app.state.credentials,
                &app.state.db,
            )
            .await
            .unwrap()
    }

    fn key_of(&self, user_id: &str) -> String {
        person_key(user_id, &self.fixture.capability_id)
    }

    /// The store key the stand-in was last handed.
    async fn last_key(&self) -> Value {
        self.fixture.fake.calls().await.last().unwrap().context["store"]["key"].clone()
    }
}

fn starts(app: &TestApp) -> Vec<String> {
    app.state.capabilities.probe(|probe| probe.starts.clone())
}

fn running(app: &TestApp) -> HashSet<String> {
    app.state.capabilities.probe(|probe| probe.running.clone())
}

#[tokio::test]
async fn chat_watch_and_listener_of_one_person_all_reach_their_one_container() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let anna = person(&app, "anna").await;
    let ben = person(&app, "ben").await;

    // Two conversations, a poll and a stream: one container.
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    linked.in_chat(&app, &anna, "thread-2").await.unwrap();
    linked.poll(&app, &anna, false).await.unwrap();
    let stream = linked.listen(&app, &anna).await;
    assert_eq!(stream.container, linked.key_of(&anna));
    assert_eq!(starts(&app), [linked.key_of(&anna)]);
    // A poll that found the container running leaves it running.
    assert!(running(&app).contains(&linked.key_of(&anna)));

    // Someone else has their own, and only that one.
    linked.in_chat(&app, &ben, "thread-3").await.unwrap();
    linked.poll(&app, &ben, true).await.unwrap();
    assert_eq!(starts(&app), [linked.key_of(&anna), linked.key_of(&ben)]);
    assert_ne!(linked.key_of(&anna), linked.key_of(&ben));

    // The stream ends: a person's container goes on for what they ask next,
    // and the reaper takes it once it has sat unused.
    drop(stream.chunks);
    app.state
        .capabilities
        .close_listener(&stream.container)
        .await;
    assert!(running(&app).contains(&linked.key_of(&anna)));
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    assert_eq!(starts(&app).len(), 2);
}

#[tokio::test]
async fn however_many_ask_at_once_a_person_never_has_two_containers() {
    let app = test_app().await;
    let linked = std::sync::Arc::new(linked(&app).await);
    let anna = person(&app, "anna").await;
    let app = std::sync::Arc::new(app);

    // Twelve conversations, six polls and a stream, all at the same moment
    // and with nothing running yet.
    let mut asking = Vec::new();
    for index in 0..18 {
        let (app, linked, anna) = (app.clone(), linked.clone(), anna.clone());
        asking.push(tokio::spawn(async move {
            if index % 3 == 0 {
                linked.poll(&app, &anna, index % 2 == 0).await.unwrap();
            } else {
                linked
                    .in_chat(&app, &anna, &format!("thread-{index}"))
                    .await
                    .unwrap();
            }
        }));
    }
    let stream = linked.listen(&app, &anna).await;
    for asked in asking {
        asked.await.unwrap();
    }
    assert_eq!(
        starts(&app),
        [linked.key_of(&anna)],
        "one start, whoever came first"
    );
    drop(stream);

    // The skill is updated: the container is stopped, and what asks next —
    // again all at once — starts exactly one again.
    app.state
        .capabilities
        .close_capability(&linked.fixture.capability_id)
        .await;
    assert!(running(&app).is_empty());
    let mut asking = Vec::new();
    for index in 0..8 {
        let (app, linked, anna) = (app.clone(), linked.clone(), anna.clone());
        asking.push(tokio::spawn(async move {
            linked
                .in_chat(&app, &anna, &format!("again-{index}"))
                .await
                .unwrap();
        }));
    }
    for asked in asking {
        asked.await.unwrap();
    }
    assert_eq!(starts(&app), [linked.key_of(&anna), linked.key_of(&anna)]);
    assert_eq!(running(&app), HashSet::from([linked.key_of(&anna)]));
}

#[test]
fn docker_itself_is_given_one_name_per_person_and_one_volume_per_person() {
    // The same person and capability: the same name, every time, so a
    // second container cannot be created beside the first.
    let name = person_container_name("instance-1", "anna", "cap");
    assert_eq!(name, person_container_name("instance-1", "anna", "cap"));
    assert!(name.starts_with("selu-cap-cap-p"), "{name}");
    assert_ne!(name, person_container_name("instance-1", "ben", "cap"));
    assert_ne!(name, person_container_name("instance-1", "anna", "other"));
    // Another Selu on the same Docker has its own.
    assert_ne!(name, person_container_name("instance-2", "anna", "cap"));
    // Who it is cannot be read from the name.
    assert!(!name.contains("anna"));

    assert_eq!(store_volume_name("anna", "cap"), "selu-store-anna-cap");
    assert_ne!(
        store_volume_name("anna", "cap"),
        store_volume_name("ben", "cap")
    );
    assert_ne!(
        store_volume_name("anna", "cap"),
        store_volume_name("anna", "other")
    );
    assert_eq!(
        store_volume_name("odd id/with:chars", "cap"),
        "selu-store-odd_id_with_chars-cap"
    );
}

#[tokio::test]
async fn the_keys_of_per_person_containers_never_mix_people_or_conversations() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let manifest = &linked.manifests[&linked.fixture.capability_id];
    let key = |thread: &str, user: Option<&str>| container_key(manifest, thread, user);
    assert_eq!(key("thread-a", Some("anna")), key("thread-b", Some("anna")));
    assert_eq!(
        key("thread-a", Some("anna")),
        key(&unattended_scope("anna"), Some("anna"))
    );
    assert_ne!(key("thread-a", Some("anna")), key("thread-a", Some("ben")));
    // What core runs for nobody is nobody's container.
    assert_eq!(
        key("discovery-1", None),
        exclusive_key("discovery-1", &manifest.id)
    );
    // The idle limit is the one the skill declared, and the capability is
    // read back from the key whatever the person is called.
    let odd = person_key("an::odd::id", &manifest.id);
    assert_eq!(pooled_capability_of(&odd), Some(manifest.id.as_str()));
    assert_eq!(
        idle_limit(&odd, &linked.manifests),
        Duration::from_secs(600)
    );
}

#[tokio::test]
async fn every_person_is_handed_their_own_key_and_nobody_elses() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let anna = person(&app, "anna").await;
    let ben = person(&app, "ben").await;
    let key_for = |user: &'static str| {
        let (db, credentials, capability) = (
            app.state.db.clone(),
            app.state.credentials.clone(),
            linked.fixture.capability_id.clone(),
        );
        async move {
            let store = skill_store::get(&db, user, &capability)
                .await
                .unwrap()
                .unwrap();
            json!(skill_store::key(&credentials, &store).unwrap())
        }
    };

    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    let annas = linked.last_key().await;
    assert_eq!(annas, key_for("anna").await);
    linked.poll(&app, &ben, true).await.unwrap();
    let bens = linked.last_key().await;
    assert_eq!(bens, key_for("ben").await);
    assert_ne!(annas, bens);

    // The stream of each carries their own as well, and where the store is.
    let stream = linked.listen(&app, &anna).await;
    let opened = linked.fixture.fake.calls().await.last().unwrap().clone();
    assert_eq!(opened.tool, linked.live_tool);
    assert_eq!(opened.context["store"]["key"], annas);
    assert_eq!(opened.context["store"]["path"], "/store");
    drop(stream);

    // The key is not a credential: it is not among what the form gave.
    for call in linked.fixture.fake.calls().await {
        assert!(!call.config.to_string().contains(annas.as_str().unwrap()));
        assert!(!call.config.to_string().contains(bens.as_str().unwrap()));
    }

    // What core runs for nobody is handed no key at all, and a skill that
    // asked for no store is told nothing.
    app.state
        .capabilities
        .invoke_direct(
            &linked.fixture.skill_id,
            &linked.manifests,
            &linked.fixture.capability_id,
            &linked.list_tool,
            json!({}),
            json!({}),
            "discovery-1",
            "discovery-1",
        )
        .await
        .unwrap();
    assert_eq!(
        linked.fixture.fake.calls().await.last().unwrap().context,
        Value::Null
    );
    let plain = install_fixture(&app, "ledger").await;
    plain.set_up(&app).await;
    let tool = plain.text("/watchers/0/tool");
    plain.fake.respond(&tool, json!({ "bookings": [] })).await;
    let manifest = app
        .state
        .skills
        .load()
        .get(&plain.skill_id)
        .unwrap()
        .capability_manifests[&plain.capability_id]
        .clone();
    app.state
        .capabilities
        .invoke_unattended(
            &HashMap::from([(manifest.id.clone(), manifest)]),
            &plain.capability_id,
            &tool,
            json!({}),
            &app.user_id,
            &plain.skill_id,
            &app.state.credentials,
            &app.state.db,
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        plain.fake.calls().await.last().unwrap().context,
        Value::Null
    );
    let stores: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM skill_stores")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(stores, 2, "one for each person of the skill that keeps one");
}

#[tokio::test]
async fn wiping_a_store_stops_that_persons_container_and_leaves_everyone_elses() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let anna = person(&app, "anna").await;
    let ben = person(&app, "ben").await;
    let capability = linked.fixture.capability_id.clone();
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    let before = linked.last_key().await;
    linked.in_chat(&app, &ben, "thread-2").await.unwrap();
    let bens = linked.last_key().await;

    assert!(
        app.state
            .capabilities
            .wipe_store(&app.state.db, &anna, &capability)
            .await
            .unwrap()
    );
    assert_eq!(
        app.state.capabilities.probe(|probe| probe.wiped.clone()),
        [store_volume_name(&anna, &capability)]
    );
    assert_eq!(running(&app), HashSet::from([linked.key_of(&ben)]));
    assert!(
        skill_store::get(&app.state.db, &anna, &capability)
            .await
            .unwrap()
            .is_none()
    );
    // Ben's is untouched, key and all.
    linked.in_chat(&app, &ben, "thread-2").await.unwrap();
    assert_eq!(linked.last_key().await, bens);
    // What Anna's skill keeps from here on has another key: the old store
    // could not be read with it even if it were still somewhere.
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    assert_ne!(linked.last_key().await, before);

    // Docker is away: the store stays marked and nothing of Anna's may use
    // it — not a new container, not a call — until it is really gone.
    app.state
        .capabilities
        .probe(|probe| probe.wipes_fail = true);
    assert!(
        !app.state
            .capabilities
            .wipe_store(&app.state.db, &anna, &capability)
            .await
            .unwrap()
    );
    assert!(!running(&app).contains(&linked.key_of(&anna)));
    let calls = linked.fixture.fake.calls().await.len();
    let refused = linked.in_chat(&app, &anna, "thread-1").await.unwrap_err();
    assert_eq!(failure::stage_of(&refused), Some(failure::CallStage::Start));
    assert!(linked.poll(&app, &anna, false).await.is_err());
    assert_eq!(linked.fixture.fake.calls().await.len(), calls);
    assert!(!running(&app).contains(&linked.key_of(&anna)));
    linked.in_chat(&app, &ben, "thread-2").await.unwrap();

    // The reaper's next round, with Docker back, removes it.
    app.state
        .capabilities
        .probe(|probe| probe.wipes_fail = false);
    app.state
        .capabilities
        .finish_store_wipes(&app.state.db)
        .await;
    assert_eq!(app.state.capabilities.probe(|probe| probe.wiped.len()), 2);
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
}

#[tokio::test]
async fn losing_the_skill_or_the_account_wipes_what_the_skill_kept() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let anna = person(&app, "anna").await;
    let ben = person(&app, "ben").await;
    let capability = linked.fixture.capability_id.clone();
    linked.in_chat(&app, &anna, "thread-1").await.unwrap();
    linked.in_chat(&app, &ben, "thread-2").await.unwrap();
    let skill = app
        .state
        .skills
        .load()
        .get(&linked.fixture.skill_id)
        .unwrap()
        .clone();

    // The skill is taken from Anna: her store goes at once, Ben's stays.
    let change = crate::agents::access::set_for_person(
        &app.state.db,
        &linked.fixture.skill_id,
        &anna,
        false,
    )
    .await
    .unwrap();
    assert_eq!(change.taken, [anna.clone()]);
    crate::agents::access::follow(&app.state, &skill, &change)
        .await
        .unwrap();
    assert_eq!(
        app.state.capabilities.probe(|probe| probe.wiped.clone()),
        [store_volume_name(&anna, &capability)]
    );
    assert_eq!(running(&app), HashSet::from([linked.key_of(&ben)]));

    // Ben's account is deleted: his store is marked at once and removed
    // with the reaper's next round.
    sqlx::query("UPDATE users SET is_admin = 1 WHERE id = ?")
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    crate::services::accounts::delete_user(&app.state.db, &app.user_id, &ben)
        .await
        .unwrap();
    assert!(
        skill_store::get(&app.state.db, &ben, &capability)
            .await
            .unwrap()
            .unwrap()
            .is_wiping()
    );
    app.state
        .capabilities
        .finish_store_wipes(&app.state.db)
        .await;
    assert_eq!(
        app.state.capabilities.probe(|probe| probe.wiped.clone()),
        [
            store_volume_name(&anna, &capability),
            store_volume_name(&ben, &capability)
        ]
    );
    assert!(running(&app).is_empty());
}

#[tokio::test]
async fn a_call_that_is_not_a_read_is_made_exactly_once_whatever_its_error_says() {
    let app = test_app().await;
    let linked = linked(&app).await;
    let anna = person(&app, "anna").await;
    let sends = linked.manifests[&linked.fixture.capability_id]
        .tools
        .iter()
        .find(|tool| tool.risk.as_deref().is_some_and(|risk| risk != "read"))
        .expect("the fixture has a tool that does more than read")
        .name
        .clone();
    let send = |thread: &'static str| {
        let (app, linked, anna, sends) = (&app, &linked, &anna, &sends);
        async move {
            app.state
                .capabilities
                .invoke(
                    &linked.manifests,
                    &format!("{}__{}", linked.fixture.capability_id, sends),
                    json!({ "to": "mara", "text": "Hello" }),
                    thread,
                    anna,
                    &linked.fixture.skill_id,
                    &app.state.credentials,
                    &app.state.db,
                )
                .await
        }
    };
    // Her container is up and holds her link: a stream is open on it.
    let stream = linked.listen(&app, &anna).await;
    assert_eq!(starts(&app), [linked.key_of(&anna)]);

    // The tool answers with an error in every wording that used to be
    // taken for a crashed container.
    for said in [
        "not connected",
        "connection lost",
        "could not connect to the other side",
        "transport error while sending",
    ] {
        let before = linked.fixture.fake.calls_of(&sends).await.len();
        linked.fixture.fake.fail_next_saying(&sends, said).await;
        let failed = send("thread-1").await.unwrap_err();
        assert!(failed.to_string().contains(said), "{failed}");
        assert_eq!(
            failure::stage_of(&failed),
            Some(failure::CallStage::ToolError)
        );
        // Made once — not a second time on a fresh container.
        assert_eq!(
            linked.fixture.fake.calls_of(&sends).await.len(),
            before + 1,
            "{said}"
        );
        // And her container was neither stopped nor started again.
        assert_eq!(starts(&app), [linked.key_of(&anna)], "{said}");
        assert!(running(&app).contains(&linked.key_of(&anna)), "{said}");
    }
    // The same for a read: what a tool says is never a lost container.
    let before = linked.fixture.fake.calls_of(&linked.list_tool).await.len();
    linked
        .fixture
        .fake
        .fail_next_saying(&linked.list_tool, "not connected")
        .await;
    assert!(linked.in_chat(&app, &anna, "thread-1").await.is_err());
    assert_eq!(
        linked.fixture.fake.calls_of(&linked.list_tool).await.len(),
        before + 1
    );
    assert_eq!(starts(&app), [linked.key_of(&anna)]);
    // The stream that was open is still open on the same container.
    assert_eq!(stream.container, linked.key_of(&anna));
    assert_eq!(linked.fixture.fake.open_streams(&linked.live_tool).await, 1);
}
