//! Stand-ins for the three voice services, speaking their wire protocols
//! over real sockets: OpenAI's Realtime API and Live API (WebSocket, JSON
//! text frames) and Amazon Nova Sonic on Bedrock (HTTP/2, AWS event-stream
//! frames both ways).
//!
//! They are written from the same documentation as the adapters, as read
//! on 2026-12-19, and are as faithful as that reading. They prove that the
//! Selu's side holds together and does the right thing with what a service
//! says; they cannot prove the reading itself. No real service is ever
//! called from a test.
//!
//! Each fake does the few things the real service does by itself (says a
//! session is there; speaks what it is told to speak) and leaves the rest
//! to the test, which plays the person and the model.
//!
//! The Nova Sonic stand-in is as strict about who calls as AWS says it is
//! (read 2026-12-19): a Bedrock key as bearer token is answered with 403,
//! and every frame has to arrive signed — wrapped in a frame with `:date`
//! and `:chunk-signature`, each signature made over the one before it,
//! beginning with the request's. The stand-in works the signatures out
//! itself, from the algorithm as AWS documents it and not with the code
//! the Selu signs with, and counts every frame that does not match.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aws_smithy_eventstream::frame::{
    DecodedFrame, MessageFrameDecoder, write_headers_to, write_message_to,
};
use aws_smithy_types::event_stream::{Header, HeaderValue, Message as Frame};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use bytes::{Bytes, BytesMut};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message;

/// A tenth of a second of silence, as audio.
pub fn tenth_of_a_second() -> Vec<u8> {
    vec![0u8; 4800]
}

/// The AWS access key the Nova Sonic stand-in knows.
pub const AWS_KEY_ID: &str = "AKIDEXAMPLEVOICE";
pub const AWS_SECRET: &str = "wJalrXUtnFEMI/K7MDENG+bPxRfiCYEXAMPLEKEY";

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    hex(ring::digest::digest(&ring::digest::SHA256, bytes).as_ref())
}

fn hmac(key: &[u8], message: &[u8]) -> Vec<u8> {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, key);
    ring::hmac::sign(&key, message).as_ref().to_vec()
}

/// What an `Authorization` header of Signature Version 4 says.
struct Signed {
    /// `<date>/<region>/<service>/aws4_request`.
    scope: String,
    signature: String,
}

fn read_authorization(header: &str) -> Option<Signed> {
    let rest = header.strip_prefix("AWS4-HMAC-SHA256 ")?;
    let mut scope = None;
    let mut signature = None;
    for part in rest.split(',') {
        let part = part.trim();
        if let Some(credential) = part.strip_prefix("Credential=") {
            let (key_id, rest) = credential.split_once('/')?;
            if key_id != AWS_KEY_ID {
                return None;
            }
            scope = Some(rest.to_string());
        } else if let Some(value) = part.strip_prefix("Signature=") {
            signature = Some(value.to_string());
        }
    }
    Some(Signed {
        scope: scope?,
        signature: signature?,
    })
}

/// Checks the signature of each frame against the one before it, as AWS
/// documents the chain for event streams.
struct Chain {
    scope: String,
    key: Vec<u8>,
    last: String,
}

impl Chain {
    fn new(signed: Signed) -> Option<Self> {
        let mut parts = signed.scope.split('/');
        let (date, region, service) = (parts.next()?, parts.next()?, parts.next()?);
        let mut key = hmac(format!("AWS4{AWS_SECRET}").as_bytes(), date.as_bytes());
        for part in [region, service, "aws4_request"] {
            key = hmac(&key, part.as_bytes());
        }
        Some(Self {
            scope: signed.scope,
            key,
            last: signed.signature,
        })
    }

    /// Whether this wrapping frame is signed over the one before it.
    fn accepts(&mut self, outer: &Frame) -> bool {
        let mut date = None;
        let mut signature = None;
        for header in outer.headers() {
            match (header.name().as_str(), header.value()) {
                (":date", HeaderValue::Timestamp(at)) => date = Some(*at),
                (":chunk-signature", HeaderValue::ByteArray(bytes)) => {
                    signature = Some(hex(bytes.as_ref()));
                }
                _ => {}
            }
        }
        let (Some(date), Some(signature)) = (date, signature) else {
            return false;
        };
        let at = chrono::DateTime::from_timestamp(date.secs(), 0).unwrap_or_default();
        let mut headers = Vec::new();
        write_headers_to(
            &[Header::new(":date", HeaderValue::Timestamp(date))],
            &mut headers,
        )
        .expect("write a header");
        let to_sign = format!(
            "AWS4-HMAC-SHA256-PAYLOAD\n{}\n{}\n{}\n{}\n{}",
            at.format("%Y%m%dT%H%M%SZ"),
            self.scope,
            self.last,
            sha256_hex(&headers),
            sha256_hex(outer.payload().as_ref()),
        );
        let expected = hex(&hmac(&self.key, to_sign.as_bytes()));
        let matches = expected == signature;
        self.last = signature;
        matches
    }
}

