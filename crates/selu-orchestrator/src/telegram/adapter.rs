/// Integrated Telegram Bot adapter.
///
/// Uses the Telegram Bot API webhook mechanism:
///   1. Exposes a webhook endpoint (`POST /api/telegram/webhook/{config_id}`)
///   2. Registers the webhook URL with Telegram via `setWebhook`
///   3. Dispatches inbound messages through the standard pipe inbound flow
///   4. Sends replies via the Telegram `sendMessage` API
///   5. Supports streaming via `sendMessageDraft` (Bot API 9.3+)
///
/// The Telegram adapter follows the same patterns as BlueBubbles:
///   - Module-level `AdapterRegistry` keyed by config_id
///   - `ChannelSender` implementation (`TelegramSender`) registered per-pipe
///   - `init_all()` at startup, `start_one()` for hot-start after setup
use anyhow::{Context as _, Result};
use axum::{
    Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::post,
};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use crate::agents::{
    engine::{ChannelKind, TurnParams, noop_sender, run_turn},
    router as agent_router, thread as thread_mgr,
};
use crate::permissions::approval_queue;
use crate::state::AppState;

// ---------------------------------------------------------------------------
// Telegram Bot API types
// ---------------------------------------------------------------------------

/// Outer wrapper for a Telegram Bot API webhook update.
#[derive(Debug, Deserialize)]
struct TgUpdate {
    update_id: i64,
    message: Option<TgMessage>,
    edited_message: Option<TgMessage>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    message_id: i64,
    from: Option<TgUser>,
    chat: TgChat,
    text: Option<String>,
    caption: Option<String>,
    #[serde(default)]
    photo: Vec<TgPhotoSize>,
    document: Option<TgDocument>,
    #[allow(dead_code)]
    date: i64,
    /// If the message is a reply, the original message
    reply_to_message: Option<Box<TgMessage>>,
}

