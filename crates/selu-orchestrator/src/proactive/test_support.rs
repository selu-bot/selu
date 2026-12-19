//! Test support: a real `AppState` on a throwaway database and a scripted
//! model, so tests can run whole proactive turns through the real engine.

use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::capabilities::{CapabilityEngine, egress_proxy, runner::CapabilityRunner};
use crate::config::{AppConfig, DatabaseConfig, ServerConfig};
use crate::llm::provider::{
    CallOptions, ChatMessage, ChunkStream, LlmProvider, LlmResponse, TokenUsage, ToolCall, ToolSpec,
};
use crate::permissions::CredentialStore;
use crate::services::docker_storage::DockerStorage;
use crate::state::AppState;

const SCRIPTED: &str = "scripted";

/// One call the scripted model received.
#[derive(Debug, Clone)]
pub struct RecordedCall {
    pub messages: Vec<ChatMessage>,
    pub tool_names: Vec<String>,
}

impl RecordedCall {
    /// Everything the model was shown, as one text.
    pub fn text(&self) -> String {
        self.messages
            .iter()
            .map(|message| message.content.as_text().to_string())
            .collect::<Vec<_>>()
            .join("\n---\n")
    }
}

/// A model that answers from a script and remembers what it was asked.
#[derive(Default)]
pub struct ScriptedModel {
    script: Mutex<VecDeque<LlmResponse>>,
    calls: Mutex<Vec<RecordedCall>>,
    failures: Mutex<u32>,
    options: Mutex<Vec<CallOptions>>,
    holds: Mutex<VecDeque<Arc<tokio::sync::Notify>>>,
}

impl ScriptedModel {
    pub async fn push(&self, response: LlmResponse) {
        self.script.lock().await.push_back(response);
    }

    pub async fn push_tool_call(&self, name: &str, arguments: Value) {
        let id = format!("call-{}", uuid::Uuid::new_v4());
        self.push(LlmResponse::ToolCalls(vec![ToolCall {
            id,
            name: name.to_string(),
            arguments,
        }]))
        .await;
    }

    /// Make the next call wait, as a model that is still thinking would,
    /// until the returned handle is notified (`notify_one`).
    pub async fn hold_next(&self) -> Arc<tokio::sync::Notify> {
        let hold = Arc::new(tokio::sync::Notify::new());
        self.holds.lock().await.push_back(hold.clone());
        hold
    }

    /// Make the next `count` calls fail, as an unreachable AI service would.
    pub async fn fail_next(&self, count: u32) {
        *self.failures.lock().await = count;
    }

    /// What each call made with options asked for, in order.
    pub async fn options(&self) -> Vec<CallOptions> {
        self.options.lock().await.clone()
    }

