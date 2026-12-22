//! Acceptance criterion B, as a test: a skill core has never heard of is
//! installed, and what happens there is noticed, judged, matched against
//! what is going on, acted on and remembered — with no change to core.
//!
//! The skill lives in `tests/fixtures/skills/` and is served by an
//! in-process stand-in, so no container is needed. Every name of it — ids,
//! tools, kinds — is read from its own files; two checks at the end make
//! sure core's code names neither it nor any published skill, and knows no
//! kind but its own.

use std::path::{Path, PathBuf};

use chrono::Utc;
use serde_json::{Value, json};

use crate::notifications::outbox::tests::card_events;
use crate::proactive::open_loops::{self, NewLoop};
use crate::proactive::test_support::{
    age_signals, fixture_skills_dir, install_fixture, set_local_hour, test_app,
};
use crate::proactive::tools::PROPOSE_CARD;
use crate::proactive::{deliberate, loop_tools, triage, watching};
use crate::providers::concepts::is_core_kind;
use crate::providers::watch;

#[tokio::test]
async fn a_skill_core_has_never_heard_of_is_noticed_matched_acted_on_and_remembered() {
    let app = test_app().await;
    let db = &app.state.db;
    set_local_hour(&app, 12).await;
    let devices: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM devices")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(devices, 0, "nothing here needs a phone");

    // ── What is going on in the user's life ──────────────────────────────
    let mira = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO people (id, user_id, name, relation, importance, identifiers_json, source)
         VALUES (?, ?, 'Mira Okafor', 'flatmate', 2, ?, 'user')",
    )
    .bind(&mira)
    .bind(&app.user_id)
    .bind(json!([{ "type": "email", "value": "mira@example.org", "confirmed": true }]).to_string())
    .execute(db)
    .await
    .unwrap();
    let (loop_id, _) = open_loops::add(
        db,
        &app.user_id,
        &NewLoop {
            kind: "waiting_on".into(),
            title: "Mira's share of the rent".into(),
            people: vec!["Mira Okafor".into()],
            created_by: "user".into(),
            ..NewLoop::default()
        },
    )
    .await
    .unwrap();

    // ── The skill is installed and set up; nothing else is done ──────────
    let skill = install_fixture(&app, "ledger").await;
    skill.set_up(&app).await;
    let list_tool = skill.text("/watchers/0/tool");
    let detail_tool = skill.text("/signals/0/detail/tool");
    let detail_call = format!("{}__{detail_tool}", skill.capability_id);
    let item = json!({
        "booking_id": "b-41",
        "text": "Miete Dezember",
        "category": "household",
        "booked_at": "2026-12-01T08:00:00Z",
        "value_date": "2026-12-03",
        "invoice_no": "RENT-2026-12",
        "weight": "high",
        "counterparty": { "name": "M. Okafor", "email": "mira@example.org" },
    });
    skill
        .fake
        .respond(&list_tool, json!({ "bookings": [item], "newest": "b-41" }))
        .await;
    skill
        .fake
        .respond(
            &detail_tool,
            json!({ "booking_id": "b-41", "amount_cents": 42000, "memo": "Miete Dezember, Anteil Mira" }),
        )
        .await;

    // ── One pass of the engine: polled, in the envelope, matched, judged ─
    let now = Utc::now();
    watch::reconcile(&app.state).await.unwrap();
    // The first look only takes stock; this is a later one.
    skill.looked_before(&app).await;
    watching::refresh(db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();
    let source_id = skill
        .source_id(&app, &skill.text("/watchers/0/id"))
        .await
        .expect("set up means watched");
    let report = watch::poll(&app.state, &source_id, now).await.unwrap();
    assert_eq!((report.new, report.error), (1, None));
    triage::run_tier0(db, now).await.unwrap();

    let (signal_id, kind, title, people, refs, topic, importance, status, tier, recall): (
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
    ) = sqlx::query_as(
        "SELECT id, kind, title, people_json, refs_json, topic_text, hint_importance, status, tier, recall_json
         FROM signals WHERE source_id = ?",
    )
    .bind(&source_id)
    .fetch_one(db)
    .await
    .unwrap();
    // The envelope, read by nothing but the declaration.
    assert_eq!(kind, skill.kind(0));
    assert_eq!(title, "M. Okafor: Miete Dezember");
    assert_eq!(topic, "Miete Dezember · household");
    assert_eq!(importance, "high");
    let refs: Value = serde_json::from_str(&refs).unwrap();
    assert_eq!(refs, json!([format!("{}:RENT-2026-12", skill.provider_id)]));
    // The person, by her confirmed address — not by the name on the item.
    let people: Value = serde_json::from_str(&people).unwrap();
    assert_eq!(people[0]["person_id"], mira.as_str());
    assert_eq!(people[0]["match"], "identifier");
    // Matched to what the user is waiting for, and passed on by rule.
    let recall: Value = serde_json::from_str(&recall).unwrap();
    assert_eq!(recall[0]["type"], "open_loop");
    assert_eq!(recall[0]["id"], loop_id.as_str());
    assert_eq!(recall[0]["strength"], "person");
    assert_eq!((status.as_str(), tier), ("escalated", 0));
    assert!(app.model.calls().await.is_empty(), "no model so far");

    // ── The closer look ──────────────────────────────────────────────────
    app.model
        .push_tool_call(&detail_call, json!({ "booking_id": "b-41" }))
        .await;
    app.model
        .push_tool_call(
            loop_tools::OPEN_LOOP_CLOSE,
            json!({ "id": loop_id, "outcome": "done" }),
        )
        .await;
    app.model
        .push_tool_call(
            "note_observation",
            json!({ "text": "Mira pays her share of the rent at the start of the month.", "about_people": ["Mira Okafor"] }),
        )
        .await;
    app.model
        .push_tool_call(
            PROPOSE_CARD,
            json!({
                "title": "Mira's share of the rent arrived",
                "body_md": "420.00 came in from Mira for December.",
                "why": "You were waiting for it.",
                "topic_key": format!("{kind}:rent"),
                "importance": 70, "urgency": "now"
            }),
        )
        .await;
    age_signals(&app).await;
    let run_id = deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .expect("there was something to look at");

    // What the run was shown — all of it from the declaration and from
    // what core found, fenced as data.
    let calls = app.model.calls().await;
    let shown = calls[0].text();
    let description = skill.text("/signals/0/description");
    let description = description.split_whitespace().collect::<Vec<_>>().join(" ");
    for expected in [
        format!("kind: {kind}"),
        format!("what this kind is: {description}"),
        "names: Mira Okafor (flatmate, importance 2 of 3)".to_string(),
        format!("relates to: open loop · Mira's share of the rent · since "),
        format!(" · id {loop_id}"),
        format!("to read the whole item: call {detail_call} with {{\"booking_id\":\"b-41\"}}"),
    ] {
        assert!(
            shown.contains(&expected),
            "missing `{expected}` in:\n{shown}"
        );
    }
    // Of the skill's tools it was offered the ones whose kind it declared:
    // what a tool of an unknown kind does cannot be judged with nobody there.
    let offered = &calls[0].tool_names;
    for tool in &skill.declared_tools {
        let name = format!("{}__{}", skill.capability_id, tool.0);
        assert_eq!(
            offered.contains(&name),
            tool.1.is_some(),
            "{name} offered: {offered:?}"
        );
    }

    // Beside them: nothing that saves something as the user's word, changes
    // who the Selu is or sets a rule — it can keep what it noticed.
    for forbidden in [
        "memory_remember",
        "memory_forget",
        "update_persona",
        "attention_rule_set",
        "store_set",
    ] {
        assert!(
            !offered.iter().any(|name| name == forbidden),
            "{forbidden} offered to a look on its own"
        );
    }

    // It read the item with the skill's own tool …
    let detail_calls = skill.fake.calls_of(&detail_tool).await;
    assert_eq!(detail_calls.len(), 1);
    assert_eq!(detail_calls[0].args, json!({ "booking_id": "b-41" }));
    assert!(calls[1].text().contains("Anteil Mira"));
    // … closed what was pending …
    let loop_status: String = sqlx::query_scalar("SELECT status FROM open_loops WHERE id = ?")
        .bind(&loop_id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(loop_status, "done");
    // … kept a note of what it noticed, stamped by core with where …
    // … in this very run, and it shows as noticed with where it was seen,
    // in the words the skill declared …
    assert!(offered.iter().any(|name| name == "note_observation"));
    let notes = crate::agents::memory::list_memories(db, &app.user_id, 10, Utc::now())
        .await
        .unwrap();
    assert_eq!(notes.len(), 1);
    let note = &notes[0];
    assert_eq!(note.source, "observed");
    assert_eq!(
        note.memory,
        "Mira pays her share of the rent at the start of the month."
    );
    let origin_json: Value = serde_json::from_str(note.origin_json.as_deref().unwrap()).unwrap();
    assert_eq!(origin_json["provider_id"], skill.provider_id.as_str());
    assert_eq!(origin_json["kind"], kind.as_str());
    assert_eq!(origin_json["signal_id"], signal_id.as_str());
    let origin = crate::agents::noticed::read_origin(note.origin_json.as_deref())
        .expect("an origin core can read");
    for (language, declared) in [
        ("en", "/signals/0/seen_in/en"),
        ("de", "/signals/0/seen_in/de"),
    ] {
        let line =
            crate::agents::noticed::origin_line(&origin, language, chrono_tz::UTC, Utc::now());
        assert!(
            line.contains(&skill.text(declared)),
            "`{line}` does not say where in the skill's own words"
        );
    }
    let read_source: bool =
        sqlx::query_scalar("SELECT read_source_content FROM conversation_runs WHERE id = ?")
            .bind(&run_id)
            .fetch_one(db)
            .await
            .unwrap();
    assert!(
        read_source,
        "the run is marked as having read source content"
    );
    // … it is in no system prompt, of this run or of a chat afterwards …
    let in_a_system_prompt = |calls: &[crate::proactive::test_support::RecordedCall]| {
        calls
            .iter()
            .flat_map(|call| call.messages.iter())
            .filter(|message| message.role == "system")
            .any(|message| message.content.as_text().contains("start of the month"))
    };
    assert!(!in_a_system_prompt(&app.model.calls().await));
    // … and nothing was added to what the user is known to have said.
    let facts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM user_profile")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(facts, 0);
    let told: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM agent_memories WHERE source <> 'observed'")
            .fetch_one(db)
            .await
            .unwrap();
    assert_eq!(told, 0);
    // … and told the user, who has no phone.
    crate::notifications::outbox::drain(&app.state).await;
    let (card_title, card_run, card_status, decision, card_refs): (
        String,
        String,
        String,
        String,
        String,
    ) = sqlx::query_as(
        "SELECT title, run_id, status, decision, refs_json FROM cards WHERE user_id = ?",
    )
    .bind(&app.user_id)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(card_title, "Mira's share of the rent arrived");
    assert_eq!(card_run, run_id);
    assert_eq!(
        (decision.as_str(), card_status.as_str()),
        ("notify", "pending")
    );
    assert!(card_refs.contains("RENT-2026-12"));
    assert_eq!(
        card_events(&app).await[0],
        ("card.created".to_string(), "main".to_string())
    );
    let signal_status: String = sqlx::query_scalar("SELECT status FROM signals WHERE id = ?")
        .bind(&signal_id)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(signal_status, "handled");
    // With the loop closed, nothing keeps the watch looking more often.
    watching::refresh(db, &app.user_id, chrono_tz::UTC, Utc::now())
        .await
        .unwrap();
    let needs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM watch_needs")
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(needs, 0);
}

/// Acceptance: a skill with no `proactivity` block behaves exactly as
/// before. It is a pack of tools for the chat; nothing of it is declared,
/// watched, polled or offered to a look the Selu takes on its own.
#[tokio::test]
async fn a_skill_with_no_proactivity_block_behaves_exactly_as_before() {
    use crate::agents::engine::{ChannelKind, TurnParams, noop_sender, run_turn};
    use crate::llm::provider::LlmResponse;
    use crate::proactive::tools::STAY_QUIET;
    use crate::proactive::{planner, wakeups};

    let app = test_app().await;
    let db = &app.state.db;
    set_local_hour(&app, 12).await;
    let skill = install_fixture(&app, "plain").await;
    assert_eq!(skill.declared, Value::Null, "the fixture declares nothing");
    assert!(skill.declared_tools.len() >= 2);
    assert!(
        skill.declared_tools.iter().all(|(_, risk)| risk.is_none()),
        "the fixture is written the way skills were before risk classes"
    );
    skill.set_up(&app).await;
    let tool_names: Vec<String> = skill
        .declared_tools
        .iter()
        .map(|(tool, _)| format!("{}__{tool}", skill.capability_id))
        .collect();
    for (tool, _) in &skill.declared_tools {
        skill.fake.respond(tool, json!({ "lines": ["milk"] })).await;
    }

    // ── The engine passes over it and finds nothing to do ────────────────
    let count = |sql: &'static str| async move {
        sqlx::query_scalar::<_, i64>(sql)
            .fetch_one(db)
            .await
            .unwrap()
    };
    let before_jobs = count("SELECT COUNT(*) FROM jobs").await;
    let now = Utc::now();
    watch::reconcile(&app.state).await.unwrap();
    watching::refresh(db, &app.user_id, chrono_tz::UTC, now)
        .await
        .unwrap();
    triage::run_tier0(db, now).await.unwrap();
    for (what, sql) in [
        (
            "provider",
            "SELECT COUNT(*) FROM providers WHERE origin = 'skill'",
        ),
        ("source", "SELECT COUNT(*) FROM sources"),
        ("need", "SELECT COUNT(*) FROM watch_needs"),
        ("signal", "SELECT COUNT(*) FROM signals"),
    ] {
        assert_eq!(count(sql).await, 0, "a {what} exists");
    }
    assert_eq!(count("SELECT COUNT(*) FROM jobs").await, before_jobs);
    let watched = watching::list(db, &app.user_id, now)
        .await
        .unwrap()
        .to_string();
    assert!(
        !watched.contains(&skill.capability_id) && !watched.contains(&skill.skill_id),
        "it shows under what is watched: {watched}"
    );
    assert!(
        deliberate::run_for_user(&app.state, &app.user_id)
            .await
            .unwrap()
            .is_none(),
        "there is nothing to look at"
    );
    assert!(
        skill.fake.calls().await.is_empty(),
        "core called it on its own"
    );

    // ── In a chat it is what it always was: its tools, used when asked ───
    app.model.push_tool_call(&tool_names[0], json!({})).await;
    app.model
        .push(LlmResponse::Text("Milk is on your pad.".into()))
        .await;
    let pipe_id = deliberate::home_pipe(db, &app.user_id).await.unwrap();
    let thread = crate::agents::thread::create_thread(db, &pipe_id, &app.user_id)
        .await
        .unwrap();
    let output = run_turn(
        &app.state,
        TurnParams {
            pipe_id,
            user_id: app.user_id.clone(),
            message: "What is on my pad?".to_string(),
            thread_id: thread.id.to_string(),
            channel_kind: ChannelKind::Interactive,
            skip_user_persist: false,
            client_message_id: None,
            enable_streaming: false,
            inbound_attachments: Vec::new(),
            location_context: None,
            proactive: None,
            run_id: None,
            trail: Default::default(),
            extras: Default::default(),
        },
        noop_sender(),
    )
    .await
    .unwrap();
    assert_eq!(output.reply_text, "Milk is on your pad.");
    let calls = app.model.calls().await;
    for name in &tool_names {
        assert!(
            calls[0].tool_names.contains(name),
            "{name} is offered in a chat: {:?}",
            calls[0].tool_names
        );
    }
    let system = calls[0].messages[0].content.as_text().to_string();
    let instructions =
        std::fs::read_to_string(fixture_skills_dir().join("plain/agent.md")).unwrap();
    assert!(
        system.contains(instructions.trim()),
        "its instructions are part of the prompt"
    );
    let used = skill.fake.calls().await;
    assert_eq!(used.len(), 1, "the one call the chat asked for");
    assert_eq!(
        count("SELECT COUNT(*) FROM providers WHERE origin = 'skill'").await,
        0
    );

    // ── A look the Selu takes on its own is offered none of its tools ────
    open_loops::add(
        db,
        &app.user_id,
        &NewLoop {
            kind: "waiting_on".into(),
            title: "The plumber's quote".into(),
            created_by: "user".into(),
            ..NewLoop::default()
        },
    )
    .await
    .unwrap();
    // It has been pending for a while: a look of the Selu's own is shown it.
    sqlx::query("UPDATE open_loops SET created_at = '2020-01-01T00:00:00.000Z'")
        .execute(db)
        .await
        .unwrap();
    // Whenever this runs, it is midday for the user: no quiet hours.
    crate::proactive::test_support::set_local_hour(&app, 12).await;
    let tz = crate::proactive::user_time_zone(db, &app.user_id).await;
    assert!(
        wakeups::plan_look_around(db, &app.user_id, tz, Utc::now())
            .await
            .unwrap()
    );
    planner::fire_due(db, Utc::now()).await.unwrap();
    triage::run_tier0(db, Utc::now()).await.unwrap();
    age_signals(&app).await;
    app.model
        .push_tool_call(STAY_QUIET, json!({ "reason": "nothing is due" }))
        .await;
    deliberate::run_for_user(&app.state, &app.user_id)
        .await
        .unwrap()
        .expect("a look around");
    let calls = app.model.calls().await;
    let look = calls.last().unwrap();
    assert!(
        look.tool_names
            .iter()
            .all(|name| !name.starts_with(&format!("{}__", skill.capability_id))),
        "a look on its own was offered the skill's tools: {:?}",
        look.tool_names
    );
    assert_eq!(skill.fake.calls().await.len(), 1);
}

