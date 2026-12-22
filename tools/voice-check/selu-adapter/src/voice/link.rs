//! Stand-ins for the types Selu's Nova Sonic adapter takes from the voice
//! module (`crates/selu-orchestrator/src/voice/link.rs`), so that the
//! adapter file itself can be compiled here unchanged. The definitions are
//! copied from the server as of 2026-12-19, with how it reads a refusal;
//! what reaches the database and the other voice services is left out.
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
    VoiceFront,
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
    /// What a tool answered, for the call the model made. The model is
    /// not asked to go on by this: one answer may have asked for several
    /// tools, and it answers once, when all of them have ([`Up::Respond`]).
    ToolResult {
        call_id: String,
        output: String,
    },
    /// Everything the model asked for has been answered: go on. Sent once
    /// for all the calls of one answer. A service whose model goes on by
    /// itself after a tool result has no use for it.
    Respond,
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
    /// A short line for the voice to say while the Selu's own turn takes
    /// its time (voice front).
    Bridge {
        text: String,
    },
    /// A hand-over that leads to nothing to say (voice front).
    NoAnswer {
        delegation_id: String,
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

/// Why a voice service did not let the Selu in. This is what an
/// administrator is told; the details go to the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The key is wrong, expired, or of a kind the service does not take.
    Credentials,
    /// The key is fine, but may not do this.
    NotPermitted,
    /// The model is not there: not switched on for the account, not in
    /// this region, or no longer offered.
    ModelUnavailable,
    /// The service could not be reached at all.
    Unreachable,
    Other,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::Credentials => "credentials",
            Self::NotPermitted => "not_permitted",
            Self::ModelUnavailable => "model_unavailable",
            Self::Unreachable => "unreachable",
            Self::Other => "other",
        }
    }

    /// From what a service answered a connection with: the HTTP status,
    /// the name it gives the error, and what it wrote about it.
    pub fn from_answer(status: u16, kind: &str, message: &str) -> Self {
        let kind = kind.to_ascii_lowercase();
        let message = message.to_ascii_lowercase();
        let about_model = || {
            ["model", "inference profile", "region"]
                .iter()
                .any(|word| message.contains(word))
        };
        let names = |words: &[&str]| words.iter().any(|word| kind.contains(word));
        if names(&[
            "invalidclienttokenid",
            "unrecognizedclient",
            "invalidsignature",
            "signaturedoesnotmatch",
            "incompletesignature",
            "missingauthenticationtoken",
            "expiredtoken",
            "requestexpired",
            "invalid_api_key",
            "incorrect_api_key",
            "invalid_authentication",
        ]) || status == 401
        {
            return Self::Credentials;
        }
        if names(&[
            "resourcenotfound",
            "modelnotready",
            "model_not_found",
            "invalid_model",
        ]) || status == 404
        {
            return Self::ModelUnavailable;
        }
        if names(&["accessdenied"]) || status == 403 {
            // AWS answers "access denied" for a kind of key the operation
            // does not take (seen on 2026-12-19: "This operation does not
            // support API Keys"), for a key that may not call the service,
            // and for a model the account has no access to.
            return if message.contains("does not support api key") {
                Self::Credentials
            } else if about_model() && message.contains("access to") {
                Self::ModelUnavailable
            } else {
                Self::NotPermitted
            };
        }
        if names(&["validation"]) && about_model() {
            return Self::ModelUnavailable;
        }
        Self::Other
    }

    /// From the reason a connection ended with, when it says one.
    pub fn from_reason(reason: &str) -> Option<Self> {
        match reason.strip_prefix("refused:")? {
            "credentials" => Some(Self::Credentials),
            "not_permitted" => Some(Self::NotPermitted),
            "model_unavailable" => Some(Self::ModelUnavailable),
            "unreachable" => Some(Self::Unreachable),
            _ => Some(Self::Other),
        }
    }

    pub fn as_reason(self) -> String {
        format!("refused:{}", self.code())
    }
}

/// A connection that was not opened, and why.
#[derive(Debug)]
pub struct NotOpened(pub Refusal);

impl std::fmt::Display for NotOpened {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the voice service did not open a connection ({})",
            self.0.code()
        )
    }
}

impl std::error::Error for NotOpened {}

/// Why opening failed, as far as the error says.
pub fn refusal_of(error: &anyhow::Error) -> Refusal {
    error
        .downcast_ref::<NotOpened>()
        .map_or(Refusal::Other, |not_opened| not_opened.0)
}

/// Write down what a service refused a connection with — never the key —
/// and turn it into the reason an administrator is given.
pub fn refused(service: &str, status: u16, kind: &str, body: &str) -> anyhow::Error {
    // Enough to see the cause; a service's answer holds no secret of ours.
    let body: String = body.chars().take(2000).collect();
    let message = serde_json::from_str::<serde_json::Value>(&body)
        .ok()
        .and_then(|value| {
            value["message"]
                .as_str()
                .or_else(|| value["Message"].as_str())
                .or_else(|| value["error"]["message"].as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| body.clone());
    let why = Refusal::from_answer(status, kind, &message);
    tracing::warn!(
        service,
        status,
        error_type = kind,
        body = %body,
        reason = why.code(),
        "The voice service refused the connection"
    );
    anyhow::Error::new(NotOpened(why))
}

/// An AWS access key: what Amazon's voice is reached with.
pub struct AwsAccess {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String,
}

/// What a voice service is reached with.
pub struct ProviderAccess {
    /// The key stored for the model provider of the same name (OpenAI).
    pub api_key: String,
    /// The access key stored with the voice settings (Amazon).
    pub aws: Option<AwsAccess>,
}
