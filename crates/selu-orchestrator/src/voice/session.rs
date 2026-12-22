//! One voice conversation: a client on one side, a voice service on the
//! other, and the Selu in between.
//!
//! The session is a single task. It relays the microphone to the service
//! and the service's voice to the client, writes down what was said, and
//! does on the server everything that has consequences: tool calls go
//! through the same policy check as a written turn, and a yes is only ever
//! taken from the person's own recognised words — never from what the
//! voice model says.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::agents::engine::{self, ChannelKind, TurnExtras, TurnOutput, VoiceDesk};
use crate::agents::noticed::RunTrail;
use crate::llm::provider::{ChatMessage, ToolCall, ToolSpec};
use crate::llm::tool_loop::{APPROVAL_ID_ARGUMENT, StopSignal, ToolDispatchResult};
use crate::proactive::deliberate::{FENCE_CLOSE, FENCE_OPEN, defuse};
use crate::services::conversations::{self, ConversationEvent};
use crate::services::runs::{self, RunInput, RunMode, RunRequest, RunStatus, RunTrigger, RunWatch};
use crate::state::AppState;

use super::consent::{self, Answer};
use super::link::{self, Down, Earlier, Link, Setup, Up, Used};
use super::settings::{self, Kind, VoiceSettings};
use super::spoken::SpeechChunker;
use super::{SAMPLE_RATE, Timing, prompt, say, usage};

/// What a client sends.
#[derive(Debug, Clone, PartialEq)]
pub enum FromClient {
    /// The microphone: 16-bit PCM, mono, 24 kHz.
    Audio(Bytes),
    /// The person wants the Selu to stop: what it says, and what it does.
    Interrupt,
    /// The client stopped playing `item_id` after this much of it.
    Cleared { item_id: String, played_ms: u64 },
    /// The microphone was muted or opened again. Nothing is sent while
    /// it is muted; the session only needs to know for its own clocks.
    Muted(bool),
    /// The person ended the conversation.
    End,
}

/// What a client gets.
#[derive(Debug, Clone, PartialEq)]
pub enum ToClient {
    /// The Selu's voice: 16-bit PCM, mono, 24 kHz.
    Audio(Bytes),
    /// One event, as JSON with a `type`.
    Event(Value),
}

/// Whose conversation is spoken in. The caller has made sure the
/// conversation belongs to the person.
#[derive(Debug, Clone)]
pub struct Who {
    pub user_id: String,
    pub thread_id: String,
    pub pipe_id: String,
}

const CONVERSATION_SEARCH: &str = "conversation_search";
const PUT_IN_CHAT: &str = "put_in_chat";
/// Risks a spoken yes is enough for. Anything else needs a tap.
const SPOKEN_YES_UP_TO: &[&str] = &["own", "read", "personal_detail", "write", "external"];
/// Earlier messages a voice front is given.
const FRONT_HISTORY_MESSAGES: usize = 40;
const FRONT_HISTORY_CHARS: usize = 10_000;

fn event(kind: &str, mut body: Value) -> ToClient {
    body["type"] = json!(kind);
    ToClient::Event(body)
}

/// The tools only a spoken conversation has.
fn own_tools() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: CONVERSATION_SEARCH.to_string(),
            description: "Look up what was said earlier in this conversation, beyond what you \
                          remember. Give a few words to look for."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "query": { "type": "string", "description": "Words to look for." } },
                "required": ["query"]
            }),
        },
        ToolSpec {
            name: PUT_IN_CHAT.to_string(),
            description: "Write something into the conversation for the user to read: a table, \
                          a list, code, a link, an address — anything that is for the eye. Say \
                          one short sentence that it is there; do not read it out."
                .to_string(),
            parameters: json!({
                "type": "object",
                "properties": { "content": { "type": "string", "description": "The text, as Markdown." } },
                "required": ["content"]
            }),
        },
    ]
}

/// A call the voice model made.
#[derive(Debug, Clone)]
struct Call {
    call_id: String,
    name: String,
    arguments: Value,
    trail: RunTrail,
}

enum Inner {
    /// A call was carried out, or has to be asked for.
    ToolDone {
        link_no: u64,
        call: Call,
        result: Result<ToolDispatchResult>,
        /// The person said yes to this call before.
        after_yes: bool,
    },
    /// The Selu's own turn is over (voice front).
    RunEnded {
        run_id: String,
        output: Result<TurnOutput>,
    },
}

enum Phase {
    /// The question is being said.
    Saying {
        since: Instant,
        first_audio: Option<Instant>,
        audio_ms: u64,
        last_audio: Option<Instant>,
        /// The service said it finished speaking.
        done: bool,
        /// The person spoke while it was being said.
        cut: bool,
    },
    /// The question was said; the person's next words are the answer.
    Listening {
        since: Instant,
        until: Instant,
        words: String,
        last_word: Option<Instant>,
    },
    /// Only a tap answers this one.
    Tap { until: Instant },
    /// The answer is recorded; what follows from it is under way.
    Deciding,
}

struct Asking {
    approval_id: String,
    risk: String,
    question: String,
    call: Option<Call>,
    receiver: Option<oneshot::Receiver<bool>>,
    phase: Phase,
    asked_again: u8,
    /// How often the question was given to the voice to say and its words
    /// have not come back yet. Those words are the question, not a reply.
    sayings: u8,
}

impl Asking {
    fn spoken_yes(&self) -> bool {
        SPOKEN_YES_UP_TO.contains(&self.risk.as_str())
    }
}

#[derive(Default)]
struct Exchange {
    run: Option<(String, RunTrail)>,
    artifacts_before: HashSet<String>,
    user_text: String,
    reply: String,
    tool_messages: Vec<ChatMessage>,
    /// Calls being carried out right now.
    open_calls: usize,
    /// Tools have answered and the model has not been asked to go on yet.
    /// It is asked once, when the answer that called them is over and
    /// every one of them has answered.
    owes_answer: bool,
    /// The model is going on from what the tools answered; what it says
    /// next belongs to this exchange.
    awaiting_answer: bool,
    /// Since when it has been asked to. A model that never goes on is not
    /// waited for for ever.
    awaiting_since: Option<Instant>,
    /// When the piece of the reply that was said last began.
    said_at: Option<String>,
    /// Where that piece begins in `reply`, and the service's name for it.
    last_piece: Option<(String, usize)>,
    /// What tools answered, kept until all of them have (a service whose
    /// model goes on by itself would answer from the first ones).
    held_results: Vec<(u64, Call, String)>,
}

struct FrontRun {
    run_id: String,
    delegation_id: Option<String>,
    chunker: SpeechChunker,
    /// What there is to say of the answer so far, for a voice that is
    /// given it whole.
    whole: String,
    stop: StopSignal,
    /// What the person said while it ran.
    over: String,
    stopping: bool,
    /// When it was begun.
    since: Instant,
    /// How often it said what it is doing: once for thinking, and again
    /// for each thing it looks at.
    progress: u32,
    /// The voice has been given the line that this takes a moment.
    bridged: bool,
}

