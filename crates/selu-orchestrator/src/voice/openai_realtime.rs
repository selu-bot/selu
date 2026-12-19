//! OpenAI's Realtime API: a speech model that listens, speaks and thinks.
//!
//! The server holds one WebSocket to `/v1/realtime?model=…` with the stored
//! OpenAI key. Events are JSON text frames; audio travels inside them as
//! base64 PCM, 24 kHz. Written from the documentation as read on
//! 2026-12-19 (guides `realtime-conversations`, `voice-websockets`,
//! `realtime-vad`; reference `realtime/client-events`, `server-events`).

use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};

use super::link::{Down, Endpoints, Link, ProviderAccess, Setup, Up, Used};

/// The model that writes down what the person said. It runs beside the
/// speech model and is what approvals and the transcript rest on.
const TRANSCRIBER: &str = "gpt-transcribe";

fn session_update(setup: &Setup, create_response: bool) -> Value {
    let tools: Vec<Value> = setup
        .tools
        .iter()
        .map(|tool| {
            json!({
                "type": "function",
                "name": tool.name,
                "description": tool.description,
                "parameters": tool.parameters,
            })
        })
        .collect();
    json!({
        "type": "session.update",
        "session": {
            "type": "realtime",
            "instructions": setup.instructions,
            "output_modalities": ["audio"],
            "audio": {
                "input": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "transcription": {
                        "model": TRANSCRIBER,
                        // German and English are both expected, whichever
                        // the person is addressed in.
                        "languages": if setup.language.starts_with("de") { ["de", "en"] } else { ["en", "de"] },
                    },
                    "turn_detection": turn_detection(create_response),
                },
                "output": {
                    "format": { "type": "audio/pcm", "rate": 24000 },
                    "voice": setup.voice,
                },
            },
            "tools": tools,
            "tool_choice": "auto",
            // Nothing of a conversation is kept for tracing.
            "tracing": null,
        }
    })
}

/// The model decides when the person has finished, by what they said and
/// not by a timer; talking over it stops it.
fn turn_detection(create_response: bool) -> Value {
    json!({
        "type": "semantic_vad",
        "eagerness": "auto",
        "create_response": create_response,
        "interrupt_response": true,
    })
}

fn item(role: &str, text: &str) -> Value {
    let part = if role == "assistant" {
        "output_text"
    } else {
        "input_text"
    };
    json!({
        "type": "conversation.item.create",
        "item": { "type": "message", "role": role, "content": [{ "type": part, "text": text }] }
    })
}

fn used(usage: &Value) -> Used {
    let n = |value: &Value| value.as_i64().unwrap_or(0);
    let input = &usage["input_token_details"];
    let output = &usage["output_token_details"];
    Used {
        input_audio_tokens: n(&input["audio_tokens"]),
        input_text_tokens: n(&input["text_tokens"]),
        cached_input_tokens: n(&input["cached_tokens"]),
        output_audio_tokens: n(&output["audio_tokens"]),
        output_text_tokens: n(&output["text_tokens"]),
    }
}