    pub async fn calls(&self) -> Vec<RecordedCall> {
        self.calls.lock().await.clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedModel {
    fn id(&self) -> &str {
        SCRIPTED
    }

    async fn chat(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        _temperature: f32,
    ) -> Result<LlmResponse> {
        self.calls.lock().await.push(RecordedCall {
            messages: messages.to_vec(),
            tool_names: tools.iter().map(|tool| tool.name.clone()).collect(),
        });
        {
            let mut failures = self.failures.lock().await;
            if *failures > 0 {
                *failures -= 1;
                anyhow::bail!("the scripted model is unreachable");
            }
        }
        let hold = self.holds.lock().await.pop_front();
        if let Some(hold) = hold {
            hold.notified().await;
        }
        let next = self.script.lock().await.pop_front();
        Ok(next.unwrap_or_else(|| LlmResponse::Text("Nothing more to add.".to_string())))
    }

    async fn chat_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
        options: &CallOptions,
    ) -> Result<(LlmResponse, TokenUsage)> {
        self.options.lock().await.push(*options);
        self.chat_with_usage(messages, tools, temperature).await
    }

    async fn chat_stream(
        &self,
        _messages: &[ChatMessage],
        _tools: &[ToolSpec],
        _temperature: f32,
    ) -> Result<ChunkStream> {
        anyhow::bail!("the scripted model does not stream")
    }
}

pub struct TestApp {
    pub state: AppState,
    pub model: Arc<ScriptedModel>,
    pub user_id: String,
    /// The test's database and files; gone when the test is over.
    _scratch: crate::test_scratch::Scratch,
}

/// A made-up skill with one capability: `tools` by name, and `capability_prompt`
/// as the capability's usage notes. Its own instructions are
/// "Instructions of <id>.".
pub fn fixture_skill(
    id: &str,
    capability_id: &str,
    tools: &[&str],
    capability_prompt: &str,
) -> crate::agents::loader::SkillDefinition {
    use crate::capabilities::manifest::{CapabilityManifest, ToolDefinition};

    let mut manifest: CapabilityManifest = serde_yaml::from_str(&format!(
        "id: {capability_id}\nclass: tool\nimage: fixture/{capability_id}:1\n"
    ))
    .expect("fixture capability manifest");
    manifest.tools = tools
        .iter()
        .map(|name| ToolDefinition {
            name: name.to_string(),
            description: format!("Fixture tool {name}."),
            input_schema: serde_json::json!({ "type": "object", "properties": {} }),
            requires_confirmation: false,
            recommended_policy: None,
            terminal_on_success: false,
            risk: None,
            draft: None,
            recipient: None,
        })
        .collect();
    manifest.prompt = capability_prompt.to_string();

    let mut skill: crate::agents::loader::SkillDefinition =
        serde_yaml::from_str(&format!("id: {id}\nname: {id}\n")).expect("fixture skill");
    skill.system_prompt = format!("Instructions of {id}.");
    skill
        .capability_manifests
        .insert(capability_id.to_string(), manifest);
    skill
}

/// Make a skill part of the running app, as a finished installation would.
pub fn install_skill(app: &TestApp, skill: crate::agents::loader::SkillDefinition) {
    let mut skills = (**app.state.skills.load()).clone();
    skills.insert(skill.id.clone(), Arc::new(skill));
    app.state.skills.store(Arc::new(skills));
}

/// A full application state: migrated database, the bundled assistant, one
/// user with a browser-chat pipe, and the scripted model as the default.
pub async fn test_app() -> TestApp {
    let scratch = crate::test_scratch::Scratch::new("selu-proactive-test");
    let root = scratch.path().to_path_buf();
    let db_path = root.join("selu.db");
    let database_url = format!("sqlite://{}?mode=rwc", db_path.display());
    let db = crate::persistence::db::connect(&database_url)
        .await
        .expect("connect test database");
    crate::agents::bundled::ensure_db_row(&db).await.unwrap();
    crate::agents::bundled::ensure_global_policies(&db)
        .await
        .unwrap();

    let config = AppConfig {
        server: ServerConfig {
            host: "127.0.0.1".into(),
            port: 0,
        },
        database: DatabaseConfig { url: database_url },
        marketplace_url: String::new(),
        installed_agents_dir: root.display().to_string(),
        encryption_key: String::new(),
        egress_proxy_addr: "127.0.0.1:0".into(),
        external_url: None,
        base_path: None,
        release_metadata_url: String::new(),
        updater_url: String::new(),
        updater_shared_secret: String::new(),
        updater_request_timeout_secs: 1,
        listeners_max: None,
        retention_days: None,
        // No test talks to the real relay: one that does not swap in its
        // own finds nobody at this address.
        push: crate::config::PushConfig {
            relay_url: "http://127.0.0.1:9".into(),
            ..Default::default()
        },
    };
    let docker_storage = DockerStorage::new(db.clone(), root.clone());
    let runner = CapabilityRunner::new(
        egress_proxy::new_registry(),
        "127.0.0.1:0",
        docker_storage.clone(),
        "test-instance",
    )
    .expect("capability runner");
    let mut skills = std::collections::HashMap::new();
    skills.insert(
        crate::agents::bundled::SELU_ID.to_string(),
        crate::agents::bundled::default_agent(),
    );
    let state = AppState::new(
        db.clone(),
        config,
        skills,
        docker_storage,
        CapabilityEngine::new(runner),
        CredentialStore::new(db.clone(), [7u8; 32]),
    );

    let model = Arc::new(ScriptedModel::default());
    sqlx::query(
        "INSERT INTO default_model_config (id, provider_id, model_id) VALUES ('global', ?, ?)
         ON CONFLICT(id) DO UPDATE SET provider_id = excluded.provider_id, model_id = excluded.model_id",
    )
    .bind(SCRIPTED)
    .bind(SCRIPTED)
    .execute(&db)
    .await
    .unwrap();
    state
        .provider_cache
        .put(SCRIPTED, SCRIPTED, model.clone())
        .await;

    let user_id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO users (id, username, display_name, password_hash, language, timezone) VALUES (?, ?, 'Test', 'x', 'en', 'UTC')")
        .bind(&user_id)
        .bind(&user_id)
        .execute(&db)
        .await
        .unwrap();
    crate::services::pipes::ensure_web_pipe(&db, &user_id, "Test").await;

    TestApp {
        state,
        model,
        user_id,
        _scratch: scratch,
    }
}

/// One turn of a chat in the app, on a conversation of its own.
pub async fn chat(app: &TestApp, message: &str) -> crate::agents::engine::TurnOutput {
    let pipe_id = crate::proactive::deliberate::home_pipe(&app.state.db, &app.user_id)
        .await
        .unwrap();
    let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
        .await
        .unwrap();
    crate::agents::engine::run_turn(
        &app.state,
        crate::agents::engine::TurnParams {
            pipe_id,
            user_id: app.user_id.clone(),
            message: message.to_string(),
            thread_id: thread.id.to_string(),
            channel_kind: crate::agents::engine::ChannelKind::Interactive,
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
        crate::agents::engine::noop_sender(),
    )
    .await
    .unwrap()
}

/// Somebody at the app who answers every question the Selu puts to them
/// the same way, as soon as it is asked. Stops when dropped.
pub struct Answering(tokio::task::JoinHandle<()>);

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn answering(app: &TestApp, approved: bool) -> Answering {
    let (state, user_id) = (app.state.clone(), app.user_id.clone());
    Answering(tokio::spawn(async move {
        loop {
            let waiting = crate::permissions::approvals::list(
                &state.db,
                &user_id,
                &[crate::permissions::approvals::PENDING],
            )
            .await
            .unwrap_or_default();
            for approval in waiting {
                let _ = crate::services::approvals::decide(
                    &state,
                    &user_id,
                    &approval.id,
                    approved,
                    "app",
                )
                .await;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }))
}

/// Set how independent the user's Selu is: `careful`, `balanced` or `trusted`.
pub async fn set_independence(app: &TestApp, level: &str) {
    crate::persona::update(
        &app.state.db,
        &app.user_id,
        &serde_json::json!({ "independence": level }),
        crate::persona::Scope::Settings,
    )
    .await
    .unwrap();
}

/// Let the debounce pass for everything that is waiting.
pub async fn age_signals(app: &TestApp) {
    sqlx::query("UPDATE signals SET received_at = '2000-01-01T00:00:00.000Z'")
        .execute(&app.state.db)
        .await
        .unwrap();
}

/// Move the user to a time zone where it is `hour` o'clock right now, so a
/// test meets the daytime or the quiet hours whenever it runs. What the Selu
/// does by the hour follows the person's own clock, and a test user starts
/// out in UTC: a test that leaves it there behaves differently in the UTC
/// evening and night. Should the hour turn while the test runs, it is one
/// later — still the daytime after 12, still the quiet hours after 23.
pub async fn set_local_hour(app: &TestApp, hour: u32) {
    set_local_hour_for(app, &app.user_id, hour).await;
}

/// The same for anybody in the house.
pub async fn set_local_hour_for(app: &TestApp, user_id: &str, hour: u32) {
    use chrono::Timelike;
    // The clock the decisions are taken by, so this also holds where a test
    // has fixed it.
    let utc_hour = app.state.proactive.now().hour() as i32;
    let offset = (hour as i32 - utc_hour + 36) % 24 - 12;
    // `Etc/GMT-3` is three hours ahead of UTC: the sign is the other way round.
    let zone = match offset {
        0 => "UTC".to_string(),
        ahead if ahead > 0 => format!("Etc/GMT-{ahead}"),
        behind => format!("Etc/GMT+{}", -behind),
    };
    sqlx::query("UPDATE users SET timezone = ? WHERE id = ?")
        .bind(zone)
        .bind(user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
}

/// Run the rule tier and pass on whatever it leaves for the cheap model, as
/// that model would when it finds everything worth a look.
pub async fn pass_on_signals(app: &TestApp) {
    crate::proactive::triage::run_tier0(&app.state.db, chrono::Utc::now())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE signals SET status = 'escalated', tier = 1 WHERE status = 'new' AND tier = 0",
    )
    .execute(&app.state.db)
    .await
    .unwrap();
}

// ── Fixture skills ───────────────────────────────────────────────────────────
//
// Skills core has never heard of, loaded from `tests/fixtures/skills/` by the
// normal loader and served by an in-process stand-in. Tests read every name
// (ids, tools, kinds) from the fixture's own files: none may appear in `src/`.

pub fn fixture_skills_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/skills")
}

/// An installed fixture skill and the stand-in that answers its tools.
pub struct Fixture {
    pub skill_id: String,
    pub capability_id: String,
    /// The provider it becomes: `skill:<capability id>`.
    pub provider_id: String,
    /// The `proactivity` block as the package wrote it.
    pub declared: Value,
    pub fake: crate::capabilities::fake::FakeCapability,
    /// Every tool of the skill with its declared risk class.
    pub declared_tools: Vec<(String, Option<String>)>,
    credentials: Vec<String>,
    policies: Vec<(String, String, crate::permissions::tool_policy::ToolPolicy)>,
}

impl Fixture {
    /// A string of the declaration, by JSON pointer (`/watchers/0/tool`).
    pub fn text(&self, pointer: &str) -> String {
        self.declared
            .pointer(pointer)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("the fixture declares no {pointer}"))
            .to_string()
    }

    /// A kind as signals carry it.
    pub fn kind(&self, index: usize) -> String {
        format!(
            "{}.{}",
            self.provider_id,
            self.text(&format!("/signals/{index}/kind"))
        )
    }

    /// Give the skill what it needs from the user and allow its tools as
    /// its package recommends, as finishing its set-up does.
    pub async fn set_up(&self, app: &TestApp) {
        crate::permissions::tool_policy::set_policies(&app.state.db, &app.user_id, &self.policies)
            .await
            .unwrap();
        for name in &self.credentials {
            app.state
                .credentials
                .set_user(&app.user_id, &self.capability_id, name, "fixture-secret")
                .await
                .unwrap();
        }
    }

    /// The name of the one thing the skill needs from a person.
    pub fn declared_credential(&self) -> String {
        self.credentials
            .first()
            .cloned()
            .expect("the fixture declares a credential")
    }

    /// The policies its package recommends, for everyone.
    pub fn recommended(
        &self,
    ) -> Vec<(String, String, crate::permissions::tool_policy::ToolPolicy)> {
        self.policies.clone()
    }

    /// The skill's watches exist and have had their first look, which only
    /// takes stock: from here on what a poll returns is news.
    pub async fn looked_before(&self, app: &TestApp) {
        crate::providers::watch::reconcile(&app.state)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE sources SET cursor_json = '{}'
             WHERE user_id = ? AND provider_id = ? AND cursor_json IS NULL",
        )
        .bind(&app.user_id)
        .bind(&self.provider_id)
        .execute(&app.state.db)
        .await
        .unwrap();
    }

    /// The user's source for one declared watcher or feed.
    pub async fn source_id(&self, app: &TestApp, decl_id: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT id FROM sources WHERE user_id = ? AND provider_id = ? AND decl_id = ?",
        )
        .bind(&app.user_id)
        .bind(&self.provider_id)
        .bind(decl_id)
        .fetch_optional(&app.state.db)
        .await
        .unwrap()
    }
}