// ── Core names no skill ──────────────────────────────────────────────────────

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
}

fn src_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// The lines of a list kept beside the fixtures, without comments.
fn listed(file: &str) -> Vec<String> {
    std::fs::read_to_string(fixture_skills_dir().join(file))
        .unwrap()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn is_name_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'
}

/// Whether `name` stands in `text` as a whole name, not as part of a longer one.
fn names(text: &str, name: &str) -> bool {
    let mut from = 0;
    while let Some(at) = text[from..].find(name) {
        let start = from + at;
        let end = start + name.len();
        let before = text[..start].chars().next_back();
        let after = text[end..].chars().next();
        // A prefix (`…-`) may be followed by anything.
        let open_ended = name.ends_with('-');
        if !before.is_some_and(is_name_char) && (open_ended || !after.is_some_and(is_name_char)) {
            return true;
        }
        from = end;
    }
    false
}

/// Every id a fixture skill goes by: the skill's and its capabilities'.
fn fixture_names() -> Vec<String> {
    let mut found = Vec::new();
    let id_of = |path: PathBuf| -> Option<String> {
        let parsed: serde_yaml::Value =
            serde_yaml::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        parsed.get("id")?.as_str().map(str::to_string)
    };
    for skill in std::fs::read_dir(fixture_skills_dir()).unwrap().flatten() {
        if !skill.path().is_dir() {
            continue;
        }
        found.extend(id_of(skill.path().join("agent.yaml")));
        if let Ok(capabilities) = std::fs::read_dir(skill.path().join("capabilities")) {
            for capability in capabilities.flatten() {
                found.extend(id_of(capability.path().join("manifest.yaml")));
            }
        }
    }
    assert!(found.len() >= 6, "the fixtures were not found: {found:?}");
    found
}

