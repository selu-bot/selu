use std::sync::Arc;

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::*;
use crate::devices::commands::{CommandHub, EVENT, Listening, results_arrived, tests::pair_phone};
use crate::devices::reach::Recording;
use crate::llm::provider::LlmResponse;
use crate::permissions::tool_policy::{ToolPolicy, set_policies};
use crate::proactive::test_support::{Fixture, TestApp, chat, install_fixture, test_app};
use crate::providers::contract::Origin;
use crate::providers::registry;

/// A connector core has never heard of: it fills `event`, serves three of
/// its verbs and one of `person`, and has a tool of its own.
fn connector() -> Value {
    json!({
        "contract": 1, "id": "almanac", "label": { "en": "Almanac", "de": "Almanach" },
        "context": [ { "id": "days", "concept": "event", "sync": "almanac",
            "map": { "id": "$.id", "title": "$.title", "starts_at": "$.start", "ends_at": "$.end" } } ],
        "serves": [
            { "verb": "event.create", "command": "almanac.create", "risk": "write" },
            { "verb": "event.update", "command": "almanac.update", "risk": "write" },
            { "verb": "event.delete", "command": "almanac.delete", "risk": "destructive" },
            { "verb": "person.contact_details", "command": "almanac.look_up", "risk": "read" },
            { "verb": "thing.set", "command": "almanac.switch", "risk": "write",
              "wording": [
                { "when": { "state.on": true },
                  "do": { "en": "Switch on {{title}}", "de": "{{title}} einschalten" },
                  "done": { "en": "Switched on {{title}}", "de": "{{title}} eingeschaltet" } },
                { "when": { "state.on": false },
                  "do": { "en": "Switch off {{title}}", "de": "{{title}} ausschalten" },
                  "done": { "en": "Switched off {{title}}", "de": "{{title}} ausgeschaltet" } }
              ] },
            { "verb": "thing.run_scene", "command": "almanac.scene", "risk": "write" }
        ],
        "tools": [ { "name": "bookmark", "description": "Put a bookmark on a day.",
                     "command": "almanac.bookmark", "risk": "write",
                     "wording": { "do": { "en": "Bookmark {{day}}", "de": "Lesezeichen bei {{day}} setzen" },
                                  "done": { "en": "Bookmarked {{day}}", "de": "Lesezeichen bei {{day}} gesetzt" } },
                     "input_schema": { "type": "object", "properties": { "day": { "type": "string" } } } } ]
    })
}

pub(crate) const PHONE: &str = "device:almanac";

/// A user with a phone that offers the connector, a short wait and a
/// recording stand-in for the push side. Every command of the connector is
/// allowed, as the user would have set it.
pub(crate) async fn app_with_phone() -> (TestApp, String) {
    let mut app = test_app().await;
    app.state.commands = CommandHub::new(
        Arc::new(Recording::default()),
        app.state.conversation_events.clone(),
    );
    app.state.commands.wait = std::time::Duration::from_millis(200);
    registry::store_declaration(&app.state.db, Origin::Device, &connector())
        .await
        .unwrap()
        .unwrap();
    let device_id = pair_phone(&app.state.db, &app.user_id, json!({ "almanac": "full" })).await;
    let allowed: Vec<(String, String, ToolPolicy)> = [
        "create", "update", "delete", "look_up", "bookmark", "switch",
    ]
    .iter()
    .map(|verb| (PHONE.to_string(), verb.to_string(), ToolPolicy::Allow))
    .collect();
    set_policies(&app.state.db, &app.user_id, &allowed)
        .await
        .unwrap();
    (app, device_id)
}

/// The phone's app, open: it does what it is handed and says so. Returns
/// what it was handed. Dropping what is returned first closes the app.
pub(crate) struct OpenPhone {
    _listening: Listening,
    app: tokio::task::JoinHandle<()>,
    /// What is on the phone because it was asked to create it.
    pub(crate) things: Arc<Mutex<Vec<String>>>,
}

impl Drop for OpenPhone {
    fn drop(&mut self) {
        self.app.abort();
    }
}

