use anyhow::{Context, Result};
use tracing::{info, warn};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

mod activity;
mod admin;
mod agents;
mod api;
mod capabilities;
mod commands;
mod config;
mod devices;
#[cfg(test)]
mod docs_impact;
mod documents;
mod i18n;
mod llm;
mod notifications;
mod permissions;
mod persistence;
mod persona;
mod proactive;
mod providers;
mod services;
mod state;
mod telemetry;
#[cfg(test)]
mod test_scratch;
mod updater;
mod voice;
mod web;

use capabilities::{CapabilityEngine, egress_proxy, runner::CapabilityRunner};
use permissions::{CredentialStore, store::parse_key};
use state::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // A replay prints a report: only warnings belong beside it, unless the
    // log level is set explicitly.
    let default_filter = if args.first().map(String::as_str) == Some("proactive") {
        "selu_orchestrator=warn"
    } else {
        "selu_orchestrator=info,tower_http=info"
    };
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| default_filter.into()),
        )
        .with(tracing_subscriber::fmt::layer())
        .init();

    let cfg = config::AppConfig::load()?;

    if let Some(cmd) = admin::parse(&args)? {
        if matches!(cmd, admin::AdminCommand::Help) {
            admin::print_usage();
            return Ok(());
        }
        if let admin::AdminCommand::Replay(options) = &cmd {
            // A replay works on its own scratch database.
            let report = proactive::replay::run(&cfg, options).await?;
            println!("{}", report.render(options.all));
            return Ok(());
        }
        let db = persistence::db::connect(&cfg.database.url).await?;
        return admin::run(cmd, &db).await;
    }

    info!(
        "Starting Selu orchestrator on {}:{}",
        cfg.server.host, cfg.server.port
    );

    let db = persistence::db::connect(&cfg.database.url).await?;
    let interrupted_runs = services::conversation_recovery::reconcile_orphaned_runs(&db).await?;
    if interrupted_runs > 0 {
        warn!(
            interrupted_runs,
            "Interrupted conversation runs orphaned by the previous process"
        );
    }

    // ── Ensure installed agents directory exists ──────────────────────────────
    tokio::fs::create_dir_all(&cfg.installed_agents_dir).await?;

    // ── The assistant's own row and the policies of its built-in tools ────────
    agents::bundled::ensure_db_row(&db).await?;
    agents::bundled::ensure_global_policies(&db).await?;

    // ── Reconcile interrupted package activations before loading code ─────────
    let recovered_activations =
        agents::marketplace::reconcile_agent_package_activations(&db, &cfg.installed_agents_dir)
            .await?;
    if recovered_activations > 0 {
        warn!(
            recovered_activations,
            "Recovered interrupted agent package activation(s) before startup"
        );
    }

    // ── Every capability of every installed skill has its own key ─────────────
    // Before anything is loaded: skills from before there were keys get
    // theirs here, and two that shared a capability's name are told apart.
    let enc_key = parse_key(&cfg.encryption_key)?;
    let cred_store = CredentialStore::new(db.clone(), enc_key);
    // Selu starts either way. If this fails, nothing was changed: each skill
    // gets its keys while it is loaded, and what two skills had stored under
    // one name stays with the one that is loaded first.
    let given = match agents::capability_keys::settle(&db, &cfg.installed_agents_dir).await {
        Ok(given) => given,
        Err(error) => {
            tracing::error!(
                "Could not give the installed skills their capability keys before loading them: {error:#}"
            );
            Vec::new()
        }
    };
    agents::capability_keys::resume(&db, &cred_store, &cfg.installed_agents_dir, &given).await;

    // ── Load installed skills from DB + filesystem ────────────────────────────
    let mut agent_defs = agents::loader::load_installed(&db, &cfg.installed_agents_dir).await?;

    // Always inject the assistant's own bundled definition (cannot be uninstalled)
    let default_agent = agents::bundled::default_agent();
    agent_defs.insert(agents::bundled::SELU_ID.to_string(), default_agent);

    info!(
        "Loaded {} skill package(s) (including the assistant's own)",
        agent_defs.len()
    );

    // ── Capability subsystem ──────────────────────────────────────────────────
    let egress_registry = egress_proxy::new_registry();
    let egress_addr: std::net::SocketAddr = cfg
        .egress_proxy_addr
        .parse()
        .unwrap_or_else(|_| "0.0.0.0:8888".parse().unwrap());
    let proxy_registry = egress_registry.clone();

    // Egress log: channel + background drain task
    let (egress_log_tx, egress_log_rx) = egress_proxy::new_log_channel(1024);
    tokio::spawn(egress_proxy::drain_egress_log(db.clone(), egress_log_rx));

    tokio::spawn(async move {
        if let Err(e) = egress_proxy::run_proxy(egress_addr, proxy_registry, egress_log_tx).await {
            tracing::error!("Egress proxy error: {e}");
        }
    });

    let updater_client = updater::client::SidecarUpdaterClient::from_config(&cfg)?;
    let docker_storage = services::docker_storage::DockerStorage::with_updater(
        db.clone(),
        &cfg.installed_agents_dir,
        updater_client,
    );
    let runner = CapabilityRunner::new(
        egress_registry,
        &cfg.egress_proxy_addr,
        docker_storage.clone(),
        persistence::db::get_instance_id(&db)
            .await
            .context("load the instance id for capability containers")?,
    )?;
    if let Err(e) = runner.ensure_networks().await {
        warn!(
            "Capability Docker setup unavailable at startup; continuing without capability network preflight: {e:#}"
        );
    }
    if let Err(e) = runner.cleanup_stale_containers().await {
        warn!("Failed to cleanup stale capability containers at startup: {e:#}");
    }
    let cap_engine = CapabilityEngine::new(runner);

    // ── Build shared state ────────────────────────────────────────────────────
    let state = AppState::new(
        db,
        cfg.clone(),
        agent_defs,
        docker_storage,
        cap_engine,
        cred_store,
    );

    // Background work that was running when the process stopped is marked
    // as interrupted; whatever it was for (a poll, say) is simply due again.
    match services::jobs::JobService::new(state.db.clone())
        .reconcile_after_restart()
        .await
    {
        Ok(interrupted) if interrupted > 0 => {
            info!(
                interrupted,
                "Marked background jobs cut short by the restart"
            )
        }
        Ok(_) => {}
        Err(error) => warn!("Could not reconcile background jobs after the restart: {error}"),
    }

    services::system_updates::hydrate_public_origin_override(&state).await;

    if let Err(error) = state.docker_storage.bootstrap().await {
        tracing::error!(%error, "Managed Docker image registry bootstrap failed; cleanup remains blocked");
    }

    // Best-effort dynamic capability tool sync at startup.
    {
        let sync_state = state.clone();
        tokio::spawn(async move {
            let agents_snapshot = sync_state.skills.load();
            capabilities::discovery::sync_dynamic_tools_for_all_agents(
                &sync_state.db,
                &sync_state.capabilities,
                &sync_state.credentials,
                &agents_snapshot,
            )
            .await;
        });
    }

    // ── Web pipe backfill ───────────────────────────────────────────────────
    // Ensure every user has a web pipe (handles existing users from before
    // auto-creation was added).
    services::pipes::backfill_web_pipes(&state.db).await;

    // ── Background tasks ──────────────────────────────────────────────────────

    // Managed Docker image cleanup: starts conservatively after five minutes,
    // then runs daily. The service itself refuses deletion unless bootstrap is ready.
    let image_cleanup_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(300)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
        loop {
            interval.tick().await;
            match image_cleanup_state.docker_storage.cleanup(true, None).await {
                Ok(report) if report.reclaimed_image_count.unwrap_or_default() > 0 => {
                    info!(
                        images = report.reclaimed_image_count.unwrap_or_default(),
                        bytes = report.reclaimed_bytes.unwrap_or_default(),
                        "Cleaned expired Selu-managed Docker images"
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "Automatic managed image cleanup failed closed")
                }
            }
        }
    });

    // Workspace volume TTL cleanup: runs every 15 minutes
    let ttl_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(900));
        loop {
            interval.tick().await;
            if let Err(e) = capabilities::cleanup_expired_workspaces(&ttl_state).await {
                tracing::error!("Workspace TTL cleanup error: {e}");
            }
        }
    });

    // Files that were put into a conversation and never sent: looked for
    // every hour, let go of after a day.
    let unsent_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            interval.tick().await;
            match api::files::forget_unsent(&unsent_state, api::files::UNSENT_FILE_HOURS).await {
                Ok(0) => {}
                Ok(count) => tracing::info!(count, "Files that were never sent were let go of"),
                Err(error) => {
                    tracing::warn!("Could not look for files that were never sent: {error:#}")
                }
            }
        }
    });

    // Idle capability containers: checked every 60 seconds. An exclusive
    // container stops after 30 minutes without a tool call, a shared one
    // after its manifest's idle timeout.
    let idle_reaper_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            // Collect all capability manifests across all agents.
            let agents = idle_reaper_state.skills.load();
            let mut all_manifests = std::collections::HashMap::new();
            for agent in agents.values() {
                for (cap_id, manifest) in &agent.capability_manifests {
                    all_manifests
                        .entry(cap_id.clone())
                        .or_insert(manifest.clone());
                }
            }
            idle_reaper_state
                .capabilities
                .close_idle(&all_manifests)
                .await;
            // A private store that could not be removed when it was to go
            // is tried again.
            idle_reaper_state
                .capabilities
                .finish_store_wipes(&idle_reaper_state.db)
                .await;
        }
    });

    // Device commands nobody did in time: marked so every minute, and the
    // Selu is told.
    let commands_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            interval.tick().await;
            if let Err(e) = devices::commands::expire_due(
                &commands_state.db,
                &commands_state.commands,
                chrono::Utc::now(),
            )
            .await
            {
                tracing::error!("Device command expiry error: {e:#}");
            }
            // Questions nobody answered in time are closed in the same round.
            if let Err(e) =
                services::approvals::expire_due(&commands_state, chrono::Utc::now()).await
            {
                tracing::error!("Approval expiry error: {e:#}");
            }
            // The number on the app's icon: whatever no event said — a card
            // whose time has passed, a number that did not get through.
            notifications::badge::tell_everyone(&commands_state).await;
        }
    });

    // Web session cleanup: runs every hour
    let ws_db = state.db.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            interval.tick().await;
            let _ = sqlx::query!("DELETE FROM web_sessions WHERE expires_at < datetime('now')")
                .execute(&ws_db)
                .await;
        }
    });

    // Thread idle cleanup: close threads with no activity for 48 hours
    let thread_db = state.db.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(3600));
        loop {
            interval.tick().await;
            match agents::thread::close_idle_threads(&thread_db, 48).await {
                Ok(count) if count > 0 => {
                    tracing::info!(count = count, "Closed idle threads (48h)");
                }
                Err(e) => tracing::error!("Thread idle cleanup error: {e}"),
                _ => {}
            }
        }
    });

    // Agent auto-update: checks the marketplace twice per day (every 12 hours)
    // with a per-instance jitter of up to 1 hour to avoid all instances hitting
    // the backend at the same time.
    let autoupdate_state = state.clone();
    tokio::spawn(async move {
        let jitter_secs = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u64)
            % 3600;
        // Initial delay: 2 minutes + instance jitter
        tokio::time::sleep(std::time::Duration::from_secs(120 + jitter_secs)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(12 * 60 * 60));
        loop {
            interval.tick().await;
            match agents::marketplace::auto_update_agents(
                &autoupdate_state.config.marketplace_url,
                &autoupdate_state.config.installed_agents_dir,
                &autoupdate_state.db,
                &autoupdate_state.skills,
                &autoupdate_state.capabilities,
                &autoupdate_state.credentials,
                &autoupdate_state.docker_storage,
            )
            .await
            {
                Ok(0) => {}
                Ok(n) => info!("Auto-updated {n} agent(s)"),
                Err(e) => tracing::warn!("Agent auto-update check failed: {e}"),
            }
        }
    });

    // System update metadata checks: runs twice per day (every 12 hours)
    // with a per-instance jitter of up to 1 hour to stagger backend load.
    let system_update_state = state.clone();
    tokio::spawn(async move {
        let jitter_secs = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .subsec_nanos() as u64)
            % 3600;
        tokio::time::sleep(std::time::Duration::from_secs(90 + jitter_secs)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(12 * 60 * 60));
        loop {
            if let Err(e) =
                services::system_updates::run_auto_check_if_enabled(&system_update_state).await
            {
                tracing::warn!("System update auto-check failed: {e}");
            }
            interval.tick().await;
        }
    });

    // Retention: once a day, items older than the period go, and with
    // them what cards, "What I did", questions and notifications quoted
    // from them.
    let retention_state = state.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(24 * 60 * 60));
        loop {
            interval.tick().await;
            let retention_db = &retention_state.db;
            let days = activity::retention::days(&retention_state.config);
            match activity::retention::purge(retention_db, chrono::Utc::now(), days).await {
                Ok(purged) if purged.signals + purged.context_items > 0 => info!(
                    signals = purged.signals,
                    context_items = purged.context_items,
                    "Removed what is no longer kept"
                ),
                Ok(_) => {}
                Err(error) => tracing::error!("Retention pass failed: {error:#}"),
            }
            // What was not told keeps what it said in full only for as long
            // as the decision about it can be looked at.
            if let Err(error) =
                proactive::decisions::forget_what_they_said(retention_db, chrono::Utc::now()).await
            {
                tracing::error!("Could not forget what untold things said: {error:#}");
            }
            match activity::retention::purge_derived(&retention_state, chrono::Utc::now()).await {
                Ok(removed) if removed.anything() => info!(
                    cards = removed.cards,
                    entries = removed.entries,
                    questions = removed.questions,
                    "Removed what was quoted from items that are no longer kept"
                ),
                Ok(_) => {}
                Err(error) => tracing::error!("Retention pass over cards failed: {error:#}"),
            }
            // What the Selu noticed is kept for a while, not for good.
            match agents::memory::purge_expired(retention_db, chrono::Utc::now()).await {
                Ok(0) => {}
                Ok(notes) => info!(notes, "Removed noticed notes that ran out"),
                Err(error) => tracing::error!("Noticed notes pass failed: {error:#}"),
            }
        }
    });

    // Anonymous installation telemetry: send at startup and every 24 hours
    let telemetry_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60 * 60 * 24));
        loop {
            interval.tick().await;
            telemetry::send_heartbeat_with_logging(&telemetry_state).await;
        }
    });

    // Proactive engine: fires due wake-ups, runs the rule tier over new
    // signals and starts deliberation runs. Runs on the server alone — it
    // never waits for a device.
    let proactive_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            proactive::tick(&proactive_state).await;
            // What the Selu put on a Lock Screen ends when its moment passed.
            if let Err(error) =
                notifications::lock_screen::upkeep(&proactive_state, chrono::Utc::now()).await
            {
                tracing::warn!("Could not look after what is on the Lock Screen: {error:#}");
            }
        }
    });

    // Making silence visible: when something watched cannot be read, what
    // came in cannot be judged or the engine above stopped passing, the
    // person is told once instead of the Selu just being quiet. In a task
    // of its own, so that it still runs when the engine's tick hangs.
    let health_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(10 * 60));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick of an interval fires at once: wait one out, so a
        // server that was down for a while first catches up.
        interval.tick().await;
        loop {
            interval.tick().await;
            if let Err(error) = proactive::health::run(&health_state, chrono::Utc::now()).await {
                tracing::warn!(
                    "Could not check whether everything is still being watched: {error:#}"
                );
            }
        }
    });

    // Notification outbox: retries what could not be sent at once.
    let outbox_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(30));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            interval.tick().await;
            notifications::outbox::drain(&outbox_state).await;
        }
    });

    // Behavioral lesson maintenance: prune expired raw signals and suggestions daily.
    // Reflection and activation happen directly after each five-turn batch.
    // The same daily pass looks back at what became of what the Selu said
    // and learns from it (habits, the user's day, who matters).
    let improvement_state = state.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60 * 60 * 24));
        loop {
            interval.tick().await;
            if let Err(e) = crate::agents::improvement::run_maintenance(&improvement_state.db).await
            {
                tracing::debug!("Behavioral lesson maintenance failed (non-fatal): {e}");
            }
            let learned =
                crate::proactive::learning::run(&improvement_state, chrono::Utc::now()).await;
            tracing::debug!(?learned, "Learned from the day");
        }
    });

    // Profile fact optimization: runs at startup and then every 24 hours.
    // Deduplicates, recategorizes, and consolidates user profile facts via LLM.
    let profile_state = state.clone();
    tokio::spawn(async move {
        // Short delay to let the system settle before first run.
        tokio::time::sleep(std::time::Duration::from_secs(120)).await;
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(60 * 60 * 24));
        loop {
            if let Err(e) = crate::agents::profile::run_optimization(
                &profile_state.db,
                &profile_state.credentials,
            )
            .await
            {
                tracing::debug!("Profile optimization failed (non-fatal): {e}");
            }
            interval.tick().await;
        }
    });

    let shutdown_state = state.clone();

    let app = axum::Router::new()
        .merge(web::router(state.clone()))
        .merge(api::router(state.clone()))
        .with_state(state.clone());

    // Wrap the entire Axum router with a Tower service that strips the
    // X-Forwarded-Prefix from the URI *before* route matching.  This must
    // be an outer Tower service — Axum's Router::layer() only wraps handlers
    // and cannot rewrite the URI before routes are matched.
    let app = tower::ServiceBuilder::new()
        .layer(web::StripPrefixLayer { state })
        .service(app);

    let addr: std::net::SocketAddr = format!("{}:{}", cfg.server.host, cfg.server.port).parse()?;
    info!("Listening on {}", addr);

    let listener = tokio::net::TcpListener::bind(addr).await?;

    // Graceful shutdown: stop accepting requests when a signal arrives, then
    // tear down all running capability containers so they don't get orphaned.
    axum::serve(listener, tower::make::Shared::new(app))
        .with_graceful_shutdown(shutdown_signal())
        .await?;

    info!("Shutting down – cleaning up capability containers...");
    shutdown_state.capabilities.close_all().await;
    info!("Shutdown complete");

    Ok(())
}

/// Wait for SIGINT (Ctrl+C) or SIGTERM (docker stop / systemd stop).
async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("Failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("Failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => info!("Received SIGINT"),
        _ = terminate => info!("Received SIGTERM"),
    }
}