struct Session {
    state: AppState,
    who: Who,
    id: String,
    settings: VoiceSettings,
    kind: Kind,
    voice: String,
    language: String,
    timing: Timing,
    silence: Duration,
    to_client: mpsc::Sender<ToClient>,
    desk: Arc<VoiceDesk>,
    /// What the voice model has read, for the whole conversation.
    trail: RunTrail,
    link: Link,
    link_no: u64,
    connected: Instant,
    lifetime: Option<Duration>,
    started: Instant,
    renewals: i64,
    used_done: Used,
    used_link: Used,
    last_activity: Instant,
    /// Until when the client is still playing what was sent to it. Sound
    /// arrives faster than it plays, so the Selu can have "finished" an
    /// answer the person is still listening to.
    playing_until: Option<Instant>,
    last_checkpoint: Instant,
    client_state: &'static str,
    muted: bool,
    /// The line each side is saying, as far as it has got.
    user_line: String,
    selu_line: String,
    /// The piece of speech the client was last sent.
    item: Option<String>,
    last_audio: Option<Instant>,
    user_speaking: bool,
    /// The model is in the middle of an answer.
    responding: bool,
    /// After a tool result this service's model goes on by itself.
    goes_on_by_itself: bool,
    /// Voice front: the answer's final line has been sent; what the voice
    /// still reads of it is not sent as lines any more.
    front_final_sent: bool,
    /// Voice front: the voice hands over through a tool it is made to call
    /// for every turn (Amazon). The person's words are whole when it does,
    /// every hand-over wants an answer, and the answer is given once.
    front_by_tool: bool,
    speech_started: Option<Instant>,
    /// The service says when the person starts to speak.
    sees_speech: bool,
    /// When the person stopped speaking, once per utterance whose words
    /// have not been recognised yet: where those words belong. They often
    /// arrive after the answer to them has begun.
    heard_at: VecDeque<String>,
    /// The piece of speech the line being said belongs to.
    selu_item: Option<String>,
    /// Pieces of speech that were closed when the person spoke: what the
    /// service still says about them is not part of any reply.
    closed_items: HashSet<String>,
    /// How much sound of the current piece the client has been sent.
    item_ms: u64,
    /// How much of a piece the person really heard, as the client said
    /// when it threw the rest away.
    heard_ms: Option<(String, u64)>,
    /// The model is being kept from answering by itself.
    held: bool,
    /// The last time a message of this conversation was given.
    last_stamp: chrono::DateTime<chrono::Utc>,
    /// The time of the newest message this conversation has stored.
    newest_stored: String,
    exchange: Exchange,
    /// Calls being carried out right now, by their id. Each is stored
    /// together with its result, when that is known.
    in_flight: HashMap<String, Call>,
    /// A reply whose question had not been recognised yet when it ended.
    unlearned: Option<(String, Vec<ChatMessage>)>,
    asking: Option<Asking>,
    waiting: VecDeque<Asking>,
    /// The wording of questions, as they were announced.
    questions: HashMap<String, String>,
    inner_tx: mpsc::Sender<Inner>,
    // Voice front.
    heard: String,
    said: String,
    /// When the small talk now collected began, on each side, and when
    /// the voice last added to its part.
    heard_since: Option<String>,
    said_since: Option<String>,
    said_last: Option<Instant>,
    last_words: Option<Instant>,
    delegated: Option<(String, Instant)>,
    run: Option<FrontRun>,
    next_request: Option<(String, String)>,
    ending: Option<(&'static str, bool)>,
}

enum Got {
    Replaced,
    Client(Option<FromClient>),
    Down(Option<Down>),
    Inner(Inner),
    Bus(Result<ConversationEvent, broadcast::error::RecvError>),
    Answer(Option<bool>),
    Tick,
}

async fn answered(asking: &mut Option<Asking>) -> Option<bool> {
    match asking.as_mut().and_then(|asking| asking.receiver.as_mut()) {
        Some(receiver) => receiver.await.ok(),
        None => std::future::pending().await,
    }
}

/// How long a model is waited for after it was asked to go on.
const NO_ANSWER_AFTER: Duration = Duration::from_secs(12);

/// The part of a line the person heard, when `part` of its sound was
/// played: cut at the last whole word before that point.
fn heard_part(line: &str, part: f64) -> String {
    let line = line.trim();
    let keep = (line.chars().count() as f64 * part.clamp(0.0, 1.0)).floor() as usize;
    let cut: String = line.chars().take(keep).collect();
    if cut.chars().count() == line.chars().count() {
        return cut;
    }
    // A word that was begun was not heard.
    let ends_on_word = line
        .chars()
        .nth(keep)
        .is_some_and(|next| next.is_whitespace());
    let cut = if ends_on_word {
        cut.as_str()
    } else {
        cut.rfind(char::is_whitespace).map_or("", |at| &cut[..at])
    };
    let cut = cut.trim_end();
    if cut.is_empty() {
        String::new()
    } else {
        format!("{cut} …")
    }
}

fn stamp_of(time: chrono::DateTime<chrono::Utc>) -> String {
    time.format("%Y-%m-%dT%H:%M:%S%.3f").to_string()
}

fn safety_identifier(user_id: &str) -> String {
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("selu-voice:{user_id}").as_bytes(),
    );
    digest.as_ref()[..16]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Hold one voice conversation until it ends. Everything the client has to
/// know arrives as events, the last of which is `state` with `ended`.
pub async fn run(
    state: AppState,
    who: Who,
    mut from_client: mpsc::Receiver<FromClient>,
    to_client: mpsc::Sender<ToClient>,
) {
    // How a conversation is over: a fatal error first when the voice
    // service is why, then the state `ended`.
    let ended = |reason: &str| -> Vec<ToClient> {
        let (code, said) = match reason {
            "not_available" => (Some("voice.not_configured"), "error"),
            "provider_unreachable" => (Some("voice.provider_unavailable"), "error"),
            "failed" => (Some("voice.unavailable"), "error"),
            "ended" | "client_gone" => (None, "client"),
            other => (None, other),
        };
        let mut events = Vec::new();
        if let Some(code) = code {
            events.push(event("error", json!({ "code": code, "fatal": true })));
        }
        events.push(event(
            "state",
            json!({
                "state": "ended",
                "reason": said,
                "fallback": code.map(|_| settings::ON_DEVICE),
            }),
        ));
        events
    };
    let settings = match settings::load(&state.db).await {
        Ok(settings) if settings.kind != Kind::Off => settings,
        _ => {
            for event in ended("not_available") {
                let _ = to_client.send(event).await;
            }
            return;
        }
    };
    let id = uuid::Uuid::new_v4().to_string();
    let trail = RunTrail::voice(format!("voice-session:{id}"));
    let desk = match VoiceDesk::open(
        &state,
        &who.user_id,
        &who.thread_id,
        &who.pipe_id,
        trail.clone(),
    )
    .await
    {
        Ok(desk) => Arc::new(desk),
        Err(error) => {
            tracing::error!("Could not open a voice conversation: {error:#}");
            for event in ended("failed") {
                let _ = to_client.send(event).await;
            }
            return;
        }
    };
    let voice = settings::voice_of(&state.db, &who.user_id, &settings).await;
    let language = desk.language.clone();
    let timing = state.voice.timing();
    let silence = timing
        .silence
        .unwrap_or(Duration::from_secs(settings.silence_seconds.max(1) as u64));

    let setup = match build_setup(&state, &who, &settings, &voice, &language, &desk).await {
        Ok(setup) => setup,
        Err(error) => {
            tracing::error!("Could not prepare a voice conversation: {error:#}");
            for event in ended("failed") {
                let _ = to_client.send(event).await;
            }
            return;
        }
    };
    let link = match link::connect(&state, &settings.provider_id, setup).await {
        Ok(link) => link,
        Err(error) => {
            tracing::warn!("The voice service could not be reached: {error:#}");
            for event in ended("provider_unreachable") {
                let _ = to_client.send(event).await;
            }
            return;
        }
    };
    if let Err(error) = usage::opened(
        &state.db,
        &usage::Opened {
            id: &id,
            user_id: &who.user_id,
            thread_id: &who.thread_id,
            kind: settings.kind.as_str(),
            provider_id: &settings.provider_id,
            model_id: &settings.model_id,
        },
    )
    .await
    {
        tracing::warn!("Could not record a voice conversation: {error:#}");
    }
    let replaced = state.voice.take(&who.thread_id, &id);
    let mut bus = state.conversation_events.subscribe();
    let (inner_tx, mut inner_rx) = mpsc::channel(64);
    let now = Instant::now();
    let mut session = Session {
        kind: settings.kind,
        sees_speech: settings.kind == Kind::SpeechToSpeech
            && settings.provider_id == settings::OPENAI,
        goes_on_by_itself: settings.provider_id == settings::BEDROCK,
        front_by_tool: settings.kind == Kind::VoiceFront
            && settings.provider_id == settings::BEDROCK,
        state: state.clone(),
        who,
        id,
        settings,
        voice,
        language,
        timing,
        silence,
        to_client,
        desk,
        trail,
        link,
        link_no: 0,
        connected: now,
        lifetime: None,
        started: now,
        renewals: 0,
        used_done: Used::default(),
        used_link: Used::default(),
        last_activity: now,
        playing_until: None,
        last_checkpoint: now,
        client_state: "",
        muted: false,
        user_line: String::new(),
        selu_line: String::new(),
        item: None,
        last_audio: None,
        user_speaking: false,
        responding: false,
        front_final_sent: false,
        speech_started: None,
        heard_at: VecDeque::new(),
        selu_item: None,
        closed_items: HashSet::new(),
        item_ms: 0,
        heard_ms: None,
        held: false,
        last_stamp: chrono::Utc::now(),
        newest_stored: String::new(),
        exchange: Exchange::default(),
        in_flight: HashMap::new(),
        unlearned: None,
        asking: None,
        waiting: VecDeque::new(),
        questions: HashMap::new(),
        inner_tx,
        heard: String::new(),
        said: String::new(),
        heard_since: None,
        said_since: None,
        said_last: None,
        last_words: None,
        delegated: None,
        run: None,
        next_request: None,
        ending: None,
    };
    session
        .tell(event(
            "session.ready",
            json!({
                "session_id": session.id,
                "conversation_id": session.who.thread_id,
                "kind": session.kind.as_str(),
                "voice": session.voice,
                "language": session.language,
                "audio": {
                    "input": { "codec": "pcm16", "sample_rate": SAMPLE_RATE, "channels": 1 },
                    "output": { "codec": "pcm16", "sample_rate": SAMPLE_RATE, "channels": 1 },
                },
                "silence_seconds": session.silence.as_secs(),
            }),
        ))
        .await;
    session.set_state("listening").await;

    let mut tick = tokio::time::interval(session.timing.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while session.ending.is_none() {
        let got = tokio::select! {
            biased;
            _ = replaced.notified() => Got::Replaced,
            client = from_client.recv() => Got::Client(client),
            down = session.link.down.recv() => Got::Down(down),
            Some(inner) = inner_rx.recv() => Got::Inner(inner),
            event = bus.recv() => Got::Bus(event),
            answer = answered(&mut session.asking) => Got::Answer(answer),
            _ = tick.tick() => Got::Tick,
        };
        match got {
            Got::Replaced => session.ending = Some(("replaced", false)),
            Got::Client(None) => session.ending = Some(("client_gone", false)),
            Got::Client(Some(message)) => session.on_client(message).await,
            Got::Down(None) => session.lost("connection_lost").await,
            Got::Down(Some(down)) => session.on_down(down).await,
            Got::Inner(inner) => {
                // What was announced before this happened is known first.
                while let Ok(event) = bus.try_recv() {
                    session.on_bus(event).await;
                }
                session.on_inner(inner).await;
            }
            Got::Bus(Ok(event)) => session.on_bus(event).await,
            Got::Bus(Err(_)) => {}
            Got::Answer(answer) => session.on_answer(answer).await,
            Got::Tick => session.on_tick().await,
        }
        session.sync_hold().await;
    }
    let (reason, _) = session.ending.unwrap_or(("ended", false));
    session.finish(reason).await;
    for event in ended(reason) {
        let _ = session.to_client.send(event).await;
    }
}

/// What a connection is opened with, from what is stored right now. A
/// renewed connection is opened the same way: what was said meanwhile is
/// in the conversation by then.
async fn build_setup(
    state: &AppState,
    who: &Who,
    settings: &VoiceSettings,
    voice: &str,
    language: &str,
    desk: &VoiceDesk,
) -> Result<Setup> {
    let (instructions, history, tools) = match settings.kind {
        Kind::VoiceFront => {
            let (persona, _) =
                crate::persona::prompt_parts(&state.db, &who.user_id, language).await;
            let messages = conversations::list_messages(&state.db, &who.thread_id, 120).await?;
            let mut kept: Vec<Earlier> = Vec::new();
            let mut size = 0;
            for message in messages.iter().rev() {
                let role = match message.role.as_str() {
                    "user" => "user",
                    "assistant" => "assistant",
                    _ => continue,
                };
                let text = message.content.trim();
                if text.is_empty() || message.tool_calls.is_some() {
                    continue;
                }
                size += text.chars().count();
                if kept.len() >= FRONT_HISTORY_MESSAGES || size > FRONT_HISTORY_CHARS {
                    break;
                }
                kept.push(Earlier {
                    role,
                    text: text.to_string(),
                });
            }
            kept.reverse();
            while kept.first().is_some_and(|first| first.role != "user") {
                kept.remove(0);
            }
            if settings.provider_id == settings::BEDROCK {
                // This voice only says what it is given. It is told
                // nothing of what was said before: it has no use for it,
                // and could answer from it by itself.
                let told =
                    prompt::voice_front_by_tool(&persona, language, super::nova_sonic::HAND_OVER);
                (told, Vec::new(), Vec::new())
            } else {
                (prompt::voice_front(&persona, language), kept, Vec::new())
            }
        }
        _ => {
            let (selu, toolbox) = desk.prompt_sources();
            let context = crate::agents::context::build(
                &state.db,
                selu,
                toolbox,
                &who.pipe_id,
                &who.thread_id,
                &who.user_id,
                language,
                None,
                false,
                state.proactive.now(),
            )
            .await?;
            let (instructions, history) = prompt::speech_to_speech(&context, language);
            let mut tools = desk.specs().to_vec();
            tools.extend(own_tools());
            (instructions, history, tools)
        }
    };
    Ok(Setup {
        kind: settings.kind,
        model_id: settings.model_id.clone(),
        voice: voice.to_string(),
        language: language.to_string(),
        instructions,
        history,
        tools,
        safety_identifier: safety_identifier(&who.user_id),
    })
}

impl Session {
    async fn tell(&mut self, message: ToClient) {
        if self.to_client.send(message).await.is_err() && self.ending.is_none() {
            self.ending = Some(("client_gone", false));
        }
    }

    async fn up(&mut self, up: Up) {
        // A connection that is gone is noticed where it is read.
        let _ = self.link.up.send(up).await;
    }

    async fn set_state(&mut self, state: &'static str) {
        if self.client_state != state {
            self.client_state = state;
            self.tell(event("state", json!({ "state": state }))).await;
        }
    }

    /// The Selu works on something; `label` says on what, in its words.
    async fn set_working(&mut self, label: &str) {
        self.client_state = "working";
        self.tell(event(
            "state",
            json!({ "state": "working", "label": label }),
        ))
        .await;
    }

    /// A line of what either side says. Without `message_id` it is the
    /// line so far and replaces the one before; with it, the line is
    /// finished and is that stored message.
    async fn transcript(&mut self, role: &str, text: &str, message_id: Option<&str>) {
        if text.trim().is_empty() {
            return;
        }
        self.tell(event(
            "transcript",
            json!({
                "role": role,
                "text": text.trim(),
                "final": message_id.is_some(),
                "message_id": message_id,
            }),
        ))
        .await;
    }

    /// The time now, as messages carry it — and never the same twice:
    /// messages are put in order by it, and two with one time would stand
    /// in an order nobody chose.
    fn stamp(&mut self) -> String {
        let mut now = chrono::Utc::now();
        let least = self.last_stamp + chrono::Duration::milliseconds(1);
        if now < least {
            now = least;
        }
        self.last_stamp = now;
        stamp_of(now)
    }

    fn active(&mut self) {
        self.last_activity = Instant::now();
    }

    fn used(&self) -> Used {
        let mut used = self.used_done;
        used.add(&self.used_link);
        used
    }

    fn s(&self, english: &'static str, german: &'static str) -> &'static str {
        say(&self.language, english, german)
    }

    // ── What is written down ──────────────────────────────────────────────

    /// Store one message of the conversation and tell everyone who has it
    /// open. Returns its id.
    async fn store_message(
        &mut self,
        role: &str,
        content: &str,
        spoken: bool,
        at: Option<String>,
    ) -> Option<String> {
        let content = content.trim();
        if content.is_empty() {
            return None;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let created_at = match at {
            Some(at) => at,
            None => self.stamp(),
        };
        // A time handed in is the time it was said: the message may belong
        // before others that are in the conversation already.
        let said_earlier = created_at < self.newest_stored;
        if !said_earlier {
            self.newest_stored = created_at.clone();
        }
        let stored = sqlx::query!(
            "INSERT INTO messages (id, pipe_id, thread_id, role, content, created_at, spoken) VALUES (?, ?, ?, ?, ?, ?, ?)",
            id,
            self.who.pipe_id,
            self.who.thread_id,
            role,
            content,
            created_at,
            spoken
        )
        .execute(&self.state.db)
        .await;
        if let Err(error) = stored {
            tracing::error!("Could not store what was said: {error}");
            return None;
        }
        let _ = sqlx::query!(
            "UPDATE threads SET started_at = COALESCE(started_at, ?) WHERE id = ? AND user_id = ?",
            created_at,
            self.who.thread_id,
            self.who.user_id
        )
        .execute(&self.state.db)
        .await;
        let message = conversations::ConversationMessage {
            id: id.clone(),
            role: role.to_string(),
            content: content.to_string(),
            // As every other message says it: UTC, with its zone. A time
            // without one is read as local time by a browser.
            created_at: crate::services::timestamps::canonical_utc(&created_at)
                .unwrap_or(created_at),
            tool_calls: None,
            tool_call_id: None,
            attachments: None,
            compacted: false,
            card_id: None,
            spoken,
            about_card_id: None,
            about_card_title: None,
            paused: false,
            failed: false,
        };
        let run_id = self.exchange.run.as_ref().map(|(run_id, _)| run_id.clone());
        let _ = self
            .state
            .conversation_events
            .publish(
                &self.state.db,
                &self.who.user_id,
                &self.who.thread_id,
                run_id.as_deref(),
                "message.created",
                Some(&id),
                json!({ "message": message }),
            )
            .await;
        if said_earlier {
            // An app that adds new messages at the end reads the
            // conversation again and has it in the right order.
            let _ = self
                .state
                .conversation_events
                .publish(
                    &self.state.db,
                    &self.who.user_id,
                    &self.who.thread_id,
                    run_id.as_deref(),
                    "conversation.changed",
                    run_id.as_deref(),
                    json!({}),
                )
                .await;
        }
        if spoken {
            self.transcript(role, content, Some(&id)).await;
            if role == "assistant" {
                self.selu_line.clear();
            }
        }
        Some(id)
    }

    /// Store a call the voice model made together with what came of it,
    /// as one block, once the result is known. Stored when it is made and
    /// again when it is answered, the two would stand apart: other calls of
    /// the same answer, what the person says meanwhile, their yes, or what
    /// is put in the chat would be stored between them — and a history
    /// with anything between a call and its result is refused by every
    /// model that is given it afterwards.
    async fn store_tool_exchange(&mut self, call: &Call, result: ChatMessage) {
        self.in_flight.remove(&call.call_id);
        // Only the server names the yes a call is made for.
        let mut arguments = call.arguments.clone();
        if let Some(arguments) = arguments.as_object_mut() {
            arguments.remove(APPROVAL_ID_ARGUMENT);
        }
        let asked = ChatMessage::assistant_with_tool_calls(
            "",
            vec![ToolCall {
                id: call.call_id.clone(),
                name: call.name.clone(),
                arguments,
            }],
        );
        // Written with this conversation's own clock, both under one time:
        // nothing said before or after, whatever time it is given, can
        // come to stand between the two.
        let created_at = self.stamp();
        self.newest_stored = created_at.clone();
        let block = [asked, result];
        let stored = engine::store_tool_exchange(
            &self.state.db,
            &self.who.pipe_id,
            &self.who.thread_id,
            &created_at,
            &block,
        )
        .await;
        if let Err(error) = stored {
            tracing::error!("Could not store a tool call of a voice conversation: {error:#}");
        }
        self.exchange.tool_messages.extend(block);
        let run_id = self.exchange.run.as_ref().map(|(run_id, _)| run_id.clone());
        let _ = self
            .state
            .conversation_events
            .publish(
                &self.state.db,
                &self.who.user_id,
                &self.who.thread_id,
                run_id.as_deref(),
                "conversation.changed",
                run_id.as_deref(),
                json!({}),
            )
            .await;
    }

    /// What follows a written exchange follows a spoken one.
    async fn learn(&self, user_text: &str, reply: &str, tool_messages: &[ChatMessage]) {
        engine::after_exchange(
            &self.state,
            &engine::Exchange {
                user_id: &self.who.user_id,
                thread_id: &self.who.thread_id,
                language: &self.language,
                user_text,
                proactive: false,
                read_source_content: self.trail.has_read_source_content(),
                spoken: true,
            },
            reply,
            tool_messages,
        )
        .await;
    }

    // ── The client ────────────────────────────────────────────────────────

    async fn on_client(&mut self, message: FromClient) {
        match message {
            FromClient::Audio(pcm) => self.up(Up::Audio(pcm)).await,
            FromClient::Cleared { item_id, played_ms } => {
                self.playing_until = None;
                self.heard_ms = Some((item_id.clone(), played_ms));
                self.up(Up::Heard { item_id, played_ms }).await;
            }
            FromClient::Interrupt => {
                self.playing_until = None;
                self.active();
                self.up(Up::Cancel).await;
                self.stop_run().await;
            }
            FromClient::Muted(muted) => {
                self.muted = muted;
                self.active();
            }
            FromClient::End => self.ending = Some(("ended", false)),
        }
    }

    /// The person started to talk: the client throws away what it still
    /// has of the Selu's voice.
    async fn clear_output(&mut self) {
        self.playing_until = None;
        let item_id = self.item.clone();
        self.tell(event("input.speech_started", json!({ "item_id": item_id })))
            .await;
    }

    // ── The voice service ─────────────────────────────────────────────────

    async fn on_down(&mut self, down: Down) {
        match down {
            Down::Ready { lifetime } => {
                self.lifetime = lifetime;
                self.connected = Instant::now();
            }
            Down::Audio { item_id, pcm } => {
                let now = Instant::now();
                self.active();
                self.exchange.awaiting_answer = false;
                if self.item.as_deref() != Some(item_id.as_str()) {
                    self.item = Some(item_id.clone());
                    self.item_ms = 0;
                    self.heard_ms = None;
                    self.tell(event("output.started", json!({ "item_id": item_id })))
                        .await;
                }
                self.item_ms += pcm.len() as u64 * 1000 / (u64::from(SAMPLE_RATE) * 2);
                if let Some(Asking {
                    phase:
                        Phase::Saying {
                            first_audio,
                            audio_ms,
                            last_audio,
                            ..
                        },
                    ..
                }) = &mut self.asking
                {
                    first_audio.get_or_insert(now);
                    *last_audio = Some(now);
                    *audio_ms += pcm.len() as u64 * 1000 / (u64::from(SAMPLE_RATE) * 2);
                }
                self.last_audio = Some(now);
                let length =
                    Duration::from_millis(pcm.len() as u64 * 1000 / (u64::from(SAMPLE_RATE) * 2));
                self.playing_until =
                    Some(self.playing_until.map_or(now, |until| until.max(now)) + length);
                self.set_state("speaking").await;
                self.tell(ToClient::Audio(pcm)).await;
            }
            Down::SpeechStarted => {
                self.active();
                self.user_speaking = true;
                self.speech_started = Some(Instant::now());
                self.talked_over().await;
                self.set_state("listening").await;
            }
            Down::SpeechStopped => {
                self.user_speaking = false;
                // What the Selu said up to here was said before these
                // words, and is written down before them.
                self.person_spoke().await;
                let stopped = self.stamp();
                self.heard_at.push_back(stopped);
                if self.heard_at.len() > 8 {
                    self.heard_at.pop_front();
                }
                self.tell(event("input.speech_stopped", json!({}))).await;
                self.set_state("thinking").await;
            }
            Down::Interrupted => {
                self.active();
                self.talked_over().await;
                if !self.sees_speech {
                    self.person_spoke().await;
                }
            }
            Down::UserSaid {
                item_id,
                text,
                done,
            } => {
                self.active();
                let _ = item_id;
                if self.kind == Kind::VoiceFront {
                    self.front_heard(&text).await;
                } else if done {
                    self.user_line.clear();
                    // Each utterance has its own time, whether or not it
                    // could be understood.
                    let at = self.heard_at.pop_front();
                    if !self.sees_speech && !text.trim().is_empty() {
                        // This service does not say when the person begins:
                        // their words are the sign that they spoke.
                        self.person_spoke().await;
                    }
                    self.heard_whole(text, at).await;
                } else {
                    self.user_line.push_str(&text);
                    let line = self.user_line.clone();
                    self.transcript("user", &line, None).await;
                }
            }
            Down::SeluSaid {
                item_id,
                text,
                done,
            } => {
                self.active();
                self.exchange.awaiting_answer = false;
                if self.kind == Kind::VoiceFront {
                    self.selu_line.push_str(&text);
                    // Once the answer's final line is out, the voice reading
                    // the rest of it aloud adds nothing to show.
                    if !self.front_final_sent {
                        let line = self.selu_line.clone();
                        self.transcript("assistant", &line, None).await;
                    }
                    // Only what answers small talk is kept from here: what
                    // the Selu's own turn answered is stored by that turn.
                    // A voice that hands every turn over has no small talk.
                    if !self.front_by_tool && !self.heard.trim().is_empty() && self.run.is_none() {
                        if self.said.is_empty() {
                            self.said_since = Some(self.stamp());
                        }
                        self.said.push_str(&text);
                        self.said_last = Some(Instant::now());
                        self.last_words = Some(Instant::now());
                    }
                } else if self.closed_items.contains(&item_id) {
                    // The rest of a piece the person talked over.
                } else if !done {
                    if self.selu_item.as_deref() != Some(item_id.as_str()) {
                        self.selu_item = Some(item_id);
                        self.selu_line.clear();
                        self.exchange.said_at = Some(self.stamp());
                    }
                    self.selu_line.push_str(&text);
                    let line = format!("{} {}", self.exchange.reply, self.selu_line);
                    self.transcript("assistant", line.trim(), None).await;
                } else if done && !text.trim().is_empty() {
                    let began_now = self.selu_item.as_deref() != Some(item_id.as_str());
                    self.selu_item = None;
                    self.selu_line.clear();
                    // A question said aloud is the system asking, in the
                    // approval's words. It is not part of the reply and is
                    // not stored.
                    if let Some(asking) = &mut self.asking {
                        if asking.sayings > 0 {
                            asking.sayings -= 1;
                            return;
                        }
                    }
                    if began_now {
                        self.exchange.said_at = Some(self.stamp());
                    }
                    if !self.exchange.reply.is_empty() {
                        self.exchange.reply.push(' ');
                    }
                    self.exchange.last_piece = Some((item_id, self.exchange.reply.len()));
                    self.exchange.reply.push_str(text.trim());
                }
            }
            Down::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                self.exchange.awaiting_answer = false;
                self.start_call(call_id, name, arguments).await;
            }
            Down::ResponseStarted => {
                self.responding = true;
                self.exchange.awaiting_answer = false;
            }
            Down::ResponseDone { used } => {
                self.responding = false;
                self.used_done.add(&used);
                if let Some(Asking {
                    phase: Phase::Saying { done, .. },
                    ..
                }) = &mut self.asking
                {
                    *done = true;
                }
                if self.kind == Kind::SpeechToSpeech {
                    // The answer that asked for tools is over: now, and
                    // only now, the model is asked to go on from them.
                    self.maybe_respond().await;
                    self.maybe_finish_exchange().await;
                }
                if self.exchange.open_calls == 0
                    && !self.exchange.owes_answer
                    && !self.exchange.awaiting_answer
                {
                    self.set_state("listening").await;
                }
            }
            Down::UsedSoFar(used) => self.used_link = used,
            Down::Delegation { id } => {
                self.active();
                if self.front_by_tool && self.asking.is_some() {
                    // This voice hands over the person's answer to a
                    // question too. Their words are with the question
                    // already; the hand-over stays open, and what is said
                    // next is what it comes back with.
                    return;
                }
                self.delegated = Some((id, Instant::now()));
                self.set_state("thinking").await;
            }
            Down::Trouble { code } => {
                tracing::warn!(code, "The voice service reported a problem");
                self.tell(event(
                    "error",
                    json!({ "code": "voice.provider_problem", "fatal": false }),
                ))
                .await;
            }
            Down::Closed { reason } => self.lost(&reason).await,
        }
    }

    /// The person talks while the Selu speaks.
    async fn talked_over(&mut self) {
        self.clear_output().await;
        if let Some(Asking {
            phase: Phase::Saying { cut, .. },
            ..
        }) = &mut self.asking
        {
            *cut = true;
        }
    }

    /// The person spoke again (speech to speech). What the Selu has said
    /// so far is over: it is written down now as its own message, with the
    /// time it was said and as far as it was heard, so that it stands
    /// before the person's new words and not in one block with whatever is
    /// answered to them.
    async fn person_spoke(&mut self) {
        if self.kind != Kind::SpeechToSpeech {
            return;
        }
        let asked_aloud = self
            .asking
            .as_ref()
            .is_some_and(|asking| asking.sayings > 0);
        let mut text = std::mem::take(&mut self.exchange.reply);
        let last_piece = self.exchange.last_piece.take();
        let heard = self.heard_ms.take();
        // How much of a piece of `length` characters was heard.
        let part = |item_id: &str, item: Option<&str>, item_ms: u64| -> Option<f64> {
            let (heard_item, played_ms) = heard.as_ref()?;
            (heard_item == item_id && item == Some(item_id) && played_ms + 250 < item_ms)
                .then(|| *played_ms as f64 / item_ms as f64)
        };
        if let (Some(item_id), false) = (self.selu_item.take(), asked_aloud) {
            // The line it was in the middle of.
            let line = std::mem::take(&mut self.selu_line);
            let line = match part(&item_id, self.item.as_deref(), self.item_ms) {
                Some(part) => heard_part(&line, part),
                None => line.trim().to_string(),
            };
            self.closed_items.insert(item_id);
            if !line.is_empty() {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(&line);
            }
        } else if let Some((item_id, begins)) = last_piece {
            // A line that was finished, but perhaps not heard to its end:
            // sound arrives faster than it plays.
            if let Some(part) = part(&item_id, self.item.as_deref(), self.item_ms) {
                let kept = heard_part(&text[begins..], part);
                text.truncate(begins);
                text.push_str(&kept);
            }
        }
        let at = self.exchange.said_at.take();
        if text.trim().is_empty() {
            return;
        }
        let nothing_open = self.exchange.open_calls == 0
            && self.asking.is_none()
            && self.waiting.is_empty()
            && !self.exchange.owes_answer
            && !self.exchange.awaiting_answer;
        if nothing_open {
            // That was the answer: the exchange is over with it.
            self.exchange.reply = text;
            self.finish_exchange(at).await;
        } else {
            // Tools of the question are still at work; what they lead to
            // is said later and is a message of its own.
            self.store_message("assistant", &text, true, at).await;
        }
    }

    /// Speech to speech: one utterance of the person, recognised.
    async fn heard_whole(&mut self, text: String, at: Option<String>) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.store_message("user", &text, true, at).await;
        if let Some((reply, tool_messages)) = self.unlearned.take() {
            self.learn(&text, &reply, &tool_messages).await;
        } else {
            if !self.exchange.user_text.is_empty() {
                self.exchange.user_text.push(' ');
            }
            self.exchange.user_text.push_str(&text);
        }
        // Words count as an answer only when they were begun after the
        // question had been said.
        let spoken_after = |since: Instant, started: Option<Instant>, sees: bool| {
            !sees || started.is_some_and(|started| started >= since)
        };
        let (started, sees) = (self.speech_started, self.sees_speech);
        match self.asking.as_ref().map(|asking| &asking.phase) {
            Some(Phase::Listening { since, .. }) if spoken_after(*since, started, sees) => {
                self.answer_in_words(&text).await;
            }
            Some(Phase::Tap { .. }) if consent::classify(&text) == Answer::No => {
                self.decide(false).await;
            }
            Some(Phase::Saying { .. }) => self.talked_over().await,
            _ => {}
        }
    }