/// Which service a fake stands in for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaks {
    Realtime,
    Live,
    NovaSonic,
}

/// One connection the Selu opened to the fake.
pub struct Conn {
    pub path: String,
    pub authorization: Option<String>,
    speaks: Speaks,
    received: Mutex<Vec<Value>>,
    pub audio_bytes: AtomicUsize,
    /// Nova Sonic: frames whose signature was right, and frames that were
    /// not signed or whose signature was wrong.
    pub signed_frames: AtomicUsize,
    pub bad_frames: AtomicUsize,
    /// Nova Sonic: the stream was ended with the signed frame around
    /// nothing.
    pub ended_signed: std::sync::atomic::AtomicBool,
    /// The microphone's sound as the Selu passed it on, when it is kept.
    heard: std::sync::Mutex<Option<Vec<u8>>>,
    out: mpsc::UnboundedSender<Option<Value>>,
    closed: std::sync::atomic::AtomicBool,
    items: AtomicUsize,
    /// The names the Selu gave its prompt and its audio (Nova Sonic).
    prompt: Mutex<String>,
    /// Nova Sonic: what it is given to say it does not say by itself.
    silent: std::sync::atomic::AtomicBool,
}

impl Conn {
    /// Everything the Selu sent, except the microphone.
    pub async fn received(&self) -> Vec<Value> {
        self.received.lock().await.clone()
    }

    /// The events of one type the Selu sent.
    pub async fn received_of(&self, kind: &str) -> Vec<Value> {
        let received = self.received.lock().await;
        received
            .iter()
            .filter(|event| event_kind(self.speaks, event) == kind)
            .cloned()
            .collect()
    }

