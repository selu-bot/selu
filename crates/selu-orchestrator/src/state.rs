use arc_swap::{ArcSwap, ArcSwapOption};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::{Mutex, oneshot};

use crate::agents::loader::SkillDefinition;
use crate::capabilities::CapabilityEngine;
use crate::channels::ChannelRegistry;
use crate::config::AppConfig;
use crate::llm::registry::ProviderCache;
use crate::permissions::CredentialStore;
use crate::services::conversations::ConversationEventBus;

/// Skill map type alias: values are `Arc<SkillDefinition>` so that cloning
/// the map (or individual entries) only copies cheap `Arc` pointers.
pub type SkillMap = HashMap<String, Arc<SkillDefinition>>;

#[derive(Debug, Clone)]
pub struct AgentUpdateJob {
    pub owner_user_id: String,
    pub agent_id: String,
    pub agent_name: String,
    pub target_version: String,
    pub progress: u8,
    pub message_key: String,
    pub done: bool,
    pub success: bool,
    pub redirect_to: Option<String>,
    pub error_key: Option<String>,
    pub updated_at: Instant,
}

/// Shared application state threaded through all Axum handlers
#[derive(Clone)]
pub struct AppState {
    pub db: SqlitePool,
    pub config: Arc<AppConfig>,
    /// Optional admin-configured public origin override, persisted in SQLite
    /// and applied immediately without restart.
    pub public_origin_override: Arc<ArcSwapOption<String>>,
    /// URL path prefix for reverse-proxy sub-path deployments (e.g. "/selu").
    /// Empty string when not configured.  Computed once at startup from config.
    pub base_path: String,
    /// Installed skills, plus the bundled `default` definition that is the
    /// assistant itself. Loaded from disk at startup (refreshable).
    ///
    /// Uses `ArcSwap` for lock-free reads: readers call `skills.load()`
    /// which returns an `Arc<SkillMap>` via an atomic pointer load — no
    /// mutex, no allocation, no `.await`. Writers (rare: marketplace
    /// install/uninstall) use `skills.store()` or `rcu()`.
    pub skills: Arc<ArcSwap<SkillMap>>,
    /// Pending tool-call confirmations keyed by confirmation_id.
    /// The oneshot sender is resolved when the user approves or denies.
    pub pending_confirmations: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    /// Owner for interactive confirmations created by the v1 conversation API.
    /// Kept alongside the one-shot sender so another signed-in user cannot
    /// resolve an approval merely by knowing its UUID.
    pub conversation_confirmation_owners: Arc<Mutex<HashMap<String, (String, String, String)>>>,
    /// Pending asynchronous tool-call approvals keyed by approval_id.
    /// Used for non-interactive channels (iMessage, webhooks) where the
    /// user approves by replying to a thread rather than clicking a button.
    pub pending_approvals: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    /// In-flight and recent agent update jobs keyed by update job id.
    pub agent_update_jobs: Arc<Mutex<HashMap<String, AgentUpdateJob>>>,
    /// Durable managed-image registry and shared Docker maintenance leases.
    pub docker_storage: crate::services::docker_storage::DockerStorage,
    /// Capability engine: manages Docker container lifecycle + gRPC dispatch
    pub capabilities: CapabilityEngine,
    /// Channel-agnostic outbound message registry.
    /// Adapters register their `ChannelSender` here at startup.
    pub channel_registry: ChannelRegistry,
    /// Encrypted credential store
    pub credentials: CredentialStore,
    /// Durable UI conversation events are replayed from SQLite and fanned out
    /// in-process to every connected web or mobile client.
    pub conversation_events: ConversationEventBus,
    /// LLM provider cache: avoids repeated DB lookups and key decryption
    pub provider_cache: ProviderCache,
    /// Conversation-scoped artifact payloads (e.g. generated PDFs) referenced by ID
    pub artifacts: crate::agents::artifacts::ArtifactStore,
    /// Which users have a proactive run in flight.
    pub proactive: crate::proactive::ProactiveRuntime,
    /// The push relay notifications for paired phones go through.
    pub push_relay: Arc<dyn crate::notifications::relay::PushRelay>,
    /// Serialises the notification sender, so a row is never sent twice.
    pub outbox_lock: Arc<Mutex<()>>,
    /// How much came through each inbound door in the last hour.
    pub door_limiter: crate::providers::inbound::DoorLimiter,
    /// Who waits for a device command, which devices are listening, and the
    /// way to a phone that is not (`devices::reach`).
    pub commands: crate::devices::commands::CommandHub,
}

impl AppState {
    pub fn new(
        db: SqlitePool,
        config: AppConfig,
        skills: HashMap<String, SkillDefinition>,
        docker_storage: crate::services::docker_storage::DockerStorage,
        capabilities: CapabilityEngine,
        channel_registry: ChannelRegistry,
        credentials: CredentialStore,
    ) -> Self {
        let base_path = config.base_path().to_string();
        let push_relay: Arc<dyn crate::notifications::relay::PushRelay> = Arc::new(
            crate::notifications::relay::HttpRelay::new(&config.push.relay_url),
        );
        // Wrap each SkillDefinition in Arc for cheap cloning
        let skills: SkillMap = skills.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
        Self {
            db,
            config: Arc::new(config),
            public_origin_override: Arc::new(ArcSwapOption::from(None)),
            base_path,
            skills: Arc::new(ArcSwap::from_pointee(skills)),
            pending_confirmations: Arc::new(Mutex::new(HashMap::new())),
            conversation_confirmation_owners: Arc::new(Mutex::new(HashMap::new())),
            pending_approvals: Arc::new(Mutex::new(HashMap::new())),
            agent_update_jobs: Arc::new(Mutex::new(HashMap::new())),
            docker_storage,
            capabilities,
            channel_registry,
            credentials,
            conversation_events: ConversationEventBus::new(),
            provider_cache: ProviderCache::new(),
            artifacts: crate::agents::artifacts::new_store(),
            proactive: crate::proactive::ProactiveRuntime::default(),
            push_relay,
            outbox_lock: Arc::new(Mutex::new(())),
            door_limiter: Default::default(),
            // The push side connects here: hand `CommandHub::new` the
            // `PhoneReach` that sends silent hints and command offers.
            commands: crate::devices::commands::CommandHub::new(Arc::new(
                crate::devices::reach::NotConnected,
            )),
        }
    }

    pub fn public_origin(&self) -> String {
        if let Some(origin) = self.public_origin_override.load_full() {
            return origin.trim_end_matches('/').to_string();
        }
        if let Some(origin) = self.config.external_url.clone() {
            let origin = origin.trim().trim_end_matches('/').to_string();
            if !origin.is_empty() {
                return origin;
            }
        }
        format!("http://localhost:{}", self.config.server.port)
    }

    pub fn public_base_url(&self) -> String {
        let origin = self.public_origin();
        if self.base_path.is_empty() {
            origin
        } else {
            format!("{}{}", origin, self.base_path)
        }
    }
}