#[derive(Debug, Deserialize)]
struct TgPhotoSize {
    file_id: String,
    file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgDocument {
    file_id: String,
    file_name: Option<String>,
    mime_type: Option<String>,
    file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgUser {
    id: i64,
    first_name: String,
    last_name: Option<String>,
    #[allow(dead_code)]
    username: Option<String>,
    #[allow(dead_code)]
    language_code: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
    #[serde(rename = "type")]
    chat_type: String,
    title: Option<String>,
    #[allow(dead_code)]
    username: Option<String>,
}

/// Telegram `sendMessage` request body.
#[derive(Debug, Serialize)]
struct TgSendMessage {
    chat_id: String,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to_message_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parse_mode: Option<String>,
}

/// Telegram `sendChatAction` request body.
#[derive(Debug, Serialize)]
struct TgChatAction {
    chat_id: String,
    action: String,
}

/// Telegram `sendMessageDraft` request body (streaming support, Bot API 9.3+).
#[derive(Debug, Serialize)]
#[allow(dead_code)]
struct TgSendMessageDraft {
    /// The business connection id — not needed for regular bots.
    #[serde(skip_serializing_if = "Option::is_none")]
    business_connection_id: Option<String>,
    chat_id: String,
    text: String,
    /// Draft message id; used to continue streaming into the same draft.
    #[serde(skip_serializing_if = "Option::is_none")]
    draft_message_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reply_to_message_id: Option<i64>,
}

/// Response from Telegram `sendMessage`.
#[derive(Debug, Deserialize)]
struct TgApiResponse {
    ok: bool,
    #[allow(dead_code)]
    description: Option<String>,
    result: Option<TgApiMessageResult>,
}

#[derive(Debug, Deserialize)]
struct TgApiMessageResult {
    message_id: i64,
}

/// Generic Telegram API response (e.g. for `setWebhook`).
#[derive(Debug, Deserialize)]
struct TgGenericResponse {
    ok: bool,
    description: Option<String>,
}

// ---------------------------------------------------------------------------
// Per-adapter state
// ---------------------------------------------------------------------------

type AdapterRegistry = Arc<RwLock<HashMap<String, AdapterState>>>;

struct AdapterState {
    bot_token: String,
    chat_id: String,
    pipe_id: String,
    inbound_token: String,
}

static ADAPTER_REGISTRY: std::sync::OnceLock<AdapterRegistry> = std::sync::OnceLock::new();

fn registry() -> &'static AdapterRegistry {
    ADAPTER_REGISTRY.get_or_init(|| Arc::new(RwLock::new(HashMap::new())))
}

// ---------------------------------------------------------------------------
// Internal config struct
// ---------------------------------------------------------------------------

struct TgConfig {
    id: String,
    name: String,
    bot_token: String,
    chat_id: String,
    pipe_id: String,
    inbound_token: String,
}

// ---------------------------------------------------------------------------
// Public: Axum router
// ---------------------------------------------------------------------------

/// Returns the Axum router for the Telegram webhook endpoint.
pub fn router() -> Router<AppState> {
    Router::new().route("/api/telegram/webhook/{config_id}", post(webhook_handler))
}

// ---------------------------------------------------------------------------
// Public: startup
// ---------------------------------------------------------------------------

/// Called from main.rs after AppState is built.
///
/// For each active Telegram config:
///   1. Stores adapter state in the module-level registry
///   2. Registers its `TelegramSender` on the `ChannelRegistry`
///
/// Does NOT call `setWebhook` — the webhook is registered once during
/// initial setup (via `start_one`).  Users can re-register it from
/// the Telegram detail page if the URL ever becomes stale.
pub async fn init_all(state: AppState) {
    let configs = match load_active_configs(&state).await {
        Ok(c) => c,
        Err(e) => {
            error!("Failed to load Telegram configs: {e}");
            return;
        }
    };

    if configs.is_empty() {
        info!("No active Telegram adapters configured");
        return;
    }

    info!("Initialising {} Telegram adapter(s)", configs.len());

    for cfg in configs {
        register_adapter_local(state.clone(), &cfg).await;
    }
}

/// Register adapter state and channel sender locally (no Telegram API call).
async fn register_adapter_local(state: AppState, cfg: &TgConfig) {
    // Store in module-level registry
    {
        let mut reg = registry().write().await;
        reg.insert(
            cfg.id.clone(),
            AdapterState {
                bot_token: cfg.bot_token.clone(),
                chat_id: cfg.chat_id.clone(),
                pipe_id: cfg.pipe_id.clone(),
                inbound_token: cfg.inbound_token.clone(),
            },
        );
    }

    // Register ChannelSender
    let sender = Arc::new(TelegramSender {
        http: Client::new(),
        bot_token: cfg.bot_token.clone(),
        chat_id: cfg.chat_id.clone(),
    });
    state.channel_registry.register(&cfg.pipe_id, sender).await;

    info!(
        config_id = %cfg.id,
        name = %cfg.name,
        "Telegram adapter registered (webhook not re-registered — use troubleshoot if needed)"
    );
}

/// Register adapter locally AND set webhook with Telegram.
/// Used during initial setup (via `start_one`).
async fn register_adapter_and_webhook(
    state: &AppState,
    cfg: &TgConfig,
    base_url: &str,
) -> Result<()> {
    let webhook_url = format!(
        "{}/api/telegram/webhook/{}?token={}",
        base_url, cfg.id, cfg.inbound_token
    );

    info!(
        config_id = %cfg.id,
        name = %cfg.name,
        "Registering webhook with Telegram"
    );

    set_webhook(&cfg.bot_token, &webhook_url).await?;
    register_adapter_local(state.clone(), cfg).await;
    info!(config_id = %cfg.id, "Webhook registered with Telegram");

    if let Err(e) = set_my_commands(&cfg.bot_token).await {
        warn!(config_id = %cfg.id, "Failed to publish the command menu to Telegram: {e}");
    }
    Ok(())
}

/// Publish Selu's slash commands to Telegram's "/" menu, in English by
/// default and in German for clients using German.
async fn set_my_commands(bot_token: &str) -> Result<()> {
    let http = Client::new();
    let token = bot_token.trim();
    let url = format!("https://api.telegram.org/bot{}/setMyCommands", token);
    for (lang, language_code) in [("en", None), ("de", Some("de"))] {
        let commands: Vec<serde_json::Value> = crate::commands::channel_menu(lang)
            .into_iter()
            .map(|(command, description)| {
                serde_json::json!({ "command": command, "description": description })
            })
            .collect();
        let mut body = serde_json::json!({ "commands": commands });
        if let Some(code) = language_code {
            body["language_code"] = serde_json::Value::String(code.to_string());
        }
        let resp = http
            .post(&url)
            .json(&body)
            .send()
            .await
            .context("Failed to reach Telegram API for setMyCommands")?;
        let resp_body = resp.text().await.unwrap_or_default();
        let tg_resp: TgGenericResponse = serde_json::from_str(&resp_body)
            .context("Failed to parse Telegram setMyCommands response")?;
        if !tg_resp.ok {
            anyhow::bail!(
                "Telegram rejected setMyCommands: {}",
                tg_resp.description.unwrap_or_default()
            );
        }
    }
    Ok(())
}

/// Register a single adapter by config ID.
/// Called after creating a new telegram_configs row so the adapter
/// is ready immediately without restart.
///
/// `external_origin` — if provided, overrides the saved public web address
/// for the webhook URL.  The setup handler passes the auto-detected origin
/// from the user's browser request (e.g. `https://selu.example.com/app`).
pub async fn start_one(
    state: AppState,
    config_id: &str,
    external_origin: Option<&str>,
) -> Result<()> {
    let cfg = load_config_by_id(&state, config_id).await?;
    let base_url = external_origin
        .map(|s| s.to_string())
        .unwrap_or_else(|| state.public_base_url());
    register_adapter_and_webhook(&state, &cfg, &base_url).await
}

/// Re-register the webhook for an existing adapter.
/// Called from the troubleshoot UI on the Telegram detail page.
pub async fn reregister_webhook(
    state: &AppState,
    config_id: &str,
    external_origin: &str,
) -> Result<()> {
    let cfg = load_config_by_id(state, config_id).await?;
    let webhook_url = format!(
        "{}/api/telegram/webhook/{}?token={}",
        external_origin, cfg.id, cfg.inbound_token
    );

    info!(
        config_id = %cfg.id,
        "Re-registering webhook with Telegram (troubleshoot)"
    );

    set_webhook(&cfg.bot_token, &webhook_url).await
}

// ---------------------------------------------------------------------------
// Webhook handler
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct WebhookQuery {
    token: Option<String>,
}

/// Axum handler: receives webhook POSTs from Telegram.
async fn webhook_handler(
    State(state): State<AppState>,
    Path(config_id): Path<String>,
    Query(query): Query<WebhookQuery>,
    axum::Json(update): axum::Json<TgUpdate>,
) -> impl IntoResponse {
    debug!(
        config_id = %config_id,
        update_id = update.update_id,
        "Telegram webhook received"
    );

    // 1. Authenticate via token
    let provided_token = match query.token {
        Some(t) => t,
        None => {
            warn!(config_id = %config_id, "Telegram webhook REJECTED: no token provided");
            return StatusCode::UNAUTHORIZED;
        }
    };

    let reg = registry().read().await;
    let adapter = match reg.get(&config_id) {
        Some(adapter) => adapter,
        None => {
            warn!(config_id = %config_id, "Telegram webhook REJECTED: config not in adapter registry");
            return StatusCode::NOT_FOUND;
        }
    };
    if provided_token != adapter.inbound_token {
        warn!(config_id = %config_id, "Telegram webhook REJECTED: token mismatch");
        return StatusCode::UNAUTHORIZED;
    }

    // 2. Extract the message (new or edited)
    let msg = match update.message.or(update.edited_message) {
        Some(m) => m,
        None => {
            debug!(config_id = %config_id, "Telegram webhook SKIPPED: no message in update");
            return StatusCode::OK;
        }
    };

    // 4. Filter by chat_id — only process messages from the configured chat
    let msg_chat_id = msg.chat.id.to_string();
    if msg_chat_id != adapter.chat_id {
        debug!(
            config_id = %config_id,
            expected = %adapter.chat_id,
            got = %msg_chat_id,
            "Telegram webhook SKIPPED: wrong chat"
        );
        return StatusCode::OK;
    }

    // 5. Skip messages from bots (loop prevention)
    let from_user = match &msg.from {
        Some(u) => u,
        None => {
            debug!(config_id = %config_id, "Telegram webhook SKIPPED: no sender info");
            return StatusCode::OK;
        }
    };

    // 6. Extract text/caption + image attachments
    let text = msg
        .text
        .as_ref()
        .or(msg.caption.as_ref())
        .cloned()
        .unwrap_or_default();
    let inbound_attachments = collect_inbound_attachments(&msg, &adapter.bot_token).await;
    if text.trim().is_empty() && inbound_attachments.is_empty() {
        debug!(config_id = %config_id, "Telegram webhook SKIPPED: no text/caption and no image");
        return StatusCode::OK;
    }

    // Telegram user ID as sender_ref
    let sender_ref = from_user.id.to_string();
    let message_id = msg.message_id;
    let reply_to_message_id = msg.reply_to_message.as_ref().map(|r| r.message_id);

    debug!(
        config_id = %config_id,
        message_id = message_id,
        sender = %sender_ref,
        text_len = text.len(),
        "Telegram webhook inbound message"
    );

    // 7. Resolve sender
    let pipe_id = adapter.pipe_id.clone();
    let resolved_user_id = match resolve_sender(&state, &pipe_id, &sender_ref).await {
        Some(uid) => uid,
        None => {
            debug!(
                config_id = %config_id,
                sender = %sender_ref,
                "Telegram webhook SKIPPED: unknown sender"
            );
            return StatusCode::OK;
        }
    };

    info!(
        sender = %sender_ref,
        user_id = %resolved_user_id,
        pipe_id = %pipe_id,
        "Processing Telegram webhook message"
    );

    // 8. Dispatch in background (return 200 immediately)
    let bot_token = adapter.bot_token.clone();
    let chat_id = adapter.chat_id.clone();
    let state_clone = state.clone();

    tokio::spawn(async move {
        dispatch_message(
            state_clone,
            pipe_id,
            resolved_user_id,
            sender_ref,
            text,
            inbound_attachments,
            message_id,
            reply_to_message_id,
            bot_token,
            chat_id,
            Client::new(),
        )
        .await;
    });

    StatusCode::OK
}

// ---------------------------------------------------------------------------
// Telegram API helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TgGetFileResponse {
    ok: bool,
    result: Option<TgFileResult>,
}