pub(crate) fn open_phone(app: &TestApp, device_id: &str) -> (OpenPhone, Arc<Mutex<Vec<Value>>>) {
    let state = app.state.clone();
    let listening = state.commands.listen(device_id);
    let handed = Arc::new(Mutex::new(Vec::new()));
    let things = Arc::new(Mutex::new(Vec::<String>::new()));
    let mut events = state.conversation_events.subscribe();
    let (user_id, device_id, seen) = (app.user_id.clone(), device_id.to_string(), handed.clone());
    let on_phone = things.clone();
    let app = tokio::spawn(async move {
        while let Ok(event) = events.recv().await {
            if event.event_type != EVENT {
                continue;
            }
            let command = event.payload["command"].clone();
            seen.lock().await.push(command.clone());
            // What it creates it can take back, and says how; what it is
            // asked to delete is gone afterwards.
            let action = command["action"].as_str().unwrap_or_default();
            let (connector, verb) = action.split_once('.').unwrap_or((action, ""));
            let mut done = json!({ "command_id": command["id"], "state": "done",
                                   "result": { "identifier": "made-1" } });
            match verb {
                "create" => {
                    on_phone.lock().await.push("made-1".to_string());
                    done["undo"] = json!({ "action": format!("{connector}.delete"),
                                           "args": { "identifier": "made-1" } });
                }
                "delete" => {
                    let gone = command["args"]["identifier"].as_str().unwrap_or_default();
                    on_phone.lock().await.retain(|thing| thing != gone);
                }
                _ => {}
            }
            let result = json!([done]);
            results_arrived(
                &state.db,
                &state.commands,
                &user_id,
                &device_id,
                result.as_array().unwrap(),
                chrono::Utc::now(),
            )
            .await
            .unwrap();
        }
    });
    (
        OpenPhone {
            _listening: listening,
            app,
            things,
        },
        handed,
    )
}

/// The name of an item field as the fixture's feed reads it (`$.key` → `key`).
fn field(fixture: &Fixture, name: &str) -> String {
    fixture
        .text(&format!("/context/0/map/{name}"))
        .trim_start_matches("$.")
        .to_string()
}

/// Install the fixture skill that fills `event` and serves two of its verbs,
/// and let its feed bring in one entry.
pub(crate) async fn install_diary(app: &TestApp, entries: Value) -> Fixture {
    let fixture = install_fixture(app, "diary").await;
    fixture.set_up(app).await;
    let items = fixture
        .text("/context/0/items")
        .trim_start_matches("$.")
        .to_string();
    fixture
        .fake
        .respond(&fixture.text("/context/0/tool"), json!({ items: entries }))
        .await;
    crate::providers::watch::reconcile(&app.state)
        .await
        .unwrap();
    let source_id = fixture
        .source_id(app, &fixture.text("/context/0/id"))
        .await
        .expect("the feed is watched");
    crate::providers::watch::poll(&app.state, &source_id, chrono::Utc::now())
        .await
        .unwrap();
    fixture
}

fn entry(fixture: &Fixture, id: &str, title: &str, start: &str, end: &str) -> Value {
    json!({
        field(fixture, "id"): id,
        field(fixture, "title"): title,
        field(fixture, "starts_at"): start,
        field(fixture, "ends_at"): end,
    })
}

/// Something the phone shared, as a sync would have stored it.
async fn phone_event(app: &TestApp, device_id: &str, id: &str, title: &str, start: &str) {
    let source = registry::ensure_declared_source(
        &app.state.db,
        &app.user_id,
        PHONE,
        "days",
        "sync",
        "Almanac",
    )
    .await
    .unwrap();
    let key = crate::providers::concepts::match_key(
        crate::providers::concepts::find("event").unwrap(),
        None,
        title,
        Some(start),
    );
    sqlx::query(
        "INSERT INTO context_items (user_id, source_id, concept, external_id, match_key, title, device_id,
                                    data_json, starts_at, ends_at, content_hash, observed_at)
         VALUES (?, ?, 'event', ?, ?, ?, ?, ?, ?, ?, 'h', ?)",
    )
    .bind(&app.user_id)
    .bind(&source.id)
    .bind(id)
    .bind(key)
    .bind(title)
    .bind(device_id)
    .bind(json!({ "starts_at": start }).to_string())
    .bind(start)
    .bind(start)
    .bind(crate::services::timestamps::to_rfc3339_utc(chrono::Utc::now()))
    .execute(&app.state.db)
    .await
    .unwrap();
}

