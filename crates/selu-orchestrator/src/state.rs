use arc_swap::{ArcSwap, ArcSwapOption};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

use crate::agents::loader::SkillDefinition;
use crate::capabilities::CapabilityEngine;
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
    /// The runs that are waiting for the user's yes or no right now. The
    /// questions themselves are rows in `approvals`; this only wakes a run
    /// that is still there when its answer comes.
    pub approvals: crate::permissions::approvals::ApprovalHub,
    /// In-flight and recent agent update jobs keyed by update job id.
    pub agent_update_jobs: Arc<Mutex<HashMap<String, AgentUpdateJob>>>,
    /// Durable managed-image registry and shared Docker maintenance leases.
    pub docker_storage: crate::services::docker_storage::DockerStorage,
    /// Capability engine: manages Docker container lifecycle + gRPC dispatch
    pub capabilities: CapabilityEngine,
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
    /// The number each phone's icon was last told.
    pub badge: crate::notifications::badge::Remembered,
    /// The push relay notifications for paired phones go through.
    pub push_relay: Arc<dyn crate::notifications::relay::PushRelay>,
    /// Serialises the notification sender, so a row is never sent twice.
    pub outbox_lock: Arc<Mutex<()>>,
    /// How much came through each inbound door in the last hour.
    pub door_limiter: crate::providers::inbound::DoorLimiter,
    /// Who waits for a device command, which devices are listening, and the
    /// way to a phone that is not (`devices::reach`).
    pub commands: crate::devices::commands::CommandHub,
    /// Which conversations are on somebody's screen right now, so an answer
    /// they are watching arrive is not also sent to their phones.
    pub looking: crate::notifications::answer::Looking,
    /// The connect steps skills are driving for people right now.
    pub connects: crate::services::connect::Sessions,
    /// The runs under way that can be told to stop.
    pub run_stops: crate::services::runs::RunStops,
    /// The chat turns under way that take what the person writes meanwhile.
    pub runs_listening: crate::services::runs::RunsListening,
    /// Voice conversations: where the voice services are, and which
    /// conversations are being spoken in.
    pub voice: crate::voice::VoiceRuntime,
}

impl AppState {
    pub fn new(
        db: SqlitePool,
        config: AppConfig,
        skills: HashMap<String, SkillDefinition>,
        docker_storage: crate::services::docker_storage::DockerStorage,
        capabilities: CapabilityEngine,
        credentials: CredentialStore,
    ) -> Self {
        let base_path = config.base_path().to_string();
        let push_relay = crate::notifications::relay::from_config(&config.push, &db, &credentials);
        // Wrap each SkillDefinition in Arc for cheap cloning
        let skills: SkillMap = skills.into_iter().map(|(k, v)| (k, Arc::new(v))).collect();
        let conversation_events = ConversationEventBus::new();
        Self {
            db,
            config: Arc::new(config),
            public_origin_override: Arc::new(ArcSwapOption::from(None)),
            base_path,
            skills: Arc::new(ArcSwap::from_pointee(skills)),
            approvals: crate::permissions::approvals::ApprovalHub::default(),
            agent_update_jobs: Arc::new(Mutex::new(HashMap::new())),
            docker_storage,
            capabilities,
            credentials,
            conversation_events: conversation_events.clone(),
            provider_cache: ProviderCache::new(),
            artifacts: crate::agents::artifacts::new_store(),
            proactive: crate::proactive::ProactiveRuntime::default(),
            badge: Default::default(),
            push_relay,
            outbox_lock: Arc::new(Mutex::new(())),
            door_limiter: Default::default(),
            // A phone that is not listening is reached through the outbox:
            // a silent hint to sync, or a notification that carries the command.
            commands: crate::devices::commands::CommandHub::new(
                Arc::new(crate::notifications::reach::ThroughOutbox),
                conversation_events,
            ),
            looking: Default::default(),
            connects: Default::default(),
            run_stops: Default::default(),
            runs_listening: Default::default(),
            voice: Default::default(),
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