    /// Wait until the Selu has sent something `test` accepts.
    pub async fn wait_for(&self, what: &str, test: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..500 {
            if let Some(found) = self.received.lock().await.iter().find(|event| test(event)) {
                return found.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "the Selu never sent {what}; it sent: {:#?}",
            self.received.lock().await
        );
    }

    /// From now on keep the sound the Selu passes on, to look at it.
    pub fn keep_sound(&self) {
        self.heard.lock().unwrap().get_or_insert_with(Vec::new);
    }

    /// The sound kept so far.
    pub fn sound(&self) -> Vec<u8> {
        self.heard.lock().unwrap().clone().unwrap_or_default()
    }

    fn hear(&self, audio: &[u8]) {
        self.audio_bytes.fetch_add(audio.len(), Ordering::SeqCst);
        if let Some(kept) = self.heard.lock().unwrap().as_mut() {
            kept.extend_from_slice(audio);
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// From now on the model does not say what it is given to say (Nova
    /// Sonic): a model that makes its call first, and one that says
    /// nothing at all, look like this.
    pub fn stays_silent(&self) {
        self.silent.store(true, Ordering::SeqCst);
    }

    /// Send one event as the service would.
    pub fn send(&self, event: Value) {
        let _ = self.out.send(Some(event));
    }

    /// Drop the connection, as a network that goes away does.
    pub fn drop_connection(&self) {
        let _ = self.out.send(None);
    }

    fn next_item(&self) -> String {
        format!("item_{}", self.items.fetch_add(1, Ordering::SeqCst))
    }

    // ── The person and the model, as each service reports them ────────────

    /// The person starts to speak (Realtime says so; the others do not).
    pub fn speech_started(&self) {
        if self.speaks == Speaks::Realtime {
            self.send(json!({ "type": "input_audio_buffer.speech_started", "audio_start_ms": 0, "item_id": "user" }));
        }
    }

    /// The person says something whose words are not recognised yet
    /// (Realtime): the transcript often comes after the answer has begun.
    pub fn user_speaks(&self) -> String {
        let item = self.next_item();
        self.send(json!({ "type": "input_audio_buffer.speech_started", "audio_start_ms": 0, "item_id": item }));
        self.send(json!({ "type": "input_audio_buffer.speech_stopped", "audio_end_ms": 900, "item_id": item }));
        item
    }

    /// The words of something said earlier arrive.
    pub fn recognises(&self, item: &str, text: &str) {
        self.send(json!({
            "type": "conversation.item.input_audio_transcription.completed",
            "item_id": item, "content_index": 0, "transcript": text,
        }));
    }

    /// Whether the model would answer by itself when the person stops
    /// speaking, as the Selu last set it (Realtime).
    pub async fn answers_by_itself(&self) -> bool {
        self.received
            .lock()
            .await
            .iter()
            .rev()
            .find_map(|event| {
                (event["type"] == "session.update")
                    .then(|| {
                        event["session"]["audio"]["input"]["turn_detection"]["create_response"]
                            .as_bool()
                    })
                    .flatten()
            })
            .unwrap_or(true)
    }

    /// A whole answer of `tenths` tenths of a second of sound (Realtime):
    /// it arrives at once, as sound does, and takes that long to play.
    pub fn selu_says_at_length(&self, text: &str, tenths: usize) -> String {
        let item = self.next_item();
        let audio = STANDARD.encode(tenth_of_a_second());
        self.send(json!({ "type": "response.created", "response": { "id": "resp" } }));
        for _ in 0..tenths {
            self.send(json!({
                "type": "response.output_audio.delta", "item_id": item,
                "output_index": 0, "content_index": 0, "delta": audio,
            }));
        }
        self.send(json!({
            "type": "response.output_audio_transcript.done", "item_id": item,
            "output_index": 0, "content_index": 0, "transcript": text,
        }));
        self.send(realtime_done());
        item
    }

    /// The person says something and it is recognised.
    pub async fn user_says(&self, text: &str) {
        match self.speaks {
            Speaks::Realtime => {
                let item = self.next_item();
                self.send(json!({ "type": "input_audio_buffer.speech_started", "audio_start_ms": 0, "item_id": item }));
                self.send(json!({ "type": "input_audio_buffer.speech_stopped", "audio_end_ms": 900, "item_id": item }));
                self.send(json!({
                    "type": "conversation.item.input_audio_transcription.completed",
                    "item_id": item, "content_index": 0, "transcript": text,
                }));
            }
            // Pieces, with no word of where an utterance begins or ends.
            Speaks::Live => {
                for piece in text.split_inclusive(' ') {
                    self.send(json!({ "type": "session.input_transcript.delta", "delta": piece }));
                }
            }
            Speaks::NovaSonic => {
                let id = self.next_item();
                self.nova_text(&id, "USER", "FINAL", text).await;
            }
        }
    }

    /// The model says something: audio and what it said. For Nova Sonic
    /// this is also the voice in front as the real service was on
    /// 2026-12-22: it answers by itself, without the call it is made to
    /// make, in the order the service sends an answer — what it is about
    /// to say, the sound, what it said.
    pub async fn selu_says(&self, text: &str) -> String {
        let item = self.next_item();
        let audio = STANDARD.encode(tenth_of_a_second());
        match self.speaks {
            Speaks::Realtime => {
                self.send(json!({ "type": "response.created", "response": { "id": "resp" } }));
                self.send(json!({
                    "type": "response.output_audio.delta", "item_id": item,
                    "output_index": 0, "content_index": 0, "delta": audio,
                }));
                self.send(json!({
                    "type": "response.output_audio_transcript.done", "item_id": item,
                    "output_index": 0, "content_index": 0, "transcript": text,
                }));
                self.send(realtime_done());
            }
            Speaks::Live => {
                self.send(json!({ "type": "session.output_audio.delta", "delta": audio }));
                self.send(json!({ "type": "session.output_transcript.delta", "delta": text }));
            }
            Speaks::NovaSonic => {
                let prompt = self.prompt.lock().await.clone();
                self.send(json!({ "event": { "completionStart": { "promptName": prompt } } }));
                // What it is about to say comes before the sound of it.
                let planned = self.next_item();
                self.nova_text(&planned, "ASSISTANT", "SPECULATIVE", text)
                    .await;
                let spoken = self.next_item();
                self.send(json!({ "event": { "contentStart": {
                    "promptName": prompt, "contentId": spoken, "type": "AUDIO", "role": "ASSISTANT",
                }}}));
                self.send(json!({ "event": { "audioOutput": {
                    "promptName": prompt, "contentId": spoken, "content": audio,
                }}}));
                self.send(json!({ "event": { "contentEnd": {
                    "promptName": prompt, "contentId": spoken, "type": "AUDIO", "stopReason": "END_TURN",
                }}}));
                self.nova_text(&item, "ASSISTANT", "FINAL", text).await;
                self.send(json!({ "event": { "usageEvent": { "details": { "total": {
                    "input": { "speechTokens": 120, "textTokens": 900 },
                    "output": { "speechTokens": 80, "textTokens": 20 },
                }}}}}));
                self.send(json!({ "event": { "completionEnd": { "promptName": prompt, "stopReason": "END_TURN" } } }));
            }
        }
        item
    }

    // One answer of the model, piece by piece: it may say something and
    // ask for several tools before it is over.

    /// The model begins an answer.
    pub async fn begins_answer(&self) {
        match self.speaks {
            Speaks::Realtime => {
                self.send(json!({ "type": "response.created", "response": { "id": "resp" } }));
            }
            Speaks::NovaSonic => {
                let prompt = self.prompt.lock().await.clone();
                self.send(json!({ "event": { "completionStart": { "promptName": prompt } } }));
            }
            Speaks::Live => panic!("the Live voice answers in no such pieces"),
        }
    }

    /// Inside an answer: the model says something.
    pub async fn says_in_answer(&self, text: &str) {
        let item = self.next_item();
        let audio = STANDARD.encode(tenth_of_a_second());
        match self.speaks {
            Speaks::Realtime => {
                self.send(json!({
                    "type": "response.output_audio.delta", "item_id": item,
                    "output_index": 0, "content_index": 0, "delta": audio,
                }));
                self.send(json!({
                    "type": "response.output_audio_transcript.done", "item_id": item,
                    "output_index": 0, "content_index": 0, "transcript": text,
                }));
            }
            Speaks::NovaSonic => {
                let prompt = self.prompt.lock().await.clone();
                let planned = self.next_item();
                self.nova_text(&planned, "ASSISTANT", "SPECULATIVE", text)
                    .await;
                let spoken = self.next_item();
                self.send(json!({ "event": { "contentStart": {
                    "promptName": prompt, "contentId": spoken, "type": "AUDIO", "role": "ASSISTANT",
                }}}));
                self.send(json!({ "event": { "audioOutput": {
                    "promptName": prompt, "contentId": spoken, "content": audio,
                }}}));
                self.send(json!({ "event": { "contentEnd": {
                    "promptName": prompt, "contentId": spoken, "type": "AUDIO", "stopReason": "END_TURN",
                }}}));
                self.nova_text(&item, "ASSISTANT", "FINAL", text).await;
            }
            Speaks::Live => panic!("the Live voice answers in no such pieces"),
        }
    }

    /// Inside an answer: the model asks for a tool.
    pub async fn calls_in_answer(&self, call_id: &str, name: &str, arguments: Value) {
        match self.speaks {
            Speaks::Realtime => self.send(json!({
                "type": "response.function_call_arguments.done", "item_id": self.next_item(),
                "output_index": 0, "call_id": call_id, "name": name,
                "arguments": arguments.to_string(),
            })),
            // Nova Sonic's tool block stands by itself.
            _ => self.calls_tool(call_id, name, arguments).await,
        }
    }

    /// The answer is over.
    pub async fn ends_answer(&self) {
        match self.speaks {
            Speaks::Realtime => self.send(realtime_done()),
            Speaks::NovaSonic => {
                let prompt = self.prompt.lock().await.clone();
                self.send(json!({ "event": { "completionEnd": { "promptName": prompt, "stopReason": "END_TURN" } } }));
            }
            Speaks::Live => panic!("the Live voice answers in no such pieces"),
        }
    }

    /// The model starts to speak and is not finished: audio without an end.
    pub fn selu_starts_speaking(&self) -> String {
        let item = self.next_item();
        let audio = STANDARD.encode(tenth_of_a_second());
        match self.speaks {
            Speaks::Realtime => {
                self.send(json!({ "type": "response.created", "response": { "id": "resp" } }));
                self.send(json!({
                    "type": "response.output_audio.delta", "item_id": item,
                    "output_index": 0, "content_index": 0, "delta": audio,
                }));
            }
            Speaks::Live => {
                self.send(json!({ "type": "session.output_audio.delta", "delta": audio }));
            }
            Speaks::NovaSonic => {}
        }
        item
    }

    /// The model asks for a tool.
    pub async fn calls_tool(&self, call_id: &str, name: &str, arguments: Value) {
        match self.speaks {
            Speaks::Realtime => {
                self.send(json!({ "type": "response.created", "response": { "id": "resp" } }));
                self.send(json!({
                    "type": "response.function_call_arguments.done", "item_id": self.next_item(),
                    "output_index": 0, "call_id": call_id, "name": name,
                    "arguments": arguments.to_string(),
                }));
                self.send(realtime_done());
            }
            Speaks::NovaSonic => {
                let prompt = self.prompt.lock().await.clone();
                let id = self.next_item();
                self.send(json!({ "event": { "contentStart": {
                    "promptName": prompt, "contentId": id, "type": "TOOL", "role": "TOOL",
                }}}));
                self.send(json!({ "event": { "toolUse": {
                    "promptName": prompt, "contentId": id, "toolName": name,
                    "toolUseId": call_id, "content": arguments.to_string(),
                }}}));
                self.send(json!({ "event": { "contentEnd": {
                    "promptName": prompt, "contentId": id, "type": "TOOL", "stopReason": "TOOL_USE",
                }}}));
            }
            Speaks::Live => panic!("the Live voice has no tools"),
        }
    }

    /// The voice in front hands the thinking over (Live).
    pub fn delegates(&self, id: &str) {
        self.send(json!({
            "type": "session.delegation.created",
            "delegation": { "id": id, "target": "client" },
        }));
    }

    async fn nova_text(&self, id: &str, role: &str, stage: &str, text: &str) {
        let prompt = self.prompt.lock().await.clone();
        self.send(json!({ "event": { "contentStart": {
            "promptName": prompt, "contentId": id, "type": "TEXT", "role": role,
            "additionalModelFields": json!({ "generationStage": stage }).to_string(),
        }}}));
        self.send(json!({ "event": { "textOutput": {
            "promptName": prompt, "contentId": id, "content": text,
        }}}));
        self.send(json!({ "event": { "contentEnd": {
            "promptName": prompt, "contentId": id, "type": "TEXT", "stopReason": "PARTIAL_TURN",
        }}}));
    }

    /// Nova Sonic ends the stream with an error of this name.
    pub fn nova_exception(&self, kind: &str, message: &str) {
        self.send(json!({ "__exception": { "type": kind, "message": message } }));
    }

    /// The person talked over the model (Nova Sonic's own mark).
    pub async fn nova_interrupted(&self) {
        let id = self.next_item();
        self.nova_text(&id, "ASSISTANT", "FINAL", "{ \"interrupted\" : true }")
            .await;
    }
}

fn realtime_done() -> Value {
    json!({
        "type": "response.done",
        "response": { "id": "resp", "status": "completed", "usage": {
            "total_tokens": 1120, "input_tokens": 1000, "output_tokens": 120,
            "input_token_details": { "text_tokens": 800, "audio_tokens": 200, "cached_tokens": 600 },
            "output_token_details": { "text_tokens": 20, "audio_tokens": 100 },
        }}
    })
}

/// The name an event goes by: its `type`, or for Nova Sonic the one key
/// under `event`.
fn event_kind(speaks: Speaks, event: &Value) -> String {
    match speaks {
        Speaks::NovaSonic => event["event"]
            .as_object()
            .and_then(|object| object.keys().next().cloned())
            .unwrap_or_default(),
        _ => event["type"].as_str().unwrap_or_default().to_string(),
    }
}

/// A voice service that is not one.
pub struct FakeVoice {
    /// `ws://127.0.0.1:<port>` or `http://127.0.0.1:<port>`.
    pub address: String,
    conns: Arc<Mutex<Vec<Arc<Conn>>>>,
    /// How many of the next connections are refused.
    refuse: Arc<AtomicUsize>,
    /// How long the service says it keeps a session, in seconds.
    lifetime: Arc<AtomicUsize>,
    /// What the next connection is answered with instead of being opened:
    /// status, the error's name, the body.
    answer: Arc<std::sync::Mutex<Option<(u16, String, String)>>>,
}

impl FakeVoice {
    pub async fn start(speaks: Speaks) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the fake voice service");
        let port = listener.local_addr().expect("local address").port();
        let fake = Self {
            address: match speaks {
                Speaks::NovaSonic => format!("http://127.0.0.1:{port}"),
                _ => format!("ws://127.0.0.1:{port}"),
            },
            conns: Arc::default(),
            refuse: Arc::default(),
            lifetime: Arc::new(AtomicUsize::new(3600)),
            answer: Arc::default(),
        };
        let (conns, refuse, lifetime, answer) = (
            fake.conns.clone(),
            fake.refuse.clone(),
            fake.lifetime.clone(),
            fake.answer.clone(),
        );
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                if refuse
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                        left.checked_sub(1)
                    })
                    .is_ok()
                {
                    drop(stream);
                    continue;
                }
                let (conns, lifetime) = (conns.clone(), lifetime.load(Ordering::SeqCst));
                let answer = answer.lock().unwrap().take();
                tokio::spawn(async move {
                    match speaks {
                        Speaks::NovaSonic => serve_h2(stream, conns, answer).await,
                        _ => serve_ws(stream, speaks, conns, lifetime, answer).await,
                    }
                });
            }
        });
        fake
    }

    pub fn refuse_next(&self, connections: usize) {
        self.refuse.store(connections, Ordering::SeqCst);
    }

    /// The next connection is not opened but answered like this, the way
    /// the real service turns one down.
    pub fn answer_next(&self, status: u16, kind: &str, body: &str) {
        *self.answer.lock().unwrap() = Some((status, kind.to_string(), body.to_string()));
    }

    /// From now on a session is kept this long.
    pub fn sessions_last(&self, seconds: usize) {
        self.lifetime.store(seconds, Ordering::SeqCst);
    }

    /// How many connections the Selu has opened so far.
    pub async fn opened(&self) -> usize {
        self.conns.lock().await.len()
    }

    /// The connection the Selu opened last.
    pub async fn latest(&self) -> Option<Arc<Conn>> {
        self.conns.lock().await.last().cloned()
    }

    /// The `index`-th connection the Selu opened, once it is there.
    pub async fn conn(&self, index: usize) -> Arc<Conn> {
        for _ in 0..500 {
            if let Some(conn) = self.conns.lock().await.get(index) {
                return conn.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the Selu never opened connection {index} to the voice service");
    }
}

/// The text the Selu asks to be said word for word, if this is such a
/// request. Each service is asked in its own way.
fn to_be_said(speaks: Speaks, event: &Value) -> Option<String> {
    match speaks {
        Speaks::Realtime => {
            if event["type"] != "response.create" {
                return None;
            }
            let instructions = event["response"]["instructions"].as_str()?;
            Some(instructions.split_once("\n\n")?.1.to_string())
        }
        Speaks::Live => match event["type"].as_str()? {
            "session.commentary.append" => Some(event["content"].as_str()?.to_string()),
            "session.instructions.append" => {
                let content = event["content"].as_str()?;
                let said = content.split_once("<say>")?.1.split_once("</say>")?.0;
                Some(said.to_string())
            }
            _ => None,
        },
        Speaks::NovaSonic => {
            // A voice in front says what its hand-over came back with.
            if let Some(result) = event["event"]["toolResult"]["content"].as_str() {
                let result: Value = serde_json::from_str(result).ok()?;
                return result["say"]
                    .as_str()
                    .filter(|say| !say.is_empty())
                    .map(str::to_string);
            }
            // … and a text it is given beside the audio with words to say.
            let content = event["event"]["textInput"]["content"].as_str()?;
            let said = content
                .split_once("Then wait for their answer: ")
                .or_else(|| content.split_once("until you are given the answer: "))?;
            Some(said.1.to_string())
        }
    }
}

async fn serve_ws(
    stream: tokio::net::TcpStream,
    speaks: Speaks,
    conns: Arc<Mutex<Vec<Arc<Conn>>>>,
    lifetime: usize,
    answer: Option<(u16, String, String)>,
) {
    let mut path = String::new();
    let mut authorization = None;
    let accepted = tokio_tungstenite::accept_hdr_async(
        stream,
        |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
            if let Some((status, _, body)) = &answer {
                return Err(hyper::Response::builder()
                    .status(*status)
                    .header("content-type", "application/json")
                    .body(Some(body.clone()))
                    .expect("a refusal"));
            }
            path = request
                .uri()
                .path_and_query()
                .map(|path| path.to_string())
                .unwrap_or_default();
            authorization = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            Ok(response)
        },
    )
    .await;
    let Ok(socket) = accepted else { return };
    let (mut sink, mut stream) = socket.split();
    let (out, mut outgoing) = mpsc::unbounded_channel::<Option<Value>>();
    let conn = Arc::new(Conn {
        path,
        authorization,
        speaks,
        received: Mutex::default(),
        audio_bytes: AtomicUsize::new(0),
        signed_frames: AtomicUsize::new(0),
        bad_frames: AtomicUsize::new(0),
        ended_signed: Default::default(),
        heard: Default::default(),
        out,
        closed: Default::default(),
        items: AtomicUsize::new(0),
        prompt: Mutex::default(),
        silent: Default::default(),
    });
    conns.lock().await.push(conn.clone());
    let session = || json!({ "id": "sess_fake", "expires_at": chrono::Utc::now().timestamp() + lifetime as i64 });
    if speaks == Speaks::Realtime {
        conn.send(json!({ "type": "session.created", "session": session() }));
    }
    loop {
        tokio::select! {
            sent = outgoing.recv() => match sent {
                Some(Some(event)) => {
                    if sink.send(Message::text(event.to_string())).await.is_err() {
                        break;
                    }
                }
                // Gone without a goodbye.
                Some(None) | None => break,
            },
            received = stream.next() => {
                let Some(Ok(Message::Text(text))) = received else { break };
                let Ok(event) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                let kind = event["type"].as_str().unwrap_or_default().to_string();
                match kind.as_str() {
                    "input_audio_buffer.append" | "session.input_audio.append" => {
                        let audio = STANDARD
                            .decode(event["audio"].as_str().unwrap_or_default())
                            .unwrap_or_default();
                        conn.hear(&audio);
                        continue;
                    }
                    "session.update" => conn.send(json!({ "type": "session.updated", "session": session() })),
                    "session.start" => conn.send(json!({ "type": "session.started", "session": session() })),
                    "session.close" => {
                        conn.send(json!({ "type": "session.closed", "reason": "client_closed" }));
                    }
                    _ => {}
                }
                let said = to_be_said(speaks, &event);
                conn.received.lock().await.push(event);
                if let Some(said) = said {
                    conn.selu_says(&said).await;
                }
            }
        }
    }
    conn.closed.store(true, Ordering::SeqCst);
}

