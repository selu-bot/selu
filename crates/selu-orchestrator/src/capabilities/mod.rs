pub mod discovery;
pub mod egress_proxy;
pub mod failure;
#[cfg(test)]
pub mod fake;
pub mod grpc;
#[cfg(test)]
mod grpc_tests;
pub mod manifest;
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
use crate::permissions::{CredentialStore, PermissionError, resolve_credentials};
use crate::state::AppState;

/// State of one running capability: the Docker container +
/// an already-connected gRPC client.
struct ActiveCapability {
    running: RunningCapability,
    client: CapabilityGrpcClient,
}

/// Streams core holds open on one container.
#[derive(Clone, Copy)]
struct ListenerHold {
    streams: usize,
    /// For a shared container: how many calls it takes at once, to tell
    /// whether someone else is using it when the last stream closes.
    shared_max: Option<usize>,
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

/// How long an exclusive (per-conversation) container may go without a tool
/// call before the idle reaper stops it. Shared containers use their
/// manifest's `idle_timeout_seconds` instead.
pub const EXCLUSIVE_IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Idle limit of a shared container whose manifest no longer says.
const DEFAULT_SHARED_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// Timeout for acquiring a shared-capability semaphore permit.
const SHARED_SEMAPHORE_TIMEOUT: Duration = Duration::from_secs(30);

/// The central orchestrator for all capability lifecycle:
///   - start containers on demand (lazy, per tool call)
///   - route tool calls to the correct container via gRPC
///   - tear down containers that sit idle, or whose conversation is deleted
///   - enforces credential permissions before each invocation
///
/// Keyed by `"{thread_id}::{capability_id}"` for exclusive containers,
/// or `"shared::{capability_id}"` for shared (cross-conversation) containers.
#[derive(Clone)]
pub struct CapabilityEngine {
    runner: CapabilityRunner,
    /// container key → active container + client
    active: Arc<RwLock<HashMap<String, ActiveCapability>>>,
    /// (user, agent, capability, thread) → effective egress policy cache
    network_policy_cache: Arc<RwLock<HashMap<String, CachedEgressPolicy>>>,
    /// Per-capability concurrency limiter for shared containers.
    shared_semaphores: Arc<RwLock<HashMap<String, Arc<Semaphore>>>>,
    /// container key → when it was last used (for idle reaping).
    last_invoked: Arc<RwLock<HashMap<String, Instant>>>,
    /// container key → how many streams core holds open on it. A container
    /// that is listened to is not idle, however long it stays quiet.
    listened: Arc<RwLock<HashMap<String, ListenerHold>>>,
    /// Tests only: capabilities answered by an in-process stand-in instead of
    /// a container, by capability id.
    #[cfg(test)]
    stand_ins: Arc<RwLock<HashMap<String, CapabilityGrpcClient>>>,
}

const NETWORK_POLICY_CACHE_TTL: Duration = Duration::from_secs(30);

impl CapabilityEngine {
    pub fn new(runner: CapabilityRunner) -> Self {
        Self {
            runner,
            active: Arc::new(RwLock::new(HashMap::new())),
            network_policy_cache: Arc::new(RwLock::new(HashMap::new())),
            shared_semaphores: Arc::new(RwLock::new(HashMap::new())),
            last_invoked: Arc::new(RwLock::new(HashMap::new())),
            listened: Arc::new(RwLock::new(HashMap::new())),
            #[cfg(test)]
            stand_ins: Arc::new(RwLock::new(HashMap::new())),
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

        let shared = manifest.is_shared();
        let key = container_key(manifest, thread_id);

        // For shared containers, use the manifest's declared network policy directly
        // (per-user overrides would conflict between conversations sharing the container).
        let egress_policy = if shared {
            crate::capabilities::egress_proxy::ContainerEgressPolicy {
                capability_id: cap_id.clone(),
                mode: manifest.network.mode.clone(),
                allowed_hosts: manifest.network.hosts.clone(),
                denied_hosts: Vec::new(),
            }
        } else {
            self.resolve_egress_policy(manifest, &cap_id, thread_id, user_id, agent_id, db)
                .await?
        };

        // Acquire concurrency permit for shared containers.
        let _permit = if shared {
            let semaphore = self.get_or_create_semaphore(&cap_id, manifest).await;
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

        let scope_for_start = if shared { None } else { Some(thread_id) };
        let user_for_start = if shared { None } else { Some(user_id) };

        // Clone args + credentials for potential retry on shared container crash.
        let (args_retry, creds_retry) = if shared {
            (Some(args.clone()), Some(credentials.clone()))
        } else {
            (None, None)
        };

        let client = self
            .get_or_start(
                agent_id,
                manifests,
                &cap_id,
                &key,
                scope_for_start,
                user_for_start,
                &egress_policy,
                false,
            )
            .await
            .map_err(|error| failure::at(failure::CallStage::Start, error))?;

        let result = client
            .invoke(&actual_tool, args, credentials, thread_id, thread_id)
            .await;
        // A long call must not make the container look idle the moment it ends.
        self.mark_used(&key).await;

        // Crash recovery for shared containers: if the gRPC call fails with a
        // transport error, remove the stale entry and retry once with a fresh container.
        if shared {
            if let Err(ref e) = result {
                let msg = e.to_string();
                if msg.contains("transport error") || msg.contains("connect") {
                    warn!(capability = %cap_id, "Shared container may have crashed, retrying with fresh container");
                    self.remove_active(&key).await;
                    let client = self
                        .get_or_start(
                            agent_id,
                            manifests,
                            &cap_id,
                            &key,
                            None,
                            None,
                            &egress_policy,
                            false,
                        )
                        .await
                        .map_err(|error| failure::at(failure::CallStage::Start, error))?;
                    return client
                        .invoke(
                            &actual_tool,
                            args_retry.unwrap(),
                            creds_retry.unwrap(),
                            thread_id,
                            thread_id,
                        )
                        .await;
                }
            }
        }

        result
    }

    /// Call a tool for core itself, with nobody in a conversation: a poll of
    /// something a skill lets the Selu watch. It runs with the user's own
    /// credentials and egress rules, exactly as if they had asked in chat.
    ///
    /// The caller owns the container's life: unless `keep_warm`, a container
    /// this call had to start is stopped right after it, instead of idling
    /// until the reaper finds it. A shared container that was already
    /// running, or is in use by someone else, is left alone.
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
        let key = container_key(manifest, &scope);
        let was_running = self.active.read().await.contains_key(&key);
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
            let in_use = match key.strip_prefix(SHARED_KEY_PREFIX) {
                Some(shared) => {
                    let max = manifest
                        .sharing_policy()
                        .map_or(1, |policy| policy.max_concurrent.max(1));
                    self.shared_semaphores
                        .read()
                        .await
                        .get(shared)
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
        let key = container_key(manifest, &scope);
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
                shared_max: None,
            });
            hold.streams += 1;
            hold.shared_max = manifest
                .sharing_policy()
                .map(|policy| policy.max_concurrent.max(1) as usize);
        }
        self.mark_used(&key).await;

        let opened = async {
            let client = self
                .get_or_start(
                    agent_id,
                    manifests,
                    capability_id,
                    &key,
                    (!shared).then_some(scope.as_str()),
                    (!shared).then_some(user_id),
                    &egress_policy,
                    false,
                )
                .await?;
            let listening = client.for_listening().await?;
            listening
                .stream_invoke(tool_name, args, credentials, &scope, &scope)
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
                // next attempt starts a fresh one.
                let message = error.to_string();
                let dead = message.contains("transport error") || message.contains("connect");
                self.release_hold(&key, dead).await;
                Err(error)
            }
        }
    }

