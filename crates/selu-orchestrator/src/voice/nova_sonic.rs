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
//! # As a voice in front
//!
//! The same model can stand in front of the Selu's own turn (voice front)
//! instead of thinking itself. Written from the documentation as read on
//! 2026-12-22 (`sonic-tool-configuration`, `sonic-async-tools`,
//! `sonic-cross-modal`, `sonic-barge-in`, `sonic-output-events`). What it
//! offers for that, and what it does not:
//!
//! - **the hand-over** is a tool the model is made to call: "Tool: Forces
//!   a specific named tool to be called exactly once at the beginning of
//!   the response" (`toolChoice`). The connection is opened with one tool,
//!   [`HAND_OVER`], and that choice, so every turn of the person reaches
//!   the Selu before the voice says anything. The person's words are not
//!   taken from the call but from the service's own transcript, which
//!   comes before it;
//! - **the answer** goes back as that tool's result ("Nova 2 Sonic
//!   incorporates the results into its spoken response"). There is no way
//!   to have given text spoken as it stands: the model is told to say the
//!   result word for word, and nothing makes it. A result is given once
//!   and whole, so the voice begins when the Selu's turn is over, not
//!   sentence by sentence;
//! - **every call wants an answer** ("If your application fails to
//!   respond … the model enters a waiting state"), so a hand-over that
//!   leads to nothing is answered with nothing to say;
//! - **while a tool runs** the model goes on listening ("asynchronous
//!   tool calling"), so the person can talk over a Selu that is at work;
//! - **what the system has to say** by itself — a question for the
//!   person — goes into a call that is still open, or, when none is, as
//!   text beside the audio ("cross-modal input"). The model answers that
//!   text with the forced call again; that call is answered here with the
//!   words to say and never reaches the Selu.
//!
//! None of this has been tried against AWS.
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
    AwsAccess, Down, Endpoints, Kind, Link, NotOpened, ProviderAccess, Refusal, Setup, Up, Used,
    refused,
};

/// The one tool a voice in front has: it hands what the person said to
/// the Selu's own turn and gets back what to say.
pub const HAND_OVER: &str = "ask_backend";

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
    cut_to(text, MAX_TEXT_BYTES)
}

fn cut_to(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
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

/// What a tool answered, as the three events that carry it.
fn tool_result(prompt: &str, call_id: &str, result: &str) -> Vec<Value> {
    let content = uuid::Uuid::new_v4().to_string();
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
            "promptName": prompt, "contentName": content, "content": result
        }}}),
        json!({ "event": { "contentEnd": { "promptName": prompt, "contentName": content }}}),
    ]
}

/// What the hand-over tool answers with: the words to say, or none.
fn to_say(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() {
        return json!({
            "say": "",
            "instruction": "There is nothing to say. Stay silent and wait for the user."
        })
        .to_string();
    }
    json!({
        // Half the room: quotes and line breaks take more as JSON.
        "say": cut_to(text, MAX_TEXT_BYTES / 2),
        "instruction": "Say the text in `say` aloud, word for word, in the language it is \
                        written in. Add nothing, leave nothing out, and do not comment on it."
    })
    .to_string()
}

