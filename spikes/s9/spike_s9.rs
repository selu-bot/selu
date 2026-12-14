//! M0 spike S9 — throwaway harness. Not product code.
//!
//! Included into the orchestrator binary through a `#[path]` module so it can
//! drive the real `CapabilityEngine`, `CapabilityRunner` and
//! `CapabilityGrpcClient` (the crate has no library target).
//!
//!   selu-orchestrator spike-s9 run --minutes 60 --out results/run.jsonl \
//!       --gaps 0,60,180,300,600,900,1200 [--repeat] [--no-polls] \
//!       [--first-delay 150] [--poll-scale 1.0]
//!
//! Everything it measures is appended to `--out` as one JSON object per line.

use std::collections::HashMap;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use futures::StreamExt;
use serde_json::{Value, json};

use crate::capabilities::CapabilityEngine;
use crate::capabilities::egress_proxy::{self, ContainerEgressPolicy};
use crate::capabilities::grpc::CapabilityGrpcClient;
use crate::capabilities::manifest::{self, CapabilityManifest};
use crate::capabilities::runner::CapabilityRunner;
use crate::config::AppConfig;
use crate::permissions::{CredentialStore, store::parse_key};

const AGENT_ID: &str = "spike-s9";
const IMAGE_REF: &str = "selu-cap-spike-s9:latest";

#[derive(Clone)]
struct Log {
    file: Arc<Mutex<std::fs::File>>,
    started: Instant,
}

impl Log {
    fn new(path: &str) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .with_context(|| format!("cannot open {path}"))?;
        Ok(Self {
            file: Arc::new(Mutex::new(file)),
            started: Instant::now(),
        })
    }

    fn event(&self, event: &str, mut fields: Value) {
        let obj = fields.as_object_mut().expect("fields must be an object");
        obj.insert("event".into(), json!(event));
        obj.insert("unix".into(), json!(unix_now()));
        obj.insert(
            "elapsed_s".into(),
            json!((self.started.elapsed().as_secs_f64() * 10.0).round() / 10.0),
        );
        let line = fields.to_string();
        println!("{line}");
        let mut file = self.file.lock().unwrap();
        let _ = writeln!(file, "{line}");
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs_f64()
}