async fn resolved(app: &TestApp, unattended: bool, name: &str, args: Value) -> Resolved {
    resolve(&app.state, &app.user_id, "en", unattended, name, &args)
        .await
        .expect("one of these tools")
        .unwrap()
}

fn said(resolved: &Resolved) -> Value {
    match resolved {
        Resolved::Answer(text) => serde_json::from_str(text).unwrap(),
        other => panic!("an answer was expected: {other:?}"),
    }
}

async fn offered(app: &TestApp) -> Vec<String> {
    tool_specs(&app.state, &app.user_id)
        .await
        .into_iter()
        .map(|spec| spec.name)
        .collect()
}

fn soon(hours: i64) -> String {
    crate::services::timestamps::to_rfc3339_utc(chrono::Utc::now() + chrono::Duration::hours(hours))
}

#[tokio::test]
async fn only_what_somebody_serves_is_offered() {
    // Rule 5. Nobody there: nothing of this kind is offered.
    let app = test_app().await;
    assert!(offered(&app).await.is_empty());

    // A skill that fills the calendar and serves two of its verbs.
    let fixture = install_diary(&app, json!([])).await;
    assert_eq!(
        offered(&app).await,
        ["calendar_create_event", "calendar_update_event"]
    );
    let entries = json!([entry(&fixture, "e1", "Dentist", &soon(2), &soon(3))]);
    let app = test_app().await;
    install_diary(&app, entries).await;
    assert_eq!(
        offered(&app).await,
        [
            "calendar_find",
            "calendar_create_event",
            "calendar_update_event"
        ]
    );
    // A phone that offers a connector adds what that declared — its own
    // tool included, under the connector's name.
    let (app, _) = app_with_phone().await;
    assert_eq!(
        offered(&app).await,
        [
            "calendar_create_event",
            "calendar_update_event",
            "calendar_delete_event",
            "person_contact_details",
            "home_set",
            "home_run_scene",
            "almanac_bookmark"
        ]
    );
    // Without the phone, nothing of it is left.
    sqlx::query("UPDATE devices SET revoked_at = datetime('now')")
        .execute(&app.state.db)
        .await
        .unwrap();
    assert!(offered(&app).await.is_empty());
}

#[tokio::test]
async fn a_new_event_goes_to_the_skill_that_serves_it_through_a_normal_turn() {
    let app = test_app().await;
    let fixture = install_diary(&app, json!([])).await;
    let tool = fixture.text("/serves/0/tool");
    fixture.fake.respond(&tool, json!({ "ok": true })).await;
    app.model
        .push_tool_call(
            "calendar_create_event",
            json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z", "location": "Main St 4" }),
        )
        .await;
    app.model
        .push(LlmResponse::Text("It is in your diary.".into()))
        .await;

    let output = chat(&app, "Put the dentist in my calendar").await;
    assert_eq!(output.reply_text, "It is in your diary.");
    // The model was offered the neutral tool, and the skill's tool ran with
    // the arguments its declaration asked for.
    let calls = app.model.calls().await;
    assert!(
        calls[0]
            .tool_names
            .contains(&"calendar_create_event".to_string())
    );
    let ran = fixture.fake.calls_of(&tool).await;
    assert_eq!(ran.len(), 1);
    let template = &fixture.declared["serves"][0]["args"];
    let mut expected = serde_json::Map::new();
    for (argument, from) in template.as_object().unwrap() {
        let value = match from.as_str().unwrap() {
            "{{title}}" => "Dentist",
            "{{starts_at}}" => "2031-03-04T09:30:00.000Z",
            "{{location}}" => "Main St 4",
            // Nothing was said about the end: the argument is left out.
            _ => continue,
        };
        expected.insert(argument.clone(), json!(value));
    }
    assert_eq!(ran[0].args, Value::Object(expected));
    assert!(calls[1].text().contains("\"ok\":true"));
    // A verb of a shared concept reads the same whoever carries it out.
    let record: Vec<(String, String)> =
        sqlx::query_as("SELECT kind, summary FROM activity_log WHERE kind IN ('did', 'failed')")
            .fetch_all(&app.state.db)
            .await
            .unwrap();
    assert_eq!(
        record,
        [(
            "did".to_string(),
            "Added “Dentist” to your calendar".to_string()
        )]
    );
}