fn opening(setup: &Setup, prompt: &str, audio: &str) -> Vec<Value> {
    let front = setup.kind == Kind::VoiceFront;
    let tools: Vec<Value> = if front {
        vec![json!({ "toolSpec": {
            "name": HAND_OVER,
            "description": "Hands what the user just said to the backend, which thinks, \
                            remembers and acts, and returns the words to say aloud. It takes \
                            no arguments: the backend hears the user's words itself.",
            "inputSchema": { "json": json!({ "type": "object", "properties": {} }).to_string() }
        }})]
    } else {
        setup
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
            .collect()
    };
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
        // In front, the model is made to hand over before it says anything.
        let choice = if front {
            json!({ "tool": { "name": HAND_OVER } })
        } else {
            json!({ "auto": {} })
        };
        prompt_start["toolConfiguration"] = json!({ "tools": tools, "toolChoice": choice });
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

/// What a voice in front has open (voice front).
#[derive(Default)]
struct Front {
    /// Hand-overs the model waits on an answer for, oldest first.
    open: Vec<String>,
    /// Words given to the model as text beside the audio, which it has
    /// not said yet. It answers such text with the forced call.
    notes: Vec<String>,
    /// The person has said something since the last hand-over.
    words: bool,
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
    // A voice in front: what is open between the two directions, and what
    // the receiving side answers by itself.
    let front = (setup.kind == Kind::VoiceFront)
        .then(|| std::sync::Arc::new(std::sync::Mutex::new(Front::default())));
    let (own, mut own_up) = mpsc::channel::<Up>(16);
    let own = front.is_some().then_some(own);

    // What the session sends.
    let sender = {
        let (prompt, audio) = (prompt.clone(), audio.clone());
        let (front, held) = (front.clone(), front.clone());
        // Words for the voice in front to say: as the answer to a hand-over
        // that is open (the one named, or else the oldest), or, when none
        // is, as text beside the audio.
        let say = move |prompt: &str, named: Option<&str>, text: &str, note: String| {
            let front = held.as_ref()?;
            let mut front = front
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let at = named
                .and_then(|named| front.open.iter().position(|id| id == named))
                .or((!front.open.is_empty()).then_some(0));
            Some(match at {
                Some(at) => tool_result(prompt, &front.open.remove(at), &to_say(text)),
                None => {
                    front.notes.push(text.to_string());
                    text_block(prompt, "USER", true, &note)
                }
            })
        };
        let exactly = |text: &str| {
            note(&format!(
                "Say exactly the following to the user, word for word, and nothing else. Then wait for their answer: {text}"
            ))
        };
        async move {
            loop {
                let sent = tokio::select! {
                    sent = up.recv() => match sent {
                        Some(sent) => sent,
                        None => break,
                    },
                    Some(sent) = own_up.recv() => sent,
                };
                let events: Vec<Value> = match sent {
                    Up::Audio(pcm) => vec![json!({ "event": { "audioInput": {
                        "promptName": prompt, "contentName": audio, "content": STANDARD.encode(&pcm)
                    }}})],
                    Up::ToolResult {
                        call_id, output, ..
                    } => {
                        // The result has to be a JSON object as text.
                        let result = match serde_json::from_str::<Value>(&output) {
                            Ok(value) if value.is_object() => value.to_string(),
                            _ => json!({ "result": output }).to_string(),
                        };
                        tool_result(&prompt, &call_id, cut(&result))
                    }
                    // ── A voice in front ──────────────────────────────────
                    Up::Commentary {
                        delegation_id,
                        text,
                    } => {
                        match say(&prompt, delegation_id.as_deref(), &text, exactly(&text)) {
                            Some(events) => events,
                            // A model that thinks itself is told no answers.
                            None => continue,
                        }
                    }
                    Up::NoAnswer { delegation_id } => {
                        let open = front.as_ref().is_some_and(|front| {
                            let mut front = front
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner());
                            let before = front.open.len();
                            front.open.retain(|id| *id != delegation_id);
                            front.open.len() < before
                        });
                        if !open {
                            continue;
                        }
                        tool_result(&prompt, &delegation_id, &to_say(""))
                    }
                    Up::Speak { text } if front.is_some() => {
                        say(&prompt, None, &text, exactly(&text)).unwrap_or_default()
                    }
                    Up::Context {
                        text,
                        respond: true,
                    } if front.is_some() => {
                        let told = note(&format!("{text} Tell the user now."));
                        say(&prompt, None, &text, told).unwrap_or_default()
                    }
                    // ── A model that thinks itself ────────────────────────
                    Up::ToolOutcome { name, output, .. } => text_block(
                        &prompt,
                        "USER",
                        true,
                        &note(&format!(
                            "The tool `{name}` has now been carried out. Its result: {output} Tell the user what happened."
                        )),
                    ),
                    Up::Speak { text } => text_block(&prompt, "USER", true, &exactly(&text)),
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
                    Up::Heard { .. } | Up::Hold(_) | Up::Cancel | Up::Respond => continue,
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
                    } else if let (Some(front), Some(block)) = (&front, blocks.get(&id)) {
                        // The session puts the pieces of a line together
                        // itself; each is a whole sentence or utterance.
                        if block.role == "USER" {
                            front
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .words = true;
                            told.push(Down::UserSaid {
                                item_id: id,
                                text: format!("{} ", content.trim()),
                                done: false,
                            });
                        } else if !block.speculative {
                            told.push(Down::SeluSaid {
                                item_id: id,
                                text: format!("{} ", content.trim()),
                                done: false,
                            });
                        }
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
                        if kind != "TOOL" {
                            // Not a call.
                        } else if let (Some(front), Some(own)) = (&front, &own) {
                            // The hand-over. One the model makes without
                            // new words of the person answers the text it
                            // was given to say, and is answered with it.
                            let answer = {
                                let mut front = front
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                front.open.push(call_id.clone());
                                let spoke = std::mem::take(&mut front.words);
                                let notes = std::mem::take(&mut front.notes);
                                if name != HAND_OVER {
                                    Some(Up::NoAnswer {
                                        delegation_id: call_id.clone(),
                                    })
                                } else if spoke {
                                    None
                                } else {
                                    (!notes.is_empty()).then(|| Up::Commentary {
                                        delegation_id: Some(call_id.clone()),
                                        text: notes.join(" "),
                                    })
                                }
                            };
                            match answer {
                                Some(answer) => {
                                    let _ = own.send(answer).await;
                                }
                                None => told.push(Down::Delegation { id: call_id }),
                            }
                        } else {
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