#[derive(Debug, Deserialize)]
struct TgFileResult {
    file_path: Option<String>,
}

async fn collect_inbound_attachments(
    msg: &TgMessage,
    bot_token: &str,
) -> Vec<selu_core::types::InboundAttachment> {
    let mut out = Vec::new();
    let http = Client::new();

    if let Some(photo) = msg.photo.last() {
        if let Some(data_base64) =
            fetch_telegram_file_as_base64(&http, bot_token, &photo.file_id).await
        {
            out.push(selu_core::types::InboundAttachment {
                filename: format!("telegram-photo-{}.jpg", msg.message_id),
                mime_type: "image/jpeg".to_string(),
                size_bytes: photo.file_size.and_then(|v| usize::try_from(v).ok()),
                download_url: None,
                data_base64: Some(data_base64),
            });
        }
    }

    if let Some(doc) = msg.document.as_ref() {
        let mime = doc
            .mime_type
            .clone()
            .unwrap_or_else(|| "application/octet-stream".to_string());
        if mime.starts_with("image/") {
            if let Some(data_base64) =
                fetch_telegram_file_as_base64(&http, bot_token, &doc.file_id).await
            {
                out.push(selu_core::types::InboundAttachment {
                    filename: doc
                        .file_name
                        .clone()
                        .unwrap_or_else(|| format!("telegram-image-{}", msg.message_id)),
                    mime_type: mime,
                    size_bytes: doc.file_size.and_then(|v| usize::try_from(v).ok()),
                    download_url: None,
                    data_base64: Some(data_base64),
                });
            }
        }
    }

    out
}