#[test]
fn no_file_of_core_names_a_published_skill_or_a_fixture() {
    let mut files = Vec::new();
    rust_files(&src_dir(), &mut files);
    assert!(files.len() > 100);
    let mut whole: Vec<String> = fixture_names();
    let mut as_skill_only: Vec<String> = Vec::new();
    for name in listed("names.txt") {
        match name.strip_prefix('~') {
            Some(everyday) => as_skill_only.push(everyday.to_string()),
            None => whole.push(name),
        }
    }
    assert!(whole.len() >= 15 && as_skill_only.len() >= 4);

    let mut named = Vec::new();
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap().to_lowercase();
        for name in &whole {
            if names(&text, name) {
                named.push(format!("{} names `{name}`", file.display()));
            }
        }
        for name in &as_skill_only {
            let shapes = [
                format!("skill:{name}"),
                format!("{name}__"),
                format!("agents/{name}"),
            ];
            let used_as_skill = names(&text, &shapes[0])
                || names(&text, &shapes[2])
                || text
                    .match_indices(&shapes[1])
                    .any(|(at, _)| !text[..at].chars().next_back().is_some_and(is_name_char));
            if used_as_skill {
                named.push(format!("{} uses `{name}` as a skill", file.display()));
            }
        }
    }
    assert!(
        named.is_empty(),
        "core must not know any skill by name:\n{}",
        named.join("\n")
    );
}

