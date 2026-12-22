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
//! `sonic-cross-modal`, `sonic-barge-in`, `sonic-output-events`), and
//! changed after the first real conversation that morning.
//!
//! What that conversation showed: of four turns one reached the Selu. For
//! the other three no turn of the Selu ran, and the voice answered from
//! what it knew — opening times, and that it had "looked it up". The
//! connection had been opened with one tool and `toolChoice` set to it
//! ("Forces a specific named tool to be called exactly once at the
//! beginning of the response"). Whether the model made the call those
//! three times was not logged. Either way the choice is no guarantee, and
//! the service says itself that its model goes on "responding naturally"
//! while a tool runs. So nothing here depends on the model any more:
//!
//! - **the hand-over is the server's.** The person's words come as the
//!   service's own transcript. They are handed to the Selu when the model
//!   calls [`HAND_OVER`] (it is still asked to), and just as well when it
//!   begins to speak instead, or does neither for [`HAND_OVER_WAIT`];
//! - **what the voice says by itself is not passed on.** The service sends
//!   what the model is about to say as text before the sound of it
//!   ("a preview of the planned speech"). A sentence is let through only
//!   when most of its words are among the words the voice was given to
//!   say since the person last spoke ([`KEPT_TO`]). Everything else —
//!   an answer of its own, a remark, a guess — is dropped here, sound and
//!   text, and reaches neither the person nor the conversation;
//! - **the answer** goes back as the result of the model's call when one
//!   is open ("Nova 2 Sonic incorporates the results into its spoken
//!   response"), and otherwise as text beside the audio ("cross-modal
//!   input"). There is no way to have given text spoken as it stands: the
//!   model is told to say it word for word, and what it then says is
//!   measured against it as above. A result is given once and whole, so
//!   the voice begins when the Selu's turn is over;
//! - **every call wants an answer** ("If your application fails to
//!   respond … the model enters a waiting state"), so a call that leads to
//!   nothing is answered with nothing to say;
//! - **while the Selu works** the model goes on listening ("asynchronous
//!   tool calling"), so the person can talk over it. A short line that it
//!   is having a look is given as text beside the audio, which is what
//!   the documentation proposes for it ("the client can send a text
//!   message to Sonic to provide a natural response while waiting").
//!
//! Each of these is logged per turn, without what was said: who handed
//! over, what was withheld, how closely a sentence kept to its words.
//!
//! Not known until the next real conversation: whether the model says a
//! text given beside the audio when it has made no call, and how closely
//! it keeps to given words.
//!
//! The signing itself is AWS's own code (`aws-sigv4`). What has not been
//! tried is the whole of it against AWS: nobody here holds a key.
//! `tools/voice-check` runs this very file against AWS with an access key
//! (its attempt `selu`) and says what AWS answers.

use std::collections::{HashMap, HashSet};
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
use tokio::time::Instant;
use tokio_stream::wrappers::ReceiverStream;

use super::link::{
    AwsAccess, Down, Endpoints, Kind, Link, NotOpened, ProviderAccess, Refusal, Setup, Up, Used,
    refused,
};

/// The one tool a voice in front has: it hands what the person said to
/// the Selu's own turn and gets back what to say.
pub const HAND_OVER: &str = "ask_backend";

/// How long a voice in front is given to hand the person's words over, or
/// to begin speaking, before the server hands them over without it.
pub const HAND_OVER_WAIT: Duration = Duration::from_millis(1500);
/// A sentence of a voice in front is let through when at least this share
/// of its words is among the words it was given to say.
pub const KEPT_TO: f64 = 0.6;
/// How a hand-over the server made itself is named, to tell it from the
/// model's calls.
const BY_SERVER: &str = "server-";

/// Whether a hand-over was made by the server and not by the voice.
pub fn by_server(delegation_id: &str) -> bool {
    delegation_id.starts_with(BY_SERVER)
}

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

/// How a note from the system begins.
const NOTE: &str = "[Note from the system, not said by the user]";

