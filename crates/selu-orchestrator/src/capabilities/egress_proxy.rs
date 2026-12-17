/// Built-in HTTP/HTTPS egress proxy for capability containers.
///
/// Each capability container is given HTTP_PROXY / HTTPS_PROXY pointing here,
/// with a unique per-container token embedded as basic-auth credentials:
///   HTTP_PROXY=http://selu:<token>@host.docker.internal:8888
///
/// The proxy:
///   - Extracts the Proxy-Authorization header to identify the container
///   - Looks up the capability's declared network allow-list by token
///   - Allows or denies each connection
///   - Logs every request (allowed + denied) via an mpsc channel
///   - For HTTPS (CONNECT): tunnels bytes after checking hostname
///   - For HTTP: forwards the request after checking Host header
///
/// Implementation uses hyper's HTTP/1 server for correct HTTP parsing and
/// upgrade handling (CONNECT tunnels via the HTTP upgrade mechanism).
use anyhow::Result;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::io::{self, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{RwLock, mpsc};
use tracing::{debug, info, warn};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::TokioIo;

use crate::capabilities::manifest::NetworkMode;

/// An allow-list entry for one running capability container
#[derive(Debug, Clone)]
pub struct ContainerEgressPolicy {
    pub capability_id: String,
    pub mode: NetworkMode,
    pub allowed_hosts: Vec<String>, // "hostname:port" or "hostname" (any port)
    pub denied_hosts: Vec<String>,  // explicit deny entries always win
}

impl ContainerEgressPolicy {
    pub fn allows(&self, host: &str, port: u16) -> bool {
        if self
            .denied_hosts
            .iter()
            .any(|entry| host_entry_matches(entry, host, port))
        {
            return false;
        }

        match self.mode {
            NetworkMode::None => false,
            NetworkMode::Any => true,
            NetworkMode::Allowlist => self
                .allowed_hosts
                .iter()
                .any(|entry| host_entry_matches(entry, host, port)),
        }
    }
}

fn host_entry_matches(entry: &str, host: &str, port: u16) -> bool {
    let entry = entry.to_ascii_lowercase();
    let host = host.to_ascii_lowercase();
    let target_with_port = format!("{}:{}", host, port);

    if let Some(pattern) = entry.strip_prefix("*.") {
        if pattern.contains(':') {
            let base = pattern.split(':').next().unwrap_or("");
            host.ends_with(&format!(".{}", base)) && entry.ends_with(&format!(":{}", port))
        } else {
            host.ends_with(&format!(".{}", pattern))
        }
    } else if entry.contains(':') {
        entry == target_with_port
    } else {
        entry == host
    }
}

/// Registry mapping proxy auth token → egress policy.
/// Each container gets a unique random token injected as proxy credentials.
pub type EgressRegistry = Arc<RwLock<HashMap<String, ContainerEgressPolicy>>>;

pub fn new_registry() -> EgressRegistry {
    Arc::new(RwLock::new(HashMap::new()))
}

/// Register a container's egress policy when it starts.
/// `token` is the unique per-container auth token.
pub async fn register(registry: &EgressRegistry, token: String, policy: ContainerEgressPolicy) {
    let cap_id = policy.capability_id.clone();
    registry.write().await.insert(token.clone(), policy);
    debug!(capability = %cap_id, "Registered egress policy");
}

/// Remove a container's egress policy when it stops.
pub async fn deregister(registry: &EgressRegistry, token: &str) {
    registry.write().await.remove(token);
    debug!("Removed egress policy");
}

// ── Egress log ────────────────────────────────────────────────────────────────

/// A single egress request log entry, emitted by the proxy and persisted
/// to the `egress_log` table by a background drain task.
#[derive(Debug, Clone)]
pub struct EgressLogEntry {
    pub capability_id: String,
    pub method: String,
    pub host: String,
    pub port: u16,
    pub allowed: bool,
}

/// Sender half — passed into the proxy. Receiver half is drained by
/// `drain_egress_log` in a background task.
pub type EgressLogSender = mpsc::Sender<EgressLogEntry>;
pub type EgressLogReceiver = mpsc::Receiver<EgressLogEntry>;

/// Create a new egress log channel.
pub fn new_log_channel(capacity: usize) -> (EgressLogSender, EgressLogReceiver) {
    mpsc::channel(capacity)
}

/// Background task: drains the egress log channel into the database.
///
/// Batches writes for efficiency — accumulates up to 50 entries or 1 second,
/// whichever comes first.
pub async fn drain_egress_log(db: sqlx::SqlitePool, mut rx: EgressLogReceiver) {
    let mut batch: Vec<EgressLogEntry> = Vec::with_capacity(50);

    loop {
        // Wait for the first entry or channel close
        match rx.recv().await {
            Some(entry) => batch.push(entry),
            None => {
                // Channel closed — flush remaining and exit
                if !batch.is_empty() {
                    flush_batch(&db, &batch).await;
                }
                return;
            }
        }

        // Drain any additional entries that are immediately available
        while batch.len() < 50 {
            match rx.try_recv() {
                Ok(entry) => batch.push(entry),
                Err(_) => break,
            }
        }

        flush_batch(&db, &batch).await;
        batch.clear();
    }
}

async fn flush_batch(db: &sqlx::SqlitePool, batch: &[EgressLogEntry]) {
    for entry in batch {
        let id = uuid::Uuid::new_v4().to_string();
        let allowed: i32 = if entry.allowed { 1 } else { 0 };
        let port = entry.port as i32;
        let _ = sqlx::query(
            "INSERT INTO egress_log (id, capability_id, method, host, port, allowed) VALUES (?, ?, ?, ?, ?, ?)"
        )
        .bind(&id)
        .bind(&entry.capability_id)
        .bind(&entry.method)
        .bind(&entry.host)
        .bind(port)
        .bind(allowed)
        .execute(db)
        .await;
    }
}

// ── Proxy server (hyper-based) ───────────────────────────────────────────────

/// Start the egress proxy server.
///
/// Uses hyper's HTTP/1 server for proper request parsing and CONNECT
/// upgrade handling.  Auth, policy, and logging are layered on top.
pub async fn run_proxy(
    listen_addr: SocketAddr,
    registry: EgressRegistry,
    log_tx: EgressLogSender,
) -> Result<()> {
    let listener = TcpListener::bind(listen_addr).await?;
    info!(addr = %listen_addr, "Egress proxy listening");
    serve(listener, registry, log_tx).await
}

async fn serve(
    listener: TcpListener,
    registry: EgressRegistry,
    log_tx: EgressLogSender,
) -> Result<()> {
    loop {
        let (stream, peer_addr) = listener.accept().await?;
        let registry = registry.clone();
        let log_tx = log_tx.clone();

        tokio::spawn(async move {
            let io = TokioIo::new(stream);
            let registry = registry.clone();
            let log_tx = log_tx.clone();

            let service = service_fn(move |req| {
                let registry = registry.clone();
                let log_tx = log_tx.clone();
                async move { proxy_request(req, registry, log_tx).await }
            });

            if let Err(e) = http1::Builder::new()
                .preserve_header_case(true)
                .title_case_headers(false)
                .serve_connection(io, service)
                .with_upgrades()
                .await
            {
                debug!(peer = %peer_addr, "Proxy connection error: {e}");
            }
        });
    }
}

/// Handle a single proxy request (both CONNECT and plain HTTP).
///
/// For CONNECT requests:
///   1. Extract credentials from Proxy-Authorization header
///   2. If missing, return 407 to trigger the browser's challenge-response
///   3. If present, check policy and either deny (403) or establish tunnel
///   4. On success, return 200 and use hyper::upgrade to get raw IO
///   5. Bidirectional copy between client and upstream
///
/// hyper handles all HTTP parsing, buffering, and upgrade mechanics.
async fn proxy_request(
    req: Request<Incoming>,
    registry: EgressRegistry,
    log_tx: EgressLogSender,
) -> Result<Response<ProxyBody>, hyper::Error> {
    // Extract the auth token from Proxy-Authorization header
    let token = extract_proxy_auth_token_from_headers(req.headers());

    // For CONNECT requests (HTTPS tunnels), require authentication.
    // If no credentials are present, challenge with 407 so browsers resend
    // with Proxy-Authorization.
    //
    // For plain HTTP requests (e.g. cert/OCSP validation that Chromium
    // sends through the proxy), we do NOT require auth. Chromium's internal
    // certificate fetcher does not send Proxy-Authorization on plain HTTP
    // requests, and blocking these causes ERR_CERT_AUTHORITY_INVALID.
    // The real security boundary is CONNECT — that's where the browsing
    // tunnel is established and where the policy check matters.
    if req.method() == Method::CONNECT && token.is_none() {
        let target = req.uri().to_string();
        debug!(target = %target, "No proxy credentials on CONNECT, sending 407 challenge");
        let resp = Response::builder()
            .status(StatusCode::PROXY_AUTHENTICATION_REQUIRED)
            .header("Proxy-Authenticate", "Basic realm=\"selu-egress\"")
            .header("Content-Length", "0")
            .body(empty())
            .unwrap();
        return Ok(resp);
    }

    // Look up policy by token (if present)
    let policy = match &token {
        Some(t) => {
            let reg = registry.read().await;
            reg.get(t).cloned()
        }
        None => None,
    };

    let ident = token.as_deref().unwrap_or("no-token").to_string();

    if req.method() == Method::CONNECT {
        handle_connect_hyper(req, &ident, policy, &log_tx).await
    } else {
        handle_http_hyper(req, &ident, policy, token.is_some(), &registry, &log_tx).await
    }
}

/// Handle CONNECT requests using hyper's upgrade mechanism.
///
/// This is the correct way to implement CONNECT proxying: hyper handles
/// the HTTP layer, we return a 200 response, and then use the upgrade
/// API to get raw bidirectional IO for the tunnel.
async fn handle_connect_hyper(
    req: Request<Incoming>,
    ident: &str,
    policy: Option<ContainerEgressPolicy>,
    log_tx: &EgressLogSender,
) -> Result<Response<ProxyBody>, hyper::Error> {
    let target = req
        .uri()
        .authority()
        .map(|a| a.to_string())
        .unwrap_or_else(|| req.uri().to_string());
    let (host, port) = parse_host_port(&target, 443);

    let allowed = is_allowed(&host, port, ident, &policy);
    let cap_id = policy
        .as_ref()
        .map(|p| p.capability_id.clone())
        .unwrap_or_else(|| "unknown".to_string());

    // Log the request
    let _ = log_tx.try_send(EgressLogEntry {
        capability_id: cap_id.clone(),
        method: "CONNECT".to_string(),
        host: host.clone(),
        port,
        allowed,
    });

    if !allowed {
        warn!(
            ident = %ident,
            target = %target,
            capability = %cap_id,
            "EGRESS DENIED"
        );
        let resp = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .body(empty())
            .unwrap();
        return Ok(resp);
    }

    debug!(ident = %ident, target = %target, "EGRESS ALLOWED (CONNECT)");

    // Spawn the tunnel task.  We need to do the upstream connect and
    // bidirectional copy after hyper has sent the 200 and completed the
    // upgrade, so we spawn a task that awaits the upgrade future.
    let target_addr = format!("{}:{}", host, port);
    let ident_owned = ident.to_string();

    tokio::spawn(async move {
        // Wait for hyper to finish sending the 200 and give us raw IO
        match hyper::upgrade::on(req).await {
            Ok(upgraded) => {
                let mut client = TokioIo::new(upgraded);

                // Connect to the real destination
                match TcpStream::connect(&target_addr).await {
                    Ok(mut upstream) => {
                        // Bidirectional byte tunnel
                        let result = io::copy_bidirectional(&mut client, &mut upstream).await;
                        if let Err(e) = result {
                            debug!(
                                ident = %ident_owned,
                                target = %target_addr,
                                "Tunnel closed: {e}"
                            );
                        }
                    }
                    Err(e) => {
                        warn!(
                            ident = %ident_owned,
                            target = %target_addr,
                            "Failed to connect upstream: {e}"
                        );
                        // Try to send an error back (best effort — client
                        // already received the 200, so this may fail)
                        let _ = client.write_all(b"HTTP/1.1 502 Bad Gateway\r\n\r\n").await;
                    }
                }
            }
            Err(e) => {
                debug!(
                    ident = %ident_owned,
                    target = %target_addr,
                    "Upgrade failed: {e}"
                );
            }
        }
    });

    // Return 200 to the client — hyper will send this and then hand over
    // the raw connection to the upgrade future above.
    let resp = Response::builder()
        .status(StatusCode::OK)
        .body(empty())
        .unwrap();
    Ok(resp)
}

/// Handle plain HTTP proxy requests: check the policy, then forward.
async fn handle_http_hyper(
    req: Request<Incoming>,
    ident: &str,
    policy: Option<ContainerEgressPolicy>,
    has_token: bool,
    registry: &EgressRegistry,
    log_tx: &EgressLogSender,
) -> Result<Response<ProxyBody>, hyper::Error> {
    // Extract host from the request URI or Host header
    let host_str = req
        .uri()
        .host()
        .map(|h| {
            if let Some(port) = req.uri().port_u16() {
                format!("{}:{}", h, port)
            } else {
                h.to_string()
            }
        })
        .or_else(|| {
            req.headers()
                .get("host")
                .and_then(|v| v.to_str().ok())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();

    let method = req.method().to_string();
    let (hostname, port) = parse_host_port(&host_str, 80);

    // Plain HTTP is checked against the policy like everything else. A
    // request that names its container is held to that container's policy;
    // a token nobody registered is refused. A request without a token —
    // Chromium's certificate fetcher sends OCSP/CRL requests that way — cannot
    // be tied to one container, so it may only go where at least one running
    // container is allowed to go.
    let allowed = if has_token {
        is_allowed(&hostname, port, ident, &policy)
    } else {
        let allowed = allowed_without_token(&*registry.read().await, &hostname, port);
        debug!(
            host = %host_str,
            method = %method,
            allowed,
            "Plain HTTP request without proxy credentials (likely cert/OCSP fetch)"
        );
        allowed
    };

    let cap_id = policy
        .as_ref()
        .map(|p| p.capability_id.clone())
        .unwrap_or_else(|| "unknown".to_string());

    // Log the request
    let _ = log_tx.try_send(EgressLogEntry {
        capability_id: cap_id.clone(),
        method: method.clone(),
        host: hostname.clone(),
        port,
        allowed,
    });

    if !allowed {
        warn!(
            ident = %ident,
            host = %host_str,
            method = %method,
            capability = %cap_id,
            "EGRESS DENIED"
        );
        let resp = Response::builder()
            .status(StatusCode::FORBIDDEN)
            .header("Content-Length", "0")
            .body(empty())
            .unwrap();
        return Ok(resp);
    }

    debug!(ident = %ident, host = %host_str, method = %method, "EGRESS ALLOWED (HTTP)");

    forward_http(req, &hostname, port).await
}

/// Send an allowed plain-HTTP request to its origin and hand the answer
/// back as it arrives.
///
/// The origin is spoken to as HTTP, not as a byte pipe: the answer ends where
/// its own framing says it ends (`Content-Length`, chunks), so a server that
/// keeps the connection open — as nearly all do — cannot hold the request up,
/// and its status and headers reach the client as status and headers.
async fn forward_http(
    req: Request<Incoming>,
    hostname: &str,
    port: u16,
) -> Result<Response<ProxyBody>, hyper::Error> {
    let bad_gateway = || {
        Response::builder()
            .status(StatusCode::BAD_GATEWAY)
            .header("Content-Length", "0")
            .body(empty())
            .unwrap()
    };
    let upstream = match tokio::time::timeout(
        UPSTREAM_CONNECT_TIMEOUT,
        TcpStream::connect((hostname, port)),
    )
    .await
    {
        Ok(Ok(upstream)) => upstream,
        Ok(Err(e)) => {
            warn!(host = %hostname, port, "Failed to connect upstream: {e}");
            return Ok(bad_gateway());
        }
        Err(_) => {
            warn!(host = %hostname, port, "Upstream did not answer the connection in time");
            return Ok(bad_gateway());
        }
    };
    let (mut sender, connection) =
        match hyper::client::conn::http1::handshake(TokioIo::new(upstream)).await {
            Ok(parts) => parts,
            Err(e) => {
                warn!(host = %hostname, port, "Upstream handshake failed: {e}");
                return Ok(bad_gateway());
            }
        };
    // Drives the connection until the answer's body has been read through.
    tokio::spawn(async move {
        if let Err(e) = connection.await {
            debug!("Upstream connection ended: {e}");
        }
    });

    // A proxy request names its target in full (http://host/path); the
    // origin gets the path alone. Nothing meant for this proxy travels on.
    let (mut parts, body) = req.into_parts();
    let path = parts
        .uri
        .path_and_query()
        .map(|path| path.as_str())
        .filter(|path| !path.is_empty())
        .unwrap_or("/");
    parts.uri = match path.parse() {
        Ok(uri) => uri,
        Err(_) => return Ok(bad_gateway()),
    };
    let proxy_headers: Vec<_> = parts
        .headers
        .keys()
        .filter(|name| name.as_str().starts_with("proxy-"))
        .cloned()
        .collect();
    for name in proxy_headers {
        parts.headers.remove(name);
    }
    if !parts.headers.contains_key(hyper::header::HOST) {
        let host = if port == 80 {
            hostname.to_string()
        } else {
            format!("{hostname}:{port}")
        };
        if let Ok(value) = host.parse() {
            parts.headers.insert(hyper::header::HOST, value);
        }
    }

    match sender.send_request(Request::from_parts(parts, body)).await {
        Ok(response) => Ok(response.map(|body| body.boxed())),
        Err(e) => {
            warn!(host = %hostname, port, "Upstream did not answer: {e}");
            Ok(bad_gateway())
        }
    }
}

/// How long the origin of a plain-HTTP request has to accept the connection.
const UPSTREAM_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// What the proxy answers with: nothing, or the origin's answer as it arrives.
type ProxyBody = http_body_util::combinators::BoxBody<Bytes, hyper::Error>;

fn empty() -> ProxyBody {
    Full::new(Bytes::new())
        .map_err(|never| match never {})
        .boxed()
}

/// Extract the token from a `Proxy-Authorization: Basic <base64>` header.
/// We expect the credentials to be `selu:<token>`, so we decode and extract the token part.
fn extract_proxy_auth_token_from_headers(headers: &hyper::HeaderMap) -> Option<String> {
    let value = headers.get("proxy-authorization")?.to_str().ok()?;
    let encoded = value
        .strip_prefix("Basic ")
        .or_else(|| value.strip_prefix("basic "))?;
    let decoded = String::from_utf8(base64_decode(encoded.trim())?).ok()?;
    // Format is "selu:<token>" — extract the token after the colon
    let token = decoded.splitn(2, ':').nth(1)?;
    Some(token.to_string())
}

/// Simple base64 decode (standard alphabet, no padding required)
fn base64_decode(input: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(input.trim())
        .ok()
}

/// Whether a plain HTTP request that names no container may pass: only if
/// some running container's policy allows the host.
fn allowed_without_token(
    registry: &HashMap<String, ContainerEgressPolicy>,
    host: &str,
    port: u16,
) -> bool {
    registry.values().any(|policy| policy.allows(host, port))
}

fn is_allowed(host: &str, port: u16, ident: &str, policy: &Option<ContainerEgressPolicy>) -> bool {
    match policy {
        None => {
            // No registered policy = unknown container; deny by default
            warn!(ident = %ident, host = %host, "Unknown container — egress denied");
            false
        }
        Some(p) => p.allows(host, port),
    }
}

fn parse_host_port(host_port: &str, default_port: u16) -> (String, u16) {
    // Handle IPv6 "[::1]:port"
    if host_port.starts_with('[') {
        if let Some(close) = host_port.find(']') {
            let host = host_port[1..close].to_ascii_lowercase();
            let port = host_port[close + 1..]
                .strip_prefix(':')
                .and_then(|p| p.parse().ok())
                .unwrap_or(default_port);
            return (host, port);
        }
    }
    match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_ascii_lowercase(), p.parse().unwrap_or(default_port)),
        None => (host_port.to_ascii_lowercase(), default_port),
    }
}

// ── Legacy helper (kept for test compatibility) ──────────────────────────────

/// Extract the token from a raw request string (used only in tests).
#[cfg(test)]
fn extract_proxy_auth_token(request: &str) -> Option<String> {
    for line in request.lines() {
        let lower = line.to_lowercase();
        if lower.starts_with("proxy-authorization:") {
            let value = line.splitn(2, ':').nth(1)?.trim();
            if let Some(encoded) = value
                .strip_prefix("Basic ")
                .or_else(|| value.strip_prefix("basic "))
            {
                let decoded = String::from_utf8(base64_decode(encoded.trim())?).ok()?;
                let token = decoded.splitn(2, ':').nth(1)?;
                return Some(token.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capabilities::manifest::NetworkMode;

    fn policy(mode: NetworkMode, hosts: &[&str]) -> ContainerEgressPolicy {
        ContainerEgressPolicy {
            capability_id: "test".into(),
            mode,
            allowed_hosts: hosts.iter().map(|s| s.to_string()).collect(),
            denied_hosts: Vec::new(),
        }
    }

    #[test]
    fn test_allowlist() {
        let p = policy(NetworkMode::Allowlist, &["api.openweathermap.org:443"]);
        assert!(p.allows("api.openweathermap.org", 443));
        assert!(!p.allows("evil.com", 443));
        assert!(!p.allows("api.openweathermap.org", 80));
    }

    #[test]
    fn test_none_blocks_all() {
        let p = policy(NetworkMode::None, &[]);
        assert!(!p.allows("anything.com", 443));
    }

    #[test]
    fn test_any_allows_all() {
        let p = policy(NetworkMode::Any, &[]);
        assert!(p.allows("evil.com", 443));
    }

    #[test]
    fn test_deny_overrides_any() {
        let mut p = policy(NetworkMode::Any, &[]);
        p.denied_hosts = vec!["pypi.org:443".into()];
        assert!(!p.allows("pypi.org", 443));
        assert!(p.allows("pypi.org", 80));
    }

    #[test]
    fn test_host_without_port_matches_any_port() {
        let p = policy(NetworkMode::Allowlist, &["example.com"]);
        assert!(p.allows("example.com", 443));
        assert!(p.allows("example.com", 80));
        assert!(!p.allows("other.com", 443));
    }

    #[test]
    fn test_wildcard_suffix_with_port() {
        let p = policy(NetworkMode::Allowlist, &["*.icloud.com:443"]);
        assert!(p.allows("p42-caldav.icloud.com", 443));
        assert!(p.allows("caldav.icloud.com", 443));
        assert!(!p.allows("p42-caldav.icloud.com", 80)); // wrong port
        assert!(!p.allows("evil.com", 443)); // wrong domain
    }

    #[test]
    fn test_wildcard_suffix_without_port() {
        let p = policy(NetworkMode::Allowlist, &["*.icloud.com"]);
        assert!(p.allows("p42-caldav.icloud.com", 443));
        assert!(p.allows("p42-caldav.icloud.com", 80));
        assert!(p.allows("anything.icloud.com", 993));
        assert!(!p.allows("icloud.com", 443)); // exact match, not a subdomain
        assert!(!p.allows("evil.com", 443));
    }

    #[test]
    fn test_wildcard_does_not_match_bare_domain() {
        // "*.example.com" should NOT match "example.com" itself
        let p = policy(NetworkMode::Allowlist, &["*.example.com"]);
        assert!(!p.allows("example.com", 443));
        assert!(p.allows("sub.example.com", 443));
    }

    #[test]
    fn plain_http_without_a_token_only_goes_where_a_running_container_may() {
        let mut registry = HashMap::new();
        assert!(!allowed_without_token(&registry, "ocsp.example.test", 80));
        registry.insert(
            "t1".to_string(),
            policy(NetworkMode::Allowlist, &["api.example.test"]),
        );
        assert!(allowed_without_token(&registry, "api.example.test", 80));
        assert!(!allowed_without_token(
            &registry,
            "elsewhere.example.test",
            80
        ));
        registry.insert("t2".to_string(), policy(NetworkMode::None, &[]));
        assert!(!allowed_without_token(
            &registry,
            "elsewhere.example.test",
            80
        ));
        registry.insert("t3".to_string(), policy(NetworkMode::Any, &[]));
        assert!(allowed_without_token(
            &registry,
            "elsewhere.example.test",
            80
        ));
        // A token nobody registered has no policy and is refused.
        assert!(!is_allowed("api.example.test", 80, "stale", &None));
    }

    /// An origin that answers once and then keeps the connection open, as
    /// servers do. It records the request it was sent.
    async fn lingering_origin(answer: &'static str) -> (u16, Arc<tokio::sync::Mutex<String>>) {
        use tokio::io::AsyncReadExt;
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(tokio::sync::Mutex::new(String::new()));
        let record = seen.clone();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                let record = record.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => request.extend_from_slice(&chunk[..read]),
                        }
                    }
                    *record.lock().await = String::from_utf8_lossy(&request).to_string();
                    socket.write_all(answer.as_bytes()).await.unwrap();
                    // Never closes: the answer's own length says where it ends.
                    tokio::time::sleep(std::time::Duration::from_secs(600)).await;
                });
            }
        });
        (port, seen)
    }

    async fn proxy_with(token: &str, allowed: ContainerEgressPolicy) -> SocketAddr {
        let registry = new_registry();
        register(&registry, token.to_string(), allowed).await;
        let (log_tx, _log_rx) = new_log_channel(16);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // The receiver is kept alive with the proxy.
            let _log_rx = _log_rx;
            let _ = serve(listener, registry, log_tx).await;
        });
        address
    }

    fn client_through(proxy: SocketAddr, token: &str) -> reqwest::Client {
        reqwest::Client::builder()
            .proxy(
                reqwest::Proxy::http(format!("http://{proxy}"))
                    .unwrap()
                    .basic_auth("selu", token),
            )
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .unwrap()
    }

    #[tokio::test]
    async fn an_allowed_plain_http_request_is_answered_while_the_origin_keeps_the_connection_open()
    {
        let (port, seen) = lingering_origin(
            "HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nX-Origin: yes\r\nContent-Length: 9\r\n\r\nnot there",
        )
        .await;
        let proxy = proxy_with("token-1", policy(NetworkMode::Allowlist, &["127.0.0.1"])).await;

        // Without the fix this waits for the origin to hang up and times out.
        let response = client_through(proxy, "token-1")
            .get(format!("http://127.0.0.1:{port}/letters?unread=1"))
            .send()
            .await
            .expect("the proxy answers although the origin keeps the connection open");
        // The origin's status and headers arrive as status and headers.
        assert_eq!(response.status(), 404);
        assert_eq!(response.headers()["x-origin"], "yes");
        assert_eq!(response.text().await.unwrap(), "not there");

        let seen = seen.lock().await.to_lowercase();
        assert!(
            seen.starts_with("get /letters?unread=1 http/1.1\r\n"),
            "{seen}"
        );
        // What was meant for the proxy stays with the proxy.
        assert!(!seen.contains("proxy-authorization"), "{seen}");
        assert!(!seen.contains("token-1"), "{seen}");
    }

    #[tokio::test]
    async fn a_chunked_answer_and_a_request_body_pass_through() {
        let (port, seen) = lingering_origin(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n",
        )
        .await;
        let proxy = proxy_with("token-1", policy(NetworkMode::Allowlist, &["127.0.0.1"])).await;
        let response = client_through(proxy, "token-1")
            .post(format!("http://127.0.0.1:{port}/submit"))
            .body("a=1")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.text().await.unwrap(), "hello world");
        let seen = seen.lock().await.to_lowercase();
        assert!(seen.starts_with("post /submit http/1.1\r\n"), "{seen}");
        assert!(seen.contains("content-length: 3"), "{seen}");
    }

    #[tokio::test]
    async fn a_plain_http_request_the_policy_does_not_allow_never_reaches_the_origin() {
        let (port, seen) = lingering_origin("HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").await;
        let proxy = proxy_with("token-1", policy(NetworkMode::Allowlist, &["example.org"])).await;
        let response = client_through(proxy, "token-1")
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 403);
        assert!(seen.lock().await.is_empty());

        // An origin that is not there is a plain 502, not a hang.
        let proxy = proxy_with("token-2", policy(NetworkMode::Any, &[])).await;
        let response = client_through(proxy, "token-2")
            .get("http://127.0.0.1:1/")
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 502);
    }

    #[test]
    fn test_parse_host_port() {
        assert_eq!(
            parse_host_port("example.com:443", 80),
            ("example.com".into(), 443)
        );
        assert_eq!(
            parse_host_port("example.com", 80),
            ("example.com".into(), 80)
        );
        assert_eq!(parse_host_port("[::1]:8080", 80), ("::1".into(), 8080));
    }

    #[test]
    fn test_extract_proxy_auth_token() {
        // "selu:my-secret-token" in base64 is "c2VsdTpteS1zZWNyZXQtdG9rZW4="
        let request = "CONNECT example.com:443 HTTP/1.1\r\nProxy-Authorization: Basic c2VsdTpteS1zZWNyZXQtdG9rZW4=\r\n\r\n";
        assert_eq!(
            extract_proxy_auth_token(request),
            Some("my-secret-token".into())
        );

        // No header
        let request = "CONNECT example.com:443 HTTP/1.1\r\n\r\n";
        assert_eq!(extract_proxy_auth_token(request), None);
    }
}