async fn fetch_telegram_file_as_base64(
    http: &Client,
    bot_token: &str,
    file_id: &str,
) -> Option<String> {
    let file_path = fetch_telegram_file_path(http, bot_token, file_id).await?;
    let url = format!(
        "https://api.telegram.org/file/bot{}/{}",
        bot_token.trim(),
        file_path
    );
    let response = http.get(&url).send().await.ok()?;
    if !response.status().is_success() {
        return None;
    }
    let bytes = response.bytes().await.ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(STANDARD.encode(bytes))
}

async fn fetch_telegram_file_path(http: &Client, bot_token: &str, file_id: &str) -> Option<String> {
    let url = format!("https://api.telegram.org/bot{}/getFile", bot_token.trim());
    let response = http
        .post(&url)
        .json(&serde_json::json!({ "file_id": file_id }))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let parsed = response.json::<TgGetFileResponse>().await.ok()?;
    if !parsed.ok {
        return None;
    }
    parsed.result.and_then(|r| r.file_path)
}

/// Set the webhook URL for the bot via Telegram Bot API.
async fn set_webhook(bot_token: &str, webhook_url: &str) -> Result<()> {
    let http = Client::new();
    let token = bot_token.trim();
    let url = format!("https://api.telegram.org/bot{}/setWebhook", token);

    let body = serde_json::json!({
        "url": webhook_url,
        "allowed_updates": ["message", "edited_message"],
    });

    let resp = http
        .post(&url)
        .json(&body)
        .send()
        .await
        .context("Failed to reach Telegram API for setWebhook")?;

    let resp_body = resp.text().await.unwrap_or_default();
    debug!(response = %resp_body, "Telegram setWebhook response");

    let tg_resp: TgGenericResponse =
        serde_json::from_str(&resp_body).context("Failed to parse Telegram setWebhook response")?;

    if !tg_resp.ok {
        anyhow::bail!(
            "Telegram rejected setWebhook: {}",
            tg_resp.description.unwrap_or_default()
        );
    }

    Ok(())
}

/// Remove the webhook for the bot.
pub async fn delete_webhook(bot_token: &str) -> Result<()> {
    let http = Client::new();
    let token = bot_token.trim();
    let url = format!("https://api.telegram.org/bot{}/deleteWebhook", token);

    let resp = http
        .post(&url)
        .json(&serde_json::json!({ "drop_pending_updates": false }))
        .send()
        .await
        .context("Failed to reach Telegram API for deleteWebhook")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        warn!("Telegram deleteWebhook returned {status}: {body}");
    } else {
        info!("Webhook deleted from Telegram");
    }

    Ok(())
}

/// Query the current webhook status from Telegram via `getWebhookInfo`.
/// Returns a structured result suitable for displaying in the UI.
pub async fn get_webhook_info(bot_token: &str) -> Result<WebhookInfo> {
    let http = Client::new();
    let token = bot_token.trim();
    let url = format!("https://api.telegram.org/bot{}/getWebhookInfo", token);

    let resp = http
        .get(&url)
        .send()
        .await
        .context("Failed to reach Telegram API for getWebhookInfo")?;

    let resp_body = resp.text().await.unwrap_or_default();
    debug!(response = %resp_body, "Telegram getWebhookInfo response");

    let parsed: TgWebhookInfoResponse = serde_json::from_str(&resp_body)
        .context("Failed to parse Telegram getWebhookInfo response")?;

    if !parsed.ok {
        anyhow::bail!(
            "Telegram rejected getWebhookInfo: {}",
            parsed.description.unwrap_or_default()
        );
    }

    let result = parsed.result.unwrap_or_default();
    Ok(WebhookInfo {
        url: result.url,
        has_custom_certificate: result.has_custom_certificate.unwrap_or(false),
        pending_update_count: result.pending_update_count.unwrap_or(0),
        last_error_date: result.last_error_date,
        last_error_message: result.last_error_message,
    })
}

/// Webhook status as returned by Telegram's `getWebhookInfo`.
#[derive(Debug, Clone, Serialize)]
pub struct WebhookInfo {
    pub url: String,
    pub has_custom_certificate: bool,
    pub pending_update_count: i64,
    pub last_error_date: Option<i64>,
    pub last_error_message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgWebhookInfoResponse {
    ok: bool,
    description: Option<String>,
    result: Option<TgWebhookInfoResult>,
}

#[derive(Debug, Deserialize, Default)]
struct TgWebhookInfoResult {
    #[serde(default)]
    url: String,
    has_custom_certificate: Option<bool>,
    pending_update_count: Option<i64>,
    last_error_date: Option<i64>,
    last_error_message: Option<String>,
}

/// Send a text message via the Telegram Bot API.
/// Returns the sent message_id on success.
async fn send_telegram_message(
    http: &Client,
    bot_token: &str,
    chat_id: &str,
    text: &str,
    reply_to_message_id: Option<i64>,
) -> Option<i64> {
    let url = format!(
        "https://api.telegram.org/bot{}/sendMessage",
        bot_token.trim()
    );

    let body = TgSendMessage {
        chat_id: chat_id.to_string(),
        text: text.to_string(),
        reply_to_message_id,
        parse_mode: Some("Markdown".to_string()),
    };

    let resp = http.post(&url).json(&body).send().await;

    match resp {
        Ok(r) if r.status().is_success() => {
            if let Ok(tg_resp) = r.json::<TgApiResponse>().await {
                if tg_resp.ok {
                    let msg_id = tg_resp.result.map(|r| r.message_id);
                    if let Some(id) = msg_id {
                        info!(message_id = id, "Sent via Telegram");
                    }
                    return msg_id;
                }
            }
            None
        }
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            // If Markdown parse fails, retry without parse_mode
            if body.contains("can't parse") {
                debug!("Markdown parse failed, retrying as plain text");
                return send_telegram_plain(http, bot_token, chat_id, text, reply_to_message_id)
                    .await;
            }
            error!(%status, %body, "Telegram rejected sendMessage");
            None
        }
        Err(e) => {
            error!("Failed to reach Telegram API: {e}");
            None
        }
    }
}