fn ms(since: Instant) -> f64 {
    (since.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

struct Opts {
    minutes: f64,
    out: String,
    gaps: Vec<f64>,
    repeat: bool,
    polls: bool,
    listen: bool,
    first_delay: f64,
    poll_scale: f64,
}

fn parse_opts(args: &[String]) -> Result<Opts> {
    let mut opts = Opts {
        minutes: 60.0,
        out: "spike-s9.jsonl".into(),
        gaps: vec![0.0, 60.0, 180.0, 300.0, 600.0, 900.0, 1200.0],
        repeat: false,
        polls: true,
        listen: true,
        first_delay: 0.0,
        poll_scale: 1.0,
    };
    let mut i = 0;
    while i < args.len() {
        let value = |i: usize| -> Result<&String> {
            args.get(i + 1)
                .ok_or_else(|| anyhow!("{} needs a value", args[i]))
        };
        match args[i].as_str() {
            "--minutes" => {
                opts.minutes = value(i)?.parse()?;
                i += 1;
            }
            "--out" => {
                opts.out = value(i)?.clone();
                i += 1;
            }
            "--gaps" => {
                opts.gaps = value(i)?
                    .split(',')
                    .map(|g| g.trim().parse::<f64>())
                    .collect::<std::result::Result<_, _>>()?;
                i += 1;
            }
            "--first-delay" => {
                opts.first_delay = value(i)?.parse()?;
                i += 1;
            }
            "--poll-scale" => {
                opts.poll_scale = value(i)?.parse()?;
                i += 1;
            }
            "--repeat" => opts.repeat = true,
            "--no-polls" => opts.polls = false,
            "--no-listen" => opts.listen = false,
            other => bail!("unknown option {other}"),
        }
        i += 1;
    }
    Ok(opts)
}

pub async fn run(args: &[String], cfg: &AppConfig) -> Result<()> {
    if args.first().map(String::as_str) != Some("run") {
        bail!("usage: selu-orchestrator spike-s9 run [options] — see spikes/s9/README.md");
    }
    let opts = parse_opts(&args[1..])?;

    // Never the dev database.
    if !cfg.database.url.contains("spikes/s9") {
        bail!(
            "refusing to run: SELU__DATABASE__URL must point into spikes/s9 (got a different database)"
        );
    }
    let package_dir = std::path::Path::new(&cfg.installed_agents_dir).join(AGENT_ID);
    if !package_dir.is_absolute() || !package_dir.exists() {
        bail!("SELU__INSTALLED_AGENTS_DIR must be the absolute path of spikes/s9/package");
    }

    let log = Log::new(&opts.out)?;
    let process_start = Instant::now();
    let db = crate::persistence::db::connect(&cfg.database.url).await?;
    seed(&db, &package_dir).await?;

    let manifests: HashMap<String, CapabilityManifest> =
        manifest::load_for_agent_strict(&package_dir)
            .await?
            .into_iter()
            .map(|m| (m.id.clone(), m))
            .collect();
    let manifests = Arc::new(manifests);

    let docker_storage =
        crate::services::docker_storage::DockerStorage::new(db.clone(), &cfg.installed_agents_dir);
    let runner = CapabilityRunner::new(
        egress_proxy::new_registry(),
        &cfg.egress_proxy_addr,
        docker_storage,
    )?;
    runner.ensure_networks().await?;

    // Start-up cleanup, exactly as `main` does it — but only when every
    // `selu-cap-*` container on this Docker daemon is ours, so a dev server
    // running next to the spike keeps its containers.
    let before = list_cap_containers().await;
    let foreign: Vec<&String> = before.iter().filter(|n| !n.contains("spike")).collect();
    let t = Instant::now();
    if foreign.is_empty() {
        runner.cleanup_stale_containers().await?;
        log.event(
            "startup_cleanup",
            json!({"removed": before, "ms": ms(t), "via": "cleanup_stale_containers"}),
        );
    } else {
        log.event(
            "startup_cleanup_skipped",
            json!({"reason": "foreign selu-cap containers present", "count": foreign.len()}),
        );
    }

    let engine = CapabilityEngine::new(runner.clone());
    let cred_store = CredentialStore::new(db.clone(), parse_key(&cfg.encryption_key)?);
    log.event(
        "ready",
        json!({"since_process_start_ms": ms(process_start), "minutes": opts.minutes,
               "gaps": opts.gaps, "poll_scale": opts.poll_scale}),
    );

    // ── Shared-container reaper: same 60 s tick as main.rs ───────────────────
    {
        let engine = engine.clone();
        let manifests = manifests.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(60));
            loop {
                interval.tick().await;
                engine.close_idle_shared(&manifests).await;
            }
        });
    }

    // ── Polled watchers ──────────────────────────────────────────────────────
    if opts.polls {
        let plan: [(&str, f64, f64, bool); 4] = [
            ("spike-poll-2m", 120.0, 0.0, true),
            ("spike-poll-10m", 600.0, 20.0, true),
            ("spike-poll-30m", 1800.0, 40.0, true),
            // Exclusive keying through invoke_direct: the path the plan names
            // as the precedent for engine-initiated calls.
            ("spike-poll-excl", 600.0, 60.0, false),
        ];
        for (cap, interval_s, offset_s, shared) in plan {
            let engine = engine.clone();
            let manifests = manifests.clone();
            let cred_store = cred_store.clone();
            let db = db.clone();
            let log = log.clone();
            let interval_s = interval_s * opts.poll_scale;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs_f64(offset_s)).await;
                let mut last_boot = String::new();
                let mut n = 0u32;
                loop {
                    n += 1;
                    for call in ["poll", "warm_followup"] {
                        let t = Instant::now();
                        let result = if shared {
                            engine
                                .invoke(
                                    &manifests,
                                    &format!("{cap}__spike_poll"),
                                    json!({"limit": 3}),
                                    "spike-session",
                                    "spike-thread",
                                    "spike-user",
                                    AGENT_ID,
                                    &cred_store,
                                    &db,
                                )
                                .await
                        } else {
                            engine
                                .invoke_direct(
                                    AGENT_ID,
                                    &manifests,
                                    cap,
                                    "spike_poll",
                                    json!({"limit": 3}),
                                    json!({}),
                                    "spike-excl-session",
                                    "spike-thread",
                                )
                                .await
                        };
                        let took = ms(t);
                        match result {
                            Ok(body) => {
                                let v: Value = serde_json::from_str(&body).unwrap_or(json!({}));
                                let boot = v["boot_id"].as_str().unwrap_or("").to_string();
                                let cold = boot != last_boot;
                                last_boot = boot.clone();
                                log.event(
                                    "poll",
                                    json!({"cap": cap, "interval_s": interval_s, "n": n,
                                           "call": call, "ms": took, "cold": cold,
                                           "boot_id": boot, "uptime_s": v["uptime_s"],
                                           "rss_kb": v["rss_kb"]}),
                                );
                            }
                            Err(e) => log.event(
                                "poll_error",
                                json!({"cap": cap, "n": n, "call": call, "ms": took,
                                       "error": format!("{e:#}")}),
                            ),
                        }
                    }
                    tokio::time::sleep(Duration::from_secs_f64(interval_s)).await;
                }
            });
        }
    }

    // ── Listener: one StreamInvoke held open through the existing client ─────
    let listener_container: Arc<Mutex<Option<crate::capabilities::runner::RunningCapability>>> =
        Arc::new(Mutex::new(None));
    if opts.listen {
        let runner = runner.clone();
        let manifests = manifests.clone();
        let log = log.clone();
        let holder = listener_container.clone();
        let gaps = opts.gaps.clone();
        let repeat = opts.repeat;
        let first_delay = opts.first_delay;
        tokio::spawn(async move {
            let manifest = manifests
                .get("spike-listen")
                .expect("spike-listen manifest");
            let policy = ContainerEgressPolicy {
                capability_id: manifest.id.clone(),
                mode: manifest.network.mode.clone(),
                allowed_hosts: manifest.network.hosts.clone(),
                denied_hosts: Vec::new(),
            };
            let mut attempt = 0u32;
            loop {
                attempt += 1;
                let t = Instant::now();
                let running = match runner.start(AGENT_ID, manifest, None, None, &policy).await {
                    Ok(r) => r,
                    Err(e) => {
                        log.event(
                            "listen_start_error",
                            json!({"attempt": attempt, "error": format!("{e:#}")}),
                        );
                        tokio::time::sleep(Duration::from_secs(30)).await;
                        continue;
                    }
                };
                let start_ms = ms(t);
                *holder.lock().unwrap() = Some(running.clone());
                let t = Instant::now();
                let client =
                    CapabilityGrpcClient::connect(&running.grpc_addr, "spike-listen").await;
                let connect_ms = ms(t);
                let opened = Instant::now();
                let outcome: Result<&str> = async {
                    let client = client?;
                    let stream = client
                        .stream_invoke(
                            "spike_listen",
                            json!({"gaps_s": gaps, "repeat": repeat,
                                   "first_chunk_delay_s": first_delay}),
                            json!({}),
                            "spike-listen-session",
                            "spike-thread",
                        )
                        .await?;
                    log.event(
                        "listen_open",
                        json!({"attempt": attempt, "container_start_ms": start_ms,
                               "connect_ms": connect_ms, "open_ms": ms(opened),
                               "container": running.container_id[..12].to_string()}),
                    );
                    futures::pin_mut!(stream);
                    let mut last = Instant::now();
                    let mut chunks = 0u32;
                    while let Some(item) = stream.next().await {
                        let data = item?;
                        let v: Value = serde_json::from_str(&data).unwrap_or(json!({}));
                        if v.get("seq").is_none() {
                            continue; // the closing chunk
                        }
                        chunks += 1;
                        let sent_at = v["sent_at"].as_f64().unwrap_or(0.0);
                        log.event(
                            "listen_chunk",
                            json!({"attempt": attempt, "seq": v["seq"], "gap_s": v["gap_s"],
                                   "silence_s": (last.elapsed().as_secs_f64() * 10.0).round() / 10.0,
                                   "delivery_ms": ((unix_now() - sent_at) * 10_000.0).round() / 10.0,
                                   "stream_age_s": opened.elapsed().as_secs(),
                                   "rss_kb": v["rss_kb"], "threads": v["threads"],
                                   "chunks": chunks}),
                        );
                        last = Instant::now();
                    }
                    Ok("stream ended by the skill")
                }
                .await;
                match outcome {
                    Ok(why) => {
                        log.event(
                            "listen_closed",
                            json!({"attempt": attempt, "why": why,
                                   "stream_age_s": opened.elapsed().as_secs()}),
                        );
                        if !repeat {
                            return;
                        }
                    }
                    Err(e) => log.event(
                        "listen_broken",
                        json!({"attempt": attempt, "error": format!("{e:#}"),
                               "stream_age_s": opened.elapsed().as_secs_f64()}),
                    ),
                }
                // A supervisor would restart with back-off; the spike restarts flat.
                runner.stop(&running).await;
                *holder.lock().unwrap() = None;
                if !repeat && first_delay > 0.0 {
                    return;
                }
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
    }

    // ── Wait for the end of the run, or a signal ─────────────────────────────
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    let why = tokio::select! {
        _ = tokio::time::sleep(Duration::from_secs_f64(opts.minutes * 60.0)) => "duration",
        _ = tokio::signal::ctrl_c() => "sigint",
        _ = term.recv() => "sigterm",
    };
    let t = Instant::now();
    engine.close_all().await;
    let listener = listener_container.lock().unwrap().take();
    if let Some(running) = listener {
        runner.stop(&running).await;
    }
    log.event(
        "shutdown",
        json!({"why": why, "ms": ms(t), "left_behind": list_cap_containers().await}),
    );
    Ok(())
}

/// Register the throwaway package the way an install would: one current
/// revision and one pinned image record. Plain `sqlx::query` on purpose — a
/// spike must not add entries to the `.sqlx` offline cache.
async fn seed(db: &sqlx::SqlitePool, package_dir: &std::path::Path) -> Result<()> {
    let inspect = tokio::process::Command::new("docker")
        .args([
            "image",
            "inspect",
            IMAGE_REF,
            "--format",
            "{{.Id}} {{.Size}}",
        ])
        .output()
        .await?;
    if !inspect.status.success() {
        bail!("image {IMAGE_REF} not found — build it first (spikes/s9/run.sh does)");
    }
    let text = String::from_utf8_lossy(&inspect.stdout).trim().to_string();
    let (image_id, size) = text
        .split_once(' ')
        .ok_or_else(|| anyhow!("unexpected docker inspect output"))?;
    let size: i64 = size.parse()?;

    sqlx::query("DELETE FROM agent_package_revisions WHERE agent_id = ?")
        .bind(AGENT_ID)
        .execute(db)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO agents (id, display_name) VALUES (?, 'S9 spike')")
        .bind(AGENT_ID)
        .execute(db)
        .await?;
    sqlx::query(
        "INSERT INTO agent_package_revisions (id, agent_id, version, package_path, state)
         VALUES ('spike-s9-rev', ?, '0.0.0', ?, 'current')",
    )
    .bind(AGENT_ID)
    .bind(package_dir.to_string_lossy().to_string())
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT OR REPLACE INTO managed_docker_images (image_id, size_bytes, display_name)
         VALUES (?, ?, ?)",
    )
    .bind(image_id)
    .bind(size)
    .bind(IMAGE_REF)
    .execute(db)
    .await?;
    sqlx::query(
        "INSERT INTO managed_docker_image_refs (id, agent_revision_id, image_id, image_ref)
         VALUES ('spike-s9-ref', 'spike-s9-rev', ?, ?)",
    )
    .bind(image_id)
    .bind(IMAGE_REF)
    .execute(db)
    .await?;
    Ok(())
}

async fn list_cap_containers() -> Vec<String> {
    let out = tokio::process::Command::new("docker")
        .args([
            "ps",
            "-a",
            "--filter",
            "name=selu-cap-",
            "--format",
            "{{.Names}}",
        ])
        .output()
        .await;
    match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .map(str::to_string)
            .collect(),
        Err(_) => Vec::new(),
    }
}
