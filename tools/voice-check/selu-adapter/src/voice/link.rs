//! Stand-ins for the types Selu's Nova Sonic adapter takes from the voice
//! module (`crates/selu-orchestrator/src/voice/link.rs`), so that the
//! adapter file itself can be compiled here unchanged. The definitions are
//! copied from the server as of 2026-12-19; what reaches the database and
//! the other voice services is left out. No logic lives here.
#![allow(dead_code)]

use std::time::Duration;

use bytes::Bytes;
use tokio::sync::mpsc;

/// `crate::llm::provider::ToolSpec`, as far as the adapter reads it.
#[derive(Debug, Clone)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

/// `voice::settings::Kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    SpeechToSpeech,
}

/// One earlier message given to a new connection so it knows what was said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
    /// `user` or `assistant`.
    pub role: &'static str,
    pub text: String,
}

/// Everything a connection is opened with.
#[derive(Debug, Clone)]
pub struct Setup {
    pub kind: Kind,
    pub model_id: String,
    pub voice: String,
    /// `en` or `de`: the language the person is spoken to in.
    pub language: String,
    /// Who the Selu is, what it knows and how to behave, in full.
    pub instructions: String,
    /// The end of the conversation so far, oldest first.
    pub history: Vec<Earlier>,
    /// The person's tools (speech to speech only).
    pub tools: Vec<ToolSpec>,
    /// A stable, meaningless name for the person, for the service's abuse
    /// checks. Never their id, name or address.
    pub safety_identifier: String,
}

/// What the session sends to the voice service.
#[derive(Debug, Clone, PartialEq)]
pub enum Up {
    /// The microphone: 16-bit PCM, mono, 24 kHz.
    Audio(Bytes),
    /// What a tool answered, for the call the model made.
    ToolResult {
        call_id: String,
        output: String,
        /// Let the model go on speaking now.
        respond: bool,
    },
    /// A call and what it answered, told after the fact: the call was
    /// carried out once the person said yes, or the connection that asked
    /// for it is gone.
    ToolOutcome {
        name: String,
        arguments: String,
        output: String,
    },
    /// Say exactly this, now, and nothing else.
    Speak {
        text: String,
    },
    /// Something the model should know. Not said by the person.
    Context {
        text: String,
        respond: bool,
    },
    /// The answer of the Selu's own turn, to be said aloud (voice front).
    Commentary {
        delegation_id: Option<String>,
        text: String,
    },
    /// How much of what the model said was really heard before the person
    /// talked over it.
    Heard {
        item_id: String,
        played_ms: u64,
    },
    /// While true, the model does not answer by itself when the person
    /// stops speaking: the session decides what happens next.
    Hold(bool),
    /// Stop speaking.
    Cancel,
    Close,
}

/// What the voice service used. Counts are for this connection so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Used {
    pub input_audio_tokens: i64,
    pub output_audio_tokens: i64,
    pub input_text_tokens: i64,
    pub output_text_tokens: i64,
    pub cached_input_tokens: i64,
}

impl Used {
    pub fn add(&mut self, other: &Used) {
        self.input_audio_tokens += other.input_audio_tokens;
        self.output_audio_tokens += other.output_audio_tokens;
        self.input_text_tokens += other.input_text_tokens;
        self.output_text_tokens += other.output_text_tokens;
        self.cached_input_tokens += other.cached_input_tokens;
    }
}

/// What the voice service tells the session.
#[derive(Debug, Clone, PartialEq)]
pub enum Down {
    /// The connection is set up. `lifetime` is how long the service keeps
    /// it, when it says.
    Ready {
        lifetime: Option<Duration>,
    },
    /// What the Selu says: 16-bit PCM, mono, 24 kHz.
    Audio {
        item_id: String,
        pcm: Bytes,
    },
    /// The person started / stopped speaking.
    SpeechStarted,
    SpeechStopped,
    /// The service stopped the Selu because the person talked over it.
    Interrupted,
    /// What the person said, as recognised. `done` closes the utterance;
    /// a service that never says so sends pieces only.
    UserSaid {
        item_id: String,
        text: String,
        done: bool,
    },
    /// What the Selu said. With `done`, `text` is the whole of it;
    /// otherwise the next piece.
    SeluSaid {
        item_id: String,
        text: String,
        done: bool,
    },
    /// The model wants a tool.
    ToolCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    /// The model started / finished answering.
    ResponseStarted,
    ResponseDone {
        used: Used,
    },
    /// Usage a service reports on its own, added up since the connection
    /// was opened.
    UsedSoFar(Used),
    /// The voice model hands the thinking to the Selu (voice front).
    Delegation {
        id: String,
    },
    /// Something went wrong; the connection is still there.
    Trouble {
        code: String,
    },
    /// The connection is over.
    Closed {
        reason: String,
    },
}

/// One connection to a voice service.
pub struct Link {
    pub up: mpsc::Sender<Up>,
    pub down: mpsc::Receiver<Down>,
}

impl Link {
    /// A pair of channels for an adapter to serve.
    pub fn pair() -> (Link, mpsc::Receiver<Up>, mpsc::Sender<Down>) {
        let (up, up_rx) = mpsc::channel(256);
        let (down_tx, down) = mpsc::channel(256);
        (Link { up, down }, up_rx, down_tx)
    }
}

/// Where the voice services are. Tests point these at local fakes.
#[derive(Debug, Clone)]
pub struct Endpoints {
    /// `wss://api.openai.com` — the Realtime and the Live API hang off it.
    pub openai_ws: String,
    /// The Bedrock runtime; `{region}` is replaced by the stored region.
    pub bedrock: String,
    /// Speak HTTP/2 without TLS negotiation (a local fake).
    pub bedrock_h2_prior_knowledge: bool,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            openai_ws: "wss://api.openai.com".to_string(),
            bedrock: "https://bedrock-runtime.{region}.amazonaws.com".to_string(),
            bedrock_h2_prior_knowledge: false,
        }
    }
}

/// The key and address stored for a model provider, which its voice
/// service is reached with.
pub struct ProviderAccess {
    pub api_key: String,
    /// For Bedrock: the region.
    pub base_url: Option<String>,
}