/// Fallback: send as plain text when Markdown parsing fails.
async fn send_telegram_plain(
    http: &Client,
    bot_token: &str,
    chat_id: &str,
    text: &str,
    reply_to_message_id: Option<i64>,
) -> Option<i64> {
    let url = format!(
        "https://api.telegram.org/bot{}/sendMessage",
        bot_token.trim()
    );

    let body = TgSendMessage {
        chat_id: chat_id.to_string(),
        text: text.to_string(),
        reply_to_message_id,
        parse_mode: None,
    };

    match http.post(&url).json(&body).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<TgApiResponse>()
            .await
            .ok()
            .and_then(|resp| resp.result.map(|r| r.message_id)),
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            error!(%status, %body, "Telegram rejected sendMessage (plain fallback)");
            None
        }
        Err(e) => {
            error!("Failed to reach Telegram API (plain fallback): {e}");
            None
        }
    }
}

/// Send a binary document via Telegram Bot API `sendDocument`.
async fn send_telegram_document(
    http: &Client,
    bot_token: &str,
    chat_id: &str,
    filename: &str,
    mime_type: &str,
    data: &[u8],
    reply_to_message_id: Option<i64>,
) -> Option<i64> {
    let url = format!(
        "https://api.telegram.org/bot{}/sendDocument",
        bot_token.trim()
    );

    let part = reqwest::multipart::Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime_type)
        .unwrap_or_else(|_| {
            reqwest::multipart::Part::bytes(data.to_vec()).file_name(filename.to_string())
        });

    let mut form = reqwest::multipart::Form::new()
        .text("chat_id", chat_id.to_string())
        .part("document", part);
    if let Some(reply_id) = reply_to_message_id {
        form = form.text("reply_to_message_id", reply_id.to_string());
    }

    match http.post(&url).multipart(form).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<TgApiResponse>()
            .await
            .ok()
            .and_then(|resp| resp.result.map(|r| r.message_id)),
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            error!(%status, %body, "Telegram rejected sendDocument");
            None
        }
        Err(e) => {
            error!("Failed to reach Telegram API (sendDocument): {e}");
            None
        }
    }
}

/// Send a binary image via Telegram Bot API `sendPhoto`.
async fn send_telegram_photo(
    http: &Client,
    bot_token: &str,
    chat_id: &str,
    filename: &str,
    mime_type: &str,
    data: &[u8],
    reply_to_message_id: Option<i64>,
) -> Option<i64> {
    let url = format!("https://api.telegram.org/bot{}/sendPhoto", bot_token.trim());

    let part = reqwest::multipart::Part::bytes(data.to_vec())
        .file_name(filename.to_string())
        .mime_str(mime_type)
        .unwrap_or_else(|_| {
            reqwest::multipart::Part::bytes(data.to_vec()).file_name(filename.to_string())
        });

    let mut form = reqwest::multipart::Form::new()
        .text("chat_id", chat_id.to_string())
        .part("photo", part);
    if let Some(reply_id) = reply_to_message_id {
        form = form.text("reply_to_message_id", reply_id.to_string());
    }

    match http.post(&url).multipart(form).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<TgApiResponse>()
            .await
            .ok()
            .and_then(|resp| resp.result.map(|r| r.message_id)),
        Ok(r) => {
            let status = r.status();
            let body = r.text().await.unwrap_or_default();
            error!(%status, %body, "Telegram rejected sendPhoto");
            None
        }
        Err(e) => {
            error!("Failed to reach Telegram API (sendPhoto): {e}");
            None
        }
    }
}

/// Send a streaming draft message via Telegram Bot API `sendMessageDraft`.
/// This shows a "typing draft" preview to the user while the agent is
/// generating its response.
///
/// - First call: `draft_message_id = None` → Telegram returns a draft ID.
/// - Subsequent calls: pass the returned draft ID to update the same draft.
///
/// Returns the draft_message_id for continuation.
#[allow(dead_code)]
async fn send_message_draft(
    http: &Client,
    bot_token: &str,
    chat_id: &str,
    text: &str,
    draft_message_id: Option<i64>,
    reply_to_message_id: Option<i64>,
) -> Option<i64> {
    let url = format!(
        "https://api.telegram.org/bot{}/sendMessageDraft",
        bot_token.trim()
    );

    let body = TgSendMessageDraft {
        business_connection_id: None,
        chat_id: chat_id.to_string(),
        text: text.to_string(),
        draft_message_id,
        reply_to_message_id,
    };

    match http.post(&url).json(&body).send().await {
        Ok(r) if r.status().is_success() => r
            .json::<TgApiResponse>()
            .await
            .ok()
            .and_then(|resp| resp.result.map(|r| r.message_id)),
        Ok(r) => {
            let status = r.status();
            let body_text = r.text().await.unwrap_or_default();
            debug!(%status, %body_text, "sendMessageDraft not available (Bot API 9.3+ required)");
            None
        }
        Err(e) => {
            debug!("sendMessageDraft request failed: {e}");
            None
        }
    }
}