#[tokio::test]
async fn with_two_places_the_user_is_asked_once_and_an_unreachable_phone_does_not_hide_the_skill() {
    let (app, device_id) = app_with_phone().await;
    let fixture = install_diary(&app, json!([])).await;
    let skill_tool = format!(
        "{}__{}",
        fixture.capability_id,
        fixture.text("/serves/0/tool")
    );
    let new_event = |extra: Value| {
        let mut args = json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" });
        args.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        args
    };

    // Rule 3: two could take it, nothing chosen — the user is asked.
    let asked = said(&resolved(&app, false, "calendar_create_event", new_event(json!({}))).await);
    assert_eq!(asked["status"], "needs_choice");
    assert_eq!(
        asked["options"],
        json!([fixture.text("/label/en"), "Almanac"])
    );

    // They say the phone: it goes there, and that is remembered.
    let Resolved::Command(command) = resolved(
        &app,
        false,
        "calendar_create_event",
        new_event(json!({ "where": "almanac" })),
    )
    .await
    else {
        panic!("the phone takes it");
    };
    assert_eq!(command.provider_id, PHONE);
    assert_eq!(command.action, "almanac.create");
    assert_eq!(command.verb(), "create");
    assert_eq!(command.risk.as_deref(), Some("write"));
    assert_eq!(
        command.args,
        json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00.000Z" })
    );
    assert_eq!(command.summary, "Add “Dentist” to your calendar");
    assert_eq!(
        command.done.as_deref(),
        Some("Added “Dentist” to your calendar")
    );
    assert_eq!(
        routing::destination(&app.state.db, &app.user_id, "event")
            .await
            .unwrap()
            .as_deref(),
        Some(PHONE)
    );

    // The phone is not listening and a skill on the server serves the verb:
    // that is offered instead of queueing.
    let offer = said(&resolved(&app, false, "calendar_create_event", new_event(json!({}))).await);
    assert_eq!(offer["status"], "phone_not_reachable");
    assert_eq!(offer["chosen"], "Almanac");
    assert_eq!(offer["instead"], fixture.text("/label/en"));
    // Taking the offer once does not change where new ones go.
    let instead = resolved(
        &app,
        false,
        "calendar_create_event",
        new_event(json!({ "where": offer["instead"] })),
    )
    .await;
    assert!(matches!(&instead, Resolved::SkillTool { name, .. } if *name == skill_tool));
    assert_eq!(
        routing::destination(&app.state.db, &app.user_id, "event")
            .await
            .unwrap()
            .as_deref(),
        Some(PHONE)
    );

    // With the app open the chosen place takes it without a question.
    let (_listening, _) = open_phone(&app, &device_id);
    assert!(matches!(
        resolved(&app, false, "calendar_create_event", new_event(json!({}))).await,
        Resolved::Command(_)
    ));

    // Rule 4: a run nobody watches prefers the server, whatever was chosen.
    assert!(matches!(
        resolved(&app, true, "calendar_create_event", new_event(json!({}))).await,
        Resolved::SkillTool { name, .. } if name == skill_tool
    ));
    // … and a verb only the phone serves still goes to the phone.
    phone_event(&app, &device_id, "p1", "Sailing", &soon(30)).await;
    let reference =
        said(&resolved(&app, true, "calendar_find", json!({})).await)["items"][0]["ref"]
            .as_str()
            .unwrap()
            .to_string();
    assert!(matches!(
        resolved(
            &app,
            true,
            "calendar_delete_event",
            json!({ "id": reference })
        )
        .await,
        Resolved::Command(_)
    ));
}

