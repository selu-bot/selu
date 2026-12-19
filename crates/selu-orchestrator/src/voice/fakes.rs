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

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder, write_message_to};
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
    /// The microphone's sound as the Selu passed it on, when it is kept.
    heard: std::sync::Mutex<Option<Vec<u8>>>,
    out: mpsc::UnboundedSender<Option<Value>>,
    closed: std::sync::atomic::AtomicBool,
    items: AtomicUsize,
    /// The names the Selu gave its prompt and its audio (Nova Sonic).
    prompt: Mutex<String>,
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

    /// The model says something: audio and what it said.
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
        };
        let (conns, refuse, lifetime) = (
            fake.conns.clone(),
            fake.refuse.clone(),
            fake.lifetime.clone(),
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
                tokio::spawn(async move {
                    match speaks {
                        Speaks::NovaSonic => serve_h2(stream, conns).await,
                        _ => serve_ws(stream, speaks, conns, lifetime).await,
                    }
                });
            }
        });
        fake
    }

    pub fn refuse_next(&self, connections: usize) {
        self.refuse.store(connections, Ordering::SeqCst);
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
            let content = event["event"]["textInput"]["content"].as_str()?;
            Some(
                content
                    .split_once("Then wait for their answer: ")?
                    .1
                    .to_string(),
            )
        }
    }
}

async fn serve_ws(
    stream: tokio::net::TcpStream,
    speaks: Speaks,
    conns: Arc<Mutex<Vec<Arc<Conn>>>>,
    lifetime: usize,
) {
    let mut path = String::new();
    let mut authorization = None;
    let accepted = tokio_tungstenite::accept_hdr_async(
        stream,
        |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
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
        heard: Default::default(),
        out,
        closed: Default::default(),
        items: AtomicUsize::new(0),
        prompt: Mutex::default(),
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
async fn serve_h2(stream: tokio::net::TcpStream, conns: Arc<Mutex<Vec<Arc<Conn>>>>) {
    use http_body_util::{BodyExt, StreamBody};
    use hyper::body::{Frame as BodyFrame, Incoming};
    use hyper_util::rt::{TokioExecutor, TokioIo};

    let service = hyper::service::service_fn(move |request: hyper::Request<Incoming>| {
        let conns = conns.clone();
        async move {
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
                heard: Default::default(),
                out,
                closed: Default::default(),
                items: AtomicUsize::new(0),
                prompt: Mutex::default(),
            });
            conns.lock().await.push(conn.clone());

            // What the Selu sends.
            let mut body = request.into_body();
            let reading = conn.clone();
            tokio::spawn(async move {
                let mut decoder = MessageFrameDecoder::new();
                let mut buffer = BytesMut::new();
                'body: while let Some(Ok(frame)) = body.frame().await {
                    let Ok(data) = frame.into_data() else {
                        continue;
                    };
                    buffer.extend_from_slice(&data);
                    while let Ok(DecodedFrame::Complete(message)) =
                        decoder.decode_frame(&mut buffer)
                    {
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
                            reading.selu_says(&said).await;
                        }
                        if ended {
                            reading.drop_connection();
                            break 'body;
                        }
                    }
                }
                reading.closed.store(true, Ordering::SeqCst);
            });

            let frames = tokio_stream::wrappers::UnboundedReceiverStream::new(outgoing)
                .take_while(|event| futures::future::ready(event.is_some()))
                .map(|event| {
                    Ok::<_, std::convert::Infallible>(BodyFrame::data(framed(
                        &event.unwrap_or_default(),
                    )))
                });
            Ok::<_, std::convert::Infallible>(
                hyper::Response::builder()
                    .status(200)
                    .header("content-type", "application/vnd.amazon.eventstream")
                    .body(StreamBody::new(frames))
                    .expect("a response"),
            )
        }
    });
    let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
        .serve_connection(TokioIo::new(stream), service)
        .await;
}