    // ── Tools (speech to speech) ──────────────────────────────────────────

    async fn ensure_run(&mut self) -> Option<RunTrail> {
        if let Some((_, trail)) = &self.exchange.run {
            return Some(trail.clone());
        }
        let run_id =
            match runs::open_voice_exchange(&self.state, &self.who.user_id, &self.who.thread_id)
                .await
            {
                Ok(run_id) => run_id,
                Err(error) => {
                    tracing::error!("Could not record a spoken exchange: {error:#}");
                    return None;
                }
            };
        let trail = self.trail.continued(&self.state.db, run_id.clone()).await;
        self.exchange.artifacts_before = crate::agents::artifacts::list_thread_artifacts(
            &self.state.artifacts,
            &self.who.user_id,
            &self.who.thread_id,
            256,
        )
        .await
        .into_iter()
        .map(|artifact| artifact.artifact_id)
        .collect();
        self.exchange.run = Some((run_id, trail.clone()));
        Some(trail)
    }

    async fn start_call(&mut self, call_id: String, name: String, arguments: String) {
        self.active();
        let arguments: Value = serde_json::from_str(&arguments)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let Some(trail) = self.ensure_run().await else {
            self.up(Up::ToolResult {
                call_id,
                output: "Tool error: this could not be done right now.".to_string(),
            })
            .await;
            self.answered_a_call().await;
            return;
        };
        // The call is stored with its result, when that is known (see
        // `store_tool_exchange`).
        let label = self.desk.label(&name);
        self.set_working(&label).await;
        self.exchange.open_calls += 1;
        let call = Call {
            call_id,
            name,
            arguments,
            trail,
        };
        self.in_flight.insert(call.call_id.clone(), call.clone());
        self.dispatch(call, false);
    }