#[tokio::test]
async fn a_change_goes_to_whoever_holds_the_item() {
    let (app, device_id) = app_with_phone().await;
    let start = soon(5);
    let fixture = install_diary(&app, json!([])).await;
    // Replace the feed's answer and read again: one entry of the skill's,
    // one of the phone's, and one both of them hold.
    let both_start = soon(8);
    let entries = json!([
        entry(&fixture, "d1", "Dentist", &start, &soon(6)),
        entry(&fixture, "d2", "Choir", &both_start, &both_start),
    ]);
    let app_entries = install_diary_again(&app, &fixture, entries).await;
    assert_eq!(app_entries, 2);
    phone_event(&app, &device_id, "p1", "Sailing", &soon(30)).await;
    phone_event(&app, &device_id, "p2", "Choir", &both_start).await;

    // Rule 1: one read over everything, each thing once, with where it is
    // from and how fresh.
    let found = said(&resolved(&app, false, "calendar_find", json!({})).await);
    let items = found["items"].as_array().unwrap();
    let titles: Vec<&str> = items
        .iter()
        .map(|item| item["title"].as_str().unwrap())
        .collect();
    assert_eq!(titles, ["Dentist", "Choir", "Sailing"]);
    assert!(items.iter().all(|item| item["observed_at"].is_string()
        && item["source"].is_string()
        && item["ref"].is_string()));
    let reference = |title: &str| {
        items.iter().find(|item| item["title"] == title).unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_string()
    };
    let by_words = said(&resolved(&app, false, "calendar_find", json!({ "query": "sail" })).await);
    assert_eq!(by_words["items"].as_array().unwrap().len(), 1);
    // Nothing stored for what was asked is not "there is nothing": the
    // answer says so, so that an empty store is not reported as an empty
    // calendar.
    let none = said(
        &resolved(
            &app,
            false,
            "calendar_find",
            json!({ "query": "no such thing" }),
        )
        .await,
    );
    assert!(none["items"].as_array().unwrap().is_empty());
    let note = none["note"].as_str().unwrap();
    assert!(
        note.contains("not the same as there being nothing") && note.contains("another tool"),
        "{note}"
    );

    // Rule 2: the skill's entry is changed by the skill, under its own id …
    let change_tool = format!(
        "{}__{}",
        fixture.capability_id,
        fixture.text("/serves/1/tool")
    );
    let Resolved::SkillTool { name, args, .. } = resolved(
        &app,
        false,
        "calendar_update_event",
        json!({ "id": reference("Dentist"), "title": "Dentist (moved)" }),
    )
    .await
    else {
        panic!("the skill holds it");
    };
    assert_eq!(name, change_tool);
    let id_argument = fixture.declared["serves"][1]["args"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, from)| from.as_str() == Some("{{id}}"))
        .map(|(argument, _)| argument.clone())
        .unwrap();
    assert_eq!(args[&id_argument], "d1");

    // … the phone's by the phone that holds it …
    let Resolved::Command(command) = resolved(
        &app,
        false,
        "calendar_update_event",
        json!({ "id": reference("Sailing"), "starts_at": "2031-03-04T10:00:00+01:00" }),
    )
    .await
    else {
        panic!("the phone holds it");
    };
    assert_eq!(command.action, "almanac.update");
    assert_eq!(command.device_id.as_deref(), Some(device_id.as_str()));
    assert_eq!(
        command.args,
        json!({ "id": "p1", "starts_at": "2031-03-04T09:00:00.000Z" })
    );
    assert_eq!(command.summary, "Change “Sailing” in your calendar");
    assert_eq!(
        command.done.as_deref(),
        Some("Changed “Sailing” in your calendar")
    );

    // … what its holder cannot do is said plainly …
    let refused = said(
        &resolved(
            &app,
            false,
            "calendar_delete_event",
            json!({ "id": reference("Dentist") }),
        )
        .await,
    );
    assert!(
        refused["error"]
            .as_str()
            .unwrap()
            .contains("cannot do this")
    );

    // … and what two hold goes to the one that can.
    let Resolved::Command(command) = resolved(
        &app,
        false,
        "calendar_delete_event",
        json!({ "id": reference("Choir") }),
    )
    .await
    else {
        panic!("the phone holds it too");
    };
    assert_eq!(command.action, "almanac.delete");
    assert_eq!(command.args, json!({ "id": "p2" }));
    assert_eq!(command.risk.as_deref(), Some("destructive"));
    // Taking something away is the gravest class, whatever was declared.
    assert_eq!(command.floor, Some(Risk::Destructive));

    let unknown = said(
        &resolved(
            &app,
            false,
            "calendar_delete_event",
            json!({ "id": "nothing:here" }),
        )
        .await,
    );
    assert!(unknown["error"].is_string());
}