/// Send the "typing" action to let the user know the bot is processing.
async fn send_typing(http: &Client, bot_token: &str, chat_id: &str) {
    let url = format!(
        "https://api.telegram.org/bot{}/sendChatAction",
        bot_token.trim()
    );

    let body = TgChatAction {
        chat_id: chat_id.to_string(),
        action: "typing".to_string(),
    };

    match http.post(&url).json(&body).send().await {
        Ok(r) if r.status().is_success() => {
            debug!("Typing indicator sent");
        }
        Ok(r) => {
            debug!(status = %r.status(), "Failed to send typing indicator");
        }
        Err(e) => {
            debug!("Typing indicator request failed: {e}");
        }
    }
}

/// Verify a bot token with Telegram by calling `getMe`.
/// Returns the bot's username on success, or an error message.
pub async fn verify_bot_token(bot_token: &str) -> Result<String> {
    let http = Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let token = bot_token.trim();
    if token.is_empty() {
        anyhow::bail!("Bot token is empty.");
    }

    let url = format!("https://api.telegram.org/bot{}/getMe", token);

    let resp = http
        .get(&url)
        .send()
        .await
        .context("Failed to reach Telegram API")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if status.as_u16() == 401 || status.as_u16() == 404 {
            anyhow::bail!(
                "Invalid bot token. Double-check the token you got from @BotFather — it should look like 123456:ABC-DEF1234ghIkl-zyx57W2v."
            );
        }
        anyhow::bail!("Telegram API error {status}: {body}");
    }

    #[derive(Deserialize)]
    struct GetMeResponse {
        ok: bool,
        result: Option<GetMeResult>,
    }
    #[derive(Deserialize)]
    struct GetMeResult {
        username: Option<String>,
        first_name: String,
    }

    let body = resp
        .json::<GetMeResponse>()
        .await
        .context("Failed to parse Telegram getMe response")?;

    if !body.ok {
        anyhow::bail!("Telegram returned an error for getMe");
    }

    let result = body.result.context("No result in getMe response")?;
    Ok(result.username.unwrap_or(result.first_name))
}

/// Fetch recent updates to discover the chat_id.
/// Called from the setup proxy to let the user pick a chat.
pub async fn get_recent_chats(bot_token: &str) -> Result<Vec<TgRecentChat>> {
    let http = Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let token = bot_token.trim();
    let url = format!("https://api.telegram.org/bot{}/getUpdates", token);

    let body = serde_json::json!({
        "limit": 100,
        "timeout": 0,
    });

    let resp = http
        .post(&url)
        .json(&body)
        .send()
        .await
        .context("Failed to reach Telegram API for getUpdates")?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        anyhow::bail!("Telegram getUpdates returned {status}: {body}");
    }

    #[derive(Deserialize)]
    struct UpdatesResponse {
        ok: bool,
        result: Option<Vec<TgUpdate>>,
    }

    let data = resp
        .json::<UpdatesResponse>()
        .await
        .context("Failed to parse Telegram getUpdates response")?;

    if !data.ok {
        anyhow::bail!("Telegram returned an error for getUpdates");
    }

    let updates = data.result.unwrap_or_default();

    // Extract unique chats from updates
    let mut seen = std::collections::HashSet::new();
    let mut chats = Vec::new();

    for update in updates {
        let msg = update.message.or(update.edited_message);
        if let Some(m) = msg {
            let chat_id = m.chat.id.to_string();
            if seen.insert(chat_id.clone()) {
                let display_name = m.chat.title.clone().unwrap_or_else(|| {
                    if let Some(ref user) = m.from {
                        let mut name = user.first_name.clone();
                        if let Some(ref last) = user.last_name {
                            name.push(' ');
                            name.push_str(last);
                        }
                        name
                    } else {
                        "Unknown".to_string()
                    }
                });

                let last_message =
                    crate::api::connectors::domain::truncate_utf8(&m.text.unwrap_or_default(), 80);

                chats.push(TgRecentChat {
                    chat_id,
                    display_name,
                    chat_type: m.chat.chat_type,
                    last_message,
                });
            }
        }
    }

    Ok(chats)
}

/// A recent chat discovered via getUpdates.
#[derive(Debug, Serialize)]
pub struct TgRecentChat {
    pub chat_id: String,
    pub display_name: String,
    pub chat_type: String,
    pub last_message: String,
}

// ---------------------------------------------------------------------------
// Sender resolution
// ---------------------------------------------------------------------------

async fn resolve_sender(state: &AppState, pipe_id: &str, sender_ref: &str) -> Option<String> {
    sqlx::query!(
        "SELECT user_id FROM user_sender_refs WHERE pipe_id = ? AND sender_ref = ?",
        pipe_id,
        sender_ref,
    )
    .fetch_optional(&state.db)
    .await
    .ok()?
    .map(|r| r.user_id)
}