    /// Carry a call out beside the conversation, so that listening and
    /// speaking go on while it runs.
    fn dispatch(&self, call: Call, after_yes: bool) {
        let (state, who, desk) = (self.state.clone(), self.who.clone(), self.desk.clone());
        let (inner, link_no) = (self.inner_tx.clone(), self.link_no);
        tokio::spawn(async move {
            let result = match call.name.as_str() {
                CONVERSATION_SEARCH => Ok(ToolDispatchResult::Done(
                    search_conversation(&state, &who, &call.arguments).await,
                )),
                // Written by the session itself, where the conversation is.
                PUT_IN_CHAT => Ok(ToolDispatchResult::Done(String::new())),
                _ => {
                    let mut arguments = call.arguments.clone();
                    if !after_yes {
                        // Only the server names the yes a call is made for.
                        if let Some(arguments) = arguments.as_object_mut() {
                            arguments.remove(APPROVAL_ID_ARGUMENT);
                        }
                    }
                    desk.call(call.trail.clone(), &call.name, arguments, after_yes)
                        .await
                }
            };
            let _ = inner
                .send(Inner::ToolDone {
                    link_no,
                    call,
                    result,
                    after_yes,
                })
                .await;
        });
    }

    async fn on_inner(&mut self, inner: Inner) {
        self.active();
        match inner {
            Inner::ToolDone {
                link_no,
                call,
                result,
                after_yes,
            } => self.tool_done(link_no, call, result, after_yes).await,
            Inner::RunEnded { run_id, output } => self.run_ended(run_id, output).await,
        }
    }