/// Let the fixture's feed answer with other entries and read it again.
/// Returns how many items the read brought.
async fn install_diary_again(app: &TestApp, fixture: &Fixture, entries: Value) -> usize {
    let items = fixture
        .text("/context/0/items")
        .trim_start_matches("$.")
        .to_string();
    fixture
        .fake
        .respond(&fixture.text("/context/0/tool"), json!({ items: entries }))
        .await;
    let source_id = fixture
        .source_id(app, &fixture.text("/context/0/id"))
        .await
        .unwrap();
    crate::providers::watch::poll(&app.state, &source_id, chrono::Utc::now())
        .await
        .unwrap()
        .items
}

#[tokio::test]
async fn reading_asks_a_provider_on_the_server_again_when_what_is_stored_is_old() {
    let app = test_app().await;
    let fixture = install_diary(&app, json!([])).await;
    let tool = fixture.text("/context/0/tool");
    let before = fixture.fake.calls_of(&tool).await.len();
    // Fresh: answered from the store.
    said(&resolved(&app, false, "calendar_find", json!({ "query": "x" })).await);
    assert_eq!(fixture.fake.calls_of(&tool).await.len(), before);
    // Old: the skill is asked first, and what it has now is the answer.
    sqlx::query("UPDATE sources SET last_ok_at = '2000-01-01T00:00:00.000Z'")
        .execute(&app.state.db)
        .await
        .unwrap();
    let items = fixture
        .text("/context/0/items")
        .trim_start_matches("$.")
        .to_string();
    fixture
        .fake
        .respond(
            &tool,
            json!({ items: [entry(&fixture, "e9", "Recital", &soon(4), &soon(5))] }),
        )
        .await;
    let found = said(&resolved(&app, false, "calendar_find", json!({})).await);
    assert_eq!(fixture.fake.calls_of(&tool).await.len(), before + 1);
    assert_eq!(found["items"][0]["title"], "Recital");
}

