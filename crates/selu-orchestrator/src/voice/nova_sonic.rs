//! Amazon Nova Sonic on Bedrock: a speech model that listens, speaks and
//! thinks.
//!
//! The server holds one HTTP/2 request to
//! `/model/{id}/invoke-with-bidirectional-stream`. Both directions are AWS
//! event-stream frames whose payload is `{"bytes": "<base64>"}` around one
//! JSON event. Written from the documentation as read on 2026-12-19 (Nova 2
//! user guide: `sonic-input-events`, `sonic-output-events`,
//! `sonic-event-flow`, `sonic-barge-in`, `sonic-chat-history`,
//! `sonic-cross-modal`, `sonic-tool-configuration`, `sonic-async-tools`;
//! Bedrock API reference `InvokeModelWithBidirectionalStream`).
//!
//! # How it is authorised
//!
//! Not with the Bedrock key the written Bedrock calls use. AWS says so in
//! as many words ("Amazon Bedrock API keys … You can't use them with the
//! following API operations: InvokeModelWithBidirectionalStream", Bedrock
//! user guide, `api-keys-supported`, read 2026-12-19), and the first real
//! try was answered with 403. It takes an AWS access key and Signature
//! Version 4, the way AWS's own SDK does it for this operation (read in
//! `aws-sdk-bedrockruntime` and `aws-sigv4`, 2026-12-19):
//!
//! - the request is signed for the service name `bedrock`, with the hash
//!   of an empty body and the path's model id percent-encoded;
//! - every frame is wrapped in a second frame that carries `:date` and
//!   `:chunk-signature`. Each signature is made over the one before it,
//!   beginning with the request's;
//! - the stream ends with a signed frame around nothing.
//!
//! The signing itself is AWS's own code (`aws-sigv4`). What has not been
//! tried is the whole of it against AWS: nobody here holds a key.
//! `tools/voice-check` runs this very file against AWS with an access key
//! (its attempt `selu`) and says what AWS answers.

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

use super::link::{
    AwsAccess, Down, Endpoints, Link, NotOpened, ProviderAccess, Refusal, Setup, Up, Used, refused,
};

/// A connection is kept for eight minutes by the service.
const LIFETIME: Duration = Duration::from_secs(8 * 60);
/// One text input may hold 50 KB; kept well below.
const MAX_TEXT_BYTES: usize = 40_000;

/// The name AWS signs Bedrock's requests under.
const SIGNING_NAME: &str = "bedrock";

/// One event, framed as the service wants it, before it is signed.
fn frame(event: &Value) -> Message {
    let payload = json!({ "bytes": STANDARD.encode(event.to_string()) }).to_string();
    Message::new(Bytes::from(payload))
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
        ))
}

/// Signs what is sent, each piece over the one before it.
struct Signer {
    identity: aws_smithy_runtime_api::client::identity::Identity,
    region: String,
    /// The signature of the piece before: the request's at first.
    last: String,
}

impl Signer {
    fn new(access: &AwsAccess) -> Self {
        Self {
            identity: aws_credential_types::Credentials::new(
                access.access_key_id.trim(),
                access.secret_access_key.trim(),
                None,
                None,
                "selu-voice",
            )
            .into(),
            region: access.region.clone(),
            last: String::new(),
        }
    }

    /// Sign the request that opens the stream. Returns the headers to send
    /// with it; its signature is what the first frame is signed over.
    fn request(&mut self, url: &str, headers: &[(&str, &str)]) -> Result<Vec<(String, String)>> {
        use aws_sigv4::http_request::{SignableBody, SignableRequest, SigningSettings, sign};
        // As AWS's SDK signs this operation: the path encoded twice in what
        // is signed, the path normalised, the hash of an empty body, and
        // no header carrying that hash.
        let params = aws_sigv4::sign::v4::SigningParams::builder()
            .identity(&self.identity)
            .region(&self.region)
            .name(SIGNING_NAME)
            .time(std::time::SystemTime::now())
            .settings(SigningSettings::default())
            .build()
            .map_err(|error| anyhow!("could not prepare the signature: {error}"))?
            .into();
        let request = SignableRequest::new(
            "POST",
            url,
            headers.iter().copied(),
            SignableBody::Bytes(&[]),
        )
        .map_err(|error| anyhow!("could not sign the request: {error}"))?;
        let (instructions, signature) = sign(request, &params)
            .map_err(|error| anyhow!("could not sign the request: {error}"))?
            .into_parts();
        self.last = signature;
        let (signed, _) = instructions.into_parts();
        Ok(signed
            .into_iter()
            .map(|header| (header.name().to_string(), header.value().to_string()))
            .collect())
    }