    async fn tool_done(
        &mut self,
        link_no: u64,
        call: Call,
        result: Result<ToolDispatchResult>,
        after_yes: bool,
    ) {
        let (stored, for_model) = match result {
            Ok(ToolDispatchResult::Queued {
                approval_id,
                receiver,
            }) => {
                self.exchange.open_calls = self.exchange.open_calls.saturating_sub(1);
                self.in_flight.remove(&call.call_id);
                self.queue_question(approval_id, Some(call.clone()), Some(receiver))
                    .await;
                // The model is told at once that the person is being asked,
                // by the server and in the approval's words.
                self.up(Up::ToolResult {
                    call_id: call.call_id,
                    output: json!({
                        "status": "waiting_for_user",
                        "note": "The user is being asked about this right now, by the system. \
                                 Do not ask them yourself, do not say it was done, and do not \
                                 call this tool again. You will be told what they decided."
                    })
                    .to_string(),
                })
                .await;
                return;
            }
            Ok(ToolDispatchResult::Done(text) | ToolDispatchResult::DoneAndReturn(text)) => {
                if call.name == PUT_IN_CHAT {
                    let content = call.arguments["content"].as_str().unwrap_or_default();
                    let written = self.store_message("assistant", content, false, None).await;
                    let text = if written.is_some() {
                        "It is in the conversation now. Say one short sentence that it is there."
                    } else {
                        "Nothing was written: `content` was empty."
                    };
                    (
                        ChatMessage::tool_result(&call.call_id, text),
                        text.to_string(),
                    )
                } else if self.desk.is_skill_tool(&call.name) || call.name == CONVERSATION_SEARCH {
                    // What a skill answers may have been written by anyone:
                    // it is data, and is shown to the model as such.
                    let fenced = format!("{FENCE_OPEN}\n{}\n{FENCE_CLOSE}", defuse(&text));
                    (ChatMessage::tool_result(&call.call_id, text), fenced)
                } else {
                    (ChatMessage::tool_result(&call.call_id, text.clone()), text)
                }
            }
            Ok(ToolDispatchResult::Blocked(text)) => {
                (ChatMessage::tool_error(&call.call_id, text.clone()), text)
            }
            // What a tool said when it failed is a skill's answer like any
            // other: data, shown to the model as such, and not logged.
            Ok(ToolDispatchResult::Failed(text)) => {
                tracing::warn!(tool = %call.name, "A tool call in a voice conversation failed: the tool answered with an error");
                let fenced = format!("{FENCE_OPEN}\n{}\n{FENCE_CLOSE}", defuse(&text));
                (ChatMessage::tool_error(&call.call_id, text), fenced)
            }
            Err(error) => {
                tracing::warn!(tool = %call.name, "A tool call in a voice conversation failed: {error:#}");
                let text = format!("Tool error: {error}");
                (ChatMessage::tool_error(&call.call_id, text.clone()), text)
            }
        };
        self.store_tool_exchange(&call, stored).await;
        self.exchange.open_calls = self.exchange.open_calls.saturating_sub(1);
        if after_yes || link_no != self.link_no {
            // The call the model made has its answer already, or was made
            // on a connection that is gone: it is told as something that
            // happened.
            self.up(Up::ToolOutcome {
                name: call.name,
                arguments: crate::permissions::approvals::public_args(&call.arguments).to_string(),
                output: for_model,
            })
            .await;
            // Told this way, the model goes on from everything it has.
            self.told_to_go_on();
        } else if self.goes_on_by_itself {
            // This model answers as soon as it has a result. It is given
            // them together, when the last one is in, so that it cannot
            // answer from the first and again from the rest.
            self.exchange.held_results.push((link_no, call, for_model));
            if self.exchange.open_calls == 0 {
                self.hand_over_results().await;
            }
        } else {
            self.up(Up::ToolResult {
                call_id: call.call_id,
                output: for_model,
            })
            .await;
            self.answered_a_call().await;
        }
    }

    async fn hand_over_results(&mut self) {
        for (link_no, call, output) in std::mem::take(&mut self.exchange.held_results) {
            if link_no == self.link_no {
                self.up(Up::ToolResult {
                    call_id: call.call_id,
                    output,
                })
                .await;
            } else {
                // The connection that asked is gone.
                self.up(Up::ToolOutcome {
                    name: call.name,
                    arguments: crate::permissions::approvals::public_args(&call.arguments)
                        .to_string(),
                    output,
                })
                .await;
            }
        }
        self.answered_a_call().await;
    }

    /// A call the model made has its answer. One answer of the model may
    /// have asked for several tools: it is asked to go on once, when that
    /// answer is over and all of them have answered — not once per tool,
    /// which gives the person the same answer several times.
    async fn answered_a_call(&mut self) {
        if self.goes_on_by_itself {
            if self.exchange.open_calls == 0 {
                self.exchange.awaiting_answer = true;
                self.exchange.awaiting_since = Some(Instant::now());
            }
            return;
        }
        self.exchange.owes_answer = true;
        self.maybe_respond().await;
    }

    async fn maybe_respond(&mut self) {
        if self.exchange.owes_answer
            && !self.responding
            && self.exchange.open_calls == 0
            && self.asking.is_none()
            && self.waiting.is_empty()
        {
            self.up(Up::Respond).await;
            self.told_to_go_on();
        }
    }

    /// The model has been asked to go on from what the tools answered.
    fn told_to_go_on(&mut self) {
        self.exchange.owes_answer = false;
        self.exchange.awaiting_answer = true;
        self.exchange.awaiting_since = Some(Instant::now());
    }

    /// While tools of a question are at work, or their answer is still to
    /// come, or a question waits for the person's yes, the model does not
    /// answer by itself when the person makes a sound: it would answer
    /// from what it has so far, and then again when the tools are through.
    /// What the person says meanwhile is heard and is part of what the one
    /// answer is given from.
    async fn sync_hold(&mut self) {
        let hold = self.asking.is_some()
            || (self.kind == Kind::SpeechToSpeech
                && (self.exchange.open_calls > 0
                    || self.exchange.owes_answer
                    || self.exchange.awaiting_answer));
        if hold != self.held {
            self.held = hold;
            self.up(Up::Hold(hold)).await;
        }
    }

    /// One question, one answer, one stored message: the exchange is over
    /// when nothing is being carried out, nothing is being asked, and the
    /// model owes no answer to what its tools returned.
    async fn maybe_finish_exchange(&mut self) {
        // An answer the person is still listening to is not written down
        // yet: sound arrives faster than it plays, and if they talk over
        // it, what is kept is what they heard.
        let still_playing = !self.exchange.reply.is_empty()
            && (self.user_speaking
                || self
                    .playing_until
                    .is_some_and(|until| Instant::now() < until));
        if self.exchange.open_calls == 0
            && !self.responding
            && !still_playing
            && self.asking.is_none()
            && self.waiting.is_empty()
            && !self.exchange.owes_answer
            && !self.exchange.awaiting_answer
        {
            self.finish_exchange(None).await;
        }
    }

    /// The Selu has answered: store the reply, close the run, and let
    /// what follows a reply follow.
    async fn finish_exchange(&mut self, at: Option<String>) {
        let exchange = std::mem::take(&mut self.exchange);
        // Kept for what is stored under it below.
        self.exchange.run = exchange.run.clone();
        let reply_id = self
            .store_message("assistant", &exchange.reply, true, at)
            .await;
        self.exchange.run = None;
        if let Some((run_id, _)) = &exchange.run {
            engine::store_new_artifacts(
                &self.state,
                &self.who.user_id,
                &self.who.thread_id,
                &exchange.artifacts_before,
                &HashSet::new(),
                reply_id.as_deref(),
            )
            .await;
            let _ = runs::set_run_status(
                &self.state,
                &self.who.user_id,
                &self.who.thread_id,
                run_id,
                RunStatus::Completed,
                None,
            )
            .await;
        }
        if exchange.reply.trim().is_empty() {
            // Nothing was answered; the person's words wait for what is.
            self.exchange.user_text = exchange.user_text;
            return;
        }
        if exchange.user_text.is_empty() && self.sees_speech {
            // The words this answers are still being recognised.
            self.unlearned = Some((exchange.reply, exchange.tool_messages));
        } else {
            self.learn(
                &exchange.user_text,
                &exchange.reply,
                &exchange.tool_messages,
            )
            .await;
        }
    }

    // ── Questions ─────────────────────────────────────────────────────────

    async fn queue_question(
        &mut self,
        approval_id: String,
        call: Option<Call>,
        receiver: Option<oneshot::Receiver<bool>>,
    ) {
        if self
            .asking
            .iter()
            .chain(self.waiting.iter())
            .any(|asking| asking.approval_id == approval_id)
        {
            return;
        }
        let approval =
            crate::permissions::approvals::get(&self.state.db, &self.who.user_id, &approval_id)
                .await
                .ok()
                .flatten();
        let Some(approval) = approval else {
            return;
        };
        let mut question = self
            .questions
            .remove(&approval_id)
            .filter(|message| !message.trim().is_empty())
            .unwrap_or_else(|| approval.summary.clone())
            .trim()
            .to_string();
        if !question.ends_with('?') {
            question.push_str(self.s(" Shall I do that?", " Soll ich das machen?"));
        }
        self.waiting.push_back(Asking {
            approval_id,
            risk: approval.risk,
            question,
            call,
            receiver,
            phase: Phase::Deciding,
            asked_again: 0,
            sayings: 0,
        });
        self.ask_next().await;
    }

    async fn ask_next(&mut self) {
        if self.asking.is_some() {
            return;
        }
        let Some(asking) = self.waiting.pop_front() else {
            return;
        };
        let spoken_yes = asking.spoken_yes();
        self.tell(event(
            "approval.requested",
            json!({
                "approval_id": asking.approval_id,
                "text": asking.question,
                "risk": asking.risk,
                "spoken_ok": spoken_yes,
            }),
        ))
        .await;
        self.asking = Some(asking);
        self.sync_hold().await;
        self.say_question(false).await;
    }

    async fn say_question(&mut self, again: bool) {
        let Some(asking) = &mut self.asking else {
            return;
        };
        let mut text = String::new();
        if again {
            text.push_str(say(
                &self.language,
                "Sorry, I need a clear yes or no. ",
                "Entschuldige, ich brauche ein klares Ja oder Nein. ",
            ));
        }
        text.push_str(&asking.question);
        asking.sayings = asking.sayings.saturating_add(1);
        asking.phase = Phase::Saying {
            since: Instant::now(),
            first_audio: None,
            audio_ms: 0,
            last_audio: None,
            done: false,
            cut: false,
        };
        self.up(Up::Speak { text }).await;
    }

    /// The person's words after the question, as recognised.
    async fn answer_in_words(&mut self, words: &str) {
        let Some(asking) = &self.asking else {
            return;
        };
        match consent::classify(words) {
            // A yes in words is enough only up to what others can see.
            Answer::Yes if asking.spoken_yes() => self.decide(true).await,
            Answer::No => self.decide(false).await,
            _ => {
                if asking.asked_again == 0 {
                    if let Some(asking) = &mut self.asking {
                        asking.asked_again += 1;
                    }
                    self.say_question(true).await;
                } else {
                    self.leave_open().await;
                }
            }
        }
    }

    /// Record the person's answer. The server decides here; nothing a
    /// model said takes part.
    async fn decide(&mut self, approved: bool) {
        let Some(asking) = &mut self.asking else {
            return;
        };
        asking.phase = Phase::Deciding;
        let approval_id = asking.approval_id.clone();
        let has_receiver = asking.receiver.is_some();
        let decided = crate::services::approvals::decide(
            &self.state,
            &self.who.user_id,
            &approval_id,
            approved,
            "voice",
        )
        .await;
        match decided {
            Ok(decided) if decided.is_settled() => {
                // A call that waits here hears it through its receiver; a
                // run that waits (voice front) through its own.
                if !has_receiver {
                    self.settled(approved).await;
                }
            }
            Ok(_) => self.close_question("answered_elsewhere").await,
            Err(error) => {
                tracing::error!("Could not record a spoken answer: {error:#}");
                self.leave_open().await;
            }
        }
    }