fn framed(event: &Value) -> Bytes {
    if let Some(exception) = event.get("__exception") {
        let payload = json!({ "message": exception["message"] }).to_string();
        let message = Frame::new(Bytes::from(payload))
            .add_header(Header::new(
                ":message-type",
                HeaderValue::String("exception".into()),
            ))
            .add_header(Header::new(
                ":exception-type",
                HeaderValue::String(
                    exception["type"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string()
                        .into(),
                ),
            ));
        let mut buffer = BytesMut::new();
        write_message_to(&message, &mut buffer).expect("frame an exception");
        return buffer.freeze();
    }
    let payload = json!({ "bytes": STANDARD.encode(event.to_string()) }).to_string();
    let message = Frame::new(Bytes::from(payload))
        .add_header(Header::new(
            ":message-type",
            HeaderValue::String("event".into()),
        ))
        .add_header(Header::new(
            ":event-type",
            HeaderValue::String("chunk".into()),
        ));
    let mut buffer = BytesMut::new();
    write_message_to(&message, &mut buffer).expect("frame an event");
    buffer.freeze()
}

/// Nova Sonic: one HTTP/2 request whose body is the Selu's events and
/// whose response is the service's, both as event-stream frames.
async fn serve_h2(
    stream: tokio::net::TcpStream,
    conns: Arc<Mutex<Vec<Arc<Conn>>>>,
    answer: Option<(u16, String, String)>,
) {
    use http_body_util::{BodyExt, StreamBody};
    use hyper::body::{Frame as BodyFrame, Incoming};
    use hyper_util::rt::{TokioExecutor, TokioIo};

    type Body = http_body_util::Either<
        http_body_util::Full<Bytes>,
        StreamBody<
            futures::stream::BoxStream<'static, Result<BodyFrame<Bytes>, std::convert::Infallible>>,
        >,
    >;
    let refusal = |status: u16, kind: &str, body: String| {
        Ok::<_, std::convert::Infallible>(
            hyper::Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .header("x-amzn-errortype", kind)
                .body(Body::Left(http_body_util::Full::new(Bytes::from(body))))
                .expect("a refusal"),
        )
    };

    let service = hyper::service::service_fn(move |request: hyper::Request<Incoming>| {
        let conns = conns.clone();
        let answer = answer.clone();
        async move {
            if let Some((status, kind, body)) = answer {
                return refusal(status, &kind, body);
            }
            // AWS does not take a Bedrock key on this operation, and takes
            // nothing that is not signed.
            let signed = request
                .headers()
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(read_authorization);
            let Some(mut chain) = signed.and_then(Chain::new) else {
                return refusal(
                    403,
                    "AccessDeniedException",
                    json!({ "message": "Authentication failed: this operation needs a signed request." })
                        .to_string(),
                );
            };
            let (out, outgoing) = mpsc::unbounded_channel::<Option<Value>>();
            let conn = Arc::new(Conn {
                path: request.uri().path().to_string(),
                authorization: request
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string),
                speaks: Speaks::NovaSonic,
                received: Mutex::default(),
                audio_bytes: AtomicUsize::new(0),
                signed_frames: AtomicUsize::new(0),
                bad_frames: AtomicUsize::new(0),
                ended_signed: Default::default(),
                heard: Default::default(),
                out,
                closed: Default::default(),
                items: AtomicUsize::new(0),
                prompt: Mutex::default(),
                silent: Default::default(),
            });
            conns.lock().await.push(conn.clone());

            // What the Selu sends.
            let mut body = request.into_body();
            let reading = conn.clone();
            tokio::spawn(async move {
                let mut decoder = MessageFrameDecoder::new();
                let mut buffer = BytesMut::new();
                while let Some(Ok(frame)) = body.frame().await {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    buffer.extend_from_slice(&data);
                    while let Ok(DecodedFrame::Complete(outer)) = decoder.decode_frame(&mut buffer)
                    {
                        // Every frame comes wrapped in its signature.
                        if !chain.accepts(&outer) {
                            reading.bad_frames.fetch_add(1, Ordering::SeqCst);
                            continue;
                        }
                        reading.signed_frames.fetch_add(1, Ordering::SeqCst);
                        if outer.payload().is_empty() {
                            reading.ended_signed.store(true, Ordering::SeqCst);
                            continue;
                        }
                        let mut inner = BytesMut::from(outer.payload().as_ref());
                        let Ok(DecodedFrame::Complete(message)) =
                            MessageFrameDecoder::new().decode_frame(&mut inner)
                        else {
                            reading.bad_frames.fetch_add(1, Ordering::SeqCst);
                            continue;
                        };
                        let event = serde_json::from_slice::<Value>(message.payload().as_ref())
                            .ok()
                            .and_then(|payload| STANDARD.decode(payload["bytes"].as_str()?).ok())
                            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
                        let Some(event) = event else { continue };
                        let inner = &event["event"];
                        if let Some(audio) = inner.get("audioInput") {
                            let audio = STANDARD
                                .decode(audio["content"].as_str().unwrap_or_default())
                                .unwrap_or_default();
                            reading.hear(&audio);
                            continue;
                        }
                        if let Some(name) = inner["promptStart"]["promptName"].as_str() {
                            *reading.prompt.lock().await = name.to_string();
                        }
                        let ended = inner.get("sessionEnd").is_some();
                        let said = to_be_said(Speaks::NovaSonic, &event);
                        reading.received.lock().await.push(event);
                        if let Some(said) = said {
                            if !reading.silent.load(Ordering::SeqCst) {
                                reading.selu_says(&said).await;
                            }
                        }
                        if ended {
                            // The signed end of the stream follows.
                            continue;
                        }
                    }
                }
                reading.drop_connection();
                reading.closed.store(true, Ordering::SeqCst);
            });

            let frames = tokio_stream::wrappers::UnboundedReceiverStream::new(outgoing)
                .take_while(|event| futures::future::ready(event.is_some()))
                .map(|event| {
                    Ok::<_, std::convert::Infallible>(BodyFrame::data(framed(
                        &event.unwrap_or_default(),
                    )))
                })
                .boxed();
            Ok::<_, std::convert::Infallible>(
                hyper::Response::builder()
                    .status(200)
                    .header("content-type", "application/vnd.amazon.eventstream")
                    .body(Body::Right(StreamBody::new(frames)))
                    .expect("a response"),
            )
        }
    });
    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}
