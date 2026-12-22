//! OpenAI's GPT-Live: a voice in front that listens and speaks in full
//! duplex and hands the thinking to the Selu's own turn ("client
//! delegation").
//!
//! The server holds one WebSocket to `/v1/live/sessions` with the stored
//! OpenAI key: the documented server-held transport, carrying audio and
//! events both ways. The phone and the browser never see it. Written from
//! the documentation as read on 2026-12-19 (guides `voice-websockets`,
//! `live`, `live-delegation`, `live-conversations`, `live-prompting`;
//! reference `live/primary-websocket`).
//!
//! What this transport does not have, and what follows from it:
//! - no "speech started" or "interrupted" events: the session takes the
//!   person's recognised words arriving as the sign that they are talking;
//! - no end of an utterance: transcripts come as pieces without turns;
//! - no way to make the voice say given words for certain: a question for
//!   the person is sent with the documented "read exactly" instruction,
//!   which the documentation itself calls not guaranteed.

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

use super::link::{
    Down, Endpoints, Link, NotOpened, ProviderAccess, Refusal, Setup, Up, Used, websocket_refused,
};

/// History a session may be started with: at most this many messages …
const MAX_INPUT_MESSAGES: usize = 100;
/// … and about 8,192 tokens together; kept well below.
const MAX_INPUT_CHARS: usize = 14_000;
/// One append takes at most 500 tokens.
pub const MAX_APPEND_CHARS: usize = 1_200;

fn session_start(setup: &Setup) -> Value {
    let mut input: Vec<Value> = Vec::new();
    let mut size = 0;
    for earlier in setup.history.iter().rev() {
        size += earlier.text.chars().count();
        if input.len() >= MAX_INPUT_MESSAGES || size > MAX_INPUT_CHARS {
            break;
        }
        let part = if earlier.role == "assistant" {
            "output_text"
        } else {
            "input_text"
        };
        input.push(json!({
            "type": "message", "role": earlier.role,
            "content": [{ "type": part, "text": earlier.text }]
        }));
    }
    input.reverse();
    if !input.is_empty() {
        input.push(json!({
            "type": "message", "role": "developer",
            "content": [{ "type": "input_text", "text": super::prompt::carry_on_note(&setup.language) }]
        }));
    }
    json!({
        "type": "session.start",
        "session": {
            "model": setup.model_id,
            "instructions": setup.instructions,
            "input": input,
            "audio": {
                "format": { "type": "audio/pcm", "rate": 24000 },
                "output": { "voice": setup.voice },
            },
            // The Selu's own turn does the thinking. A moment is left
            // before the voice says it is checking, so a quick answer
            // comes without it.
            "delegation": { "type": "client", "acknowledgement_delay_ms": 600 },
            // Nothing of a conversation is kept at the service.
            "store": false,
            "safety_identifier": setup.safety_identifier,
        }
    })
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_APPEND_CHARS).collect()
}