/// Load a fixture skill from disk, make it part of the app, allow its tools
/// as its package recommends and answer them from a stand-in.
pub async fn install_fixture(app: &TestApp, name: &str) -> Fixture {
    let skill = crate::agents::loader::load_one_strict(&fixture_skills_dir().join(name))
        .await
        .expect("the fixture skill loads");
    let manifest = skill
        .capability_manifests
        .values()
        .next()
        .expect("the fixture has one capability")
        .clone();
    let (fake, address) = crate::capabilities::fake::FakeCapability::start().await;
    app.state
        .capabilities
        .attach_stand_in(&manifest.id, &address)
        .await;
    sqlx::query(
        "INSERT OR IGNORE INTO skills (id, display_name, version, is_bundled, setup_complete)
         VALUES (?, ?, '0.1.0', 0, 1)",
    )
    .bind(&skill.id)
    .bind(&skill.name)
    .execute(&app.state.db)
    .await
    .ok();
    let fixture = Fixture {
        skill_id: skill.id.clone(),
        capability_id: manifest.id.clone(),
        provider_id: format!("skill:{}", manifest.id),
        declared: manifest
            .proactivity
            .as_ref()
            .and_then(|block| serde_json::to_value(block).ok())
            .unwrap_or(Value::Null),
        fake,
        declared_tools: manifest
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.risk.clone()))
            .collect(),
        credentials: manifest
            .credentials
            .iter()
            .map(|credential| credential.name.clone())
            .collect(),
        policies: manifest
            .tools
            .iter()
            .filter_map(|tool| {
                let policy = crate::permissions::tool_policy::ToolPolicy::from_str(
                    tool.recommended_policy.as_deref()?,
                )
                .ok()?;
                Some((manifest.id.clone(), tool.name.clone(), policy))
            })
            .collect(),
    };
    install_skill(app, skill);
    fixture
}

