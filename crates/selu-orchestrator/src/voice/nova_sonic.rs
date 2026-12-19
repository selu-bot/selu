//! Amazon Nova Sonic on Bedrock: a speech model that listens, speaks and
//! thinks.
//!
//! The server holds one HTTP/2 request to
//! `/model/{id}/invoke-with-bidirectional-stream`, authorised with the
//! stored Bedrock key like the written Bedrock calls. Both directions are
//! AWS event-stream frames whose payload is `{"bytes": "<base64>"}` around
//! one JSON event. Written from the documentation as read on 2026-12-19
//! (Nova 2 user guide: `sonic-input-events`, `sonic-output-events`,
//! `sonic-event-flow`, `sonic-barge-in`, `sonic-chat-history`,
//! `sonic-cross-modal`, `sonic-tool-configuration`, `sonic-async-tools`;
//! Bedrock API reference `InvokeModelWithBidirectionalStream`).
//!
//! The documentation shows this operation through AWS's SDKs with signed
//! requests. Whether it takes a Bedrock key as bearer token over a plain
//! HTTP/2 request, as the written Bedrock calls here do, is not written
//! down anywhere that was read: the first real conversation will tell.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Result, anyhow};
use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder, write_message_to};
use aws_smithy_types::event_stream::{Header, HeaderValue, Message};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use super::link::{Down, Endpoints, Link, ProviderAccess, Setup, Up, Used};

/// A connection is kept for eight minutes by the service.
const LIFETIME: Duration = Duration::from_secs(8 * 60);
/// One text input may hold 50 KB; kept well below.
const MAX_TEXT_BYTES: usize = 40_000;

/// One event, framed as the service wants it.
fn frame(event: &Value) -> Result<Bytes> {
    let payload = json!({ "bytes": STANDARD.encode(event.to_string()) }).to_string();
    let message = Message::new(Bytes::from(payload))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String("chunk".into()),
        ))
        .add_header(Header::new(
            ":content-type",
            HeaderValue::String("application/json".into()),
        ));
    let mut buffer = BytesMut::new();
    write_message_to(&message, &mut buffer).map_err(|error| anyhow!("could not frame: {error}"))?;
    Ok(buffer.freeze())
}

