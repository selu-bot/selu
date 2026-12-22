//! The Rust half of the voice check. Started by `check.mjs`, never by hand.
//!
//! `adapter`: drives Selu's real Nova Sonic adapter — the server's own
//! file, compiled in unchanged — against AWS, or against the address it is
//! given (the self-test's stand-in).
//!
//! `signed`: the same frames, signed independently of the adapter with IAM
//! credentials (SigV4 for the request, a signature chain for the frames),
//! sent straight to AWS. It announces the body the way AWS's JavaScript SDK
//! does (`x-amz-content-sha256: STREAMING-AWS4-HMAC-SHA256-EVENTS`); the
//! adapter signs the way AWS's Rust SDK does (the hash of an empty body, no
//! such header). Run both: if one is let in and the other is not, that
//! difference is the reason.
//!
//! Both write one JSON object per line to standard output for the check to
//! read. Credentials come from the environment and are never written out.

mod signed;
mod voice {
    pub mod link;
    #[path = "../../../../../crates/selu-orchestrator/src/voice/nova_sonic.rs"]
    pub mod nova_sonic;
}

use std::time::{Duration, Instant};

use bytes::Bytes;
use serde_json::{Value, json};

use voice::link::{AwsAccess, Down, Endpoints, Kind, ProviderAccess, Setup, Up};

/// What both attempts are run with.
pub struct Run {
    pub region: String,
    pub model: String,
    pub voice: String,
    pub system: String,
    /// Where to connect instead of AWS (the relay, or a local stand-in).
    pub endpoint: Option<String>,
    /// The sentence as 16-bit PCM, mono, 24 kHz — the format the adapter
    /// announces.
    pub speech: Option<Vec<u8>>,
    /// The sentence typed, when there is no speech to send.
    pub text: String,
    pub pcm_out: Option<String>,
}

/// 32 ms of 16-bit mono audio at 24 kHz.
pub const CHUNK: usize = 1536;
const FIRST_EVENT: Duration = Duration::from_secs(15);
const WHOLE: Duration = Duration::from_secs(40);
const QUIET_AFTER_ANSWER: Duration = Duration::from_millis(2500);

pub fn tell(line: Value) {
    println!("{line}");
}

fn var(name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
}

/// When a short conversation is over: the answer has begun and then gone
/// quiet, or time is up.
pub struct Clock {
    started: Instant,
    first: bool,
    last_audio: Option<Instant>,
}

impl Clock {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            first: false,
            last_audio: None,
        }
    }
    pub fn event(&mut self) {
        if !self.first {
            self.first = true;
            tell(json!({ "type": "first_event" }));
        }
    }
    pub fn audio(&mut self) {
        self.last_audio = Some(Instant::now());
    }
    /// How long to wait for the next thing, or `None` when it is over.
    pub fn wait(&self) -> Option<Duration> {
        let now = Instant::now();
        let limit = if self.first { WHOLE } else { FIRST_EVENT };
        let mut until = self.started + limit;
        if let Some(last) = self.last_audio {
            until = until.min(last + QUIET_AFTER_ANSWER);
        }
        (until > now).then(|| until - now)
    }
    pub fn answered(&self) -> bool {
        self.last_audio.is_some()
    }
}

/// What the stand-in for the Selu answers a hand-over with: nothing the
/// model could say by itself.
const FRONT_ANSWER: &str = "Das habe ich nachgesehen: Der Papagei heißt Kasimir und es ist genau sieben Minuten nach drei.";

/// The short of what the server tells a voice in front
/// (`voice::prompt::voice_front_by_tool`).
const FRONT_SYSTEM: &str = "You are an assistant's voice. You listen and you speak; you do not think. \
    Your own mind — the backend — is reached through the tool `ask_backend`, which is called for \
    everything the user says. It takes no arguments. The tool returns a JSON object with the words \
    to say in `say`. Say exactly those words, in their order, and nothing else: no introduction, no \
    comment, nothing left out. When `say` is empty, say nothing at all. While the backend works, \
    stay quiet. Never answer from your own knowledge. Speak German (Deutsch); never translate what \
    you are given to say.";

#[tokio::main]
async fn main() {
    // The adapter's log, on standard error and without colours, for the
    // check to read. It never holds a credential.
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .init();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let run = Run {
        region: var("VC_REGION").unwrap_or_else(|| "us-east-1".into()),
        model: var("VC_MODEL").unwrap_or_else(|| "amazon.nova-2-sonic-v1:0".into()),
        voice: var("VC_VOICE").unwrap_or_else(|| "tina".into()),
        system: var("VC_SYSTEM").unwrap_or_else(|| "You are a friendly assistant.".into()),
        endpoint: var("VC_ENDPOINT"),
        speech: var("VC_PCM_IN").and_then(|path| std::fs::read(path).ok()),
        text: var("VC_TEXT").unwrap_or_default(),
        pcm_out: var("VC_PCM_OUT"),
    };
    let outcome = match mode.as_str() {
        "adapter" => adapter(&run).await,
        "signed" => signed::run(&run).await,
        _ => Err(anyhow::anyhow!("say `adapter` or `signed`")),
    };
    if let Err(error) = outcome {
        tell(json!({ "type": "error", "message": error.to_string() }));
    }
}