    fn params(&self) -> Result<aws_sigv4::event_stream::SigningParams<'_>> {
        aws_sigv4::sign::v4::SigningParams::builder()
            .identity(&self.identity)
            .region(&self.region)
            .name(SIGNING_NAME)
            .time(std::time::SystemTime::now())
            .settings(())
            .build()
            .map_err(|error| anyhow!("could not prepare the signature: {error}"))
    }

    fn written(&mut self, signed: Message, signature: String) -> Result<Bytes> {
        self.last = signature;
        let mut buffer = BytesMut::new();
        write_message_to(&signed, &mut buffer)
            .map_err(|error| anyhow!("could not frame: {error}"))?;
        Ok(buffer.freeze())
    }

    /// One event, signed and ready to send.
    fn event(&mut self, event: &Value) -> Result<Bytes> {
        let (signed, signature) =
            aws_sigv4::event_stream::sign_message(&frame(event), &self.last, &self.params()?)
                .map_err(|error| anyhow!("could not sign: {error}"))?
                .into_parts();
        self.written(signed, signature)
    }

    /// The signed frame around nothing that ends the stream.
    fn end(&mut self) -> Result<Bytes> {
        let (signed, signature) =
            aws_sigv4::event_stream::sign_empty_message(&self.last, &self.params()?)
                .map_err(|error| anyhow!("could not sign: {error}"))?
                .into_parts();
        self.written(signed, signature)
    }
}

/// The model's id as it stands in the path. Some ids hold a colon, which
/// has to be encoded or the signature does not match.
fn in_path(model_id: &str) -> String {
    model_id
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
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
    let Some(aws) = &access.aws else {
        return Err(anyhow::Error::new(NotOpened(Refusal::Credentials)));
    };
    let url = format!(
        "{}/model/{}/invoke-with-bidirectional-stream",
        endpoints
            .bedrock
            .replace("{region}", aws.region.trim())
            .trim_end_matches('/'),
        in_path(&setup.model_id)
    );
    let host = reqwest::Url::parse(&url)
        .ok()
        .and_then(|url| {
            let host = url.host_str()?.to_string();
            Some(match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host,
            })
        })
        .ok_or_else(|| anyhow!("the voice service's address is not valid"))?;
    const CONTENT_TYPE: &str = "application/vnd.amazon.eventstream";
    let mut signer = Signer::new(aws);
    let signed_headers =
        signer.request(&url, &[("host", &host), ("content-type", CONTENT_TYPE)])?;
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
            .send(Ok(signer.event(&event)?))
            .await
            .map_err(|_| anyhow!("the voice connection closed while opening"))?;
    }
    let mut request = client.post(url).header("content-type", CONTENT_TYPE);
    for (name, value) in &signed_headers {
        request = request.header(name, value);
    }
    let response = tokio::time::timeout(
        Duration::from_secs(15),
        request
            .body(reqwest::Body::wrap_stream(ReceiverStream::new(body)))
            .send(),
    )
    .await
    .map_err(|_| anyhow::Error::new(NotOpened(Refusal::Unreachable)))?
    .map_err(|error| {
        tracing::warn!(
            "Amazon's voice service could not be reached: {}",
            error.without_url()
        );
        anyhow::Error::new(NotOpened(Refusal::Unreachable))
    })?;
    if !response.status().is_success() {
        let status = response.status().as_u16();
        // AWS names the error in a header; the body says more.
        let kind = response
            .headers()
            .get("x-amzn-errortype")
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let body = tokio::time::timeout(Duration::from_secs(5), response.text())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        return Err(refused("Amazon Bedrock", status, &kind, &body));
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
                    // After a tool result its model goes on by itself.
                    Up::Heard { .. }
                    | Up::Hold(_)
                    | Up::Cancel
                    | Up::Commentary { .. }
                    | Up::Respond => continue,
                    Up::Close => break,
                };
                for event in events {
                    let Ok(bytes) = signer.event(&event) else {
                        continue;
                    };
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
                if let Ok(bytes) = signer.event(&event) {
                    let _ = frames.send(Ok(bytes)).await;
                }
            }
            if let Ok(bytes) = signer.end() {
                let _ = frames.send(Ok(bytes)).await;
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
                Some(Err(_)) => break "connection_lost".to_string(),
                None => break "closed".to_string(),
            };
            buffer.extend_from_slice(&chunk);
            loop {
                let message = match decoder.decode_frame(&mut buffer) {
                    Ok(DecodedFrame::Complete(message)) => message,
                    Ok(DecodedFrame::Incomplete) => break,
                    Err(_) => break 'stream "connection_lost".to_string(),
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
                    let body = String::from_utf8_lossy(message.payload().as_ref()).into_owned();
                    // Logged with what the service wrote, and told on as
                    // the reason the connection ended.
                    let why = super::link::refusal_of(&refused("Amazon Bedrock", 0, &kind, &body));
                    break 'stream why.as_reason();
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
        let _ = down.send(Down::Closed { reason }).await;
    });
    Ok(link)
}
