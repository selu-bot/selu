/// Capability runner: spawns Docker containers with hardened flags,
/// waits for gRPC readiness, and tears them down when done.
///
/// Security posture for every container:
///   - read-only root filesystem
///   - all Linux capabilities dropped
///   - no-new-privileges
///   - non-root user (1000:1000)
///   - auto-removed on exit
///   - resource limits from the capability manifest
///   - connected to isolated internal bridge networks (no default route to internet)
///   - HTTP_PROXY / HTTPS_PROXY pointing at the orchestrator's egress proxy
use anyhow::{Context, Result, anyhow};
use bollard::Docker;
use bollard::errors::Error as DockerError;
use bollard::models::{
    ContainerCreateBody, ContainerInspectResponse, HostConfig, NetworkConnectRequest,
    NetworkCreateRequest, PortBinding, ResourcesUlimits,
};
use bollard::query_parameters::{
    CreateContainerOptions, CreateImageOptions, ListContainersOptions, LogsOptions,
    RemoveContainerOptions,
};
use futures::StreamExt;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{Mutex, OwnedRwLockReadGuard, RwLock};
use tokio::time::sleep;
use tracing::{debug, error, info};
use uuid::Uuid;

use crate::capabilities::egress_proxy::{ContainerEgressPolicy, EgressRegistry};
use crate::capabilities::manifest::{CapabilityClass, CapabilityManifest};
use crate::services::docker_storage::{
    DockerStorage, RecordedImageReference, restore_ref_for_recorded_image,
};

/// The gRPC port that capability containers must listen on
pub const CAPABILITY_GRPC_PORT: u16 = 50051;

/// Name of the internal Docker bridge network for tool-class capabilities
pub const TOOLS_NETWORK: &str = "selu-tools-net";

/// Name of the internal Docker bridge network for environment-class capabilities
pub const ENVS_NETWORK: &str = "selu-envs-net";

/// The Docker label every capability container carries: the id of the Selu
/// instance that started it.
pub const INSTANCE_LABEL: &str = "bot.selu.instance";

/// The label filter that matches this instance's containers and no others.
fn instance_label(instance_id: &str) -> String {
    format!("{INSTANCE_LABEL}={instance_id}")
}

/// A running capability container with its connection details
#[derive(Debug, Clone)]
pub struct RunningCapability {
    pub container_id: String,
    pub capability_id: String,
    /// Full gRPC address to reach this container, e.g. `http://127.0.0.1:55001`
    /// when running on the host, or `http://172.18.0.3:50051` when running
    /// inside Docker (using the container's IP on the shared bridge network).
    pub grpc_addr: String,
    /// Unique egress proxy auth token for this container
    pub egress_token: String,
}

/// Manages the Docker lifecycle for capability containers
#[derive(Clone)]
pub struct CapabilityRunner {
    docker: Arc<Docker>,
    docker_storage: DockerStorage,
    egress_registry: EgressRegistry,
    /// Port the egress proxy listens on (resolved per-network with the gateway IP)
    egress_proxy_port: u16,
    /// When Selu itself runs inside Docker, this holds our own container ID
    /// so we can join the capability bridge networks and connect via container IP.
    /// Populated during `ensure_networks()` at startup.
    self_container_id: Arc<RwLock<Option<String>>>,
    /// The id of this Selu instance. Every container it starts is labelled
    /// with it, so start-up cleanup only ever removes its own.
    instance_id: String,
    /// Prevent concurrent requests from downloading the same missing image.
    image_pull_locks: Arc<RwLock<HashMap<String, Arc<Mutex<()>>>>>,
}

impl CapabilityRunner {
    pub fn new(
        egress_registry: EgressRegistry,
        egress_proxy_addr: impl Into<String>,
        docker_storage: DockerStorage,
        instance_id: impl Into<String>,
    ) -> Result<Self> {
        let docker =
            Docker::connect_with_local_defaults().context("Failed to connect to Docker daemon")?;
        let addr_str = egress_proxy_addr.into();
        let port = addr_str
            .rsplit_once(':')
            .and_then(|(_, p)| p.parse::<u16>().ok())
            .unwrap_or(8888);

        Ok(Self {
            docker: Arc::new(docker),
            docker_storage,
            egress_registry,
            egress_proxy_port: port,
            self_container_id: Arc::new(RwLock::new(None)),
            instance_id: instance_id.into(),
            image_pull_locks: Arc::new(RwLock::new(HashMap::new())),
        })
    }

    pub(crate) async fn shared_maintenance_lease(&self) -> OwnedRwLockReadGuard<()> {
        self.docker_storage.shared_lease().await
    }

    pub(crate) async fn validate_current_manifest(
        &self,
        agent_id: &str,
        manifest: &CapabilityManifest,
    ) -> Result<()> {
        self.docker_storage
            .validate_current_manifest(agent_id, manifest)
            .await
    }

    /// Return whether the exact image recorded for the current agent revision is
    /// available. The manifest's mutable tag is only a database lookup key.
    pub async fn is_image_available(&self, agent_id: &str, image: &str) -> Result<bool> {
        let _maintenance_lease = self.docker_storage.shared_lease().await;
        let recorded = self
            .docker_storage
            .current_image_reference(agent_id, image)
            .await?;
        self.inspect_image_available(&recorded.image_id).await
    }

    async fn inspect_image_available(&self, image: &str) -> Result<bool> {
        match self.docker.inspect_image(image).await {
            Ok(_) => Ok(true),
            Err(error) if is_missing_image_error(&error) => Ok(false),
            Err(error) => Err(error)
                .with_context(|| format!("Failed to inspect capability image '{}'", image)),
        }
    }