    /// Core no longer listens on a stream: when it was the last one on its
    /// container, the container is stopped — unless someone else is using a
    /// shared one right now, which is then left to the idle reaper.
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
        let in_use = match (key.strip_prefix(SHARED_KEY_PREFIX), hold.shared_max) {
            (Some(capability_id), Some(max)) => self
                .shared_semaphores
                .read()
                .await
                .get(capability_id)
                .is_some_and(|semaphore| semaphore.available_permits() < max),
            _ => false,
        };
        if in_use && !discard {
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
            )
            .await?;
        client
            .invoke(tool_name, args, credentials, scope_id, thread_id)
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
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let shared = manifest.is_shared();
        let key = container_key(manifest, thread_id);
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
        let scope_for_start = if shared { None } else { Some(thread_id) };
        let user_for_start = if shared { None } else { Some(user_id) };
        let client = self
            .get_or_start(
                agent_id,
                manifests,
                capability_id,
                &key,
                scope_for_start,
                user_for_start,
                &egress_policy,
                false,
            )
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
        let manifest = manifests
            .get(capability_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", capability_id))?;
        let shared = manifest.is_shared();
        let key = container_key(manifest, thread_id);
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
        let scope_for_start = if shared { None } else { Some(thread_id) };
        let user_for_start = if shared { None } else { Some(user_id) };
        let client = self
            .get_or_start(
                agent_id,
                manifests,
                capability_id,
                &key,
                scope_for_start,
                user_for_start,
                &egress_policy,
                false,
            )
            .await?;
        client
            .download_output_artifact(capability_artifact_id)
            .await
    }