/// The text of a file that is not test code: test files are left out and
/// everything from the first test module on is cut off.
fn code_only(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if name.ends_with("tests.rs") || name == "test_support.rs" || name == "criterion_b.rs" {
        return None;
    }
    let text = std::fs::read_to_string(path).ok()?;
    Some(match text.find("#[cfg(test)]") {
        Some(at) => text[..at].to_string(),
        None => text,
    })
}

/// A text that has the shape of a signal kind: lower-case parts joined by dots.
fn looks_like_a_kind(literal: &str) -> bool {
    let mut parts = literal.split('.');
    let first = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    let part_ok = |part: &str| {
        !part.is_empty()
            && part.chars().all(|ch| {
                ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, '_' | '-' | ':')
            })
    };
    !rest.is_empty()
        && first
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_lowercase())
        && part_ok(first)
        && rest.iter().all(|part| part_ok(part))
}

#[test]
fn the_engine_and_the_providers_know_no_kind_but_cores_own() {
    let allowed = listed("not-kinds.txt");
    let is_allowed = |literal: &str| {
        allowed.iter().any(|entry| match entry.strip_suffix('*') {
            Some(prefix) => literal.starts_with(prefix),
            None => entry == literal,
        })
    };
    let mut files = Vec::new();
    rust_files(&src_dir().join("proactive"), &mut files);
    rust_files(&src_dir().join("providers"), &mut files);
    let mut literals = 0;
    let mut foreign = Vec::new();
    for file in &files {
        let Some(code) = code_only(file) else {
            continue;
        };
        // Every "…" on one line; kinds have no quotes or escapes in them.
        for line in code.lines() {
            for literal in line.split('"').skip(1).step_by(2) {
                literals += 1;
                if looks_like_a_kind(literal) && !is_core_kind(literal) && !is_allowed(literal) {
                    foreign.push(format!("{}: \"{literal}\"", file.display()));
                }
            }
        }
    }
    assert!(literals > 1000, "the code was not read");
    assert!(
        foreign.is_empty(),
        "a kind that is not core's own is written into core:\n{}",
        foreign.join("\n")
    );
    // The check itself tells kinds from other texts.
    assert!(looks_like_a_kind("task.overdue") && is_core_kind("task.overdue"));
    assert!(looks_like_a_kind("skill:anything.item") && !is_core_kind("skill:anything.item"));
    assert!(
        !looks_like_a_kind("$.items")
            && !looks_like_a_kind("Agent.yaml")
            && !looks_like_a_kind("plain")
    );
}