    /// Ensure the exact image recorded for the current revision exists locally.
    /// A missing pin is restored only through its recorded repository digest.
    pub async fn ensure_image_available(&self, agent_id: &str, image: &str) -> Result<bool> {
        let _maintenance_lease = self.docker_storage.shared_lease().await;
        self.ensure_image_available_locked(agent_id, image).await
    }

    async fn ensure_image_available_locked(&self, agent_id: &str, image: &str) -> Result<bool> {
        let recorded = self
            .docker_storage
            .current_image_reference(agent_id, image)
            .await?;
        self.ensure_recorded_image_available_locked(image, &recorded)
            .await
    }

    async fn ensure_recorded_image_available_locked(
        &self,
        declared_image: &str,
        recorded: &RecordedImageReference,
    ) -> Result<bool> {
        if self.inspect_image_available(&recorded.image_id).await? {
            return Ok(false);
        }

        let restore_ref = restore_ref_for_recorded_image(declared_image, recorded)?;
        let image_lock = {
            let mut locks = self.image_pull_locks.write().await;
            locks
                .entry(recorded.image_id.clone())
                .or_insert_with(|| Arc::new(Mutex::new(())))
                .clone()
        };
        let _guard = image_lock.lock().await;

        // Another request may have restored the exact pin while we waited.
        if self.inspect_image_available(&recorded.image_id).await? {
            return Ok(false);
        }

        info!(
            image_id = %recorded.image_id,
            repo_digest = %restore_ref,
            "Pinned capability image is missing; restoring its recorded digest"
        );
        let options = CreateImageOptions {
            from_image: Some(restore_ref.clone()),
            ..Default::default()
        };
        let mut stream = self.docker.create_image(Some(options), None, None);
        while let Some(result) = stream.next().await {
            result.with_context(|| {
                format!(
                    "Failed to restore pinned capability image '{}'",
                    recorded.image_id
                )
            })?;
        }

        let restored = self
            .docker_storage
            .inspect_image(&self.docker, &restore_ref)
            .await
            .with_context(|| {
                format!(
                    "Failed to verify restored capability image '{}'",
                    recorded.image_id
                )
            })?;
        verify_restored_image_id(&recorded.image_id, &restored.image_id)?;
        if !self.inspect_image_available(&recorded.image_id).await? {
            return Err(anyhow!(
                "Docker restored capability image '{}' but its pinned image ID is unavailable",
                recorded.image_id
            ));
        }

        info!(image_id = %recorded.image_id, "Pinned capability image restored");
        Ok(true)
    }