    /// Shut down the exclusive containers of one scope — a conversation that
    /// was deleted or whose workspace expired, or a control-plane scope.
    /// Shared containers are not touched.
    pub async fn close_scope(&self, scope_id: &str) {
        let prefix = format!("{}::", scope_id);
        let closed: Vec<(String, ActiveCapability)> = {
            let mut active = self.active.write().await;
            let keys: Vec<String> = active
                .keys()
                .filter(|k| !k.starts_with(SHARED_KEY_PREFIX) && k.starts_with(&prefix))
                .cloned()
                .collect();
            keys.into_iter()
                .filter_map(|key| active.remove(&key).map(|ac| (key, ac)))
                .collect()
        };

        for (key, ac) in closed {
            self.runner.stop(&ac.running).await;
            self.last_invoked.write().await.remove(&key);
            info!(scope = %scope_id, capability = %ac.running.capability_id, "Stopped capability container for closed scope");
        }

        self.network_policy_cache
            .write()
            .await
            .retain(|k, _| !k.ends_with(&format!("::{}", scope_id)));
    }

    /// Shut down all containers for a specific capability (across all conversations).
    /// Used during agent updates to stop old containers before replacing files.
    pub async fn close_capability(&self, capability_id: &str) {
        let mut active = self.active.write().await;

        let keys_to_remove: Vec<String> = active
            .keys()
            .filter(|k| k.ends_with(&format!("::{}", capability_id)))
            .cloned()
            .collect();

        for key in keys_to_remove {
            if let Some(ac) = active.remove(&key) {
                self.runner.stop(&ac.running).await;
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
    /// after [`EXCLUSIVE_IDLE_TIMEOUT`], a shared one after its manifest's
    /// `idle_timeout_seconds`. Called periodically by the background reaper.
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
            let shared_capability = key.strip_prefix(SHARED_KEY_PREFIX);
            if let Some(cap_id) = shared_capability {
                // Check the semaphore: skip if there are in-flight invocations.
                if let Some(sem) = self.shared_semaphores.read().await.get(cap_id) {
                    let max = manifests
                        .get(cap_id)
                        .and_then(|m| m.sharing_policy())
                        .map_or(1, |p| p.max_concurrent.max(1));
                    if sem.available_permits() < max as usize {
                        debug!(capability = %cap_id, "Skipping idle close — in-flight invocations");
                        continue;
                    }
                }
            }

            let stopped = self.active.write().await.remove(&key);
            if let Some(ac) = stopped {
                self.runner.stop(&ac.running).await;
                info!(
                    key = %key,
                    capability = %ac.running.capability_id,
                    idle_secs = elapsed.as_secs(),
                    "Stopped idle capability container"
                );
            }

            // Clean up tracking state for the closed container.
            self.last_invoked.write().await.remove(&key);
            if let Some(cap_id) = shared_capability {
                self.shared_semaphores.write().await.remove(cap_id);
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
    ) -> Result<CapabilityGrpcClient> {
        let manifest = manifests
            .get(cap_id)
            .ok_or_else(|| anyhow!("Unknown capability '{}'", cap_id))?;
        #[cfg(test)]
        if let Some(client) = self.stand_ins.read().await.get(cap_id) {
            return Ok(client.clone());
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

        {
            let active = self.active.read().await;
            if let Some(ac) = active.get(key) {
                let client = ac.client.clone();
                let token = ac.running.egress_token.clone();
                drop(active);
                self.runner
                    .update_policy(&token, egress_policy.clone())
                    .await;
                return Ok(client);
            }
        }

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
        let client = CapabilityGrpcClient::connect(&running.grpc_addr, cap_id).await?;

        let mut active = self.active.write().await;
        if let Some(existing) = active.get(key) {
            // Another task started the same container while we were booting ours.
            self.runner.stop(&running).await;
            return Ok(existing.client.clone());
        }

        active.insert(
            key.to_string(),
            ActiveCapability {
                running,
                client: client.clone(),
            },
        );
        drop(active);
        drop(_maintenance_lease);
        Ok(client)
    }

    /// Note that a container is in use, so the idle reaper leaves it alone.
    async fn mark_used(&self, key: &str) {
        self.last_invoked
            .write()
            .await
            .insert(key.to_string(), Instant::now());
    }

    /// Remove an active container entry by key (used for crash recovery).
    async fn remove_active(&self, key: &str) {
        let mut active = self.active.write().await;
        if let Some(ac) = active.remove(key) {
            self.runner.stop(&ac.running).await;
        }
    }

    /// Get or create a concurrency-limiting semaphore for a shared capability.
    async fn get_or_create_semaphore(
        &self,
        cap_id: &str,
        manifest: &CapabilityManifest,
    ) -> Arc<Semaphore> {
        let semaphores = self.shared_semaphores.read().await;
        if let Some(sem) = semaphores.get(cap_id) {
            return sem.clone();
        }
        drop(semaphores);

        let max_concurrent = manifest
            .sharing_policy()
            .map_or(1, |p| p.max_concurrent.max(1));
        let sem = Arc::new(Semaphore::new(max_concurrent as usize));
        self.shared_semaphores
            .write()
            .await
            .entry(cap_id.to_string())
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

/// Compute the key of a capability container.
///
/// Shared capabilities use `"shared::{capability_id}"` (one container for
/// everyone). Exclusive capabilities use `"{thread_id}::{capability_id}"`
/// (one per conversation).
fn container_key(manifest: &CapabilityManifest, thread_id: &str) -> String {
    if manifest.is_shared() {
        format!("{}{}", SHARED_KEY_PREFIX, manifest.id)
    } else {
        exclusive_key(thread_id, &manifest.id)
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

/// How long the container behind `key` may go unused.
fn idle_limit(key: &str, manifests: &HashMap<String, CapabilityManifest>) -> Duration {
    match key.strip_prefix(SHARED_KEY_PREFIX) {
        Some(cap_id) => manifests
            .get(cap_id)
            .and_then(|m| m.sharing_policy())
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
        assert_eq!(container_key(&exclusive, "thread-a"), "thread-a::sketchpad");
        assert_eq!(container_key(&exclusive, "thread-b"), "thread-b::sketchpad");

        let shared = shared_manifest("lookup", 300);
        assert_eq!(container_key(&shared, "thread-a"), "shared::lookup");
        assert_eq!(
            container_key(&shared, "thread-a"),
            container_key(&shared, "thread-b"),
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