// ── What the server writes to its log ────────────────────────────────────────

/// The log of one test, as text: everything written from this thread while
/// the returned guard lives. (`#[tokio::test]` runs on one thread, so that
/// includes what spawned tasks write.)
#[derive(Clone, Default)]
pub struct CapturedLog(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

thread_local! {
    /// The log the test on this thread keeps, while it keeps one.
    static CAPTURING: std::cell::RefCell<Option<CapturedLog>> =
        const { std::cell::RefCell::new(None) };
}

/// While this lives, what the thread logs is kept.
pub struct Capturing;

impl Drop for Capturing {
    fn drop(&mut self) {
        CAPTURING.with(|capturing| capturing.borrow_mut().take());
    }
}

/// Hands each line to the test on the thread that wrote it, if it keeps a log.
struct ToTheTestOnThisThread;

impl CapturedLog {
    /// One subscriber for the whole test process, which sorts by thread —
    /// not one per test and thread. With only one of those alive, `tracing`
    /// decides whether a log statement is wanted by asking whichever thread
    /// reaches it first, and remembers the answer for everybody: a test
    /// next door that got there first, keeping no log, switched the
    /// statement off for the test that does.
    pub fn start() -> (Self, Capturing) {
        static INSTALLED: std::sync::Once = std::sync::Once::new();
        INSTALLED.call_once(|| {
            let subscriber = tracing_subscriber::fmt()
                .with_ansi(false)
                .with_max_level(tracing::Level::INFO)
                .with_writer(|| ToTheTestOnThisThread)
                .finish();
            tracing::subscriber::set_global_default(subscriber)
                .expect("no test installs another log subscriber for the process");
            // Statements reached while it was being installed are asked again.
            tracing::callsite::rebuild_interest_cache();
        });
        let log = Self::default();
        CAPTURING.with(|capturing| *capturing.borrow_mut() = Some(log.clone()));
        (log, Capturing)
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|e| e.into_inner())).into_owned()
    }

    /// The lines that hold all of `parts`.
    pub fn lines_with(&self, parts: &[&str]) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| parts.iter().all(|part| line.contains(part)))
            .map(str::to_string)
            .collect()
    }
}

impl std::io::Write for ToTheTestOnThisThread {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        CAPTURING.with(|capturing| {
            if let Some(log) = capturing.borrow().as_ref() {
                log.0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .extend_from_slice(bytes);
            }
        });
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