    async fn on_answer(&mut self, answer: Option<bool>) {
        if let Some(asking) = &mut self.asking {
            asking.receiver = None;
        }
        match answer {
            Some(approved) => self.settled(approved).await,
            // Nobody will answer this call here any more.
            None => self.close_question("unanswered").await,
        }
    }

    /// The question was answered — here in words, or with a tap.
    async fn settled(&mut self, approved: bool) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        self.active();
        self.tell(event(
            "approval.resolved",
            json!({ "approval_id": asking.approval_id, "outcome": if approved { "approved" } else { "denied" } }),
        ))
        .await;
        if let Some(call) = asking.call {
            if approved {
                let mut call = call;
                if let Some(arguments) = call.arguments.as_object_mut() {
                    arguments.insert(
                        APPROVAL_ID_ARGUMENT.to_string(),
                        Value::String(asking.approval_id.clone()),
                    );
                }
                self.exchange.open_calls += 1;
                let label = self.desk.label(&call.name);
                self.set_working(&label).await;
                self.in_flight.insert(call.call_id.clone(), call.clone());
                self.dispatch(call, true);
            } else {
                let text = "The user denied this action. Do NOT retry it. Acknowledge the \
                            denial and ask how they'd like to proceed.";
                self.store_tool_exchange(&call, ChatMessage::tool_error(&call.call_id, text))
                    .await;
                let respond = self.waiting.is_empty();
                self.up(Up::Context {
                    text: format!("About `{}`: {text}", call.name),
                    respond,
                })
                .await;
                if respond {
                    self.told_to_go_on();
                }
            }
        }
        self.ask_next().await;
        self.maybe_respond().await;
    }

    /// Nobody gave a clear answer: the question stays open in the apps,
    /// and nothing is done.
    async fn leave_open(&mut self) {
        if let Some(asking) = &self.asking {
            // Whoever says yes later has the stored call carried out then.
            self.state.approvals.forget(&asking.approval_id);
        }
        self.close_question("unanswered").await;
    }

    async fn close_question(&mut self, outcome: &str) {
        let Some(asking) = self.asking.take() else {
            return;
        };
        self.tell(event(
            "approval.resolved",
            json!({ "approval_id": asking.approval_id, "outcome": outcome }),
        ))
        .await;
        let text = "The user has not answered yet, so this was not done. The question stays \
                    open for them in the app: if they say yes later, it is carried out then \
                    and they are told. Do NOT retry it, and say that it waits for their yes.";
        if let Some(call) = asking.call {
            self.store_tool_exchange(&call, ChatMessage::tool_result(&call.call_id, text))
                .await;
            let respond = self.waiting.is_empty();
            self.up(Up::Context {
                text: format!("About `{}`: {text}", call.name),
                respond,
            })
            .await;
            if respond {
                self.told_to_go_on();
            }
        } else {
            let line = self.s(
                "That is waiting for your yes in the app.",
                "Das wartet in der App auf dein Ja.",
            );
            self.up(Up::Speak {
                text: line.to_string(),
            })
            .await;
        }
        self.ask_next().await;
        self.maybe_respond().await;
    }

    // ── The conversation's events ─────────────────────────────────────────

    async fn on_bus(&mut self, event_: ConversationEvent) {
        // Only this person's events of this conversation are ever looked at.
        if event_.user_id != self.who.user_id || event_.conversation_id != self.who.thread_id {
            return;
        }
        let of_run = self
            .run
            .as_ref()
            .is_some_and(|run| event_.run_id.as_deref() == Some(run.run_id.as_str()));
        match event_.event_type.as_str() {
            "approval.requested" => {
                let Some(approval_id) = event_.payload["approval_id"].as_str() else {
                    return;
                };
                if let Some(message) = event_.payload["message"].as_str() {
                    self.questions
                        .insert(approval_id.to_string(), message.to_string());
                }
                if of_run {
                    self.queue_question(approval_id.to_string(), None, None)
                        .await;
                }
            }
            "approval.decided" => {
                let approval_id = event_.payload["approval_id"].as_str().unwrap_or_default();
                let approved = event_.payload["status"] == "approved";
                self.waiting.retain(|asking| {
                    asking.receiver.is_some() || asking.approval_id != approval_id
                });
                if self.asking.as_ref().is_some_and(|asking| {
                    asking.receiver.is_none()
                        && asking.call.is_none()
                        && asking.approval_id == approval_id
                }) {
                    self.settled(approved).await;
                }
            }
            "message.text_delta" if of_run => {
                self.active();
                let pieces = match &mut self.run {
                    Some(run) if !run.stopping => run
                        .chunker
                        .push(event_.payload["text"].as_str().unwrap_or_default()),
                    _ => Vec::new(),
                };
                let delegation_id = self.run.as_ref().and_then(|run| run.delegation_id.clone());
                if self.front_by_tool {
                    // This voice is given the answer once, when it is whole.
                    if let Some(run) = &mut self.run {
                        for text in pieces {
                            if !run.whole.is_empty() {
                                run.whole.push(' ');
                            }
                            run.whole.push_str(&text);
                        }
                    }
                    return;
                }
                for text in pieces {
                    self.up(Up::Commentary {
                        delegation_id: delegation_id.clone(),
                        text,
                    })
                    .await;
                }
            }
            "run.progress" if of_run => {
                self.active();
                if let Some(run) = &mut self.run {
                    run.progress += 1;
                }
                let label = event_.payload["label"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                self.set_working(&label).await;
            }
            _ => {}
        }
    }

    // ── Voice front ───────────────────────────────────────────────────────

    /// A piece of what the person says, as it is recognised.
    async fn front_heard(&mut self, text: &str) {
        let now = Instant::now();
        self.last_words = Some(now);
        match self.asking.as_mut().map(|asking| &mut asking.phase) {
            Some(Phase::Listening {
                words, last_word, ..
            }) => {
                words.push_str(text);
                *last_word = Some(now);
                return;
            }
            Some(Phase::Saying { cut, .. }) => {
                *cut = true;
                return;
            }
            Some(Phase::Tap { .. }) => {
                self.heard.push_str(text);
                if consent::classify(&self.heard) == Answer::No {
                    let words = std::mem::take(&mut self.heard);
                    self.store_message("user", &words, true, None).await;
                    self.decide(false).await;
                }
                return;
            }
            _ => {}
        }
        if let Some(run) = &mut self.run {
            // Said while the Selu works or answers: the person talks over it.
            run.over.push_str(text);
            if !run.stopping && consent::interrupts(&run.over) {
                self.clear_output().await;
                self.stop_run().await;
            }
            return;
        }
        // The service does not say when the person starts to speak: words
        // that come while the voice is still going are the sign.
        if self
            .last_audio
            .is_some_and(|at| at.elapsed() < Duration::from_millis(600))
        {
            self.clear_output().await;
        }
        if std::mem::take(&mut self.front_final_sent) {
            // New words of the person: what the voice says from here on is
            // a new line.
            self.selu_line.clear();
        }
        // The voice has answered what was said before and has been quiet
        // since: these words begin something new. What was said so far is
        // written down first, each side as its own message, so that two
        // exchanges do not end up as one block.
        if !self.said.trim().is_empty()
            && self
                .said_last
                .is_some_and(|at| at.elapsed() >= self.timing.words_pause)
        {
            self.store_small_talk().await;
        }
        if self.heard.is_empty() {
            self.heard_since = Some(self.stamp());
        }
        self.heard.push_str(text);
        let line = self.heard.clone();
        self.transcript("user", &line, None).await;
    }

    /// Stop the Selu's own turn, when one runs.
    async fn stop_run(&mut self) {
        if let Some(run) = &mut self.run {
            if !run.stopping {
                run.stopping = true;
                let stop = run.stop.clone();
                let told =
                    runs::stop_runs(&self.state, &self.who.user_id, &self.who.thread_id).await;
                if !told.is_ok_and(|told| !told.is_empty()) {
                    // Not on the list of what can be stopped: tell it directly.
                    stop.stop();
                }
            }
        }
    }

    /// Hand what the person said to the Selu's own turn.
    async fn start_run(&mut self, delegation_id: String, text: String) {
        let text = text.trim().to_string();
        self.said.clear();
        if text.is_empty() {
            // The voice asked for the Selu without recognised words, as it
            // does around a yes or a no. There is nothing to think about.
            self.up(Up::NoAnswer { delegation_id }).await;
            return;
        }
        if !runs::wait_until_free(&self.state, &self.who.thread_id, Duration::ZERO).await {
            let line = self.s(
                "I'm still busy with something else in this conversation. One moment.",
                "Ich bin in diesem Gespräch noch mit etwas anderem beschäftigt. Einen Moment.",
            );
            self.up(Up::Commentary {
                delegation_id: Some(delegation_id),
                text: line.to_string(),
            })
            .await;
            self.heard = text;
            return;
        }
        let stop = StopSignal::default();
        let message_id = uuid::Uuid::new_v4().to_string();
        let said = text.clone();
        let model = (!self.settings.thinking_provider_id.is_empty()
            && !self.settings.thinking_model_id.is_empty())
        .then(|| {
            (
                self.settings.thinking_provider_id.clone(),
                self.settings.thinking_model_id.clone(),
            )
        });
        let request = RunRequest {
            user_id: self.who.user_id.clone(),
            thread_id: self.who.thread_id.clone(),
            pipe_id: self.who.pipe_id.clone(),
            trigger: RunTrigger::UserMessage,
            trigger_ref: None,
            mode: RunMode::Chat,
            input: RunInput {
                text,
                client_message_id: Some(message_id.clone()),
                extras: TurnExtras {
                    stop: stop.clone(),
                    model,
                    spoken: true,
                    about_card: None,
                },
                ..RunInput::default()
            },
            channel_kind: ChannelKind::Interactive,
            watch: RunWatch::Live,
        };
        let run = match runs::open_run(&self.state, &request).await {
            Ok(run) => run,
            Err(error) => {
                tracing::error!(
                    "Could not start the Selu's turn for a voice conversation: {error:#}"
                );
                let line = self.s(
                    "Sorry, that didn't work. Try again?",
                    "Entschuldige, das hat nicht geklappt. Versuchst du es noch einmal?",
                );
                self.up(Up::Commentary {
                    delegation_id: Some(delegation_id),
                    text: line.to_string(),
                })
                .await;
                return;
            }
        };
        // The person's words are that turn's message.
        self.transcript("user", &said, Some(&message_id)).await;
        self.selu_line.clear();
        if self.front_by_tool {
            tracing::info!(
                run_id = %run.id,
                thread_id = %self.who.thread_id,
                delegation = %delegation_id,
                handed_over_by = if super::nova_sonic::by_server(&delegation_id) {
                    "server"
                } else {
                    "voice"
                },
                "Voice in front: the Selu's turn started for what the person said"
            );
        }
        self.run = Some(FrontRun {
            since: Instant::now(),
            progress: 0,
            bridged: false,
            run_id: run.id.clone(),
            delegation_id: Some(delegation_id),
            chunker: SpeechChunker::new(&self.language),
            whole: String::new(),
            stop,
            over: String::new(),
            stopping: false,
        });
        let (state, inner, run_id) = (self.state.clone(), self.inner_tx.clone(), run.id.clone());
        tokio::spawn(async move {
            let output = run.drive(&state, request.input).await;
            let _ = inner.send(Inner::RunEnded { run_id, output }).await;
        });
    }

    async fn run_ended(&mut self, run_id: String, output: Result<TurnOutput>) {
        let Some(run) = self.run.take_if(|run| run.run_id == run_id) else {
            return;
        };
        let mut run = run;
        if self.front_by_tool {
            // Which tools the turn used, from what it stored: the names
            // only, never what they were asked or answered.
            let mut tools: Vec<String> = Vec::new();
            for message in conversations::list_messages(&self.state.db, &self.who.thread_id, 60)
                .await
                .unwrap_or_default()
                .iter()
                .rev()
                .take_while(|message| message.role != "user")
            {
                let calls = message
                    .tool_calls
                    .as_ref()
                    .and_then(|calls| calls.as_array());
                for call in calls.into_iter().flatten().rev() {
                    if let Some(name) = call["name"].as_str() {
                        tools.insert(0, name.to_string());
                    }
                }
            }
            tracing::info!(
                run_id = %run.run_id,
                took_ms = run.since.elapsed().as_millis() as u64,
                outcome = match &output {
                    Ok(output) if output.stopped || run.stopping => "stopped",
                    Ok(_) => "answered",
                    Err(_) => "failed",
                },
                steps = run.progress,
                tools = ?tools,
                bridged = run.bridged,
                "Voice in front: the Selu's turn ended"
            );
        }
        // A question the turn had is not waited on any more.
        if self
            .asking
            .as_ref()
            .is_some_and(|asking| asking.call.is_none())
        {
            self.asking = None;
        }
        self.waiting.retain(|asking| asking.call.is_some());
        let delegation_id = run.delegation_id.clone();
        match output {
            Ok(output) if output.stopped || run.stopping => {
                // What was done before the stop is said: it happened.
                let done = sqlx::query_scalar!(
                    "SELECT summary FROM activity_log
                     WHERE user_id = ? AND run_id = ? AND kind = 'did' ORDER BY created_at",
                    self.who.user_id,
                    run.run_id
                )
                .fetch_all(&self.state.db)
                .await
                .unwrap_or_default();
                let line = if done.is_empty() {
                    self.s(
                        "Okay, I've stopped. Nothing had been done yet.",
                        "Okay, ich habe aufgehört. Es war noch nichts erledigt.",
                    )
                    .to_string()
                } else {
                    format!(
                        "{} {}",
                        self.s(
                            "Okay, I've stopped. This was already done:",
                            "Okay, ich habe aufgehört. Das war schon erledigt:",
                        ),
                        done.join(" ")
                    )
                };
                self.store_message("assistant", &line, true, None).await;
                self.up(Up::Speak { text: line }).await;
                // What the person said over it is where they go on from.
                self.heard = std::mem::take(&mut run.over);
                if self.front_by_tool && consent::only_stops(&self.heard) {
                    // This voice hands every turn over, the stop too: it
                    // has been answered just now and is no new request.
                    self.heard.clear();
                }
            }
            Ok(_) => {
                // What the turn answered is the line that was said, as it
                // stands in the conversation.
                let stored = conversations::list_messages(&self.state.db, &self.who.thread_id, 4)
                    .await
                    .unwrap_or_default()
                    .into_iter()
                    .rev()
                    .find(|message| message.role == "assistant" && message.tool_calls.is_none());
                if let Some(message) = stored.filter(|message| message.spoken) {
                    self.transcript("assistant", &message.content, Some(&message.id))
                        .await;
                    self.selu_line.clear();
                    // The voice goes on reading; its line is complete.
                    self.front_final_sent = true;
                }
                let rest = run.chunker.finish();
                if self.front_by_tool {
                    // The whole answer at once, as what the hand-over
                    // comes back with — or word that there is nothing.
                    let whole = format!("{} {}", run.whole, rest.text).trim().to_string();
                    if !whole.is_empty() {
                        self.up(Up::Commentary {
                            delegation_id,
                            text: whole,
                        })
                        .await;
                    } else if let Some(delegation_id) = delegation_id {
                        self.up(Up::NoAnswer { delegation_id }).await;
                    }
                } else if !rest.text.trim().is_empty() {
                    self.up(Up::Commentary {
                        delegation_id,
                        text: rest.text,
                    })
                    .await;
                }
            }
            Err(error) => {
                tracing::warn!("The Selu's turn in a voice conversation failed: {error:#}");
                let line = self.s(
                    "Sorry, something went wrong there. Try again?",
                    "Entschuldige, da ist etwas schiefgegangen. Versuchst du es noch einmal?",
                );
                self.up(Up::Speak {
                    text: line.to_string(),
                })
                .await;
            }
        }
        self.set_state("listening").await;
        if let Some((delegation_id, text)) = self.next_request.take() {
            self.start_run(delegation_id, text).await;
        }
    }

    /// Small talk the voice answered by itself is written down like
    /// everything else that was said.
    async fn store_small_talk(&mut self) {
        let heard = std::mem::take(&mut self.heard);
        let said = std::mem::take(&mut self.said);
        // Each side with the time it spoke, not the time it is written down.
        let (heard_at, said_at) = (self.heard_since.take(), self.said_since.take());
        self.said_last = None;
        if heard.trim().is_empty() {
            return;
        }
        self.store_message("user", &heard, true, heard_at).await;
        if self
            .store_message("assistant", &said, true, said_at)
            .await
            .is_some()
        {
            self.learn(heard.trim(), said.trim(), &[]).await;
        }
    }

    // ── The clocks ────────────────────────────────────────────────────────

    async fn on_tick(&mut self) {
        let now = Instant::now();
        let timing = self.timing.clone();

        // The question: has it been said, and has the person answered?
        enum Step {
            Nothing,
            Said { cut: bool, heard_nothing: bool },
            Words(String),
            Over,
        }
        let step = match self.asking.as_ref().map(|asking| &asking.phase) {
            Some(Phase::Saying {
                since,
                first_audio,
                audio_ms,
                last_audio,
                done,
                cut,
            }) => {
                let finished =
                    *done || last_audio.is_some_and(|at| now.duration_since(at) >= timing.said_gap);
                match first_audio {
                    // It counts as said once the person can have heard all
                    // of it: the audio is as long as it is.
                    Some(first)
                        if finished
                            && now.duration_since(*first) >= Duration::from_millis(*audio_ms)
                            && !self.user_speaking =>
                    {
                        Step::Said {
                            cut: *cut,
                            heard_nothing: false,
                        }
                    }
                    None if now.duration_since(*since) >= Duration::from_secs(15) => Step::Said {
                        cut: false,
                        heard_nothing: true,
                    },
                    _ => Step::Nothing,
                }
            }
            Some(Phase::Listening {
                until,
                words,
                last_word,
                ..
            }) => {
                if !words.trim().is_empty()
                    && last_word.is_some_and(|at| now.duration_since(at) >= timing.words_pause)
                {
                    Step::Words(words.clone())
                } else if now >= *until && words.trim().is_empty() && !self.user_speaking {
                    Step::Over
                } else {
                    Step::Nothing
                }
            }
            Some(Phase::Tap { until }) if now >= *until => Step::Over,
            _ => Step::Nothing,
        };
        match step {
            Step::Nothing => {}
            Step::Said {
                heard_nothing: true,
                ..
            } => self.leave_open().await,
            Step::Said { cut: true, .. } => {
                let again = self
                    .asking
                    .as_mut()
                    .map(|asking| {
                        asking.asked_again += 1;
                        asking.asked_again <= 2
                    })
                    .unwrap_or(false);
                if again {
                    self.say_question(false).await;
                } else {
                    self.leave_open().await;
                }
            }
            Step::Said { .. } => {
                let mut waiting = None;
                if let Some(asking) = &mut self.asking {
                    let spoken_yes = asking.spoken_yes();
                    asking.phase = if spoken_yes {
                        Phase::Listening {
                            since: now,
                            until: now + timing.approval_wait,
                            words: String::new(),
                            last_word: None,
                        }
                    } else {
                        Phase::Tap {
                            until: now + timing.tap_wait,
                        }
                    };
                    waiting = Some((asking.approval_id.clone(), spoken_yes));
                }
                // From here on the person's words are the answer.
                if let Some((approval_id, spoken_yes)) = waiting {
                    self.tell(event(
                        "approval.waiting",
                        json!({
                            "approval_id": approval_id,
                            "for": if spoken_yes { "answer" } else { "tap" },
                        }),
                    ))
                    .await;
                }
            }
            Step::Words(words) => {
                if let Some(Asking {
                    phase: Phase::Listening { words, .. },
                    ..
                }) = &mut self.asking
                {
                    words.clear();
                }
                self.store_message("user", &words, true, None).await;
                self.answer_in_words(&words).await;
            }
            Step::Over => self.leave_open().await,
        }

        // A voice that says no such line by itself is given one while the
        // Selu's turn takes its time: that it is having a look once it
        // looks at something, or just to wait a moment. An answer that
        // comes at once comes without it.
        if self.front_by_tool && self.asking.is_none() && self.waiting.is_empty() {
            let looking = match &mut self.run {
                Some(run) if !run.bridged && !run.stopping => {
                    let waited = now.duration_since(run.since);
                    // The first word of what it is doing is that it
                    // thinks; the next, that it reaches for something.
                    let looking = run.progress >= 2;
                    let due = (looking && waited >= timing.bridge_looking)
                        || waited >= timing.bridge_quiet;
                    if due {
                        run.bridged = true;
                        tracing::info!(
                            run_id = %run.run_id,
                            after_ms = waited.as_millis() as u64,
                            looking,
                            "Voice in front: the voice is given a line to say while the Selu works"
                        );
                    }
                    due.then_some(looking)
                }
                _ => None,
            };
            if let Some(looking) = looking {
                let text = if looking {
                    self.s(
                        "One moment, I'm having a look.",
                        "Einen Moment, ich schaue das eben nach.",
                    )
                } else {
                    self.s("One moment.", "Einen Moment.")
                };
                self.up(Up::Bridge {
                    text: text.to_string(),
                })
                .await;
            }
        }

        if self.kind == Kind::VoiceFront {
            let quiet_for = self.last_words.map(|at| now.duration_since(at));
            // The request is taken once its last words have arrived.
            if let Some((_, at)) = &self.delegated {
                // A voice that hands over by tool has the person's words
                // whole by then; the others' may still be arriving.
                if (self.front_by_tool && !self.heard.trim().is_empty())
                    || quiet_for.is_none_or(|quiet| quiet >= timing.words_pause)
                    || now.duration_since(*at) >= timing.small_talk_pause
                {
                    let delegation_id = self
                        .delegated
                        .take()
                        .map(|(delegation_id, _)| delegation_id)
                        .unwrap_or_default();
                    let text = std::mem::take(&mut self.heard);
                    if self.asking.is_some() {
                        // Words around a question are its answer, not a
                        // request. A hand-over that came with them stays
                        // open: what is said next answers it.
                        self.heard = text;
                    } else if self.run.is_some() {
                        // With a voice that hands over by tool, what the
                        // person said over the Selu's work came with this
                        // hand-over. When it stopped the work and asks for
                        // something new, that is the next request.
                        let over = match &mut self.run {
                            Some(run)
                                if self.front_by_tool
                                    && text.trim().is_empty()
                                    && run.stopping
                                    && !consent::only_stops(&run.over) =>
                            {
                                std::mem::take(&mut run.over)
                            }
                            _ => text,
                        };
                        if !over.trim().is_empty() {
                            if let Some((earlier, _)) =
                                self.next_request.replace((delegation_id, over))
                            {
                                self.up(Up::NoAnswer {
                                    delegation_id: earlier,
                                })
                                .await;
                            }
                            self.stop_run().await;
                        } else {
                            self.up(Up::NoAnswer { delegation_id }).await;
                        }
                    } else {
                        self.start_run(delegation_id, text).await;
                    }
                }
            } else if self.run.is_none()
                && self.asking.is_none()
                && !self.heard.trim().is_empty()
                && !self.said.trim().is_empty()
                && quiet_for.is_some_and(|quiet| quiet >= timing.small_talk_pause)
            {
                self.store_small_talk().await;
            }
        }

        if self.exchange.awaiting_answer
            && self
                .exchange
                .awaiting_since
                .is_some_and(|since| now.duration_since(since) >= NO_ANSWER_AFTER)
        {
            // It was asked to go on and did not. Waiting on would keep it
            // from ever answering the person again.
            tracing::warn!("The voice model did not go on after its tools had answered");
            self.exchange.awaiting_answer = false;
            self.maybe_finish_exchange().await;
            self.set_state("listening").await;
        }

        if self.kind == Kind::SpeechToSpeech
            && (!self.exchange.reply.is_empty() || self.exchange.run.is_some())
        {
            // An answer that has been heard out by now.
            self.maybe_finish_exchange().await;
        }

        let busy = self.exchange.open_calls > 0
            || self.run.is_some()
            || self.asking.is_some()
            || self.user_speaking;
        // What the client still plays is not silence: the quiet stretch
        // begins when the person has heard the Selu out.
        let playing = self.playing_until.is_some_and(|until| now < until);
        if busy || playing {
            self.active();
        }
        let speaking = playing
            || self
                .last_audio
                .is_some_and(|at| now.duration_since(at) < Duration::from_millis(800));

        // A connection that runs out is replaced before it does, at a
        // quiet moment if there is one.
        if let Some(lifetime) = self.lifetime {
            let age = now.duration_since(self.connected);
            let ahead = timing.renew_ahead.min(lifetime / 4);
            let last = Duration::from_secs(5).min(lifetime / 10);
            let quiet = !busy && !speaking && self.exchange.reply.is_empty();
            if age >= lifetime.saturating_sub(last)
                || (age >= lifetime.saturating_sub(ahead) && quiet)
            {
                self.replace_link("renewed").await;
                return;
            }
        }

        if !busy && !speaking && now.duration_since(self.last_activity) >= self.silence {
            self.ending = Some(("silence", false));
        }
        if now.duration_since(self.last_checkpoint) >= Duration::from_secs(20) {
            self.last_checkpoint = now;
            usage::update(
                &self.state.db,
                &self.id,
                self.started.elapsed().as_secs() as i64,
                self.renewals,
                &self.used(),
                None,
            )
            .await;
        }
    }

    // ── The connection ────────────────────────────────────────────────────

    async fn lost(&mut self, reason: &str) {
        if self.ending.is_some() {
            return;
        }
        // A service that says it will not have this key, this model or
        // this call is not asked again: the answer would be the same.
        if let Some(why) = link::Refusal::from_reason(reason) {
            if !matches!(why, link::Refusal::Other | link::Refusal::Unreachable) {
                self.state.voice.note_problem(Some(why));
                self.ending = Some(("provider_unreachable", true));
                return;
            }
        }
        tracing::info!(
            reason,
            "The connection to the voice service ended; opening the next"
        );
        self.replace_link("reconnected").await;
    }

    /// Open the next connection and go on with it. What was said so far is
    /// stored, so the new connection is told the conversation as it stands.
    async fn replace_link(&mut self, why: &'static str) {
        if self.kind == Kind::SpeechToSpeech {
            if !self.exchange.reply.is_empty()
                && self.exchange.open_calls == 0
                && self.asking.is_none()
            {
                self.finish_exchange(None).await;
            }
        } else if self.run.is_none() {
            self.store_small_talk().await;
        }
        let mut next = None;
        for attempt in 0..3 {
            if attempt > 0 {
                tokio::time::sleep(self.timing.reconnect_pause).await;
            }
            let setup = build_setup(
                &self.state,
                &self.who,
                &self.settings,
                &self.voice,
                &self.language,
                &self.desk,
            )
            .await;
            let opened = match setup {
                Ok(setup) => link::connect(&self.state, &self.settings.provider_id, setup).await,
                Err(error) => Err(error),
            };
            match opened {
                Ok(link) => {
                    next = Some(link);
                    break;
                }
                Err(error) => {
                    tracing::warn!(
                        attempt,
                        "Could not open the next voice connection: {error:#}"
                    );
                }
            }
        }
        let Some(next) = next else {
            self.ending = Some(("provider_unreachable", true));
            return;
        };
        let old = std::mem::replace(&mut self.link, next);
        let _ = old.up.send(Up::Close).await;
        self.link_no += 1;
        self.renewals += 1;
        self.used_done.add(&self.used_link);
        self.used_link = Used::default();
        self.connected = Instant::now();
        self.lifetime = None;
        self.user_speaking = false;
        // The new connection's model is not in the middle of anything.
        self.responding = false;
        self.active();
        // The new connection does not know the old one's request ids.
        if let Some(run) = &mut self.run {
            run.delegation_id = None;
        }
        self.delegated = None;
        self.tell(event("session.renewed", json!({ "reason": why })))
            .await;
        // The new connection has not been told to hold back.
        self.held = false;
        self.sync_hold().await;
        if self.asking.is_some() {
            self.say_question(false).await;
        }
    }

    /// The conversation is over: write down what is left, let go of what
    /// waited, and close the connection.
    async fn finish(&mut self, reason: &str) {
        if let Some(run) = &self.run {
            // The person is gone; the turn finishes and its answer waits
            // in the conversation. Only a talk-over stops it.
            tracing::debug!(run_id = %run.run_id, "A voice conversation ended while the Selu was still answering");
        }
        // Questions stay open in the apps; nothing waits for them here.
        let open: Vec<Asking> = self
            .asking
            .take()
            .into_iter()
            .chain(self.waiting.drain(..))
            .collect();
        for asking in open {
            if asking.call.is_some() {
                self.state.approvals.forget(&asking.approval_id);
                if let Some(call) = &asking.call {
                    let text = "The user has not answered yet, so this was not done. The \
                                question stays open for them.";
                    self.store_tool_exchange(call, ChatMessage::tool_result(&call.call_id, text))
                        .await;
                }
            }
        }
        // Calls still being carried out: whatever comes of them is not
        // heard here any more. They are stored as cut off, never as a call
        // without a result.
        let mut cut_off: Vec<Call> = self.in_flight.drain().map(|(_, call)| call).collect();
        cut_off.sort_by(|a, b| a.call_id.cmp(&b.call_id));
        for call in cut_off {
            let result =
                ChatMessage::tool_result(&call.call_id, crate::llm::pairing::CUT_OFF_RESULT);
            self.store_tool_exchange(&call, result).await;
        }
        if self.kind == Kind::SpeechToSpeech {
            if self.exchange.run.is_some() || !self.exchange.reply.is_empty() {
                self.finish_exchange(None).await;
            }
        } else {
            self.store_small_talk().await;
        }
        self.up(Up::Close).await;
        self.state.voice.release(&self.who.thread_id, &self.id);
        usage::update(
            &self.state.db,
            &self.id,
            self.started.elapsed().as_secs() as i64,
            self.renewals,
            &self.used(),
            Some(reason),
        )
        .await;
    }
}