fn cut(text: &str) -> &str {
    if text.len() <= MAX_TEXT_BYTES {
        return text;
    }
    let mut end = MAX_TEXT_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The three events that carry one text into the conversation.
fn text_block(prompt: &str, role: &str, interactive: bool, text: &str) -> Vec<Value> {
    let content = uuid::Uuid::new_v4().to_string();
    vec![
        json!({ "event": { "contentStart": {
            "promptName": prompt, "contentName": content, "type": "TEXT",
            "interactive": interactive, "role": role,
            "textInputConfiguration": { "mediaType": "text/plain" }
        }}}),
        json!({ "event": { "textInput": {
            "promptName": prompt, "contentName": content, "content": cut(text)
        }}}),
        json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": content }}}),
    ]
}

fn opening(setup: &Setup, prompt: &str, audio: &str) -> Vec<Value> {
    let tools: Vec<Value> = setup
        .tools
        .iter()
        .map(|tool| {
            json!({ "toolSpec": {
                "name": tool.name,
                "description": tool.description,
                // The schema travels as a string.
                "inputSchema": { "json": tool.parameters.to_string() }
            }})
        })
        .collect();
    let mut prompt_start = json!({
        "promptName": prompt,
        "textOutputConfiguration": { "mediaType": "text/plain" },
        "audioOutputConfiguration": {
            "mediaType": "audio/lpcm", "sampleRateHertz": 24000, "sampleSizeBits": 16,
            "channelCount": 1, "voiceId": setup.voice, "encoding": "base64", "audioType": "SPEECH"
        },
    });
    if !tools.is_empty() {
        prompt_start["toolUseOutputConfiguration"] = json!({ "mediaType": "application/json" });
        prompt_start["toolConfiguration"] = json!({ "tools": tools, "toolChoice": { "auto": {} } });
    }
    let mut events = vec![
        json!({ "event": { "sessionStart": {
            "inferenceConfiguration": { "maxTokens": 2048, "topP": 0.9, "temperature": 0.7 },
            // The shortest pause the service offers before it takes the
            // person's turn as finished.
            "turnDetectionConfiguration": { "endpointingSensitivity": "HIGH" }
        }}}),
        json!({ "event": { "promptStart": prompt_start }}),
    ];
    events.extend(text_block(prompt, "SYSTEM", false, &setup.instructions));
    for earlier in &setup.history {
        let role = if earlier.role == "assistant" {
            "ASSISTANT"
        } else {
            "USER"
        };
        events.extend(text_block(prompt, role, false, &earlier.text));
    }
    events.push(json!({ "event": { "contentStart": {
        "promptName": prompt, "contentName": audio, "type": "AUDIO", "interactive": true,
        "role": "USER",
        "audioInputConfiguration": {
            "mediaType": "audio/lpcm", "sampleRateHertz": 24000, "sampleSizeBits": 16,
            "channelCount": 1, "audioType": "SPEECH", "encoding": "base64"
        }
    }}}));
    events
}

/// A note from the system to the model, sent as text beside the audio.
/// The service has no other way to tell the model something mid-way.
fn note(text: &str) -> String {
    format!("[Note from the system, not said by the user] {text}")
}

/// What is known about a block of output the service has opened.
struct Block {
    kind: String,
    role: String,
    speculative: bool,
    tool: Option<(String, String, String)>,
}

pub async fn connect(endpoints: &Endpoints, access: &ProviderAccess, setup: Setup) -> Result<Link> {
    let region = access
        .base_url
        .clone()
        .filter(|region| !region.trim().is_empty())
        .unwrap_or_else(|| "us-east-1".to_string());
    let url = format!(
        "{}/model/{}/invoke-with-bidirectional-stream",
        endpoints
            .bedrock
            .replace("{region}", region.trim())
            .trim_end_matches('/'),
        setup.model_id
    );
    let mut builder = reqwest::Client::builder().connect_timeout(Duration::from_secs(10));
    if endpoints.bedrock_h2_prior_knowledge {
        builder = builder.http2_prior_knowledge();
    }
    let client = builder.build()?;

    let prompt = uuid::Uuid::new_v4().to_string();
    let audio = uuid::Uuid::new_v4().to_string();
    let (frames, body) = mpsc::channel::<Result<Bytes, std::io::Error>>(256);
    for event in opening(&setup, &prompt, &audio) {
        frames
            .send(Ok(frame(&event)?))
            .await
            .map_err(|_| anyhow!("the voice connection closed while opening"))?;
    }
    let response = tokio::time::timeout(
        Duration::from_secs(15),
        client
            .post(url)
            .bearer_auth(&access.api_key)
            .header("content-type", "application/vnd.amazon.eventstream")
            .header("accept", "application/vnd.amazon.eventstream")
            .body(reqwest::Body::wrap_stream(ReceiverStream::new(body)))
            .send(),
    )
    .await
    .map_err(|_| anyhow!("the voice service did not answer in time"))?
    .map_err(|error| anyhow!("could not reach the voice service: {}", error.without_url()))?;
    if !response.status().is_success() {
        return Err(anyhow!(
            "the voice service refused the connection ({})",
            response.status()
        ));
    }

    let (link, mut up, down) = Link::pair();
    let _ = down
        .send(Down::Ready {
            lifetime: Some(LIFETIME),
        })
        .await;

    // What the session sends.
    let sender = {
        let (prompt, audio) = (prompt.clone(), audio.clone());
        async move {
            while let Some(sent) = up.recv().await {
                let events: Vec<Value> = match sent {
                    Up::Audio(pcm) => vec![json!({ "event": { "audioInput": {
                        "promptName": prompt, "contentName": audio, "content": STANDARD.encode(&pcm)
                    }}})],
                    Up::ToolResult {
                        call_id, output, ..
                    } => {
                        let content = uuid::Uuid::new_v4().to_string();
                        // The result has to be a JSON object as text.
                        let result = match serde_json::from_str::<Value>(&output) {
                            Ok(value) if value.is_object() => value.to_string(),
                            _ => json!({ "result": output }).to_string(),
                        };
                        vec![
                            json!({ "event": { "contentStart": {
                                "promptName": prompt, "contentName": content, "interactive": false,
                                "type": "TOOL", "role": "TOOL",
                                "toolResultInputConfiguration": {
                                    "toolUseId": call_id, "type": "TEXT",
                                    "textInputConfiguration": { "mediaType": "text/plain" }
                                }
                            }}}),
                            json!({ "event": { "toolResult": {
                                "promptName": prompt, "contentName": content, "content": cut(&result)
                            }}}),
                            json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": content }}}),
                        ]
                    }
                    Up::ToolOutcome { name, output, .. } => text_block(
                        &prompt,
                        "USER",
                        true,
                        &note(&format!(
                            "The tool `{name}` has now been carried out. Its result: {output} Tell the user what happened."
                        )),
                    ),
                    Up::Speak { text } => text_block(
                        &prompt,
                        "USER",
                        true,
                        &note(&format!(
                            "Say exactly the following to the user, word for word, and nothing else. Then wait for their answer: {text}"
                        )),
                    ),
                    Up::Context { text, respond } => text_block(
                        &prompt,
                        "USER",
                        true,
                        &note(&if respond {
                            format!("{text} Tell the user now.")
                        } else {
                            text
                        }),
                    ),
                    // The service stops by itself when the person talks
                    // over it, and has nothing to hold or to be told about
                    // what was heard.
                    Up::Heard { .. } | Up::Hold(_) | Up::Cancel | Up::Commentary { .. } => continue,
                    Up::Close => break,
                };
                for event in events {
                    let Ok(bytes) = frame(&event) else { continue };
                    if frames.send(Ok(bytes)).await.is_err() {
                        return;
                    }
                }
            }
            // Close what was opened, in order.
            for event in [
                json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": audio }}}),
                json!({ "event": { "promptEnd": { "promptName": prompt }}}),
                json!({ "event": { "sessionEnd": {} }}),
            ] {
                if let Ok(bytes) = frame(&event) {
                    let _ = frames.send(Ok(bytes)).await;
                }
            }
        }
    };
    tokio::spawn(sender);

    // What the service sends.
    tokio::spawn(async move {
        let mut decoder = MessageFrameDecoder::new();
        let mut buffer = BytesMut::new();
        let mut blocks: HashMap<String, Block> = HashMap::new();
        let mut body = response.bytes_stream();
        let reason = 'stream: loop {
            let chunk = match body.next().await {
                Some(Ok(chunk)) => chunk,
                Some(Err(_)) => break "connection_lost",
                None => break "closed",
            };
            buffer.extend_from_slice(&chunk);
            loop {
                let message = match decoder.decode_frame(&mut buffer) {
                    Ok(DecodedFrame::Complete(message)) => message,
                    Ok(DecodedFrame::Incomplete) => break,
                    Err(_) => break 'stream "connection_lost",
                };
                let header = |name: &str| {
                    message
                        .headers()
                        .iter()
                        .find(|header| header.name().as_str() == name)
                        .and_then(|header| match header.value() {
                            HeaderValue::String(value) => Some(value.as_str().to_string()),
                            _ => None,
                        })
                };
                if header(":message-type").as_deref() == Some("exception") {
                    let kind = header(":exception-type").unwrap_or_else(|| "exception".into());
                    tracing::warn!(kind, "The voice service ended the connection with an error");
                    break 'stream "provider_error";
                }
                let Some(event) = serde_json::from_slice::<Value>(message.payload().as_ref())
                    .ok()
                    .and_then(|payload| STANDARD.decode(payload["bytes"].as_str()?).ok())
                    .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                else {
                    continue;
                };
                let event = &event["event"];
                let mut told: Vec<Down> = Vec::new();
                if event.get("completionStart").is_some() {
                    told.push(Down::ResponseStarted);
                } else if let Some(start) = event.get("contentStart") {
                    let stage = start["additionalModelFields"]
                        .as_str()
                        .and_then(|fields| serde_json::from_str::<Value>(fields).ok())
                        .and_then(|fields| fields["generationStage"].as_str().map(str::to_string));
                    blocks.insert(
                        start["contentId"].as_str().unwrap_or_default().to_string(),
                        Block {
                            kind: start["type"].as_str().unwrap_or_default().to_string(),
                            role: start["role"].as_str().unwrap_or_default().to_string(),
                            speculative: stage.as_deref() == Some("SPECULATIVE"),
                            tool: None,
                        },
                    );
                } else if let Some(text) = event.get("textOutput") {
                    let id = text["contentId"].as_str().unwrap_or_default().to_string();
                    let content = text["content"].as_str().unwrap_or_default();
                    // The mark that the person talked over the Selu.
                    if content.contains("{ \"interrupted\" : true }") {
                        told.push(Down::Interrupted);
                    } else if let Some(block) = blocks.get(&id) {
                        if block.role == "USER" {
                            told.push(Down::UserSaid {
                                item_id: id,
                                text: content.to_string(),
                                done: true,
                            });
                        } else {
                            // What it plans to say is shown as it comes;
                            // what it did say is what is kept.
                            told.push(Down::SeluSaid {
                                item_id: id,
                                text: content.to_string(),
                                done: !block.speculative,
                            });
                        }
                    }
                } else if let Some(audio) = event.get("audioOutput") {
                    if let Ok(pcm) = STANDARD.decode(audio["content"].as_str().unwrap_or_default())
                    {
                        told.push(Down::Audio {
                            item_id: audio["contentId"].as_str().unwrap_or_default().to_string(),
                            pcm: Bytes::from(pcm),
                        });
                    }
                } else if let Some(tool) = event.get("toolUse") {
                    let id = tool["contentId"].as_str().unwrap_or_default();
                    if let Some(block) = blocks.get_mut(id) {
                        block.tool = Some((
                            tool["toolUseId"].as_str().unwrap_or_default().to_string(),
                            tool["toolName"].as_str().unwrap_or_default().to_string(),
                            tool["content"].as_str().unwrap_or("{}").to_string(),
                        ));
                    }
                } else if let Some(end) = event.get("contentEnd") {
                    let block = blocks.remove(end["contentId"].as_str().unwrap_or_default());
                    if end["stopReason"] == "INTERRUPTED" {
                        told.push(Down::Interrupted);
                    }
                    if let Some(Block {
                        kind,
                        tool: Some((call_id, name, arguments)),
                        ..
                    }) = block
                    {
                        if kind == "TOOL" {
                            told.push(Down::ToolCall {
                                call_id,
                                name,
                                arguments,
                            });
                        }
                    }
                } else if event.get("completionEnd").is_some() {
                    told.push(Down::ResponseDone {
                        used: Used::default(),
                    });
                } else if let Some(usage) = event.get("usageEvent") {
                    let n = |value: &Value| value.as_i64().unwrap_or(0);
                    let total = &usage["details"]["total"];
                    told.push(Down::UsedSoFar(Used {
                        input_audio_tokens: n(&total["input"]["speechTokens"]),
                        input_text_tokens: n(&total["input"]["textTokens"]),
                        output_audio_tokens: n(&total["output"]["speechTokens"]),
                        output_text_tokens: n(&total["output"]["textTokens"]),
                        cached_input_tokens: 0,
                    }));
                }
                for told in told {
                    if down.send(told).await.is_err() {
                        return;
                    }
                }
            }
        };
        let _ = down
            .send(Down::Closed {
                reason: reason.to_string(),
            })
            .await;
    });
    Ok(link)
}