/// Selu's adapter, called the way the server calls it.
async fn adapter(run: &Run) -> anyhow::Result<()> {
    let (Some(access_key_id), Some(secret_access_key)) =
        (var("AWS_ACCESS_KEY_ID"), var("AWS_SECRET_ACCESS_KEY"))
    else {
        return Err(anyhow::anyhow!("no AWS access key in the environment"));
    };
    let endpoints = match &run.endpoint {
        Some(address) => Endpoints {
            bedrock: address.clone(),
            bedrock_h2_prior_knowledge: address.starts_with("http://"),
            ..Endpoints::default()
        },
        None => Endpoints::default(),
    };
    // What the server reads from its voice settings: an access key of an
    // IAM user and the region. It signs the request and every frame.
    let access = ProviderAccess {
        api_key: String::new(),
        aws: Some(AwsAccess {
            access_key_id,
            secret_access_key,
            region: run.region.clone(),
        }),
    };
    // `--front`: the model stands in front of a Selu that thinks, as in
    // "A voice in front, Selu thinks as always". The adapter makes it call
    // one tool for every turn; this program plays the Selu and answers
    // each hand-over with a sentence the model cannot know.
    let front = var("VC_FRONT").is_some();
    let setup = Setup {
        kind: if front {
            Kind::VoiceFront
        } else {
            Kind::SpeechToSpeech
        },
        model_id: run.model.clone(),
        voice: run.voice.clone(),
        language: "de".into(),
        instructions: if front {
            FRONT_SYSTEM.into()
        } else {
            run.system.clone()
        },
        history: Vec::new(),
        tools: Vec::new(),
        safety_identifier: "voice-check".into(),
    };
    let mut link = match voice::nova_sonic::connect(&endpoints, &access, setup).await {
        Ok(link) => link,
        Err(error) => {
            // What AWS said is in the adapter's log line, just written.
            tell(json!({ "type": "refused", "adapter_says": error.to_string() }));
            return Ok(());
        }
    };
    tell(json!({ "type": "connected" }));

    // The microphone: the sentence, then silence, in real time.
    let up = link.up.clone();
    let speech = run.speech.clone();
    let text = run.text.clone();
    let microphone = tokio::spawn(async move {
        if speech.is_none() && !text.is_empty() {
            let _ = up
                .send(Up::Context {
                    text,
                    respond: true,
                })
                .await;
        }
        let speech = speech.unwrap_or_default();
        let mut at = 0;
        let mut tick = tokio::time::interval(Duration::from_millis(32));
        loop {
            tick.tick().await;
            let chunk = if at < speech.len() {
                let end = (at + CHUNK).min(speech.len());
                let chunk = Bytes::copy_from_slice(&speech[at..end]);
                at = end;
                chunk
            } else {
                Bytes::from(vec![0u8; CHUNK])
            };
            if up.send(Up::Audio(chunk)).await.is_err() {
                return;
            }
        }
    });

    let mut clock = Clock::new();
    let mut answer: Vec<u8> = Vec::new();
    let mut closed = false;
    while let Some(wait) = clock.wait() {
        let Ok(next) = tokio::time::timeout(wait, link.down.recv()).await else {
            break;
        };
        let Some(down) = next else {
            closed = true;
            break;
        };
        match down {
            Down::Ready { .. } => continue,
            Down::Audio { pcm, .. } => {
                clock.event();
                clock.audio();
                answer.extend_from_slice(&pcm);
            }
            Down::UserSaid { text, .. } => {
                clock.event();
                tell(json!({ "type": "said", "who": "user", "text": text, "done": true }));
            }
            Down::SeluSaid { text, done, .. } => {
                clock.event();
                tell(json!({ "type": "said", "who": "model", "text": text, "done": done }));
            }
            Down::UsedSoFar(used) => {
                clock.event();
                tell(json!({ "type": "used",
                    "speech_in": used.input_audio_tokens, "text_in": used.input_text_tokens,
                    "speech_out": used.output_audio_tokens, "text_out": used.output_text_tokens }));
            }
            Down::Delegation { id } => {
                clock.event();
                // Who handed over: the voice with its call, or the server
                // because the voice spoke or did nothing instead.
                let by = if voice::nova_sonic::by_server(&id) {
                    "server"
                } else {
                    "voice"
                };
                tell(json!({ "type": "handed_over", "id": id, "by": by, "answered_with": FRONT_ANSWER }));
                let _ = link
                    .up
                    .send(Up::Commentary {
                        delegation_id: Some(id),
                        text: FRONT_ANSWER.into(),
                    })
                    .await;
            }
            Down::ToolCall { name, .. } => {
                clock.event();
                tell(json!({ "type": "tool_call", "name": name }));
            }
            Down::Closed { reason } => {
                tell(json!({ "type": "closed", "reason": reason }));
                closed = true;
                break;
            }
            _ => clock.event(),
        }
    }
    microphone.abort();
    if !closed {
        let _ = link.up.send(Up::Close).await;
        let _ = tokio::time::timeout(Duration::from_secs(3), async {
            while let Some(down) = link.down.recv().await {
                if matches!(down, Down::Closed { .. }) {
                    break;
                }
            }
        })
        .await;
    }
    finish(run, &clock, &answer);
    Ok(())
}

pub fn finish(run: &Run, clock: &Clock, answer: &[u8]) {
    if let (Some(path), false) = (&run.pcm_out, answer.is_empty()) {
        let _ = std::fs::write(path, answer);
    }
    tell(json!({ "type": "done", "answered": clock.answered(), "answer_bytes": answer.len() }));
}