/// A note from the system to the model, sent as text beside the audio.
/// The service has no other way to tell the model something mid-way.
fn note(text: &str) -> String {
    format!("{NOTE} {text}")
}

/// The words of a text, as they are compared: lower case, without marks.
fn words_of(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|letter: char| !letter.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
}

/// How much of what the voice is about to say it was given to say: the
/// share of its words that are among the given ones. Nothing given, or
/// nothing said, is none of it.
fn kept_to(said: &str, given: &[String]) -> f64 {
    let given: HashSet<String> = given.iter().flat_map(|text| words_of(text)).collect();
    let (mut all, mut kept) = (0usize, 0usize);
    for word in words_of(said) {
        all += 1;
        kept += usize::from(given.contains(&word));
    }
    if all == 0 {
        return 0.0;
    }
    kept as f64 / all as f64
}

/// What a voice in front has open (voice front).
#[derive(Default)]
struct Front {
    /// Calls of the model that wait on an answer, oldest first.
    open: Vec<String>,
    /// Words given to the model as text beside the audio since the person
    /// last spoke. A call it makes without new words of the person answers
    /// such a text, and is answered with it.
    notes: Vec<String>,
    /// The person has said something that is not handed over yet: when
    /// the last of it came.
    words: Option<Instant>,
    /// A hand-over the server made without the voice, not answered yet.
    own: Option<String>,
    /// A call the voice made after the server had handed over: what the
    /// Selu answers goes back with it.
    carrier: Option<String>,
    /// Everything the voice has been given to say since the person last
    /// spoke. Only this is let through.
    given: Vec<String>,
}

impl Front {
    /// The person said something: whatever the voice was given to say
    /// before is over.
    fn person_spoke(&mut self) {
        self.words = Some(Instant::now());
        self.given.clear();
        self.notes.clear();
    }

    /// The server hands the person's words over itself.
    fn hand_over(&mut self, why: &'static str) -> Down {
        let id = format!("{BY_SERVER}{}", uuid::Uuid::new_v4());
        self.words = None;
        self.own = Some(id.clone());
        tracing::info!(
            delegation = %id,
            why,
            "Voice in front: the server handed the turn over, the voice did not"
        );
        Down::Delegation { id }
    }

    /// The voice may say this.
    fn give(&mut self, text: &str) {
        if self.given.len() >= 8 {
            self.given.remove(0);
        }
        self.given.push(text.to_string());
    }

    /// The call that takes what there is to say: the one named, the one
    /// that carries the server's own hand-over, or else the oldest.
    fn call_for(&mut self, named: Option<&str>) -> Option<String> {
        if named.is_none() || named == self.own.as_deref() {
            self.own = None;
        }
        let carrier = self.carrier.take();
        let at = named
            .and_then(|named| self.open.iter().position(|id| id == named))
            .or_else(|| {
                let carrier = carrier.as_deref()?;
                self.open.iter().position(|id| id == carrier)
            })
            .or((!self.open.is_empty()).then_some(0))?;
        Some(self.open.remove(at))
    }

    /// The call to answer with nothing to say, for a hand-over that leads
    /// to nothing.
    fn call_to_close(&mut self, delegation_id: &str) -> Option<String> {
        if let Some(at) = self.open.iter().position(|id| id == delegation_id) {
            if self.carrier.as_deref() == Some(delegation_id) {
                self.carrier = None;
            }
            return Some(self.open.remove(at));
        }
        if self.own.as_deref() != Some(delegation_id) {
            return None;
        }
        self.own = None;
        let carrier = self.carrier.take()?;
        let at = self.open.iter().position(|id| *id == carrier)?;
        Some(self.open.remove(at))
    }

    /// Whether the voice may say this sentence, and how closely it keeps
    /// to what it was given.
    fn may_say(&self, text: &str) -> (bool, f64) {
        let kept = kept_to(text, &self.given);
        (kept >= KEPT_TO, kept)
    }

