pub mod discovery;
pub mod egress_proxy;
pub mod failure;
#[cfg(test)]
pub mod fake;
pub mod grpc;
#[cfg(test)]
mod grpc_tests;
pub mod manifest;
#[cfg(test)]
mod person_tests;
pub mod runner;

use anyhow::{Result, anyhow};
use serde_json::Value;
use sqlx::Row;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{RwLock, Semaphore};
use tracing::{debug, info, warn};
use uuid::Uuid;

use grpc::CapabilityGrpcClient;
use manifest::CapabilityManifest;
use runner::{CapabilityRunner, RunningCapability};

use crate::permissions::network_policy;
use crate::permissions::skill_store;
use crate::permissions::{CredentialStore, PermissionError, resolve_credentials};
use crate::state::AppState;

/// State of one running capability: the Docker container +
/// an already-connected gRPC client.
struct ActiveCapability {
    running: RunningCapability,
    client: CapabilityGrpcClient,
    /// The person it runs for. `None`: a shared container, or one core
    /// started for itself.
    user_id: Option<String>,
}

/// Streams core holds open on one container.
#[derive(Clone, Copy)]
struct ListenerHold {
    streams: usize,
    /// For a container that outlives one conversation: how many calls it
    /// takes at once, to tell whether someone else is using it when the
    /// last stream closes.
    pooled_max: Option<usize>,
}

/// A stream core holds open on a skill's tool. Dropping `chunks` ends the
/// call; [`CapabilityEngine::close_listener`] with `container` then lets the
/// container go.
pub struct OpenListener {
    /// The container the stream runs in, as the engine keys it.
    pub container: String,
    pub chunks: futures::stream::BoxStream<'static, Result<String>>,
}

#[derive(Clone)]
struct CachedEgressPolicy {
    policy: crate::capabilities::egress_proxy::ContainerEgressPolicy,
    fetched_at: Instant,
}

/// Prefix used for shared (cross-conversation) container keys in the `active` map.
const SHARED_KEY_PREFIX: &str = "shared::";

/// Prefix of the key of a container that is one person's, whatever they or
/// core do with it: `person::{user_id}::{capability_id}`.
const PERSON_KEY_PREFIX: &str = "person::";

/// How long an exclusive (per-conversation) container may go without a tool
/// call before the idle reaper stops it. Shared and per-person containers
/// use their manifest's `idle_timeout_seconds` instead.
pub const EXCLUSIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Idle limit of a shared or per-person container whose manifest no longer says.
const DEFAULT_SHARED_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for acquiring a slot in a shared or per-person container.
const SHARED_SEMAPHORE_TIMEOUT: Duration = Duration::from_secs(30);

/// Tests only: what the engine did where a real one would have used Docker.
#[cfg(test)]
#[derive(Default)]
pub struct Probe {
    /// The containers that would be running, by key.
    pub running: std::collections::HashSet<String>,
    /// Every container that would have been started, in order, by key.
    pub starts: Vec<String>,
    /// The store volumes that would have been removed.
    pub wiped: Vec<String>,
    /// Removing a store volume fails, as it does while Docker is away.
    pub wipes_fail: bool,
}

/// The central orchestrator for all capability lifecycle:
///   - start containers on demand (lazy, per tool call)
///   - route tool calls to the correct container via gRPC
///   - tear down containers that sit idle, or whose conversation is deleted
///   - enforces credential permissions before each invocation
///
/// Keyed by `"{thread_id}::{capability_id}"` for exclusive containers,
/// `"person::{user_id}::{capability_id}"` for one that is a person's, or
/// `"shared::{capability_id}"` for shared (cross-conversation) containers.
#[derive(Clone)]
pub struct CapabilityEngine {
    runner: CapabilityRunner,
    /// container key → active container + client
    active: Arc<RwLock<HashMap<String, ActiveCapability>>>,
    /// (user, agent, capability, thread) → effective egress policy cache
    network_policy_cache: Arc<RwLock<HashMap<String, CachedEgressPolicy>>>,
    /// Concurrency limiter of containers that outlive one conversation
    /// (shared, per person), by container key.
    pooled_semaphores: Arc<RwLock<HashMap<String, Arc<Semaphore>>>>,
    /// container key → when it was last used (for idle reaping).
    last_invoked: Arc<RwLock<HashMap<String, Instant>>>,
    /// container key → how many streams core holds open on it. A container
    /// that is listened to is not idle, however long it stays quiet.
    listened: Arc<RwLock<HashMap<String, ListenerHold>>>,
    /// container key → the one who may start or stop that container right
    /// now. Starting and stopping the container of a key never overlap, so
    /// there are never two of them.
    lifecycle: Arc<std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    /// Tests only: capabilities answered by an in-process stand-in instead of
    /// a container, by capability id.
    #[cfg(test)]
    stand_ins: Arc<RwLock<HashMap<String, CapabilityGrpcClient>>>,
    #[cfg(test)]
    probe: Arc<std::sync::Mutex<Probe>>,
}

const NETWORK_POLICY_CACHE_TTL: Duration = Duration::from_secs(30);

/// One call to a capability: where it goes and what it carries.
struct Call<'a> {
    manifests: &'a HashMap<String, CapabilityManifest>,
    capability_id: &'a str,
    tool: &'a str,
    args: Value,
    credentials: Value,
    /// The conversation, or the scope of what core does on its own.
    thread_id: &'a str,
    user_id: &'a str,
    agent_id: &'a str,
    cred_store: &'a CredentialStore,
    db: &'a sqlx::SqlitePool,
}

impl CapabilityEngine {
    pub fn new(runner: CapabilityRunner) -> Self {
        Self {
            runner,
            active: Arc::new(RwLock::new(HashMap::new())),
            network_policy_cache: Arc::new(RwLock::new(HashMap::new())),
            pooled_semaphores: Arc::new(RwLock::new(HashMap::new())),
            last_invoked: Arc::new(RwLock::new(HashMap::new())),
            listened: Arc::new(RwLock::new(HashMap::new())),
            lifecycle: Arc::new(std::sync::Mutex::new(HashMap::new())),
            #[cfg(test)]
            stand_ins: Arc::new(RwLock::new(HashMap::new())),
            #[cfg(test)]
            probe: Arc::new(std::sync::Mutex::new(Probe::default())),
        }
    }

    /// Tests only: answer every call to a capability from an in-process
    /// stand-in at `grpc_addr` instead of starting a container.
    #[cfg(test)]
    pub async fn attach_stand_in(&self, capability_id: &str, grpc_addr: &str) {
        let client = CapabilityGrpcClient::connect(grpc_addr, capability_id)
            .await
            .expect("connect to the stand-in capability");
        self.stand_ins
            .write()
            .await
            .insert(capability_id.to_string(), client);
    }

    /// Tests only: stop answering a capability from its stand-in, so the
    /// next call starts its real container.
    #[cfg(test)]
    pub async fn detach_stand_in(&self, capability_id: &str) {
        self.stand_ins.write().await.remove(capability_id);
    }