#[tokio::test]
async fn an_open_phone_does_it_at_once_and_a_silent_one_is_said_to_be_queued() {
    let (app, device_id) = app_with_phone().await;
    let (listening, handed) = open_phone(&app, &device_id);

    // The whole way, through a turn: the neutral tool, the user's policy
    // for the connector's command, the command, the phone's answer.
    app.model
        .push_tool_call(
            "calendar_create_event",
            json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
        )
        .await;
    app.model.push(LlmResponse::Text("Done.".into())).await;
    chat(&app, "Put the dentist in my calendar").await;
    let commands = handed.lock().await.clone();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["action"], "almanac.create");
    assert_eq!(commands[0]["args"]["title"], "Dentist");
    let calls = app.model.calls().await;
    let result = calls[1].text();
    assert!(result.contains("\"status\":\"done\""), "{result}");
    assert!(result.contains("made-1"), "{result}");
    // The command knows the run that asked for it.
    let run_known: Option<String> =
        sqlx::query_scalar("SELECT summary FROM device_commands WHERE action = 'almanac.create'")
            .fetch_one(&app.state.db)
            .await
            .unwrap();
    assert_eq!(run_known.as_deref(), Some("Add “Dentist” to your calendar"));

    // The connector's own tool is a command like any other.
    let Resolved::Command(own) = resolved(
        &app,
        false,
        "almanac_bookmark",
        json!({ "day": "2031-03-04" }),
    )
    .await
    else {
        panic!("the connector's own tool");
    };
    assert_eq!(own.action, "almanac.bookmark");
    assert_eq!(own.args, json!({ "day": "2031-03-04" }));
    // It reads the way its connector worded it, asked and done.
    assert_eq!(own.summary, "Bookmark 2031-03-04");
    assert_eq!(own.done.as_deref(), Some("Bookmarked 2031-03-04"));
    let done: Value = serde_json::from_str(
        &run_command(&app.state, &app.user_id, None, &own)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(done["status"], "done");
    // The record says what was done, as a sentence of its own.
    let record: Vec<String> = sqlx::query_scalar(
        "SELECT summary FROM activity_log WHERE kind = 'did' ORDER BY created_at, rowid",
    )
    .fetch_all(&app.state.db)
    .await
    .unwrap();
    assert_eq!(
        record,
        ["Added “Dentist” to your calendar", "Bookmarked 2031-03-04"]
    );

    // The app goes away: the call is queued, and says so — with what is
    // known already when a person was asked for.
    drop(listening);
    sqlx::query(
        r#"INSERT INTO people (id, user_id, name, importance, details_json, identifiers_json, source)
           VALUES ('p1', ?, 'Anna Weber', 1, '{}',
                   '[{"type":"email","value":"anna@example.test","provider_id":"x","confirmed":true}]', 'user')"#,
    )
    .bind(&app.user_id)
    .execute(&app.state.db)
    .await
    .unwrap();
    let Resolved::Command(look_up) = resolved(
        &app,
        false,
        "person_contact_details",
        json!({ "name": "Anna Weber" }),
    )
    .await
    else {
        panic!("the phone's address book");
    };
    assert_eq!(look_up.action, "almanac.look_up");
    // Declared `read`, but it moves another person's details.
    assert_eq!(
        Risk::with_floor(look_up.risk.as_deref(), look_up.floor),
        Some(Risk::PersonalDetail)
    );
    let queued: Value = serde_json::from_str(
        &run_command(&app.state, &app.user_id, None, &look_up)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(queued["status"], "queued");
    assert!(queued["say"].as_str().unwrap().contains("notification"));
    assert_eq!(queued["known"][0]["name"], "Anna Weber");
    // What a device answers is handed to the model and stored nowhere as
    // something known.
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM context_items")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn a_command_the_user_has_not_allowed_is_not_handed_to_the_phone() {
    let (app, device_id) = app_with_phone().await;
    let (_listening, handed) = open_phone(&app, &device_id);
    // The user is asked, and says no.
    let _user = crate::proactive::test_support::answering(&app, false);
    sqlx::query("DELETE FROM tool_policies")
        .execute(&app.state.db)
        .await
        .unwrap();
    app.model
        .push_tool_call(
            "calendar_create_event",
            json!({ "title": "Dentist", "starts_at": "2031-03-04T09:30:00Z" }),
        )
        .await;
    app.model
        .push(LlmResponse::Text("I may not do that.".into()))
        .await;
    chat(&app, "Put the dentist in my calendar").await;
    assert!(handed.lock().await.is_empty());
    assert!(app.model.calls().await[1].text().contains("denied"));
    let queued: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM device_commands")
        .fetch_one(&app.state.db)
        .await
        .unwrap();
    assert_eq!(queued, 0);
}

/// A thing in the user's home, as a sync would have stored it.
async fn home_thing(app: &TestApp, device_id: &str, id: &str, name: &str, secures: bool) {
    let source = registry::ensure_declared_source(
        &app.state.db,
        &app.user_id,
        PHONE,
        "days",
        "sync",
        "Almanac",
    )
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO context_items (user_id, source_id, concept, external_id, title, device_id,
                                    data_json, content_hash, observed_at)
         VALUES (?, ?, 'thing', ?, ?, ?, ?, 'h', ?)",
    )
    .bind(&app.user_id)
    .bind(&source.id)
    .bind(id)
    .bind(name)
    .bind(device_id)
    .bind(json!({ "state": { "on": false }, "secures": secures }).to_string())
    .bind(crate::services::timestamps::to_rfc3339_utc(
        chrono::Utc::now(),
    ))
    .execute(&app.state.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn anything_done_to_what_secures_the_home_is_the_gravest_class() {
    let (app, device_id) = app_with_phone().await;
    home_thing(&app, &device_id, "t1", "Desk lamp", false).await;
    home_thing(&app, &device_id, "t2", "Front door", true).await;
    let things = said(&resolved(&app, false, "home_list", json!({})).await);
    let switch = |name: &'static str| {
        let reference = things["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["title"] == name)
            .unwrap()["ref"]
            .clone();
        let app = &app;
        async move {
            match resolved(
                app,
                false,
                "home_set",
                json!({ "id": reference, "state": { "on": true } }),
            )
            .await
            {
                Resolved::Command(command) => command,
                other => panic!("the phone switches it: {other:?}"),
            }
        }
    };
    let lamp = switch("Desk lamp").await;
    assert_eq!(lamp.action, "almanac.switch");
    // The connector said how switching reads, each way and once it is done.
    assert_eq!(lamp.summary, "Switch on Desk lamp");
    assert_eq!(lamp.done.as_deref(), Some("Switched on Desk lamp"));
    let Some(Ok(Resolved::Command(german))) = resolve(
        &app.state,
        &app.user_id,
        "de",
        false,
        "home_set",
        &json!({ "id": things["items"][0]["ref"], "state": { "on": false } }),
    )
    .await
    else {
        panic!("the phone switches it");
    };
    let name = things["items"][0]["title"].as_str().unwrap();
    assert_eq!(german.summary, format!("{name} ausschalten"));
    assert_eq!(german.done, Some(format!("{name} ausgeschaltet")));
    // What it did not word falls back on the concept's own words.
    let Some(Ok(Resolved::Command(dimmed))) = resolve(
        &app.state,
        &app.user_id,
        "de",
        false,
        "home_set",
        &json!({ "id": things["items"][0]["ref"], "state": { "brightness": 40 } }),
    )
    .await
    else {
        panic!("the phone sets it");
    };
    assert_eq!(dimmed.done, Some(format!("{name} geschaltet")));
    assert!(!lamp.needs_unlock());
    assert_eq!(lamp.args, json!({ "id": "t1", "state": { "on": true } }));
    assert_eq!(
        Risk::with_floor(lamp.risk.as_deref(), lamp.floor),
        Some(Risk::Write)
    );
    // Declared `write` like the lamp — but opening it lets someone in.
    let door = switch("Front door").await;
    assert_eq!(
        Risk::with_floor(door.risk.as_deref(), door.floor),
        Some(Risk::Destructive)
    );
    // … and the phone has to be unlocked for it.
    assert!(door.needs_unlock());
    // However independent the Selu is, it asks.
    for level in ["careful", "balanced", "trusted"] {
        crate::proactive::test_support::set_independence(&app, level).await;
        sqlx::query("DELETE FROM tool_policies")
            .execute(&app.state.db)
            .await
            .unwrap();
        let judged = crate::permissions::tool_policy::judge(
            &app.state.db,
            &app.user_id,
            &door.provider_id,
            door.verb(),
            Risk::with_floor(door.risk.as_deref(), door.floor),
            false,
        )
        .await
        .unwrap();
        assert_eq!(judged.policy, Some(ToolPolicy::Ask), "{level}");
    }
}

/// A scene as a sync would have stored it.
async fn home_scene(app: &TestApp, device_id: &str, id: &str, name: &str, secures: bool) {
    home_thing(app, device_id, id, name, secures).await;
    sqlx::query("UPDATE context_items SET data_json = ? WHERE external_id = ?")
        .bind(json!({ "class": "scene", "secures": secures }).to_string())
        .bind(id)
        .execute(&app.state.db)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_scene_that_opens_something_or_that_nobody_has_seen_is_the_gravest_class() {
    let (app, device_id) = app_with_phone().await;
    home_scene(&app, &device_id, "s1", "Movie night", false).await;
    home_scene(&app, &device_id, "s2", "Coming home", true).await;
    // A lamp that happens to be called like a scene says nothing about one.
    home_thing(&app, &device_id, "t9", "Bedtime", false).await;
    let start = |name: &'static str| {
        let app = &app;
        async move {
            match resolved(app, false, "home_run_scene", json!({ "name": name })).await {
                Resolved::Command(command) => command,
                other => panic!("the phone starts it: {other:?}"),
            }
        }
    };
    let movie = start("movie night").await;
    assert_eq!(movie.action, "almanac.scene");
    assert_eq!(
        Risk::with_floor(movie.risk.as_deref(), movie.floor),
        Some(Risk::Write)
    );
    assert!(!movie.needs_unlock());
    for name in ["Coming home", "Never heard of it", "Bedtime"] {
        let scene = start(name).await;
        assert_eq!(
            Risk::with_floor(scene.risk.as_deref(), scene.floor),
            Some(Risk::Destructive),
            "{name}"
        );
        assert!(scene.needs_unlock(), "{name}");
    }
}