    /// The voice says this of what it was given beside the audio. A call
    /// it makes afterwards is not answered with it again: it would say it
    /// twice.
    fn said(&mut self, text: &str) {
        self.notes
            .retain(|note| kept_to(text, std::slice::from_ref(note)) < KEPT_TO);
    }
}

fn locked(front: &std::sync::Mutex<Front>) -> std::sync::MutexGuard<'_, Front> {
    front
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What is known about a block of output the service has opened.
struct Block {
    kind: String,
    role: String,
    speculative: bool,
    tool: Option<(String, String, String)>,
    /// What the model is about to say (a voice in front).
    text: String,
    /// Sound of a voice in front that is passed on.
    heard: bool,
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
        // Words for the voice in front to say: as the answer to a call
        // that is open, or, when none is, as text beside the audio.
        let say = move |prompt: &str, named: Option<&str>, text: &str, note: String| {
            let mut front = locked(held.as_ref()?);
            front.give(text);
            let call = front.call_for(named);
            tracing::info!(
                by = if call.is_some() { "result" } else { "text" },
                chars = text.chars().count(),
                "Voice in front: the voice was given words to say"
            );
            Some(match call {
                Some(call) => tool_result(prompt, &call, &to_say(text)),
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
                        let call = front
                            .as_ref()
                            .and_then(|front| locked(front).call_to_close(&delegation_id));
                        match call {
                            Some(call) => tool_result(&prompt, &call, &to_say("")),
                            None => continue,
                        }
                    }
                    // The line that the Selu is having a look. It goes
                    // beside the audio and leaves an open call alone: that
                    // one is for the answer.
                    Up::Bridge { text } => {
                        let Some(front) = &front else { continue };
                        let mut front = locked(front);
                        front.give(&text);
                        front.notes.push(text.clone());
                        text_block(
                            &prompt,
                            "USER",
                            true,
                            &note(&format!(
                                "Say exactly the following to the user, word for word, and nothing else. Then stay quiet until you are given the answer: {text}"
                            )),
                        )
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
        // Whether what the model is about to say may be heard: decided on
        // the text that comes before the sound of it (a voice in front).
        let mut planned: Option<bool> = None;
        let reason = 'stream: loop {
            // A voice in front that neither hands the person's words over
            // nor says anything is not waited on for long.
            let until = front
                .as_ref()
                .and_then(|front| locked(front).words)
                .map(|at| at + HAND_OVER_WAIT);
            let chunk = tokio::select! {
                chunk = body.next() => chunk,
                () = async {
                    match until {
                        Some(until) => tokio::time::sleep_until(until).await,
                        None => std::future::pending().await,
                    }
                } => {
                    let told = front.as_ref().and_then(|front| {
                        let mut front = locked(front);
                        front
                            .words
                            .is_some_and(|at| at.elapsed() >= HAND_OVER_WAIT)
                            .then(|| front.hand_over("it did nothing"))
                    });
                    if let Some(told) = told {
                        if down.send(told).await.is_err() {
                            return;
                        }
                    }
                    continue;
                }
            };
            let chunk = match chunk {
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
                    let kind = start["type"].as_str().unwrap_or_default().to_string();
                    let role = start["role"].as_str().unwrap_or_default().to_string();
                    let mut heard = true;
                    if let (Some(front), "ASSISTANT") = (&front, role.as_str()) {
                        let mut front = locked(front);
                        // It speaks, and the person's words have not been
                        // handed over: the server does that now.
                        if front.words.is_some() {
                            told.push(front.hand_over("it began to speak"));
                        }
                        if kind == "AUDIO" {
                            // Sound whose text did not come first is let
                            // through only when there is something to say.
                            heard = planned.take().unwrap_or(!front.given.is_empty());
                            if !heard {
                                tracing::info!(
                                    "Voice in front: withheld sound the voice made by itself"
                                );
                            }
                        }
                    }
                    blocks.insert(
                        start["contentId"].as_str().unwrap_or_default().to_string(),
                        Block {
                            kind,
                            role,
                            speculative: stage.as_deref() == Some("SPECULATIVE"),
                            tool: None,
                            text: String::new(),
                            heard,
                        },
                    );
                } else if let Some(text) = event.get("textOutput") {
                    let id = text["contentId"].as_str().unwrap_or_default().to_string();
                    let content = text["content"].as_str().unwrap_or_default();
                    // The mark that the person talked over the Selu.
                    if content.contains("{ \"interrupted\" : true }") {
                        told.push(Down::Interrupted);
                    } else if let (Some(front), Some(block)) = (&front, blocks.get_mut(&id)) {
                        // The session puts the pieces of a line together
                        // itself; each is a whole sentence or utterance.
                        if block.role == "USER" {
                            // A text given beside the audio is not the
                            // person speaking, should the service repeat it.
                            if !content.trim_start().starts_with(NOTE) {
                                locked(front).person_spoke();
                                told.push(Down::UserSaid {
                                    item_id: id,
                                    text: format!("{} ", content.trim()),
                                    done: false,
                                });
                            }
                        } else if block.speculative {
                            // What it is about to say: judged when whole.
                            block.text.push_str(content);
                            block.text.push(' ');
                        } else if locked(front).may_say(content).0 {
                            // What it did say, of what it was given to say.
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
                    let id = audio["contentId"].as_str().unwrap_or_default();
                    // A voice in front is heard only with what it was given.
                    let heard = match (&front, blocks.get(id)) {
                        (None, _) => true,
                        (Some(_), Some(block)) => block.heard,
                        (Some(front), None) => !locked(front).given.is_empty(),
                    };
                    if !heard {
                        continue;
                    }
                    if let Ok(pcm) = STANDARD.decode(audio["content"].as_str().unwrap_or_default())
                    {
                        told.push(Down::Audio {
                            item_id: id.to_string(),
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
                    match block {
                        // What a voice in front is about to say, whole:
                        // only what it was given to say will be heard.
                        Some(Block {
                            kind,
                            role,
                            speculative: true,
                            text,
                            ..
                        }) if kind == "TEXT" && role == "ASSISTANT" => {
                            if let Some(front) = &front {
                                let (may, kept) = {
                                    let mut front = locked(front);
                                    let (may, kept) = front.may_say(&text);
                                    if may {
                                        front.said(&text);
                                    }
                                    (may, kept)
                                };
                                planned = Some(may);
                                tracing::info!(
                                    words = words_of(&text).count(),
                                    kept_to = format!("{kept:.2}"),
                                    "Voice in front: {}",
                                    if may {
                                        "the voice says what it was given"
                                    } else {
                                        "withheld what the voice said by itself"
                                    }
                                );
                            }
                        }
                        Some(Block {
                            kind,
                            tool: Some((call_id, name, arguments)),
                            ..
                        }) => {
                            if kind != "TOOL" {
                                // Not a call.
                            } else if let (Some(front), Some(own)) = (&front, &own) {
                                // The voice's call. With new words of the
                                // person it is the hand-over. Without, it
                                // answers a text it was given, or comes
                                // after the server has handed over itself.
                                enum Is {
                                    HandOver,
                                    Answered(Up),
                                    Kept,
                                }
                                let is = {
                                    let mut front = locked(front);
                                    front.open.push(call_id.clone());
                                    if name != HAND_OVER {
                                        Is::Answered(Up::NoAnswer {
                                            delegation_id: call_id.clone(),
                                        })
                                    } else if front.words.take().is_some() {
                                        tracing::info!(
                                            delegation = %call_id,
                                            "Voice in front: the voice handed the turn over"
                                        );
                                        Is::HandOver
                                    } else if !front.notes.is_empty() {
                                        Is::Answered(Up::Commentary {
                                            delegation_id: Some(call_id.clone()),
                                            text: std::mem::take(&mut front.notes).join(" "),
                                        })
                                    } else if front.own.is_some() {
                                        // The Selu is at work on what the
                                        // server handed over: its answer
                                        // goes back with this call.
                                        tracing::info!(
                                            delegation = %call_id,
                                            "Voice in front: the voice's call came after the server's hand-over"
                                        );
                                        match front.carrier.replace(call_id.clone()) {
                                            Some(earlier) => Is::Answered(Up::NoAnswer {
                                                delegation_id: earlier,
                                            }),
                                            None => Is::Kept,
                                        }
                                    } else {
                                        Is::HandOver
                                    }
                                };
                                match is {
                                    Is::HandOver => told.push(Down::Delegation { id: call_id }),
                                    Is::Answered(answer) => {
                                        let _ = own.send(answer).await;
                                    }
                                    Is::Kept => {}
                                }
                            } else {
                                told.push(Down::ToolCall {
                                    call_id,
                                    name,
                                    arguments,
                                });
                            }
                        }
                        _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    fn given(texts: &[&str]) -> Front {
        let mut front = Front::default();
        for text in texts {
            front.give(text);
        }
        front
    }

    #[test]
    fn a_voice_in_front_may_say_what_it_was_given_and_nothing_of_its_own() {
        // Nothing given: nothing may be said, whatever it is.
        let front = Front::default();
        assert!(
            !front
                .may_say("The recycling centre is open from eight to four.")
                .0
        );
        assert!(!front.may_say("Okay.").0);

        let front =
            given(&["Der Wertstoffhof hat heute von 9 bis 17 Uhr geöffnet. Es kostet 4,95 Euro."]);
        // Sentence by sentence, as the service sends it, and marks aside.
        assert!(
            front
                .may_say("Der Wertstoffhof hat heute von 9 bis 17 Uhr geöffnet.")
                .0
        );
        assert!(front.may_say("es kostet 4,95 euro").0);
        // Numbers written out still keep to it closely enough.
        assert!(front.may_say("Es kostet vier Euro fünfundneunzig.").0);
        // An answer of its own does not, nor a claim about itself.
        assert!(
            !front
                .may_say("Ich habe das nachgeschaut. Ich rate nie bei Öffnungszeiten.")
                .0
        );
        assert!(
            !front
                .may_say("Das Roadstop in Münster öffnet morgen um acht.")
                .0
        );
        assert!(!front.may_say("").0);
    }

    #[tokio::test]
    async fn what_the_person_says_ends_what_the_voice_was_given_to_say() {
        let mut front = given(&["Einen Moment, ich schaue das eben nach."]);
        assert!(front.may_say("Einen Moment, ich schaue das eben nach.").0);
        // With only that line given, "I looked it up" is not it.
        assert!(!front.may_say("Ich habe das nachgeschaut.").0);
        front.person_spoke();
        assert!(!front.may_say("Einen Moment, ich schaue das eben nach.").0);
        assert!(front.words.is_some());
    }

    #[test]
    fn what_there_is_to_say_goes_to_the_call_it_belongs_to() {
        let mut front = Front::default();
        // No call: beside the audio.
        assert_eq!(front.call_for(None), None);
        // The server handed over; a call that came after carries the answer.
        let Down::Delegation { id } = front.hand_over("test") else {
            panic!("a hand-over");
        };
        assert!(by_server(&id) && !by_server("tooluse_1"));
        front.open.push("tu_1".into());
        front.carrier = Some("tu_1".into());
        assert_eq!(front.call_for(Some(&id)).as_deref(), Some("tu_1"));
        assert!(front.own.is_none() && front.open.is_empty());
        // A hand-over of the server's that leads to nothing closes the
        // call that carries it, and no other.
        front.hand_over("test");
        let id = front.own.clone().unwrap();
        front.open.push("tu_2".into());
        assert_eq!(front.call_to_close(&id), None);
        front.own = Some(id.clone());
        front.carrier = Some("tu_2".into());
        assert_eq!(front.call_to_close(&id).as_deref(), Some("tu_2"));
        assert_eq!(front.call_to_close("unknown"), None);
    }
}