/// Earlier messages of this conversation that contain the words asked for.
/// Only ever this person's own conversation.
async fn search_conversation(state: &AppState, who: &Who, arguments: &Value) -> String {
    let words: Vec<String> = arguments["query"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .map(|word| {
            word.trim_matches(|c: char| !c.is_alphanumeric())
                .to_lowercase()
        })
        .filter(|word| word.chars().count() >= 3)
        .take(5)
        .collect();
    if words.is_empty() {
        return "Give a few words to look for.".to_string();
    }
    // Five places for words; the ones not used match nothing.
    let mut patterns = words.iter().map(|word| {
        let escaped = word
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        format!("%{escaped}%")
    });
    let mut next = || patterns.next().unwrap_or_else(|| "\u{1}".to_string());
    let query = sqlx::query_as::<_, (String, String, String)>(
        "SELECT m.role, m.content, m.created_at FROM messages m
         JOIN threads t ON t.id = m.thread_id
         WHERE m.thread_id = ? AND t.user_id = ? AND m.role IN ('user', 'assistant')
           AND m.content != ''
           AND (LOWER(m.content) LIKE ? ESCAPE '\\' OR LOWER(m.content) LIKE ? ESCAPE '\\'
                OR LOWER(m.content) LIKE ? ESCAPE '\\' OR LOWER(m.content) LIKE ? ESCAPE '\\'
                OR LOWER(m.content) LIKE ? ESCAPE '\\')
         ORDER BY julianday(m.created_at) DESC LIMIT 8",
    )
    .bind(&who.thread_id)
    .bind(&who.user_id)
    .bind(next())
    .bind(next())
    .bind(next())
    .bind(next())
    .bind(next());
    let rows = match query.fetch_all(&state.db).await {
        Ok(rows) => rows,
        Err(error) => {
            tracing::warn!("Could not search a conversation: {error}");
            return "The conversation could not be searched right now.".to_string();
        }
    };
    if rows.is_empty() {
        return "Nothing was found.".to_string();
    }
    rows.into_iter()
        .rev()
        .map(|(role, content, at)| {
            let text: String = content.chars().take(500).collect();
            format!("[{at}] {role}: {text}")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::heard_part;

    #[test]
    fn what_was_heard_of_a_line_ends_on_a_whole_word() {
        let line = "On Monday you fetch the fryer at four";
        // All of it was played: all of it was heard.
        assert_eq!(heard_part(line, 1.0), line);
        // Half of it: up to the last word that was finished.
        assert_eq!(heard_part(line, 0.5), "On Monday you …");
        // A cut right behind a word keeps that word.
        assert_eq!(heard_part("one two three", 0.25), "one …");
        // Nothing of it, or not even one word.
        assert_eq!(heard_part(line, 0.0), "");
        assert_eq!(heard_part(line, 0.03), "");
        // Letters that take more than one byte are not cut in two.
        assert_eq!(heard_part("Übermorgen früh", 0.8), "Übermorgen …");
    }
}