    /// Remove the capability containers a previous run of **this** instance
    /// left behind. Called once at startup before accepting requests.
    ///
    /// Only containers labelled with this instance's id are touched: another
    /// Selu on the same Docker daemon (a second install, a dev server) keeps
    /// its containers. Containers from before the label existed carry none
    /// and are left alone.
    pub async fn cleanup_stale_containers(&self) -> Result<()> {
        let mut filters = HashMap::new();
        filters.insert("name".to_string(), vec!["selu-cap-".to_string()]);
        filters.insert("label".to_string(), vec![instance_label(&self.instance_id)]);

        let containers = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true, // include stopped containers too
                filters: Some(filters),
                ..Default::default()
            }))
            .await
            .context("Failed to list stale capability containers")?;

        if containers.is_empty() {
            debug!("No stale capability containers found");
            return Ok(());
        }

        info!(
            "Found {} stale capability container(s) from previous run, removing...",
            containers.len()
        );

        for container in &containers {
            let id = container.id.as_deref().unwrap_or("unknown");
            let names = container
                .names
                .as_ref()
                .map(|n| n.join(", "))
                .unwrap_or_default();

            if let Err(e) = self
                .docker
                .remove_container(
                    id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await
            {
                tracing::warn!(container_id = %id, names = %names, "Failed to remove stale container: {e}");
            } else {
                info!(container_id = %id, names = %names, "Removed stale capability container");
            }
        }

        Ok(())
    }

    /// Ensure the isolated bridge networks exist (called once at startup).
    /// Also detects if Selu is running inside Docker and if so, joins
    /// the capability networks so we can reach containers by internal IP.
    pub async fn ensure_networks(&self) -> Result<()> {
        self.ensure_network(TOOLS_NETWORK).await?;
        self.ensure_network(ENVS_NETWORK).await?;

        // Detect if we are running inside Docker.
        // First try filesystem heuristics, then fall back to the Docker API.
        let mut container_id = detect_self_container_id();

        // Fallback: ask Docker if our hostname matches a running container.
        // This is the most reliable method because it works regardless of
        // cgroup version or runtime quirks.
        if container_id.is_none() {
            debug!(
                "Filesystem-based container detection did not find a container ID, trying Docker API"
            );
            container_id = self.detect_via_docker_api().await;
        }

        if let Some(ref self_id) = container_id {
            info!(container_id = %self_id, "Running inside Docker — will connect to capabilities via container network IP");
            self.join_network_if_needed(self_id, TOOLS_NETWORK).await?;
            self.join_network_if_needed(self_id, ENVS_NETWORK).await?;
            *self.self_container_id.write().await = Some(self_id.clone());
        } else {
            debug!("Not running inside Docker (or could not detect container ID)");
        }

        Ok(())
    }

    async fn ensure_network(&self, name: &str) -> Result<()> {
        // Check if the network already exists
        match self.docker.inspect_network(name, None).await {
            Ok(_) => {
                debug!(network = name, "Docker network already exists");
                return Ok(());
            }
            Err(_) => {} // doesn't exist, create it
        }

        let mut options: HashMap<String, String> = HashMap::new();
        options.insert(
            "com.docker.network.bridge.enable_ip_masquerade".into(),
            "false".into(),
        );

        self.docker
            .create_network(NetworkCreateRequest {
                name: name.to_string(),
                internal: Some(false), // containers need to reach the host-bound egress proxy
                driver: Some("bridge".to_string()),
                options: Some(options),
                ..Default::default()
            })
            .await
            .with_context(|| format!("Failed to create Docker network '{}'", name))?;

        info!(network = name, "Created Docker bridge network");
        Ok(())
    }

    /// Connect the Selu container to a capability bridge network (idempotent).
    async fn join_network_if_needed(&self, container_id: &str, network: &str) -> Result<()> {
        use bollard::models::EndpointSettings;
        // Check if already connected by inspecting our container
        if let Ok(inspect) = self.docker.inspect_container(container_id, None).await {
            if let Some(nets) = inspect
                .network_settings
                .as_ref()
                .and_then(|n| n.networks.as_ref())
            {
                if nets.contains_key(network) {
                    debug!(
                        network = network,
                        "Selu container already connected to network"
                    );
                    return Ok(());
                }
            }
        }

        self.docker
            .connect_network(
                network,
                NetworkConnectRequest {
                    container: container_id.to_string(),
                    endpoint_config: Some(EndpointSettings::default()),
                },
            )
            .await
            .with_context(|| {
                format!("Failed to connect Selu container to network '{}'", network)
            })?;

        info!(
            network = network,
            "Connected Selu container to capability network"
        );
        Ok(())
    }

    /// Use the Docker API to check if our hostname corresponds to a running
    /// container.  Docker sets the hostname to the short (12-char) container ID
    /// by default, so we can inspect it to get the full ID.
    async fn detect_via_docker_api(&self) -> Option<String> {
        // Read the hostname — try /proc first (Linux), then /etc/hostname
        let hostname = std::fs::read_to_string("/proc/sys/kernel/hostname")
            .or_else(|_| std::fs::read_to_string("/etc/hostname"))
            .ok()
            .map(|h| h.trim().to_string())
            .unwrap_or_default();

        if hostname.is_empty() {
            debug!("Could not read hostname for Docker API detection");
            return None;
        }

        debug!(hostname = %hostname, "Attempting Docker API detection with hostname");

        match self.docker.inspect_container(&hostname, None).await {
            Ok(inspect) => {
                if let Some(id) = inspect.id {
                    debug!(container_id = %id, "Detected own container via Docker API");
                    return Some(id);
                }
            }
            Err(e) => {
                debug!(hostname = %hostname, error = %e, "Hostname did not match a Docker container");
            }
        }

        None
    }

    /// Start a capability container for the given manifest + scope.
    ///
    /// `scope_id` is the conversation (thread) an exclusive container belongs
    /// to; pass `None` for shared (cross-conversation) containers. An
    /// exclusive container receives the scope in `SELU_SESSION_ID` — the name
    /// published capabilities read — while shared containers omit it and set
    /// `SELU_SHARED=true`.
    /// Returns a `RunningCapability` once the container's gRPC port is ready.
    pub async fn start(
        &self,
        agent_id: &str,
        manifest: &CapabilityManifest,
        scope_id: Option<&str>,
        user_id: Option<&str>,
        egress_policy: &ContainerEgressPolicy,
    ) -> Result<RunningCapability> {
        let _maintenance_lease = self.docker_storage.shared_lease().await;
        self.validate_current_manifest(agent_id, manifest).await?;
        self.start_with_maintenance_lease(agent_id, manifest, scope_id, user_id, egress_policy)
            .await
    }

    /// Start a current capability while the caller already holds the shared
    /// maintenance lease. The declared tag resolves only through the immutable
    /// record owned by the current package revision.
    pub(crate) async fn start_with_maintenance_lease(
        &self,
        agent_id: &str,
        manifest: &CapabilityManifest,
        scope_id: Option<&str>,
        user_id: Option<&str>,
        egress_policy: &ContainerEgressPolicy,
    ) -> Result<RunningCapability> {
        let recorded = self
            .docker_storage
            .current_image_reference(agent_id, &manifest.image)
            .await?;
        self.ensure_recorded_image_available_locked(&manifest.image, &recorded)
            .await
            .with_context(|| {
                format!(
                    "Failed to restore the pinned image for capability '{}'",
                    manifest.id
                )
            })?;

        let mut pinned_manifest = manifest.clone();
        pinned_manifest.image = recorded.image_id;
        self.start_available_image(&pinned_manifest, scope_id, user_id, egress_policy)
            .await
    }

    /// Start a staged capability whose image was already pulled and recorded
    /// against the staged revision. This must not create a current-image
    /// reference before the package revision is activated.
    pub(crate) async fn start_staged_with_maintenance_lease(
        &self,
        manifest: &CapabilityManifest,
        scope_id: Option<&str>,
        user_id: Option<&str>,
        egress_policy: &ContainerEgressPolicy,
    ) -> Result<RunningCapability> {
        if !is_exact_image_id(&manifest.image) {
            return Err(anyhow!(
                "Staged capability '{}' did not provide an immutable image ID",
                manifest.id
            ));
        }
        if !self.inspect_image_available(&manifest.image).await? {
            return Err(anyhow!(
                "The staged image for capability '{}' is no longer available",
                manifest.id
            ));
        }
        self.start_available_image(manifest, scope_id, user_id, egress_policy)
            .await
    }

    async fn start_available_image(
        &self,
        manifest: &CapabilityManifest,
        scope_id: Option<&str>,
        user_id: Option<&str>,
        egress_policy: &ContainerEgressPolicy,
    ) -> Result<RunningCapability> {
        let is_shared = scope_id.is_none();
        // A person's one container has a name of its own: Docker itself
        // refuses a second one, whoever asks for it and whenever.
        let per_person = user_id.filter(|_| !is_shared && manifest.is_per_person());
        let container_name = if is_shared {
            format!(
                "selu-cap-shared-{}-{}",
                manifest.id,
                Uuid::new_v4().as_simple()
            )
        } else if let Some(user_id) = per_person {
            person_container_name(&self.instance_id, user_id, &manifest.id)
        } else {
            format!("selu-cap-{}-{}", manifest.id, Uuid::new_v4().as_simple())
        };
        if per_person.is_some() {
            // One a crashed run left behind, or one whose stop never
            // reached Docker, goes before the new one is made.
            self.remove_container_named(&container_name).await;
        }

        // ── Choose network ────────────────────────────────────────────────────
        let network_name = match manifest.class {
            CapabilityClass::Environment => ENVS_NETWORK,
            CapabilityClass::Tool => TOOLS_NETWORK,
        };

        // ── Port bindings: bind gRPC port to a random host port ───────────────
        let mut port_bindings: HashMap<String, Option<Vec<PortBinding>>> = HashMap::new();
        port_bindings.insert(
            format!("{}/tcp", CAPABILITY_GRPC_PORT),
            Some(vec![PortBinding {
                host_ip: Some("127.0.0.1".into()),
                host_port: Some("0".into()), // OS assigns a free port
            }]),
        );

        // ── Egress proxy address ───────────────────────────────────────────────
        // Generate a unique token for this container and embed it in the proxy URL
        // as basic-auth credentials. The egress proxy uses this to identify the
        // container and look up its allowlist policy.
        let egress_token = Uuid::new_v4().as_simple().to_string();

        // When Selu runs inside Docker, capability containers reach the egress
        // proxy via the Selu container's IP on the shared bridge network (not
        // host.docker.internal, which may be unreachable without IP masquerading).
        let self_id = self.self_container_id.read().await;
        let proxy_host = if let Some(ref id) = *self_id {
            let self_inspect = self
                .docker
                .inspect_container(id, None)
                .await
                .context("Failed to inspect Selu container for egress proxy IP")?;
            extract_container_ip(&self_inspect, network_name)
                .unwrap_or_else(|| "host.docker.internal".to_string())
        } else {
            "host.docker.internal".to_string()
        };
        drop(self_id);

        let proxy_url = format!(
            "http://selu:{}@{}:{}",
            egress_token, proxy_host, self.egress_proxy_port
        );

        // ── Environment variables ─────────────────────────────────────────────
        let mut env_vars = vec![
            format!("HTTP_PROXY={}", proxy_url),
            format!("HTTPS_PROXY={}", proxy_url),
            format!("http_proxy={}", proxy_url),
            format!("https_proxy={}", proxy_url),
            // Its own package's name for the capability, not this Selu's key.
            format!("SELU_CAPABILITY_ID={}", manifest.declared_id()),
        ];
        if let Some(scope) = scope_id {
            env_vars.push(format!("SELU_SESSION_ID={}", scope));
        }
        if is_shared {
            env_vars.push("SELU_SHARED=true".to_string());
        }
        if per_person.is_some() {
            env_vars.push("SELU_CONTAINER_SCOPE=person".to_string());
        }
        // Where the store is, never its key: that comes with each call.
        if store_bind(manifest, user_id).is_some() {
            env_vars.push(format!(
                "SELU_STORE_PATH={}",
                crate::capabilities::manifest::STORE_PATH
            ));
        }

        // ── Exposed ports ─────────────────────────────────────────────────────
        let exposed_ports = vec![format!("{}/tcp", CAPABILITY_GRPC_PORT)];

        // ── Resource limits ───────────────────────────────────────────────────
        let res = &manifest.resources;
        let memory_bytes = (res.max_memory_mb as i64) * 1024 * 1024;
        let nano_cpus = (res.max_cpu_fraction as f64 * 1e9) as i64;

        // ── Filesystem config ─────────────────────────────────────────────────
        let mut binds: Vec<String> = Vec::new();
        let tmpfs = {
            let mut m: HashMap<String, String> = HashMap::new();
            m.insert("/tmp".into(), "size=64m,noexec".into());
            m
        };

        if manifest.class == CapabilityClass::Environment
            && manifest.filesystem == crate::capabilities::manifest::FilesystemPolicy::Workspace
        {
            if let Some(scope) = scope_id {
                // Named Docker volume for the workspace (one per conversation)
                binds.push(format!("{}:/workspace:rw", workspace_volume_name(scope)));
            }
        }

        // User-scoped persistent cache volume (survives across conversations)
        if manifest.cache.enabled {
            if let Some(uid) = user_id {
                let cache_volume = format!("selu-cache-{}-{}", uid, manifest.id);
                binds.push(format!("{}:/cache:rw", cache_volume));
            }
        }

        // A person's private store: theirs alone, by its name.
        if let Some(bind) = store_bind(manifest, user_id) {
            binds.push(bind);
        }

        let host_config = HostConfig {
            // Security hardening
            readonly_rootfs: Some(true),
            cap_drop: Some(vec!["ALL".into()]),
            security_opt: Some(vec!["no-new-privileges:true".into()]),
            // Networking
            network_mode: Some(network_name.into()),
            port_bindings: Some(port_bindings),
            // host.docker.internal → host IP (needed on Linux; Docker Desktop adds it automatically)
            extra_hosts: Some(vec!["host.docker.internal:host-gateway".into()]),
            // Filesystem
            binds: if binds.is_empty() { None } else { Some(binds) },
            tmpfs: Some(tmpfs),
            // Resources
            memory: Some(memory_bytes),
            nano_cpus: Some(nano_cpus),
            pids_limit: Some(res.pids_limit as i64),
            ulimits: Some(vec![ResourcesUlimits {
                name: Some("nofile".into()),
                soft: Some(256),
                hard: Some(256),
            }]),
            // Auto-remove on exit
            auto_remove: Some(true),
            ..Default::default()
        };

        let config = ContainerCreateBody {
            image: Some(manifest.image.clone()),
            env: Some(env_vars),
            exposed_ports: Some(exposed_ports),
            host_config: Some(host_config),
            user: Some("1000:1000".into()),
            labels: Some(HashMap::from([(
                INSTANCE_LABEL.to_string(),
                self.instance_id.clone(),
            )])),
            ..Default::default()
        };

        // ── Create + start container ──────────────────────────────────────────
        let create_opts = CreateContainerOptions {
            name: Some(container_name.clone()),
            ..Default::default()
        };

        let container = match self
            .docker
            .create_container(Some(create_opts.clone()), config.clone())
            .await
        {
            // The name is taken: another one of this person's is there
            // after all. It goes, and this one is made in its place.
            Err(error) if per_person.is_some() && is_name_conflict(&error) => {
                self.remove_container_named(&container_name).await;
                self.docker
                    .create_container(Some(create_opts), config)
                    .await
            }
            made => made,
        }
        .with_context(|| {
            format!(
                "Failed to create container for capability '{}'",
                manifest.id
            )
        })?;

        let container_id = container.id.clone();
        let started = async {
            self.docker
                .start_container(&container_id, None)
                .await
                .with_context(|| format!("Failed to start container '{}'", container_id))?;

            info!(
                container_id = %container_id,
                capability = %manifest.id,
                "Started capability container"
            );

            let inspect = self
                .docker
                .inspect_container(&container_id, None)
                .await
                .with_context(|| format!("Failed to inspect container '{}'", container_id))?;

            let grpc_addr = if self.self_container_id.read().await.is_some() {
                let container_ip =
                    extract_container_ip(&inspect, network_name).ok_or_else(|| {
                        anyhow!(
                            "No container IP found for '{}' on network '{}'",
                            container_id,
                            network_name
                        )
                    })?;
                format!("http://{}:{}", container_ip, CAPABILITY_GRPC_PORT)
            } else {
                let host_port =
                    extract_host_port(&inspect, CAPABILITY_GRPC_PORT).ok_or_else(|| {
                        anyhow!("No host port assigned for container '{}'", container_id)
                    })?;
                format!("http://127.0.0.1:{}", host_port)
            };

            crate::capabilities::egress_proxy::register(
                &self.egress_registry,
                egress_token.clone(),
                egress_policy.clone(),
            )
            .await;

            wait_for_grpc_ready(&self.docker, &container_id, &grpc_addr, 30)
                .await
                .with_context(|| {
                    format!("Capability '{}' did not become ready in time", manifest.id)
                })?;

            Ok::<RunningCapability, anyhow::Error>(RunningCapability {
                container_id: container_id.clone(),
                capability_id: manifest.id.clone(),
                grpc_addr,
                egress_token: egress_token.clone(),
            })
        }
        .await;

        if started.is_err() {
            crate::capabilities::egress_proxy::deregister(&self.egress_registry, &egress_token)
                .await;
            if let Err(error) = self
                .docker
                .remove_container(
                    &container_id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await
            {
                debug!(container_id = %container_id, %error, "Failed startup container cleanup");
            }
        }

        started
    }

    /// Stop and remove a running capability container
    pub async fn stop(&self, running: &RunningCapability) {
        // Deregister egress policy by token
        crate::capabilities::egress_proxy::deregister(&self.egress_registry, &running.egress_token)
            .await;

        // Force-remove the container (auto_remove handles normal exit, but stop in case it's still running)
        if let Err(e) = self
            .docker
            .remove_container(
                &running.container_id,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await
        {
            // Not fatal — container may have already exited due to auto_remove
            debug!(
                container_id = %running.container_id,
                "Container removal: {e}"
            );
        } else {
            info!(container_id = %running.container_id, capability = %running.capability_id, "Stopped capability container");
        }
    }

    /// Force-remove a container by its name; one that is not there is fine.
    async fn remove_container_named(&self, name: &str) {
        match self
            .docker
            .remove_container(
                name,
                Some(RemoveContainerOptions {
                    force: true,
                    ..Default::default()
                }),
            )
            .await
        {
            Ok(()) => info!(container = %name, "Removed a container that was in the way"),
            Err(error) if is_missing_error(&error) => {}
            Err(error) => debug!(container = %name, "Container removal: {error}"),
        }
    }

    /// Remove a Docker volume. One that is not there counts as removed; one
    /// a container still has mounted is an error.
    #[cfg_attr(test, allow(dead_code))]
    pub async fn remove_volume(&self, name: &str) -> Result<()> {
        match self
            .docker
            .remove_volume(name, None::<bollard::query_parameters::RemoveVolumeOptions>)
            .await
        {
            Ok(()) => Ok(()),
            Err(error) if is_missing_error(&error) => Ok(()),
            Err(error) => Err(error).with_context(|| format!("Failed to remove volume '{name}'")),
        }
    }

    pub async fn update_policy(&self, token: &str, policy: ContainerEgressPolicy) {
        crate::capabilities::egress_proxy::register(
            &self.egress_registry,
            token.to_string(),
            policy,
        )
        .await;
    }
}

// ── Helpers ───────────────────────────────────────────────────────────────────

/// Name of the Docker volume holding one conversation's workspace.
///
/// Conversation ids are UUIDs and pass through unchanged; anything Docker
/// would not accept in a volume name becomes `_`.
pub fn workspace_volume_name(scope_id: &str) -> String {
    let safe: String = scope_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("selu-workspace-{safe}")
}

/// What Docker accepts in a name, everything else as `_`.
fn docker_safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Name of the Docker volume holding one person's private store of one
/// capability. The person and the capability are both in it, so no two
/// people and no two capabilities ever share one.
pub fn store_volume_name(user_id: &str, capability_id: &str) -> String {
    format!(
        "selu-store-{}-{}",
        docker_safe(user_id),
        docker_safe(capability_id)
    )
}

/// The mount of a person's private store, when the capability has one and
/// the container runs for a person.
fn store_bind(manifest: &CapabilityManifest, user_id: Option<&str>) -> Option<String> {
    let user_id = user_id?;
    if !manifest.store.enabled || manifest.is_shared() {
        return None;
    }
    Some(format!(
        "{}:{}:rw",
        store_volume_name(user_id, &manifest.id),
        crate::capabilities::manifest::STORE_PATH
    ))
}

/// The name of the one container a person has of a capability on this
/// instance. The same every time, so that Docker never holds two.
pub fn person_container_name(instance_id: &str, user_id: &str, capability_id: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{instance_id}\n{user_id}").as_bytes(),
    );
    let who: String = digest
        .as_ref()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("selu-cap-{}-p{who}", docker_safe(capability_id))
}

