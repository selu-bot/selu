//! Test support: a real `AppState` on a throwaway database and a scripted
//! model, so tests can run whole proactive turns through the real engine.

use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use serde_json::Value;
use tokio::sync::Mutex;

use crate::capabilities::{CapabilityEngine, egress_proxy, runner::CapabilityRunner};
use crate::channels::ChannelRegistry;
use crate::config::{AppConfig, DatabaseConfig, ServerConfig};
use crate::llm::provider::{
    ChatMessage, ChunkStream, LlmProvider, LlmResponse, ToolCall, ToolSpec,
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

    /// Make the next `count` calls fail, as an unreachable AI service would.
    pub async fn fail_next(&self, count: u32) {
        *self.failures.lock().await = count;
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
        Ok(self
            .script
            .lock()
            .await
            .pop_front()
            .unwrap_or_else(|| LlmResponse::Text("Nothing more to add.".to_string())))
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
}

/// A full application state: migrated database, bundled default agent, one
/// user with a browser-chat pipe, and the scripted model as the default.
pub async fn test_app() -> TestApp {
    let root = std::env::var_os("KIROCREW_SCRATCH")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let db_path = root.join(format!("selu-proactive-test-{}.db", uuid::Uuid::new_v4()));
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
        max_tool_loop_iterations: 8,
        external_url: None,
        base_path: None,
        release_metadata_url: String::new(),
        updater_url: String::new(),
        updater_shared_secret: String::new(),
        updater_request_timeout_secs: 1,
        push: Default::default(),
    };
    let docker_storage = DockerStorage::new(db.clone(), root.clone());
    let runner = CapabilityRunner::new(
        egress_proxy::new_registry(),
        "127.0.0.1:0",
        docker_storage.clone(),
    )
    .expect("capability runner");
    let mut agents = std::collections::HashMap::new();
    agents.insert(
        "default".to_string(),
        crate::agents::bundled::default_agent(),
    );
    let state = AppState::new(
        db.clone(),
        config,
        agents,
        docker_storage,
        CapabilityEngine::new(runner),
        ChannelRegistry::new(),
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
        .insert_for_test(SCRIPTED, SCRIPTED, model.clone())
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
    }
}

/// Let the debounce pass for everything that is waiting.
pub async fn age_signals(app: &TestApp) {
    sqlx::query("UPDATE signals SET received_at = '2000-01-01T00:00:00.000Z'")
        .execute(&app.state.db)
        .await
        .unwrap();
}

/// Move the user to a time zone where it is `hour` o'clock right now, so a
/// test meets the daytime or the quiet hours whenever it runs.
pub async fn set_local_hour(app: &TestApp, hour: u32) {
    use chrono::Timelike;
    let utc_hour = chrono::Utc::now().hour() as i32;
    let offset = (hour as i32 - utc_hour + 36) % 24 - 12;
    // `Etc/GMT-3` is three hours ahead of UTC: the sign is the other way round.
    let zone = match offset {
        0 => "UTC".to_string(),
        ahead if ahead > 0 => format!("Etc/GMT-{ahead}"),
        behind => format!("Etc/GMT+{}", -behind),
    };
    sqlx::query("UPDATE users SET timezone = ? WHERE id = ?")
        .bind(zone)
        .bind(&app.user_id)
        .execute(&app.state.db)
        .await
        .unwrap();
}