    /// Tests only: look at, or change, what the engine did in place of
    /// Docker.
    #[cfg(test)]
    pub fn probe<T>(&self, look: impl FnOnce(&mut Probe) -> T) -> T {
        look(&mut self.probe.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// Return whether a capability image is present in Docker's local image store.
    pub async fn is_image_available(&self, agent_id: &str, image: &str) -> Result<bool> {
        self.runner.is_image_available(agent_id, image).await
    }

    /// Download a missing capability image. Returns whether a download was needed.
    pub async fn ensure_image_available(&self, agent_id: &str, image: &str) -> Result<bool> {
        self.runner.ensure_image_available(agent_id, image).await
    }

    /// Invoke a tool by name. Starts the capability container if not already running.
    ///
    /// `manifests`    — capability manifests available to the current agent  
    /// `tool_name`    — e.g. `"<capability id>__<tool>"`  
    /// `args`         — JSON args from the LLM  
    /// `thread_id`    — the conversation: the scope of exclusive containers and  
    ///                  workspace volumes, and what the container receives as  
    ///                  both its session id and its thread id  
    /// `user_id`      — the acting user (for credential lookup)  
    /// `cred_store`   — credential store for resolving declared credentials  
    ///
    /// Returns `Err` with a user-visible message if a required credential is missing.
    pub async fn invoke(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        tool_name: &str,
        args: Value,
        thread_id: &str,
        user_id: &str,
        agent_id: &str,
        cred_store: &CredentialStore,
        db: &sqlx::SqlitePool,
    ) -> Result<String> {
        let (cap_id, actual_tool) = resolve_tool(manifests, tool_name)?;

        let manifest = manifests
            .get(&cap_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", cap_id))?;

        // Resolve credentials — surfaces a user-visible error if anything required is missing
        let credentials = resolve_credentials(cred_store, manifest, user_id)
            .await
            .map_err(|e: PermissionError| anyhow!("{}", e))?;

        self.call(Call {
            manifests,
            capability_id: &cap_id,
            tool: &actual_tool,
            args,
            credentials,
            thread_id,
            user_id,
            agent_id,
            cred_store,
            db,
        })
        .await
    }

    /// Call the tool a capability drives its connect step with, for the
    /// person who is connecting it. It runs where everything core does for
    /// that person runs — in their one container when the capability keeps
    /// one per person — and that container is left running, so that what the
    /// step set up (a link that is being made) is still there for the next
    /// call.
    ///
    /// `credentials` is what the person has given so far: the step is how
    /// the rest comes to be, so nothing is required yet.
    pub async fn invoke_for_connect(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        credentials: Value,
        user_id: &str,
        agent_id: &str,
        cred_store: &CredentialStore,
        db: &sqlx::SqlitePool,
    ) -> Result<String> {
        let scope = unattended_scope(user_id);
        self.call(Call {
            manifests,
            capability_id,
            tool: tool_name,
            args,
            credentials,
            thread_id: &scope,
            user_id,
            agent_id,
            cred_store,
            db,
        })
        .await
    }

    async fn call(&self, call: Call<'_>) -> Result<String> {
        let Call {
            manifests,
            capability_id: cap_id,
            tool,
            args,
            credentials,
            thread_id,
            user_id,
            agent_id,
            cred_store,
            db,
        } = call;
        let manifest = manifests
            .get(cap_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", cap_id))?;
        let shared = manifest.is_shared();
        let pooled = manifest.pooled_policy().is_some();
        let key = container_key(manifest, thread_id, Some(user_id));

        // For shared containers, use the manifest's declared network policy directly
        // (per-user overrides would conflict between conversations sharing the container).
        let egress_policy = if shared {
            crate::capabilities::egress_proxy::ContainerEgressPolicy {
                capability_id: cap_id.to_string(),
                mode: manifest.network.mode.clone(),
                allowed_hosts: manifest.network.hosts.clone(),
                denied_hosts: Vec::new(),
            }
        } else {
            self.resolve_egress_policy(manifest, cap_id, thread_id, user_id, agent_id, db)
                .await?
        };

        // A container that serves more than one conversation takes as many
        // calls at once as its manifest says.
        let _permit = if pooled {
            let semaphore = self.get_or_create_semaphore(&key, manifest).await;
            let permit = tokio::time::timeout(SHARED_SEMAPHORE_TIMEOUT, semaphore.acquire_owned())
                .await
                .map_err(|_| {
                    failure::at(
                        failure::CallStage::Busy,
                        anyhow!(
                            "Shared capability '{}' is at max concurrency — timed out waiting for a slot",
                            cap_id
                        ),
                    )
                })?
                .map_err(|_| anyhow!("Shared capability '{}' semaphore closed", cap_id))?;
            Some(permit)
        } else {
            None
        };
        self.mark_used(&key).await;

        let (scope_for_start, user_for_start) = start_identity(manifest, thread_id, user_id);

        // Only a call that changes nothing may be made a second time: a
        // tool that sends, writes or deletes might have done so before the
        // answer was lost.
        let only_reads = manifest
            .tools
            .iter()
            .find(|declared| declared.name == *tool)
            .is_some_and(|declared| declared.risk.as_deref() == Some("read"));
        // Clone args + credentials for the one retry of a read whose
        // container turned out to be gone.
        let (args_retry, creds_retry) = if pooled && only_reads {
            (Some(args.clone()), Some(credentials.clone()))
        } else {
            (None, None)
        };

        let client = self
            .get_or_start(
                agent_id,
                manifests,
                cap_id,
                &key,
                scope_for_start.as_deref(),
                user_for_start,
                &egress_policy,
                false,
                Some(db),
            )
            .await
            .map_err(|error| failure::at(failure::CallStage::Start, error))?;
        // After the container is there: the key is the one of the store it
        // has mounted.
        let context = self
            .call_context(manifest, user_id, cred_store, db)
            .await
            .map_err(|error| failure::at(failure::CallStage::Start, error))?;

        let result = client
            .invoke(tool, args, credentials, &context, thread_id, thread_id)
            .await;
        // A long call must not make the container look idle the moment it ends.
        self.mark_used(&key).await;

        // Crash recovery for containers that outlive a conversation: when
        // the transport says the container is gone, its stale entry is
        // removed so that the next call starts a fresh one. What the tool
        // itself answered — whatever its words — is never a reason: the
        // container is there, and may hold a person's live link.
        if pooled {
            if let Err(ref e) = result {
                if failure::is_container_lost(e) {
                    self.remove_active(&key).await;
                    let (Some(args_retry), Some(creds_retry)) = (args_retry, creds_retry) else {
                        warn!(capability = %cap_id, "Container was gone during a call that is not a read; not made a second time");
                        return result;
                    };
                    warn!(capability = %cap_id, "Container was gone, reading once more from a fresh one");
                    let client = self
                        .get_or_start(
                            agent_id,
                            manifests,
                            cap_id,
                            &key,
                            scope_for_start.as_deref(),
                            user_for_start,
                            &egress_policy,
                            false,
                            Some(db),
                        )
                        .await
                        .map_err(|error| failure::at(failure::CallStage::Start, error))?;
                    let context = self
                        .call_context(manifest, user_id, cred_store, db)
                        .await
                        .map_err(|error| failure::at(failure::CallStage::Start, error))?;
                    return client
                        .invoke(
                            tool,
                            args_retry,
                            creds_retry,
                            &context,
                            thread_id,
                            thread_id,
                        )
                        .await;
                }
            }
        }

        result
    }

    /// What core tells a container about a call for one person. For a
    /// capability with a private store that is where the store is and its
    /// key — this person's, derived for them and this capability alone.
    async fn call_context(
        &self,
        manifest: &CapabilityManifest,
        user_id: &str,
        cred_store: &CredentialStore,
        db: &sqlx::SqlitePool,
    ) -> Result<Value> {
        if !has_store(manifest) {
            return Ok(Value::Object(Default::default()));
        }
        let store = skill_store::ensure(db, user_id, &manifest.id).await?;
        if store.is_wiping() {
            return Err(anyhow!(
                "The store of capability '{}' is being removed",
                manifest.id
            ));
        }
        Ok(serde_json::json!({
            "store": {
                "path": manifest::STORE_PATH,
                "key": skill_store::key(cred_store, &store)?,
            }
        }))
    }

    /// Remove a person's private store of a capability for good: every
    /// container of theirs that has it mounted is stopped, then the volume
    /// is removed. Returns whether it is gone — `false` when the volume
    /// could not be removed right now; it stays marked, nothing can use it,
    /// and [`finish_store_wipes`](Self::finish_store_wipes) tries again.
    pub async fn wipe_store(
        &self,
        db: &sqlx::SqlitePool,
        user_id: &str,
        capability_id: &str,
    ) -> Result<bool> {
        if !skill_store::mark_wiping(db, user_id, capability_id).await? {
            // Never had one. A container of theirs is stopped all the same:
            // whoever asks for a wipe wants nothing of it left running.
            self.stop_containers_of(user_id, capability_id).await;
            return Ok(true);
        }
        self.stop_containers_of(user_id, capability_id).await;
        let volume = runner::store_volume_name(user_id, capability_id);
        #[cfg(test)]
        let removed: Result<()> = self.probe(|probe| {
            if probe.wipes_fail {
                Err(anyhow!("the probe was told to fail"))
            } else {
                probe.wiped.push(volume.clone());
                Ok(())
            }
        });
        #[cfg(not(test))]
        let removed = self.runner.remove_volume(&volume).await;
        match removed {
            Ok(()) => {
                skill_store::forget(db, user_id, capability_id).await?;
                info!(capability = %capability_id, "Removed a person's private store");
                Ok(true)
            }
            Err(error) => {
                warn!(capability = %capability_id, "A private store could not be removed yet: {error}");
                Ok(false)
            }
        }
    }

    /// Try again to remove every store that is marked for it. Called
    /// periodically by the background reaper.
    pub async fn finish_store_wipes(&self, db: &sqlx::SqlitePool) {
        let waiting = match skill_store::wiping(db).await {
            Ok(waiting) => waiting,
            Err(error) => {
                warn!("Could not read the stores that are to be removed: {error}");
                return;
            }
        };
        for store in waiting {
            if let Err(error) = self
                .wipe_store(db, &store.user_id, &store.capability_id)
                .await
            {
                warn!(capability = %store.capability_id, "A private store could not be removed: {error}");
            }
        }
    }

    /// Stop every container of one capability that runs for one person.
    pub async fn stop_containers_of(&self, user_id: &str, capability_id: &str) {
        let mut keys: Vec<String> = self
            .active
            .read()
            .await
            .iter()
            .filter(|(_, ac)| {
                ac.user_id.as_deref() == Some(user_id) && ac.running.capability_id == capability_id
            })
            .map(|(key, _)| key.clone())
            .collect();
        // Theirs by its key, whether or not it is running: a start that is
        // under way is waited for and then stopped.
        let own = person_key(user_id, capability_id);
        if !keys.contains(&own) {
            keys.push(own);
        }
        for key in keys {
            self.remove_active(&key).await;
            self.last_invoked.write().await.remove(&key);
        }
    }

    /// Call a tool for core itself, with nobody in a conversation: a poll of
    /// something a skill lets the Selu watch. It runs with the user's own
    /// credentials and egress rules, exactly as if they had asked in chat.
    ///
    /// The caller owns the container's life: unless `keep_warm`, a container
    /// this call had to start is stopped right after it, instead of idling
    /// until the reaper finds it. A shared or per-person container that was
    /// already running, or is in use by someone else, is left alone.
    pub async fn invoke_unattended(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        user_id: &str,
        agent_id: &str,
        cred_store: &CredentialStore,
        db: &sqlx::SqlitePool,
        keep_warm: bool,
    ) -> Result<String> {
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let scope = unattended_scope(user_id);
        let key = container_key(manifest, &scope, Some(user_id));
        let was_running = self.is_running(&key).await;
        let result = self
            .invoke(
                manifests,
                &format!("{capability_id}__{tool_name}"),
                args,
                &scope,
                user_id,
                agent_id,
                cred_store,
                db,
            )
            .await;
        if !keep_warm && !was_running {
            let in_use = match manifest.pooled_policy() {
                Some(policy) => {
                    let max = policy.max_concurrent.max(1);
                    self.pooled_semaphores
                        .read()
                        .await
                        .get(&key)
                        .is_some_and(|semaphore| semaphore.available_permits() < max as usize)
                }
                None => false,
            };
            // A stream opened on it meanwhile keeps it.
            let listened = self.listened.read().await.contains_key(&key);
            if !in_use && !listened {
                self.remove_active(&key).await;
                self.last_invoked.write().await.remove(&key);
            }
        }
        result
    }

    /// Open a stream on a tool for core itself and keep it open: the skill
    /// sends a chunk whenever it has something. Like
    /// [`invoke_unattended`](Self::invoke_unattended) this runs with nobody
    /// in a conversation, as the user, with their credentials and egress
    /// rules, in the same container their polls use.
    ///
    /// The container is started if needed and is kept out of the idle
    /// reapers until [`close_listener`](Self::close_listener) is called for
    /// the returned stream. There is no time limit on the stream.
    pub async fn open_listener(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        user_id: &str,
        agent_id: &str,
        cred_store: &CredentialStore,
        db: &sqlx::SqlitePool,
    ) -> Result<OpenListener> {
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let credentials = resolve_credentials(cred_store, manifest, user_id)
            .await
            .map_err(|e: PermissionError| anyhow!("{}", e))?;
        let scope = unattended_scope(user_id);
        let key = container_key(manifest, &scope, Some(user_id));
        let shared = manifest.is_shared();
        let egress_policy = if shared {
            crate::capabilities::egress_proxy::ContainerEgressPolicy {
                capability_id: capability_id.to_string(),
                mode: manifest.network.mode.clone(),
                allowed_hosts: manifest.network.hosts.clone(),
                denied_hosts: Vec::new(),
            }
        } else {
            self.resolve_egress_policy(manifest, capability_id, &scope, user_id, agent_id, db)
                .await?
        };

        // Held before the container is looked for, so no reaper can take it
        // between its start and the stream.
        {
            let mut listened = self.listened.write().await;
            let hold = listened.entry(key.clone()).or_insert(ListenerHold {
                streams: 0,
                pooled_max: None,
            });
            hold.streams += 1;
            hold.pooled_max = manifest
                .pooled_policy()
                .map(|policy| policy.max_concurrent.max(1) as usize);
        }
        self.mark_used(&key).await;

        let (scope_for_start, user_for_start) = start_identity(manifest, &scope, user_id);
        let opened = async {
            let client = self
                .get_or_start(
                    agent_id,
                    manifests,
                    capability_id,
                    &key,
                    scope_for_start.as_deref(),
                    user_for_start,
                    &egress_policy,
                    false,
                    Some(db),
                )
                .await?;
            let context = self.call_context(manifest, user_id, cred_store, db).await?;
            let listening = client.for_listening().await?;
            listening
                .stream_invoke(tool_name, args, credentials, &context, &scope, &scope)
                .await
        }
        .await;
        match opened {
            Ok(chunks) => Ok(OpenListener {
                container: key,
                chunks,
            }),
            Err(error) => {
                // A container that no longer answers is put away, so the
                // next attempt starts a fresh one. One that answered — with
                // whatever words — stays: it may hold a person's live link.
                let dead = failure::is_container_lost(&error);
                self.release_hold(&key, dead).await;
                Err(error)
            }
        }
    }

    /// Core no longer listens on a stream: when it was the last one on its
    /// container, the container is stopped — unless someone else is using a
    /// shared or per-person one right now, which is then left to the idle
    /// reaper.
    pub async fn close_listener(&self, container: &str) {
        self.release_hold(container, false).await;
    }

    async fn release_hold(&self, key: &str, discard: bool) {
        let last = {
            let mut listened = self.listened.write().await;
            match listened.get_mut(key) {
                Some(hold) if hold.streams > 1 => {
                    hold.streams -= 1;
                    None
                }
                Some(_) => listened.remove(key),
                None => None,
            }
        };
        let Some(hold) = last else {
            if discard {
                self.remove_active(key).await;
            }
            return;
        };
        let in_use = match hold.pooled_max {
            Some(max) => self
                .pooled_semaphores
                .read()
                .await
                .get(key)
                .is_some_and(|semaphore| semaphore.available_permits() < max),
            None => false,
        };
        // A person's own container goes on for a while: what they ask next
        // in chat finds the connection it holds still up.
        let personal = key.starts_with(PERSON_KEY_PREFIX);
        if (in_use || personal) && !discard {
            // From now on it is idle like any other container.
            self.mark_used(key).await;
        } else {
            self.remove_active(key).await;
            self.last_invoked.write().await.remove(key);
        }
    }

    /// The containers core is listening on right now.
    pub async fn listened_containers(&self) -> Vec<String> {
        self.listened.read().await.keys().cloned().collect()
    }

    /// Invoke a specific tool on a specific capability with explicit
    /// credentials. This is used by internal control-plane flows
    /// (e.g. dynamic tool discovery) and bypasses tool-name resolution.
    ///
    /// `scope_id` takes the place a conversation id has in a turn: it keys
    /// the container, and [`close_scope`](Self::close_scope) stops it.
    pub async fn invoke_direct(
        &self,
        agent_id: &str,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        credentials: Value,
        scope_id: &str,
        thread_id: &str,
    ) -> Result<String> {
        self.invoke_direct_inner(
            agent_id,
            manifests,
            capability_id,
            tool_name,
            args,
            credentials,
            scope_id,
            thread_id,
            false,
        )
        .await
    }

    /// Invoke a control-plane tool while the caller already holds the shared
    /// Docker maintenance lease.
    pub async fn invoke_direct_with_maintenance_lease(
        &self,
        agent_id: &str,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        credentials: Value,
        scope_id: &str,
        thread_id: &str,
    ) -> Result<String> {
        self.invoke_direct_inner(
            agent_id,
            manifests,
            capability_id,
            tool_name,
            args,
            credentials,
            scope_id,
            thread_id,
            true,
        )
        .await
    }

    async fn invoke_direct_inner(
        &self,
        agent_id: &str,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        tool_name: &str,
        args: Value,
        credentials: Value,
        scope_id: &str,
        thread_id: &str,
        maintenance_lease_held: bool,
    ) -> Result<String> {
        if !manifests.contains_key(capability_id) {
            return Err(anyhow!("Unknown capability '{}'", capability_id));
        }
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let egress_policy = crate::capabilities::egress_proxy::ContainerEgressPolicy {
            capability_id: capability_id.to_string(),
            mode: manifest.network.mode.clone(),
            allowed_hosts: manifest.network.hosts.clone(),
            denied_hosts: Vec::new(),
        };
        // Control-plane flows run in an ephemeral scope, so they always use
        // exclusive keying even if the manifest normally enables sharing.
        // They run for nobody: no person's store is mounted and no key sent.
        let key = exclusive_key(scope_id, capability_id);
        self.mark_used(&key).await;
        let client = self
            .get_or_start(
                agent_id,
                manifests,
                capability_id,
                &key,
                Some(scope_id),
                None, // no user_id for internal flows
                &egress_policy,
                maintenance_lease_held,
                None,
            )
            .await?;
        client
            .invoke(
                tool_name,
                args,
                credentials,
                &Value::Null,
                scope_id,
                thread_id,
            )
            .await
    }

    pub async fn upload_input_artifact(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        thread_id: &str,
        user_id: &str,
        agent_id: &str,
        db: &sqlx::SqlitePool,
        filename: &str,
        mime_type: &str,
        data: &[u8],
    ) -> Result<String> {
        let client = self
            .client_for_files(manifests, capability_id, thread_id, user_id, agent_id, db)
            .await?;
        client
            .upload_input_artifact(filename, mime_type, data)
            .await
    }

    pub async fn download_output_artifact(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        thread_id: &str,
        user_id: &str,
        agent_id: &str,
        db: &sqlx::SqlitePool,
        capability_artifact_id: &str,
    ) -> Result<Vec<u8>> {
        let client = self
            .client_for_files(manifests, capability_id, thread_id, user_id, agent_id, db)
            .await?;
        client
            .download_output_artifact(capability_artifact_id)
            .await
    }

    /// The container a conversation's tool calls go to, for handing it a
    /// file or fetching one from it.
    async fn client_for_files(
        &self,
        manifests: &HashMap<String, CapabilityManifest>,
        capability_id: &str,
        thread_id: &str,
        user_id: &str,
        agent_id: &str,
        db: &sqlx::SqlitePool,
    ) -> Result<CapabilityGrpcClient> {
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let shared = manifest.is_shared();
        let key = container_key(manifest, thread_id, Some(user_id));
        self.mark_used(&key).await;
        let egress_policy = if shared {
            crate::capabilities::egress_proxy::ContainerEgressPolicy {
                capability_id: capability_id.to_string(),
                mode: manifest.network.mode.clone(),
                allowed_hosts: manifest.network.hosts.clone(),
                denied_hosts: Vec::new(),
            }
        } else {
            self.resolve_egress_policy(manifest, capability_id, thread_id, user_id, agent_id, db)
                .await?
        };
        let (scope_for_start, user_for_start) = start_identity(manifest, thread_id, user_id);
        self.get_or_start(
            agent_id,
            manifests,
            capability_id,
            &key,
            scope_for_start.as_deref(),
            user_for_start,
            &egress_policy,
            false,
            Some(db),
        )
        .await
    }

    /// Shut down the exclusive containers of one scope — a conversation that
    /// was deleted or whose workspace expired, or a control-plane scope.
    /// Shared and per-person containers are not touched.
    pub async fn close_scope(&self, scope_id: &str) {
        let prefix = format!("{}::", scope_id);
        let keys: Vec<String> = self
            .running_keys()
            .await
            .iter()
            .filter(|k| {
                !k.starts_with(SHARED_KEY_PREFIX)
                    && !k.starts_with(PERSON_KEY_PREFIX)
                    && k.starts_with(&prefix)
            })
            .cloned()
            .collect();

        for key in keys {
            if let Some(capability_id) = self.stop_key(&key).await {
                self.last_invoked.write().await.remove(&key);
                info!(scope = %scope_id, capability = %capability_id, "Stopped capability container for closed scope");
            }
        }

        self.network_policy_cache
            .write()
            .await
            .retain(|k, _| !k.ends_with(&format!("::{}", scope_id)));
    }

    /// Shut down all containers for a specific capability (across all conversations).
    /// Used during agent updates to stop old containers before replacing files.
    pub async fn close_capability(&self, capability_id: &str) {
        let suffix = format!("::{}", capability_id);
        let keys: Vec<String> = self
            .running_keys()
            .await
            .iter()
            .filter(|k| k.ends_with(&suffix))
            .cloned()
            .collect();

        for key in keys {
            if self.stop_key(&key).await.is_some() {
                self.last_invoked.write().await.remove(&key);
                info!(capability = %capability_id, "Stopped capability container for update");
            }
        }
        self.network_policy_cache
            .write()
            .await
            .retain(|k, _| !k.contains(&format!("::{}::", capability_id)));
    }

    /// Stop containers nobody has used for a while: an exclusive container
    /// after [`EXCLUSIVE_IDLE_TIMEOUT`], a shared or per-person one after its
    /// manifest's `idle_timeout_seconds`. Called periodically by the
    /// background reaper.
    pub async fn close_idle(&self, manifests: &HashMap<String, CapabilityManifest>) {
        let idle = {
            let last_invoked = self.last_invoked.read().await;
            idle_container_keys(&last_invoked, manifests, Instant::now())
        };

        for (key, elapsed) in idle {
            // Core is listening on it: quiet is not idle.
            if self.listened.read().await.contains_key(&key) {
                continue;
            }
            let pooled_capability = pooled_capability_of(&key);
            if let Some(cap_id) = pooled_capability {
                // Check the semaphore: skip if there are in-flight invocations.
                if let Some(sem) = self.pooled_semaphores.read().await.get(&key) {
                    let max = manifests
                        .get(cap_id)
                        .and_then(|m| m.pooled_policy())
                        .map_or(1, |p| p.max_concurrent.max(1));
                    if sem.available_permits() < max as usize {
                        debug!(capability = %cap_id, "Skipping idle close — in-flight invocations");
                        continue;
                    }
                }
            }

            if let Some(capability_id) = self.stop_key(&key).await {
                info!(
                    key = %key,
                    capability = %capability_id,
                    idle_secs = elapsed.as_secs(),
                    "Stopped idle capability container"
                );
            }

            // Clean up tracking state for the closed container.
            self.last_invoked.write().await.remove(&key);
            if pooled_capability.is_some() {
                self.pooled_semaphores.write().await.remove(&key);
            }
        }
    }

    /// Shut down **all** active containers (used during graceful shutdown).
    pub async fn close_all(&self) {
        let mut active = self.active.write().await;
        let count = active.len();
        if count == 0 {
            return;
        }
        info!("Shutting down {} active capability container(s)...", count);
        let entries: Vec<(String, ActiveCapability)> = active.drain().collect();
        // Drop the lock before doing potentially slow Docker calls
        drop(active);
        for (key, ac) in entries {
            self.runner.stop(&ac.running).await;
            info!(key = %key, capability = %ac.running.capability_id, "Stopped capability container (shutdown)");
        }
        self.network_policy_cache.write().await.clear();
        self.last_invoked.write().await.clear();
        self.listened.write().await.clear();
    }

    pub async fn invalidate_network_policy_cache(
        &self,
        user_id: &str,
        agent_id: &str,
        capability_id: &str,
    ) {
        let prefix = format!("{}::{}::{}::", user_id, agent_id, capability_id);
        self.network_policy_cache
            .write()
            .await
            .retain(|k, _| !k.starts_with(&prefix));
    }

    // ── Private helpers ───────────────────────────────────────────────────────

    /// The one who may start or stop the container of a key right now.
    fn lifecycle_of(&self, key: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.lifecycle
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.to_string())
            .or_default()
            .clone()
    }

    /// The keys of every container that is running.
    async fn running_keys(&self) -> Vec<String> {
        #[allow(unused_mut)]
        let mut keys: Vec<String> = self.active.read().await.keys().cloned().collect();
        #[cfg(test)]
        keys.extend(self.probe(|probe| probe.running.iter().cloned().collect::<Vec<_>>()));
        keys
    }

    /// Whether the container of a key is running.
    async fn is_running(&self, key: &str) -> bool {
        #[cfg(test)]
        if self.probe(|probe| probe.running.contains(key)) {
            return true;
        }
        self.active.read().await.contains_key(key)
    }

    async fn get_or_start(
        &self,
        agent_id: &str,
        manifests: &HashMap<String, CapabilityManifest>,
        cap_id: &str,
        key: &str,
        scope_for_start: Option<&str>,
        user_id: Option<&str>,
        egress_policy: &crate::capabilities::egress_proxy::ContainerEgressPolicy,
        maintenance_lease_held: bool,
        db: Option<&sqlx::SqlitePool>,
    ) -> Result<CapabilityGrpcClient> {
        let manifest = manifests
            .get(cap_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", cap_id))?;
        #[cfg(test)]
        if let Some(client) = self.stand_ins.read().await.get(cap_id).cloned() {
            if self.probe(|probe| probe.running.contains(key)) {
                return Ok(client);
            }
            let lifecycle = self.lifecycle_of(key);
            let _starting = lifecycle.lock().await;
            if self.probe(|probe| probe.running.contains(key)) {
                return Ok(client);
            }
            self.store_is_usable(manifest, user_id, db).await?;
            // A container takes a moment to come up.
            tokio::time::sleep(Duration::from_millis(15)).await;
            self.probe(|probe| {
                probe.running.insert(key.to_string());
                probe.starts.push(key.to_string());
            });
            return Ok(client);
        }

        // Normal invocations acquire exactly one shared lease before observing
        // active state. Staged discovery already runs under the caller's
        // exclusive lease and must not recursively acquire this fair RwLock.
        let _maintenance_lease = if maintenance_lease_held {
            None
        } else {
            Some(self.runner.shared_maintenance_lease().await)
        };
        if !maintenance_lease_held {
            self.runner
                .validate_current_manifest(agent_id, manifest)
                .await?;
        }

        if let Some(client) = self.running_client(key, egress_policy).await {
            return Ok(client);
        }

        // One start at a time per key: whoever comes second finds the
        // container the first one started.
        let lifecycle = self.lifecycle_of(key);
        let _starting = lifecycle.lock().await;
        if let Some(client) = self.running_client(key, egress_policy).await {
            return Ok(client);
        }
        self.store_is_usable(manifest, user_id, db).await?;

        debug!(capability = %cap_id, key = %key, "Starting capability container");
        let running = if maintenance_lease_held {
            self.runner
                .start_staged_with_maintenance_lease(
                    manifest,
                    scope_for_start,
                    user_id,
                    egress_policy,
                )
                .await?
        } else {
            self.runner
                .start_with_maintenance_lease(
                    agent_id,
                    manifest,
                    scope_for_start,
                    user_id,
                    egress_policy,
                )
                .await?
        };
        // The container is told the name its own package gives the
        // capability, as it always was: the key is this Selu's business.
        let client =
            match CapabilityGrpcClient::connect(&running.grpc_addr, manifest.declared_id()).await {
                Ok(client) => client,
                Err(error) => {
                    // Not left running where nobody would ever find it.
                    self.runner.stop(&running).await;
                    return Err(error);
                }
            };

        self.active.write().await.insert(
            key.to_string(),
            ActiveCapability {
                running,
                client: client.clone(),
                user_id: user_id.map(str::to_string),
            },
        );
        Ok(client)
    }

    /// The client of a container that is running, with its egress rules
    /// brought up to date.
    async fn running_client(
        &self,
        key: &str,
        egress_policy: &crate::capabilities::egress_proxy::ContainerEgressPolicy,
    ) -> Option<CapabilityGrpcClient> {
        let (client, token) = {
            let active = self.active.read().await;
            let ac = active.get(key)?;
            (ac.client.clone(), ac.running.egress_token.clone())
        };
        self.runner
            .update_policy(&token, egress_policy.clone())
            .await;
        Some(client)
    }

    /// A container is not started onto a store that is being removed: what
    /// it would write there would be gone, or worse, be kept.
    async fn store_is_usable(
        &self,
        manifest: &CapabilityManifest,
        user_id: Option<&str>,
        db: Option<&sqlx::SqlitePool>,
    ) -> Result<()> {
        let (Some(user_id), Some(db)) = (user_id, db) else {
            return Ok(());
        };
        if !has_store(manifest) {
            return Ok(());
        }
        if skill_store::ensure(db, user_id, &manifest.id)
            .await?
            .is_wiping()
        {
            return Err(anyhow!(
                "The store of capability '{}' is being removed",
                manifest.id
            ));
        }
        Ok(())
    }

    /// Note that a container is in use, so the idle reaper leaves it alone.
    async fn mark_used(&self, key: &str) {
        self.last_invoked
            .write()
            .await
            .insert(key.to_string(), Instant::now());
    }

    /// Stop the container of a key, if it runs. Waits for a start of the
    /// same key that is under way, so that what was just started is what is
    /// stopped. Returns the capability it was of.
    async fn stop_key(&self, key: &str) -> Option<String> {
        let lifecycle = self.lifecycle_of(key);
        let _stopping = lifecycle.lock().await;
        #[cfg(test)]
        if self.probe(|probe| probe.running.remove(key)) {
            return key
                .rsplit_once("::")
                .map(|(_, capability_id)| capability_id.to_string());
        }
        let stopped = self.active.write().await.remove(key);
        match stopped {
            Some(ac) => {
                self.runner.stop(&ac.running).await;
                Some(ac.running.capability_id)
            }
            None => None,
        }
    }

    /// Remove an active container entry by key (used for crash recovery).
    async fn remove_active(&self, key: &str) {
        self.stop_key(key).await;
    }

    /// Get or create the concurrency-limiting semaphore of a container that
    /// outlives one conversation.
    async fn get_or_create_semaphore(
        &self,
        key: &str,
        manifest: &CapabilityManifest,
    ) -> Arc<Semaphore> {
        let semaphores = self.pooled_semaphores.read().await;
        if let Some(sem) = semaphores.get(key) {
            return sem.clone();
        }
        drop(semaphores);

        let max_concurrent = manifest
            .pooled_policy()
            .map_or(1, |p| p.max_concurrent.max(1));
        let sem = Arc::new(Semaphore::new(max_concurrent as usize));
        self.pooled_semaphores
            .write()
            .await
            .entry(key.to_string())
            .or_insert(sem)
            .clone()
    }

    async fn resolve_egress_policy(
        &self,
        manifest: &CapabilityManifest,
        cap_id: &str,
        thread_id: &str,
        user_id: &str,
        agent_id: &str,
        db: &sqlx::SqlitePool,
    ) -> Result<crate::capabilities::egress_proxy::ContainerEgressPolicy> {
        let cache_key = network_policy_cache_key(user_id, agent_id, cap_id, thread_id);
        if let Some(policy) = {
            let cache = self.network_policy_cache.read().await;
            cache
                .get(&cache_key)
                .filter(|cached| cached.fetched_at.elapsed() <= NETWORK_POLICY_CACHE_TTL)
                .map(|cached| cached.policy.clone())
        } {
            return Ok(policy);
        }

        let effective = network_policy::resolve_effective_policy(
            db,
            user_id,
            agent_id,
            cap_id,
            &manifest.network,
        )
        .await?;
        let resolved = crate::capabilities::egress_proxy::ContainerEgressPolicy {
            capability_id: cap_id.to_string(),
            mode: effective.mode,
            allowed_hosts: effective.allowed_hosts,
            denied_hosts: effective.denied_hosts,
        };
        self.network_policy_cache.write().await.insert(
            cache_key,
            CachedEgressPolicy {
                policy: resolved.clone(),
                fetched_at: Instant::now(),
            },
        );
        Ok(resolved)
    }
}

fn network_policy_cache_key(
    user_id: &str,
    agent_id: &str,
    capability_id: &str,
    thread_id: &str,
) -> String {
    format!(
        "{}::{}::{}::{}",
        user_id, agent_id, capability_id, thread_id
    )
}

/// Whether a person's container of this capability has a private store.
fn has_store(manifest: &CapabilityManifest) -> bool {
    manifest.store.enabled && !manifest.is_shared()
}

/// Compute the key of a capability container.
///
/// Shared capabilities use `"shared::{capability_id}"` (one container for
/// everyone). A capability that keeps one container per person uses
/// `"person::{user_id}::{capability_id}"` — whichever conversation the call
/// comes from, and for what core does for that person on its own. Exclusive
/// capabilities use `"{thread_id}::{capability_id}"` (one per conversation).
fn container_key(manifest: &CapabilityManifest, thread_id: &str, user_id: Option<&str>) -> String {
    if manifest.is_shared() {
        return format!("{}{}", SHARED_KEY_PREFIX, manifest.id);
    }
    match user_id {
        Some(user_id) if manifest.is_per_person() => person_key(user_id, &manifest.id),
        _ => exclusive_key(thread_id, &manifest.id),
    }
}

/// The key of the one container a person has of a capability.
pub(crate) fn person_key(user_id: &str, capability_id: &str) -> String {
    format!("{PERSON_KEY_PREFIX}{user_id}::{capability_id}")
}

/// What a container is started as: the scope it is told and the person it
/// runs for. A shared one has neither; a person's own is told the scope of
/// what core does for them, whoever started it.
fn start_identity<'a>(
    manifest: &CapabilityManifest,
    thread_id: &str,
    user_id: &'a str,
) -> (Option<String>, Option<&'a str>) {
    if manifest.is_shared() {
        (None, None)
    } else if manifest.is_per_person() {
        (Some(unattended_scope(user_id)), Some(user_id))
    } else {
        (Some(thread_id.to_string()), Some(user_id))
    }
}

/// The scope of calls core makes on its own for one user. It takes the place
/// a conversation id has in a turn.
pub fn unattended_scope(user_id: &str) -> String {
    format!("watch-{user_id}")
}

/// Key of a container that belongs to one scope (a conversation, or the
/// ephemeral scope of a control-plane call).
fn exclusive_key(scope_id: &str, capability_id: &str) -> String {
    format!("{}::{}", scope_id, capability_id)
}

/// The capability of a container that outlives one conversation, from its
/// key: one for everyone, or one per person.
fn pooled_capability_of(key: &str) -> Option<&str> {
    if let Some(capability_id) = key.strip_prefix(SHARED_KEY_PREFIX) {
        return Some(capability_id);
    }
    key.strip_prefix(PERSON_KEY_PREFIX)
        .and_then(|rest| rest.rsplit_once("::"))
        .map(|(_, capability_id)| capability_id)
}

/// How long the container behind `key` may go unused.
fn idle_limit(key: &str, manifests: &HashMap<String, CapabilityManifest>) -> Duration {
    match pooled_capability_of(key) {
        Some(cap_id) => manifests
            .get(cap_id)
            .and_then(|m| m.pooled_policy())
            .map_or(DEFAULT_SHARED_IDLE_TIMEOUT, |p| {
                Duration::from_secs(p.idle_timeout_seconds)
            }),
        None => EXCLUSIVE_IDLE_TIMEOUT,
    }
}

/// The containers that have been unused for longer than their limit, with
/// how long each has been idle.
fn idle_container_keys(
    last_invoked: &HashMap<String, Instant>,
    manifests: &HashMap<String, CapabilityManifest>,
    now: Instant,
) -> Vec<(String, Duration)> {
    last_invoked
        .iter()
        .filter_map(|(key, last)| {
            let elapsed = now.saturating_duration_since(*last);
            (elapsed > idle_limit(key, manifests)).then(|| (key.clone(), elapsed))
        })
        .collect()
}

/// Given a tool_name from the LLM, find which capability it belongs to and
/// return `(capability_id, bare_tool_name)`.

fn resolve_tool(
    manifests: &HashMap<String, CapabilityManifest>,
    tool_name: &str,
) -> Result<(String, String)> {
    if let Some((cap_id, bare)) = tool_name.split_once("__") {
        if manifests.contains_key(cap_id) {
            return Ok((cap_id.to_string(), bare.to_string()));
        }
    }

    for (cap_id, manifest) in manifests {
        if manifest.tools.iter().any(|t| t.name == tool_name) {
            return Ok((cap_id.clone(), tool_name.to_string()));
        }
    }

    Err(anyhow!(
        "No capability found that provides tool '{}'",
        tool_name
    ))
}

/// Build `ToolSpec` objects from all capability manifests, with tool names
/// namespaced as `"{cap_id}__{tool_name}"`.
///
/// Tool-call authorization (allow / ask / block) is now handled by the
/// per-user tool policy system rather than the manifest's
/// `requires_confirmation` flag. This function only builds the specs
/// that are exposed to the LLM.
pub fn build_tool_specs(
    manifests: &HashMap<String, CapabilityManifest>,
) -> Vec<crate::llm::provider::ToolSpec> {
    let mut specs = Vec::new();
    for (cap_id, manifest) in manifests {
        for tool in &manifest.tools {
            let namespaced = format!("{}__{}", cap_id, tool.name);
            specs.push(crate::llm::provider::ToolSpec {
                name: namespaced.clone(),
                description: tool.description.clone(),
                parameters: tool.input_schema.clone(),
            });
        }
    }
    specs
}

/// The tools of these capabilities whose skill declared a risk class — what
/// a run nobody is watching is offered. What a tool of an unknown kind does
/// cannot be judged without the user there.
pub fn build_classified_tool_specs(
    manifests: &HashMap<String, CapabilityManifest>,
) -> Vec<crate::llm::provider::ToolSpec> {
    let mut specs = Vec::new();
    for (cap_id, manifest) in manifests {
        for tool in &manifest.tools {
            let classified = tool
                .risk
                .as_deref()
                .and_then(crate::permissions::tool_policy::Risk::from_declared)
                .is_some();
            if classified {
                specs.push(crate::llm::provider::ToolSpec {
                    name: format!("{}__{}", cap_id, tool.name),
                    description: tool.description.clone(),
                    parameters: tool.input_schema.clone(),
                });
            }
        }
    }
    specs.sort_by(|a, b| a.name.cmp(&b.name));
    specs
}

/// Mark workspace activity for an environment capability invocation.
///
/// Only capabilities with `class: environment` and `filesystem: workspace`
/// are tracked. A row is created in `workspaces` on first use and touched
/// (`last_active_at`) on every subsequent invocation.
pub async fn touch_workspace_activity(
    db: &sqlx::SqlitePool,
    manifest: &CapabilityManifest,
    thread_id: &str,
) -> Result<()> {
    use crate::capabilities::manifest::{CapabilityClass, FilesystemPolicy};

    if manifest.class != CapabilityClass::Environment
        || manifest.filesystem != FilesystemPolicy::Workspace
    {
        return Ok(());
    }

    let existing = sqlx::query_scalar!(
        "SELECT id
         FROM workspaces
         WHERE thread_id = ? AND capability_id = ? AND status != 'destroyed'
         ORDER BY created_at DESC
         LIMIT 1",
        thread_id,
        manifest.id,
    )
    .fetch_optional(db)
    .await?
    .flatten();

    if let Some(ws_id) = existing {
        sqlx::query!(
            "UPDATE workspaces
             SET status = 'active',
                 suspended_at = NULL,
                 last_active_at = datetime('now')
             WHERE id = ?",
            ws_id,
        )
        .execute(db)
        .await?;
        return Ok(());
    }

    let ws_id = Uuid::new_v4().to_string();
    sqlx::query!(
        "INSERT INTO workspaces (id, thread_id, capability_id, status, last_active_at)
         VALUES (?, ?, ?, 'active', datetime('now'))",
        ws_id,
        thread_id,
        manifest.id,
    )
    .execute(db)
    .await?;

    Ok(())
}

/// Mark cache volume activity for a capability invocation.
///
/// Only capabilities with `cache.enabled: true` are tracked.
/// Creates a row in `cache_volumes` on first use (per user + capability)
/// and touches `last_active_at` on every subsequent invocation.
pub async fn touch_cache_volume_activity(
    db: &sqlx::SqlitePool,
    manifest: &CapabilityManifest,
    user_id: &str,
) -> Result<()> {
    if !manifest.cache.enabled {
        return Ok(());
    }

    let existing = sqlx::query(
        "SELECT id
         FROM cache_volumes
         WHERE user_id = ? AND capability_id = ? AND status = 'active'
         LIMIT 1",
    )
    .bind(user_id)
    .bind(&manifest.id)
    .fetch_optional(db)
    .await?;

    if let Some(row) = existing {
        let cv_id: String = row.get("id");
        sqlx::query(
            "UPDATE cache_volumes
             SET last_active_at = datetime('now')
             WHERE id = ?",
        )
        .bind(cv_id)
        .execute(db)
        .await?;
        return Ok(());
    }

    let cv_id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO cache_volumes (id, user_id, capability_id, last_active_at)
         VALUES (?, ?, ?, datetime('now'))",
    )
    .bind(cv_id)
    .bind(user_id)
    .bind(&manifest.id)
    .execute(db)
    .await?;

    Ok(())
}

/// Purge a single cache volume by its database ID.
///
/// Removes the Docker volume and marks the row as `destroyed`.
/// Returns `true` if the volume was found and purged.
pub async fn purge_cache_volume(
    db: &sqlx::SqlitePool,
    cache_id: &str,
    restrict_user_id: Option<&str>,
) -> Result<bool> {
    // Look up the cache volume, optionally restricting to a specific user.
    let row = if let Some(uid) = restrict_user_id {
        sqlx::query(
            "SELECT id, user_id, capability_id
             FROM cache_volumes
             WHERE id = ? AND user_id = ? AND status = 'active'",
        )
        .bind(cache_id)
        .bind(uid)
        .fetch_optional(db)
        .await?
    } else {
        sqlx::query(
            "SELECT id, user_id, capability_id
             FROM cache_volumes
             WHERE id = ? AND status = 'active'",
        )
        .bind(cache_id)
        .fetch_optional(db)
        .await?
    };

    let row = match row {
        Some(r) => r,
        None => return Ok(false),
    };

    let cv_id: String = row.get("id");
    let user_id: String = row.get("user_id");
    let cap_id: String = row.get("capability_id");
    let volume_name = format!("selu-cache-{}-{}", user_id, cap_id);

    match bollard::Docker::connect_with_local_defaults() {
        Ok(docker) => {
            if let Err(e) = docker
                .remove_volume(
                    &volume_name,
                    None::<bollard::query_parameters::RemoveVolumeOptions>,
                )
                .await
            {
                warn!(volume = %volume_name, "Failed to remove cache volume: {e}");
            } else {
                info!(volume = %volume_name, "Purged cache volume");
            }
        }
        Err(e) => warn!("Cannot connect to Docker for cache purge: {e}"),
    }

    sqlx::query("UPDATE cache_volumes SET status = 'destroyed' WHERE id = ?")
        .bind(&cv_id)
        .execute(db)
        .await?;

    Ok(true)
}

/// Clean up expired workspace volumes.
/// Checks the `workspaces` table for entries whose TTL has expired and
/// removes the corresponding Docker volumes.
pub async fn cleanup_expired_workspaces(state: &AppState) -> Result<()> {
    // Workspace volumes are keyed by conversation. Expire conversations where
    // all active workspace rows are beyond TTL.
    let expired_threads = sqlx::query_scalar!(
        r#"SELECT thread_id AS "thread_id!"
           FROM workspaces
           WHERE status = 'active'
           GROUP BY thread_id
           HAVING MAX(datetime(COALESCE(last_active_at, created_at), '+' || ttl_hours || ' hours')) < datetime('now')"#,
    )
    .fetch_all(&state.db)
    .await?;

    if expired_threads.is_empty() {
        return Ok(());
    }

    info!(
        "Found {} conversation(s) with an expired workspace to clean up",
        expired_threads.len()
    );

    for thread_id in &expired_threads {
        destroy_thread_workspace(state, thread_id).await;
    }

    Ok(())
}

/// Stop a conversation's exclusive containers, remove its workspace volume
/// and mark its workspace rows destroyed. Used when the workspace expires
/// and when the conversation is deleted.
pub async fn destroy_thread_workspace(state: &AppState, thread_id: &str) {
    // The volume cannot be removed while a container still mounts it.
    state.capabilities.close_scope(thread_id).await;

    let has_workspace = sqlx::query_scalar!(
        "SELECT COUNT(*) FROM workspaces WHERE thread_id = ? AND status != 'destroyed'",
        thread_id,
    )
    .fetch_one(&state.db)
    .await
    .unwrap_or(0)
        > 0;
    if !has_workspace {
        return;
    }

    let volume_name = runner::workspace_volume_name(thread_id);
    match bollard::Docker::connect_with_local_defaults() {
        Ok(docker) => {
            if let Err(e) = docker
                .remove_volume(
                    &volume_name,
                    None::<bollard::query_parameters::RemoveVolumeOptions>,
                )
                .await
            {
                warn!(volume = %volume_name, "Failed to remove workspace volume: {e}");
            } else {
                info!(volume = %volume_name, "Removed workspace volume");
            }
        }
        Err(e) => {
            warn!("Cannot connect to Docker for volume cleanup: {e}");
        }
    }

    if let Err(e) = sqlx::query!(
        "UPDATE workspaces
         SET status = 'destroyed'
         WHERE thread_id = ? AND status != 'destroyed'",
        thread_id,
    )
    .execute(&state.db)
    .await
    {
        warn!(thread_id = %thread_id, "Failed to mark workspaces destroyed: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::manifest::{
        CachePolicy, CapabilityClass, CredentialDeclaration, FilesystemPolicy, NetworkPolicy,
        ResourceLimits, ToolSource,
    };
    use sqlx::SqlitePool;

    fn env_manifest(cap_id: &str, filesystem: FilesystemPolicy) -> CapabilityManifest {
        CapabilityManifest {
            declared_id: String::new(),
            formerly: Vec::new(),
            id: cap_id.to_string(),
            class: CapabilityClass::Environment,
            image: "test:latest".to_string(),
            tool_source: ToolSource::Manifest,
            discovery_tool_name: "list_tools".to_string(),
            tools: vec![],
            network: NetworkPolicy::default(),
            filesystem,
            credentials: Vec::<CredentialDeclaration>::new(),
            resources: ResourceLimits::default(),
            cache: CachePolicy::default(),
            sharing: None,
            prompt: String::new(),
            localized_prompts: HashMap::new(),
            proactivity: None,
            store: Default::default(),
            connect: None,
        }
    }

    async fn setup_db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE workspaces (
                id TEXT PRIMARY KEY,
                thread_id TEXT NOT NULL,
                capability_id TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'active',
                ttl_hours INTEGER NOT NULL DEFAULT 24,
                created_at TEXT NOT NULL DEFAULT (datetime('now')),
                suspended_at TEXT,
                last_active_at TEXT
            )",
        )
        .execute(&db)
        .await
        .unwrap();
        db
    }

    fn shared_manifest(cap_id: &str, idle_timeout_seconds: u64) -> CapabilityManifest {
        let mut manifest = env_manifest(cap_id, FilesystemPolicy::Temp);
        manifest.sharing = Some(crate::capabilities::manifest::SharingPolicy {
            mode: crate::capabilities::manifest::SharingMode::Shared,
            max_concurrent: 1,
            idle_timeout_seconds,
        });
        manifest
    }

    #[test]
    fn an_exclusive_container_is_keyed_by_conversation_and_a_shared_one_is_not() {
        let exclusive = env_manifest("sketchpad", FilesystemPolicy::Temp);
        assert_eq!(
            container_key(&exclusive, "thread-a", Some("anna")),
            "thread-a::sketchpad"
        );
        assert_eq!(
            container_key(&exclusive, "thread-b", Some("anna")),
            "thread-b::sketchpad"
        );

        let shared = shared_manifest("lookup", 300);
        assert_eq!(
            container_key(&shared, "thread-a", Some("anna")),
            "shared::lookup"
        );
        assert_eq!(
            container_key(&shared, "thread-a", Some("anna")),
            container_key(&shared, "thread-b", Some("ben")),
            "every conversation uses the one shared container"
        );
    }

    #[test]
    fn the_reaper_picks_containers_idle_for_longer_than_their_limit() {
        let now = Instant::now() + Duration::from_secs(24 * 60 * 60);
        let ago = |secs: u64| now - Duration::from_secs(secs);
        let manifests = HashMap::from([
            ("lookup".to_string(), shared_manifest("lookup", 120)),
            (
                "slow-lookup".to_string(),
                shared_manifest("slow-lookup", 7200),
            ),
        ]);
        let last_invoked = HashMap::from([
            // Exclusive: the limit is the one constant.
            (
                "thread-old::sketchpad".to_string(),
                ago(EXCLUSIVE_IDLE_TIMEOUT.as_secs() + 1),
            ),
            (
                "thread-busy::sketchpad".to_string(),
                ago(EXCLUSIVE_IDLE_TIMEOUT.as_secs() - 60),
            ),
            // Shared: the manifest decides, in both directions.
            ("shared::lookup".to_string(), ago(121)),
            ("shared::slow-lookup".to_string(), ago(3600)),
            // Shared, manifest gone: the default applies.
            (
                "shared::removed".to_string(),
                ago(DEFAULT_SHARED_IDLE_TIMEOUT.as_secs() + 1),
            ),
        ]);

        let mut idle: Vec<String> = idle_container_keys(&last_invoked, &manifests, now)
            .into_iter()
            .map(|(key, _)| key)
            .collect();
        idle.sort();

        assert_eq!(
            idle,
            vec![
                "shared::lookup".to_string(),
                "shared::removed".to_string(),
                "thread-old::sketchpad".to_string(),
            ]
        );
        assert_eq!(EXCLUSIVE_IDLE_TIMEOUT, Duration::from_secs(30 * 60));
    }

    #[test]
    fn workspace_volumes_are_named_after_the_conversation() {
        assert_eq!(
            runner::workspace_volume_name("0b6f3c1e-5a4d-4f0e-9a51-2f6f0c1d2e3f"),
            "selu-workspace-0b6f3c1e-5a4d-4f0e-9a51-2f6f0c1d2e3f"
        );
        assert_eq!(
            runner::workspace_volume_name("odd id/with:chars"),
            "selu-workspace-odd_id_with_chars"
        );
    }

    #[tokio::test]
    async fn touch_workspace_activity_creates_and_reuses_workspace_row() {
        let db = setup_db().await;
        let thread_id = "thread-1";
        let manifest = env_manifest("coding", FilesystemPolicy::Workspace);

        touch_workspace_activity(&db, &manifest, thread_id)
            .await
            .unwrap();
        touch_workspace_activity(&db, &manifest, thread_id)
            .await
            .unwrap();

        let count: i64 = sqlx::query(
            "SELECT COUNT(*) AS cnt
             FROM workspaces
             WHERE thread_id = ? AND capability_id = ? AND status = 'active'",
        )
        .bind(thread_id)
        .bind("coding")
        .fetch_one(&db)
        .await
        .unwrap()
        .get("cnt");

        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn touch_workspace_activity_skips_non_workspace_filesystem() {
        let db = setup_db().await;
        let manifest = env_manifest("coding", FilesystemPolicy::Temp);

        touch_workspace_activity(&db, &manifest, "thread-1")
            .await
            .unwrap();

        let count: i64 = sqlx::query("SELECT COUNT(*) AS cnt FROM workspaces")
            .fetch_one(&db)
            .await
            .unwrap()
            .get("cnt");

        assert_eq!(count, 0);
    }
}