fn is_missing_error(error: &DockerError) -> bool {
    matches!(
        error,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn is_name_conflict(error: &DockerError) -> bool {
    matches!(
        error,
        DockerError::DockerResponseServerError {
            status_code: 409,
            ..
        }
    )
}

fn is_exact_image_id(value: &str) -> bool {
    let Some(hex) = value.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.chars().all(|character| character.is_ascii_hexdigit())
}

fn verify_restored_image_id(expected: &str, actual: &str) -> Result<()> {
    if expected != actual {
        return Err(anyhow!(
            "Restored capability image ID '{}' did not match the revision pin '{}'",
            actual,
            expected
        ));
    }
    Ok(())
}

fn is_missing_image_error(error: &DockerError) -> bool {
    matches!(
        error,
        DockerError::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

fn extract_host_port(inspect: &ContainerInspectResponse, container_port: u16) -> Option<u16> {
    let ports = inspect.network_settings.as_ref()?.ports.as_ref()?;

    let key = format!("{}/tcp", container_port);
    let bindings = ports.get(&key)?.as_ref()?;
    let binding = bindings.first()?;
    binding.host_port.as_ref()?.parse().ok()
}

/// Extract the container's IP address on a specific Docker network.
fn extract_container_ip(inspect: &ContainerInspectResponse, network_name: &str) -> Option<String> {
    let networks = inspect.network_settings.as_ref()?.networks.as_ref()?;

    let endpoint = networks.get(network_name)?;
    let ip = endpoint.ip_address.as_ref()?;
    if ip.is_empty() {
        None
    } else {
        Some(ip.clone())
    }
}

/// Detect whether we are running inside a Docker container and return our
/// container ID if so.  Uses multiple heuristics for robustness:
///
/// 1. `/proc/self/mountinfo`  — look for `/docker/containers/<id>/`
/// 2. `/proc/1/cgroup`        — look for `docker-<id>.scope` or `/<id>` paths
/// 3. `/etc/hostname`         — Docker sets this to the short container ID
///
/// Returns `None` when running directly on the host.
fn detect_self_container_id() -> Option<String> {
    // Strategy 1: /proc/self/mountinfo (most reliable on standard Docker)
    if let Ok(contents) = std::fs::read_to_string("/proc/self/mountinfo") {
        for line in contents.lines() {
            if let Some(pos) = line.find("/docker/containers/") {
                let after = &line[pos + "/docker/containers/".len()..];
                if let Some(end) = after.find('/') {
                    let id = &after[..end];
                    if id.len() >= 12 && id.chars().all(|c| c.is_ascii_hexdigit()) {
                        debug!("Detected container ID from mountinfo: {}", id);
                        return Some(id.to_string());
                    }
                }
            }
        }
        debug!("mountinfo exists but no /docker/containers/ pattern found");
    } else {
        debug!("/proc/self/mountinfo not available");
    }

    // Strategy 2: /proc/1/cgroup — works on cgroup v1 and some v2 setups
    if let Ok(contents) = std::fs::read_to_string("/proc/1/cgroup") {
        for line in contents.lines() {
            // cgroup v1: `.../docker/<container_id>`
            if let Some(pos) = line.rfind("/docker/") {
                let after = &line[pos + "/docker/".len()..];
                let id = after.split('/').next().unwrap_or("");
                if id.len() >= 12 && id.chars().all(|c| c.is_ascii_hexdigit()) {
                    debug!("Detected container ID from cgroup (v1): {}", id);
                    return Some(id.to_string());
                }
            }
            // cgroup v2 / systemd: `docker-<container_id>.scope`
            if let Some(pos) = line.find("docker-") {
                let after = &line[pos + "docker-".len()..];
                if let Some(end) = after.find('.') {
                    let id = &after[..end];
                    if id.len() >= 12 && id.chars().all(|c| c.is_ascii_hexdigit()) {
                        debug!("Detected container ID from cgroup (v2/systemd): {}", id);
                        return Some(id.to_string());
                    }
                }
            }
        }
        debug!("/proc/1/cgroup exists but no docker pattern found");
    } else {
        debug!("/proc/1/cgroup not available");
    }

    // Strategy 3: /.dockerenv file exists — we're definitely in Docker,
    // use the hostname as a container ID hint
    if std::path::Path::new("/.dockerenv").exists() {
        debug!("/.dockerenv exists — we are in Docker");
        if let Ok(hostname) = std::fs::read_to_string("/etc/hostname") {
            let hostname = hostname.trim();
            debug!(hostname = %hostname, "Read /etc/hostname for container ID");
            if hostname.len() == 12 && hostname.chars().all(|c| c.is_ascii_hexdigit()) {
                debug!("Detected container ID from hostname: {}", hostname);
                return Some(hostname.to_string());
            }
        }
    } else {
        debug!("/.dockerenv does not exist");
    }

    None
}

/// Polls the gRPC healthcheck until the container is ready or timeout expires.
///
/// On failure, inspects the container state and fetches its logs to provide
/// actionable diagnostics (e.g. crash on startup, missing dependencies).
async fn wait_for_grpc_ready(
    docker: &Docker,
    container_id: &str,
    grpc_addr: &str,
    timeout_secs: u64,
) -> Result<()> {
    use crate::capabilities::grpc::selu_capability::HealthRequest;
    use crate::capabilities::grpc::selu_capability::capability_client::CapabilityClient;
    use tonic::transport::Channel;

    let deadline = std::time::Instant::now() + Duration::from_secs(timeout_secs);

    loop {
        if std::time::Instant::now() > deadline {
            // Timeout — try to fetch container logs to explain why
            let logs = fetch_container_logs(docker, container_id).await;
            let state = fetch_container_state(docker, container_id).await;

            error!(
                container_id = %container_id,
                addr = %grpc_addr,
                container_state = %state,
                "gRPC healthcheck timed out after {}s", timeout_secs,
            );
            if !logs.is_empty() {
                error!(container_id = %container_id, "Container logs:\n{}", logs);
            }

            return Err(anyhow!(
                "gRPC healthcheck timed out after {}s (container state: {})",
                timeout_secs,
                state,
            ));
        }

        // Check if the container is still running before trying gRPC
        match docker.inspect_container(container_id, None).await {
            Ok(inspect) => {
                let status = inspect
                    .state
                    .as_ref()
                    .and_then(|s| s.status.as_ref())
                    .map(|s| format!("{:?}", s))
                    .unwrap_or_else(|| "unknown".to_string());

                let running = inspect
                    .state
                    .as_ref()
                    .and_then(|s| s.running)
                    .unwrap_or(false);

                if !running {
                    let exit_code = inspect
                        .state
                        .as_ref()
                        .and_then(|s| s.exit_code)
                        .unwrap_or(-1);

                    let logs = fetch_container_logs(docker, container_id).await;

                    error!(
                        container_id = %container_id,
                        status = %status,
                        exit_code = exit_code,
                        "Capability container exited before becoming ready"
                    );
                    if !logs.is_empty() {
                        error!(container_id = %container_id, "Container logs:\n{}", logs);
                    }

                    return Err(anyhow!(
                        "Container exited (status={}, exit_code={}) before gRPC became ready",
                        status,
                        exit_code,
                    ));
                }
            }
            Err(_) => {
                // Container already removed (auto_remove) — it crashed and was cleaned up
                error!(
                    container_id = %container_id,
                    "Capability container disappeared (likely crashed and was auto-removed)"
                );
                return Err(anyhow!(
                    "Container disappeared before gRPC became ready \
                     (crashed and auto-removed). Run the container image \
                     manually with `docker run --rm -it <image>` to see the error."
                ));
            }
        }

        match Channel::from_shared(grpc_addr.to_string())
            .context("Invalid gRPC address")?
            .connect()
            .await
        {
            Ok(channel) => {
                let mut client = CapabilityClient::new(channel);
                match client.healthcheck(HealthRequest {}).await {
                    Ok(resp) => {
                        if resp.into_inner().ready {
                            debug!(addr = grpc_addr, "Capability gRPC endpoint is ready");
                            return Ok(());
                        }
                    }
                    Err(e) => {
                        debug!(addr = grpc_addr, "Healthcheck RPC failed (retrying): {e}");
                    }
                }
            }
            Err(e) => {
                debug!(addr = grpc_addr, "gRPC connect failed (retrying): {e}");
            }
        }

        sleep(Duration::from_millis(200)).await;
    }
}

/// Fetch the last N lines of a container's stdout/stderr logs.
/// Returns an empty string if the container is already gone or logs are unavailable.
async fn fetch_container_logs(docker: &Docker, container_id: &str) -> String {
    let options = LogsOptions {
        stdout: true,
        stderr: true,
        tail: "50".to_string(),
        ..Default::default()
    };

    let mut stream = docker.logs(container_id, Some(options));
    let mut output = String::new();

    while let Some(chunk) = stream.next().await {
        match chunk {
            Ok(log) => {
                output.push_str(&log.to_string());
            }
            Err(_) => break,
        }
    }

    output.trim().to_string()
}

/// Fetch a human-readable description of the container's current state.
/// Returns "removed/unknown" if the container no longer exists.
async fn fetch_container_state(docker: &Docker, container_id: &str) -> String {
    match docker.inspect_container(container_id, None).await {
        Ok(inspect) => {
            let status = inspect
                .state
                .as_ref()
                .and_then(|s| s.status.as_ref())
                .map(|s| format!("{:?}", s))
                .unwrap_or_else(|| "unknown".to_string());
            let exit_code = inspect.state.as_ref().and_then(|s| s.exit_code);
            match exit_code {
                Some(code) => format!("{}, exit_code={}", status, code),
                None => status,
            }
        }
        Err(_) => "removed/unknown (auto-removed after exit)".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bollard::models::{EndpointSettings, NetworkSettings};

    /// Two Selu instances on one machine must not remove each other's
    /// containers: the start-up cleanup filters on its own instance id.
    #[test]
    fn cleanup_only_matches_containers_of_this_instance() {
        let mine = instance_label("instance-a");
        let theirs = instance_label("instance-b");
        assert_eq!(mine, "bot.selu.instance=instance-a");
        assert_ne!(mine, theirs);
    }

    #[test]
    fn classifies_only_docker_not_found_as_missing_image() {
        let missing = DockerError::DockerResponseServerError {
            status_code: 404,
            message: "No such image".to_string(),
        };
        let unavailable = DockerError::DockerResponseServerError {
            status_code: 500,
            message: "Docker unavailable".to_string(),
        };

        assert!(is_missing_image_error(&missing));
        assert!(!is_missing_image_error(&unavailable));
        assert!(!is_missing_image_error(&DockerError::RequestTimeoutError));
    }

    #[test]
    fn missing_pinned_image_without_digest_fails_closed() {
        let recorded = RecordedImageReference {
            image_id: "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                .to_string(),
            repo_digest: None,
        };

        let error =
            restore_ref_for_recorded_image("example/capability:latest", &recorded).unwrap_err();
        assert!(error.to_string().contains("no immutable repository digest"));
    }

    #[test]
    fn missing_pinned_image_restores_only_same_repository_exact_digest() {
        let recorded = RecordedImageReference {
            image_id:
                "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
                    .to_string(),
            repo_digest: Some(
                "example/capability@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_string(),
            ),
        };
        assert_eq!(
            restore_ref_for_recorded_image("example/capability:latest", &recorded).unwrap(),
            recorded.repo_digest.clone().unwrap()
        );

        let wrong_repository = RecordedImageReference {
            repo_digest: Some(
                "attacker/capability@sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb"
                    .to_string(),
            ),
            ..recorded
        };
        assert!(
            restore_ref_for_recorded_image("example/capability:latest", &wrong_repository).is_err()
        );
    }

    #[test]
    fn restored_image_must_match_recorded_image_id() {
        let expected = "sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let moved = "sha256:bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        assert!(verify_restored_image_id(expected, expected).is_ok());
        assert!(verify_restored_image_id(expected, moved).is_err());
    }

    fn make_inspect(
        networks: HashMap<String, EndpointSettings>,
        port_map: HashMap<String, Option<Vec<PortBinding>>>,
    ) -> ContainerInspectResponse {
        ContainerInspectResponse {
            network_settings: Some(NetworkSettings {
                networks: Some(networks),
                ports: Some(port_map),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn test_extract_host_port() {
        let mut ports = HashMap::new();
        ports.insert(
            "50051/tcp".to_string(),
            Some(vec![PortBinding {
                host_ip: Some("127.0.0.1".into()),
                host_port: Some("54321".into()),
            }]),
        );
        let inspect = make_inspect(HashMap::new(), ports);
        assert_eq!(extract_host_port(&inspect, 50051), Some(54321));
    }

    #[test]
    fn test_extract_container_ip() {
        let mut networks = HashMap::new();
        networks.insert(
            TOOLS_NETWORK.to_string(),
            EndpointSettings {
                ip_address: Some("172.18.0.3".into()),
                ..Default::default()
            },
        );
        let inspect = make_inspect(networks, HashMap::new());
        assert_eq!(
            extract_container_ip(&inspect, TOOLS_NETWORK),
            Some("172.18.0.3".to_string())
        );
    }

    #[test]
    fn test_extract_container_ip_missing_network() {
        let inspect = make_inspect(HashMap::new(), HashMap::new());
        assert_eq!(extract_container_ip(&inspect, TOOLS_NETWORK), None);
    }

    #[test]
    fn test_extract_container_ip_empty_ip() {
        let mut networks = HashMap::new();
        networks.insert(
            TOOLS_NETWORK.to_string(),
            EndpointSettings {
                ip_address: Some("".into()),
                ..Default::default()
            },
        );
        let inspect = make_inspect(networks, HashMap::new());
        assert_eq!(extract_container_ip(&inspect, TOOLS_NETWORK), None);
    }
}