pub async fn connect(endpoints: &Endpoints, access: &ProviderAccess, setup: Setup) -> Result<Link> {
    let url = format!(
        "{}/v1/live/sessions",
        endpoints.openai_ws.trim_end_matches('/')
    );
    let mut request = url
        .into_client_request()
        .context("the voice service's address is not valid")?;
    request.headers_mut().insert(
        "Authorization",
        format!("Bearer {}", access.api_key)
            .parse()
            .map_err(|_| anyhow!("the stored key cannot be sent"))?,
    );
    let (socket, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| anyhow::Error::new(NotOpened(Refusal::Unreachable)))?
    .map_err(|error| websocket_refused("OpenAI Live", error))?;
    let (mut sink, mut stream) = socket.split();
    sink.send(Message::text(session_start(&setup).to_string()))
        .await?;

    let (link, mut up, down) = Link::pair();
    tokio::spawn(async move {
        // Nothing but `session.start` may be sent before the service says
        // the session has started.
        let mut started = false;
        let mut early: Vec<Value> = Vec::new();
        loop {
            tokio::select! {
                sent = up.recv() => {
                    let Some(sent) = sent else { break };
                    let event = match sent {
                        Up::Audio(pcm) => {
                            // Audio from before the start is of no use later.
                            if !started {
                                continue;
                            }
                            json!({ "type": "session.input_audio.append", "audio": STANDARD.encode(&pcm) })
                        }
                        Up::Commentary { delegation_id, text } => json!({
                            "type": "session.commentary.append",
                            "delegation_id": delegation_id,
                            "content": clip(&text),
                        }),
                        Up::Speak { text } => json!({
                            "type": "session.instructions.append",
                            "delegation_id": null,
                            "content": clip(&format!(
                                "Read the following exactly, without an introduction or explanation: <say>{text}</say>"
                            )),
                        }),
                        Up::Context { text, respond } => json!({
                            "type": "session.thinking.append",
                            "delegation_id": null,
                            "content": clip(&if respond { format!("{text} Reply aloud now.") } else { text }),
                        }),
                        Up::Close => {
                            let _ = sink.send(Message::text(json!({ "type": "session.close" }).to_string())).await;
                            // The service says how long the session was.
                            let closing = tokio::time::timeout(Duration::from_secs(5), async {
                                while let Some(Ok(message)) = stream.next().await {
                                    if let Message::Text(text) = message {
                                        if let Ok(event) = serde_json::from_str::<Value>(text.as_str()) {
                                            if event["type"] == "session.closed" {
                                                return;
                                            }
                                        }
                                    }
                                }
                            });
                            let _ = closing.await;
                            break;
                        }
                        // This voice has no tools and takes no orders about
                        // turns: it hands over and speaks.
                        Up::ToolResult { .. } | Up::ToolOutcome { .. } | Up::Heard { .. }
                        | Up::Hold(_) | Up::Cancel | Up::Respond | Up::NoAnswer { .. }
                        // It says by itself that it is checking.
                        | Up::Bridge { .. } => continue,
                    };
                    if !started {
                        early.push(event);
                        continue;
                    }
                    if sink.send(Message::text(event.to_string())).await.is_err() {
                        let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                        return;
                    }
                }
                received = stream.next() => {
                    let text = match received {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Close(_))) | None => {
                            let _ = down.send(Down::Closed { reason: "closed".into() }).await;
                            return;
                        }
                        Some(Ok(_)) => continue,
                        Some(Err(_)) => {
                            let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                            return;
                        }
                    };
                    let Ok(event) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                    let text_of = |key: &str| event[key].as_str().unwrap_or_default().to_string();
                    let told = match event["type"].as_str().unwrap_or_default() {
                        "session.started" => {
                            started = true;
                            for event in early.drain(..) {
                                if sink.send(Message::text(event.to_string())).await.is_err() {
                                    let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                                    return;
                                }
                            }
                            let lifetime = event["session"]["expires_at"].as_i64().map(|at| {
                                Duration::from_secs((at - chrono::Utc::now().timestamp()).max(0) as u64)
                            });
                            Some(Down::Ready { lifetime })
                        }
                        "session.input_transcript.delta" => Some(Down::UserSaid {
                            item_id: String::new(), text: text_of("delta"), done: false,
                        }),
                        "session.output_transcript.delta" => Some(Down::SeluSaid {
                            item_id: String::new(), text: text_of("delta"), done: false,
                        }),
                        "session.output_audio.delta" => STANDARD
                            .decode(event["delta"].as_str().unwrap_or_default())
                            .ok()
                            .map(|pcm| Down::Audio { item_id: "live".into(), pcm: Bytes::from(pcm) }),
                        "session.delegation.created" => Some(Down::Delegation {
                            id: event["delegation"]["id"].as_str().unwrap_or_default().to_string(),
                        }),
                        // Billed by the second; there are no tokens.
                        "session.usage.updated" => Some(Down::UsedSoFar(Used::default())),
                        "session.closed" => {
                            let _ = down.send(Down::Closed { reason: text_of("reason") }).await;
                            return;
                        }
                        "error" => {
                            let code = event["error"]["code"]
                                .as_str()
                                .or_else(|| event["error"]["type"].as_str())
                                .unwrap_or("error")
                                .to_string();
                            tracing::warn!(
                                code,
                                message = event["error"]["message"].as_str().unwrap_or_default(),
                                "OpenAI Live reported an error"
                            );
                            Some(Down::Trouble { code })
                        }
                        _ => None,
                    };
                    if let Some(told) = told {
                        if down.send(told).await.is_err() {
                            return;
                        }
                    }
                }
            }
        }
        let _ = sink.send(Message::Close(None)).await;
        let _ = down
            .send(Down::Closed {
                reason: "closed".into(),
            })
            .await;
    });
    Ok(link)
}