pub async fn connect(endpoints: &Endpoints, access: &ProviderAccess, setup: Setup) -> Result<Link> {
    let url = format!(
        "{}/v1/realtime?model={}",
        endpoints.openai_ws.trim_end_matches('/'),
        setup.model_id
    );
    let mut request = url
        .into_client_request()
        .context("the voice service's address is not valid")?;
    let headers = request.headers_mut();
    headers.insert(
        "Authorization",
        format!("Bearer {}", access.api_key)
            .parse()
            .map_err(|_| anyhow!("the stored key cannot be sent"))?,
    );
    if let Ok(value) = setup.safety_identifier.parse() {
        headers.insert("OpenAI-Safety-Identifier", value);
    }
    let (socket, _) = tokio::time::timeout(
        Duration::from_secs(10),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| anyhow!("the voice service did not answer in time"))?
    // The error can name the address; never the key.
    .map_err(|error| anyhow!("could not reach the voice service: {error}"))?;
    let (mut sink, mut stream) = socket.split();

    sink.send(Message::text(session_update(&setup, true).to_string()))
        .await?;
    for earlier in &setup.history {
        sink.send(Message::text(item(earlier.role, &earlier.text).to_string()))
            .await?;
    }

    let (link, mut up, down) = Link::pair();
    tokio::spawn(async move {
        // What must wait until the model has finished its current answer.
        let mut waiting: Vec<Value> = Vec::new();
        let mut answering = false;
        let mut ready = false;
        loop {
            tokio::select! {
                sent = up.recv() => {
                    let Some(sent) = sent else { break };
                    let mut out: Vec<Value> = Vec::new();
                    match sent {
                        Up::Audio(pcm) => out.push(json!({
                            "type": "input_audio_buffer.append",
                            "audio": STANDARD.encode(&pcm),
                        })),
                        Up::ToolResult { call_id, output, respond } => {
                            out.push(json!({
                                "type": "conversation.item.create",
                                "item": { "type": "function_call_output", "call_id": call_id, "output": output }
                            }));
                            if respond {
                                waiting.push(json!({ "type": "response.create" }));
                            }
                        }
                        Up::ToolOutcome { name, arguments, output } => {
                            let call_id = format!("call_{}", uuid::Uuid::new_v4().simple());
                            out.push(json!({
                                "type": "conversation.item.create",
                                "item": { "type": "function_call", "call_id": call_id, "name": name, "arguments": arguments }
                            }));
                            out.push(json!({
                                "type": "conversation.item.create",
                                "item": { "type": "function_call_output", "call_id": call_id, "output": output }
                            }));
                            waiting.push(json!({ "type": "response.create" }));
                        }
                        Up::Speak { text } => waiting.push(json!({
                            "type": "response.create",
                            "response": {
                                "instructions": format!(
                                    "Say exactly the following to the user, word for word, in the \
                                     language it is written in, and nothing before or after it. Then \
                                     stop and wait.\n\n{text}"
                                ),
                                "tool_choice": "none",
                            }
                        })),
                        Up::Context { text, respond } => {
                            out.push(item("system", &text));
                            if respond {
                                waiting.push(json!({ "type": "response.create" }));
                            }
                        }
                        Up::Heard { item_id, played_ms } => out.push(json!({
                            "type": "conversation.item.truncate",
                            "item_id": item_id, "content_index": 0, "audio_end_ms": played_ms,
                        })),
                        Up::Hold(hold) => out.push(json!({
                            "type": "session.update",
                            "session": {
                                "type": "realtime",
                                "audio": { "input": { "turn_detection": turn_detection(!hold) } }
                            }
                        })),
                        Up::Cancel => {
                            if answering {
                                out.push(json!({ "type": "response.cancel" }));
                            }
                        }
                        // The answer of a turn of the Selu's own: this
                        // model is the Selu and has none.
                        Up::Commentary { .. } => {}
                        Up::Close => break,
                    }
                    // One answer at a time writes to the conversation.
                    if !answering && !waiting.is_empty() {
                        out.push(waiting.remove(0));
                        answering = true;
                    }
                    let mut failed = false;
                    for event in out {
                        if sink.send(Message::text(event.to_string())).await.is_err() {
                            failed = true;
                            break;
                        }
                    }
                    if failed {
                        let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                        return;
                    }
                }
                received = stream.next() => {
                    let text = match received {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Binary(_) | Message::Frame(_))) => continue,
                        Some(Ok(Message::Close(_))) | None => {
                            let _ = down.send(Down::Closed { reason: "closed".into() }).await;
                            return;
                        }
                        Some(Err(_)) => {
                            let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                            return;
                        }
                    };
                    let Ok(event) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                    let kind = event["type"].as_str().unwrap_or_default();
                    let text_of = |key: &str| event[key].as_str().unwrap_or_default().to_string();
                    let told = match kind {
                        "session.created" | "session.updated" if !ready => {
                            ready = true;
                            let lifetime = event["session"]["expires_at"].as_i64().map(|at| {
                                Duration::from_secs((at - chrono::Utc::now().timestamp()).max(0) as u64)
                            });
                            Some(Down::Ready { lifetime })
                        }
                        "input_audio_buffer.speech_started" => Some(Down::SpeechStarted),
                        "input_audio_buffer.speech_stopped" => Some(Down::SpeechStopped),
                        "conversation.item.input_audio_transcription.delta" => Some(Down::UserSaid {
                            item_id: text_of("item_id"), text: text_of("delta"), done: false,
                        }),
                        "conversation.item.input_audio_transcription.completed" => Some(Down::UserSaid {
                            item_id: text_of("item_id"), text: text_of("transcript"), done: true,
                        }),
                        // What could not be understood is an empty
                        // utterance: never an answer to anything.
                        "conversation.item.input_audio_transcription.failed" => Some(Down::UserSaid {
                            item_id: text_of("item_id"), text: String::new(), done: true,
                        }),
                        "response.created" => {
                            answering = true;
                            Some(Down::ResponseStarted)
                        }
                        "response.output_audio.delta" => STANDARD
                            .decode(event["delta"].as_str().unwrap_or_default())
                            .ok()
                            .map(|pcm| Down::Audio { item_id: text_of("item_id"), pcm: Bytes::from(pcm) }),
                        "response.output_audio_transcript.delta" => Some(Down::SeluSaid {
                            item_id: text_of("item_id"), text: text_of("delta"), done: false,
                        }),
                        "response.output_audio_transcript.done" => Some(Down::SeluSaid {
                            item_id: text_of("item_id"), text: text_of("transcript"), done: true,
                        }),
                        "response.function_call_arguments.done" => Some(Down::ToolCall {
                            call_id: text_of("call_id"), name: text_of("name"), arguments: text_of("arguments"),
                        }),
                        "response.done" => {
                            answering = false;
                            let response = &event["response"];
                            let done = Down::ResponseDone { used: used(&response["usage"]) };
                            if down.send(done).await.is_err() {
                                return;
                            }
                            // The next answer that was waiting can start.
                            if !waiting.is_empty() {
                                let next = waiting.remove(0);
                                answering = true;
                                if sink.send(Message::text(next.to_string())).await.is_err() {
                                    let _ = down.send(Down::Closed { reason: "connection_lost".into() }).await;
                                    return;
                                }
                            }
                            None
                        }
                        "error" => {
                            let code = event["error"]["code"].as_str().unwrap_or("error").to_string();
                            // Cancelling when nothing is being said is not trouble.
                            (code != "response_cancel_not_active").then_some(Down::Trouble { code })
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