// ---------------------------------------------------------------------------
// Message dispatch
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn dispatch_message(
    state: AppState,
    pipe_id: String,
    user_id: String,
    sender_ref: String,
    text: String,
    inbound_attachments: Vec<selu_core::types::InboundAttachment>,
    message_id: i64,
    reply_to_message_id: Option<i64>,
    bot_token: String,
    chat_id: String,
    http: Client,
) {
    let inbound_envelope = selu_core::types::InboundEnvelope {
        sender_ref,
        text,
        attachments: if inbound_attachments.is_empty() {
            None
        } else {
            Some(inbound_attachments)
        },
        metadata: Some(serde_json::json!({
            "message_guid": message_id.to_string(),
            "reply_to_ref": reply_to_message_id.map(|id| id.to_string()),
            "chat_ref": chat_id
        })),
    };
    let conversation_ref = crate::pipes::ingest::conversation_ref(&inbound_envelope);
    let Some(inbound_envelope) = crate::pipes::ingest::aggregate_inbound_envelope(
        &pipe_id,
        &conversation_ref,
        inbound_envelope,
    )
    .await
    else {
        return;
    };
    let inbound_attachment_inputs =
        crate::pipes::ingest::load_inbound_attachment_inputs(&inbound_envelope, &http).await;
    let message_id_ref = inbound_envelope
        .metadata
        .as_ref()
        .and_then(|m| m.get("message_guid"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(message_id);
    let reply_ref = inbound_envelope
        .metadata
        .as_ref()
        .and_then(|m| m.get("reply_to_ref"))
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<i64>().ok());

    // Route to agent
    let agents_snapshot = state.agents.load();
    let user_agents =
        crate::agents::access::visible_agents(&state.db, &user_id, &agents_snapshot).await;
    let default_agent_id = sqlx::query!("SELECT default_agent_id FROM pipes WHERE id = ?", pipe_id)
        .fetch_optional(&state.db)
        .await
        .ok()
        .flatten()
        .and_then(|r| r.default_agent_id);

    let (agent_id, effective_text) = agent_router::route(
        &inbound_envelope.text,
        default_agent_id.as_deref(),
        &user_agents,
    );
    let force_new_session = user_agents
        .get(&agent_id)
        .map(|a| a.session.requires_thread_isolation())
        .unwrap_or(false);

    // Thread resolution
    let origin_ref = Some(message_id_ref.to_string());
    let reply_ref = reply_ref.map(|id| id.to_string());

    let thread = match thread_mgr::find_or_create_thread(
        &state.db,
        &pipe_id,
        &user_id,
        &agent_id,
        force_new_session,
        origin_ref.as_deref(),
        reply_ref.as_deref(),
    )
    .await
    {
        Ok(t) => t,
        Err(e) => {
            error!("Failed to find/create thread: {e}");
            return;
        }
    };

    let thread_id = thread.id.to_string();

    // Approval interception
    if approval_queue::try_resolve_pending(&state, &thread_id).await
        || approval_queue::try_resolve_pending_for_user_pipe(&state, &user_id, &pipe_id).await
    {
        info!(thread_id = %thread_id, "Message consumed as tool approval response (Telegram)");
        let lang = crate::i18n::user_language(&state.db, &user_id).await;
        let ack_text = crate::i18n::t(&lang, "approval.approved_processing");
        let _ = send_telegram_message(&http, &bot_token, &chat_id, ack_text, Some(message_id_ref))
            .await;
        return;
    }

    // Slash commands are answered directly, without an agent turn.
    if let Some(reply) = crate::commands::try_handle_message(
        &state,
        &user_id,
        &thread_id,
        &inbound_envelope.text,
        None,
    )
    .await
    {
        if let Some(id) = send_telegram_message(
            &http,
            &bot_token,
            &chat_id,
            &reply.text,
            Some(message_id_ref),
        )
        .await
        {
            let _ = thread_mgr::update_reply_guid(&state.db, &thread_id, &pipe_id, &id.to_string())
                .await;
        }
        return;
    }

    // Show typing indicator
    send_typing(&http, &bot_token, &chat_id).await;

    let params = TurnParams {
        pipe_id: pipe_id.clone(),
        user_id: user_id.clone(),
        agent_id: Some(agent_id),
        message: effective_text,
        thread_id: Some(thread_id.clone()),
        chain_depth: 0,
        channel_kind: ChannelKind::ThreadedNonInteractive {
            pipe_id: pipe_id.clone(),
            thread_id: thread_id.clone(),
        },
        skip_user_persist: false,
        client_message_id: None,
        enable_streaming: true,
        inbound_attachments: inbound_attachment_inputs,
        delegation_trace: Vec::new(),
        location_context: None,
        proactive: None,
    };

    let reply = run_turn(&state, params, noop_sender()).await;

    let output = match reply {
        Ok(t) if !t.reply_text.is_empty() || !t.attachments.is_empty() => t,
        Ok(_) => {
            warn!("Agent turn returned empty reply");
            let lang = crate::i18n::user_language(&state.db, &user_id).await;
            let error_text = crate::i18n::t(&lang, "error.agent_turn_failed");
            let _ = send_telegram_message(
                &http,
                &bot_token,
                &chat_id,
                error_text,
                Some(message_id_ref),
            )
            .await;
            return;
        }
        Err(e) => {
            error!("Agent turn failed: {e}");
            let _ = thread_mgr::fail_thread(&state.db, &thread_id).await;
            let lang = crate::i18n::user_language(&state.db, &user_id).await;
            let error_text = crate::i18n::t(&lang, "error.agent_turn_failed");
            let _ = send_telegram_message(
                &http,
                &bot_token,
                &chat_id,
                error_text,
                Some(message_id_ref),
            )
            .await;
            return;
        }
    };

    // Send reply, replying to the original message
    let sent_id = if !output.reply_text.is_empty() {
        send_telegram_message(
            &http,
            &bot_token,
            &chat_id,
            &output.reply_text,
            Some(message_id_ref),
        )
        .await
    } else {
        None
    };

    for attachment in &output.attachments {
        if let Some(stored) = crate::agents::artifacts::get_for_user(
            &state.artifacts,
            &attachment.artifact_id,
            &user_id,
        )
        .await
        {
            if stored.mime_type.starts_with("image/") {
                let _ = send_telegram_photo(
                    &http,
                    &bot_token,
                    &chat_id,
                    &stored.filename,
                    &stored.mime_type,
                    &stored.data,
                    Some(message_id_ref),
                )
                .await;
            } else if stored.mime_type == "application/pdf" {
                let _ = send_telegram_document(
                    &http,
                    &bot_token,
                    &chat_id,
                    &stored.filename,
                    &stored.mime_type,
                    &stored.data,
                    Some(message_id_ref),
                )
                .await;
            }
        }
    }

    // Store the sent message ID for thread matching
    if let Some(id) = sent_id {
        let guid = id.to_string();
        let _ = thread_mgr::update_reply_guid(&state.db, &thread_id, &pipe_id, &guid).await;
    }
}

// ---------------------------------------------------------------------------
// ChannelSender implementation
// ---------------------------------------------------------------------------

pub struct TelegramSender {
    http: Client,
    bot_token: String,
    chat_id: String,
}

#[async_trait::async_trait]
impl crate::channels::ChannelSender for TelegramSender {
    async fn send_message(
        &self,
        _thread_id: &str,
        message: &crate::channels::ChannelMessage,
        reply_to_guid: Option<&str>,
    ) -> Result<Option<String>> {
        let reply_to_id = reply_to_guid.and_then(|s| s.parse::<i64>().ok());

        let msg_id = if !message.text.is_empty() {
            send_telegram_message(
                &self.http,
                &self.bot_token,
                &self.chat_id,
                &message.text,
                reply_to_id,
            )
            .await
        } else {
            None
        };

        for attachment in &message.attachments {
            let Some(data_base64) = attachment.data_base64.as_ref() else {
                continue;
            };
            let Ok(data) = STANDARD.decode(data_base64) else {
                continue;
            };
            if attachment.mime_type.starts_with("image/") {
                let _ = send_telegram_photo(
                    &self.http,
                    &self.bot_token,
                    &self.chat_id,
                    &attachment.filename,
                    &attachment.mime_type,
                    &data,
                    reply_to_id,
                )
                .await;
            } else if attachment.mime_type == "application/pdf" {
                let _ = send_telegram_document(
                    &self.http,
                    &self.bot_token,
                    &self.chat_id,
                    &attachment.filename,
                    &attachment.mime_type,
                    &data,
                    reply_to_id,
                )
                .await;
            }
        }

        Ok(msg_id.map(|id| id.to_string()))
    }
}

// ---------------------------------------------------------------------------
// DB helpers
// ---------------------------------------------------------------------------

async fn load_active_configs(state: &AppState) -> Result<Vec<TgConfig>> {
    use sqlx::Row as _;
    let rows = sqlx::query(
        "SELECT tc.id, tc.name, tc.bot_token_encrypted, tc.chat_id, \
                tc.pipe_id, p.inbound_token_encrypted \
         FROM telegram_configs tc \
         JOIN pipes p ON p.id = tc.pipe_id \
         WHERE tc.active = 1 AND p.active = 1",
    )
    .fetch_all(&state.db)
    .await
    .context("Failed to load telegram_configs")?;

    rows.into_iter()
        .map(|row| {
            let bot_blob: String = row.try_get("bot_token_encrypted")?;
            let inbound_blob: String = row.try_get("inbound_token_encrypted")?;
            Ok(TgConfig {
                id: row.try_get::<Option<String>, _>("id")?.unwrap_or_default(),
                name: row.try_get("name")?,
                bot_token: crate::api::connectors::domain::decrypt_required(
                    &state.credentials,
                    &bot_blob,
                )?
                .trim()
                .to_string(),
                chat_id: row.try_get::<String, _>("chat_id")?.trim().to_string(),
                pipe_id: row.try_get("pipe_id")?,
                inbound_token: crate::api::connectors::domain::decrypt_required(
                    &state.credentials,
                    &inbound_blob,
                )?,
            })
        })
        .collect()
}

async fn load_config_by_id(state: &AppState, config_id: &str) -> Result<TgConfig> {
    use sqlx::Row as _;
    let row = sqlx::query(
        "SELECT tc.id, tc.name, tc.bot_token_encrypted, tc.chat_id, \
                tc.pipe_id, p.inbound_token_encrypted \
         FROM telegram_configs tc \
         JOIN pipes p ON p.id = tc.pipe_id \
         WHERE tc.id = ? AND tc.active = 1 AND p.active = 1",
    )
    .bind(config_id)
    .fetch_optional(&state.db)
    .await
    .context("Failed to load Telegram config")?
    .ok_or_else(|| anyhow::anyhow!("Telegram config not found or inactive: {config_id}"))?;
    let bot_blob: String = row.try_get("bot_token_encrypted")?;
    let inbound_blob: String = row.try_get("inbound_token_encrypted")?;
    Ok(TgConfig {
        id: row.try_get::<Option<String>, _>("id")?.unwrap_or_default(),
        name: row.try_get("name")?,
        bot_token: crate::api::connectors::domain::decrypt_required(&state.credentials, &bot_blob)?
            .trim()
            .to_string(),
        chat_id: row.try_get::<String, _>("chat_id")?.trim().to_string(),
        pipe_id: row.try_get("pipe_id")?,
        inbound_token: crate::api::connectors::domain::decrypt_required(
            &state.credentials,
            &inbound_blob,
        )?,
    })
}

pub async fn stop_one(state: &AppState, config_id: &str, pipe_id: &str) {
    registry().write().await.remove(config_id);
    state.channel_registry.deregister(pipe_id).await;
}
