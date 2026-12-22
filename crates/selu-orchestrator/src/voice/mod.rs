//! Voice conversations held through the Selu server.
//!
//! A phone or a browser opens one WebSocket to its Selu and sends the
//! microphone; the server holds the connection to the voice service and
//! sends back what the Selu says. No client ever talks to a voice service,
//! and no key of one ever reaches a client.
//!
//! Two kinds of conversation ([`settings::Kind`]):
//!
//! - **speech to speech** — a realtime speech model listens, speaks and is
//!   itself the mind. It is told who the Selu is and what it knows as its
//!   instructions, and is handed the person's tools; every call it makes is
//!   carried out here, through the same policy check as a written turn
//!   (`agents::engine::VoiceDesk`).
//! - **voice front** — a voice model listens and speaks and hands the
//!   thinking to the Selu's own turn (`services::runs`), whose answer it
//!   says aloud.
//!
//! What both keep: the transcript as ordinary messages marked `spoken`,
//! approvals (a spoken yes only from the person's own recognised words, and
//! never for something destructive), the stop when the person talks over
//! the Selu, the renewal of a connection that runs out, and the end after a
//! stretch of silence.

pub mod check;
pub mod consent;
pub mod link;
pub mod nova_sonic;
pub mod openai_live;
pub mod openai_realtime;
pub mod prompt;
pub mod session;
pub mod settings;
pub mod spoken;
pub mod usage;

#[cfg(test)]
pub mod fakes;
#[cfg(test)]
mod stage;
#[cfg(test)]
mod tests;

/// The audio every client sends and gets: 16-bit signed little-endian PCM,
/// one channel, at this rate. All three voice services take and give it
/// natively, so nothing is resampled on the way.
pub const SAMPLE_RATE: u32 = 24_000;

/// English or German, by the language code.
pub(crate) fn say<'a>(language: &str, english: &'a str, german: &'a str) -> &'a str {
    if language.starts_with("de") {
        german
    } else {
        english
    }
}

use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// How long the session waits for things. Tests shorten these.
#[derive(Debug, Clone)]
pub struct Timing {
    /// How often the session looks at its clocks.
    pub tick: Duration,
    /// How long a question waits for a spoken answer once it was asked.
    pub approval_wait: Duration,
    /// How long a question that needs a tap is waited on in the conversation.
    pub tap_wait: Duration,
    /// A question counts as said when the voice has been quiet this long
    /// (services that do not say when they finished speaking).
    pub said_gap: Duration,
    /// Words that come in pieces count as finished after this pause.
    pub words_pause: Duration,
    /// Small talk is written down once both sides were quiet this long.
    pub small_talk_pause: Duration,
    /// The pause before a lost connection is tried again.
    pub reconnect_pause: Duration,
    /// How long before a connection runs out the next one is opened.
    pub renew_ahead: Duration,
    /// A voice in front that says no line of its own while the Selu works
    /// is given one: this long after the turn began at the earliest, once
    /// the Selu looks something up …
    pub bridge_looking: Duration,
    /// … and after this long whatever it does.
    pub bridge_quiet: Duration,
    /// Instead of the stored setting, for tests.
    pub silence: Option<Duration>,
    /// How long a service that is being tried is given to object once the
    /// connection is open.
    pub check_wait: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_millis(200),
            approval_wait: Duration::from_secs(30),
            tap_wait: Duration::from_secs(90),
            said_gap: Duration::from_millis(700),
            words_pause: Duration::from_millis(900),
            small_talk_pause: Duration::from_millis(2500),
            reconnect_pause: Duration::from_secs(1),
            renew_ahead: Duration::from_secs(90),
            // As long as the other voice in front waits before it says
            // that it is checking.
            bridge_looking: Duration::from_millis(600),
            bridge_quiet: Duration::from_millis(2500),
            silence: None,
            check_wait: Duration::from_millis(2500),
        }
    }
}

/// What the running server knows about voice: where the services are and
/// which conversations are being spoken in right now.
#[derive(Clone, Default)]
pub struct VoiceRuntime(Arc<RuntimeInner>);

#[derive(Default)]
struct RuntimeInner {
    endpoints: RwLock<link::Endpoints>,
    timing: RwLock<Timing>,
    /// Conversation → the voice session held in it, and how to end it.
    sessions: Mutex<HashMap<String, (String, Arc<tokio::sync::Notify>)>>,
    /// Why the voice service last did not let the Selu in, and when. Gone
    /// again with the next connection that opens.
    problem: Mutex<Option<(link::Refusal, chrono::DateTime<chrono::Utc>)>>,
}

impl VoiceRuntime {
    pub fn endpoints(&self) -> link::Endpoints {
        self.0
            .endpoints
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn timing(&self) -> Timing {
        self.0
            .timing
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn note_problem(&self, problem: Option<link::Refusal>) {
        *self
            .0
            .problem
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) =
            problem.map(|problem| (problem, chrono::Utc::now()));
    }

    /// Why the voice service last refused, if the last try was refused.
    pub fn problem(&self) -> Option<(link::Refusal, chrono::DateTime<chrono::Utc>)> {
        *self
            .0
            .problem
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[cfg(test)]
    pub fn set_endpoints(&self, endpoints: link::Endpoints) {
        *self.0.endpoints.write().unwrap() = endpoints;
    }

    #[cfg(test)]
    pub fn set_timing(&self, timing: Timing) {
        *self.0.timing.write().unwrap() = timing;
    }

    /// Take the conversation for a new session. One that is already held
    /// in it is told to end: the newest device wins.
    pub(crate) fn take(&self, thread_id: &str, session_id: &str) -> Arc<tokio::sync::Notify> {
        let replaced = Arc::new(tokio::sync::Notify::new());
        let before = self
            .0
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(
                thread_id.to_string(),
                (session_id.to_string(), replaced.clone()),
            );
        if let Some((_, earlier)) = before {
            earlier.notify_one();
        }
        replaced
    }

    pub(crate) fn release(&self, thread_id: &str, session_id: &str) {
        let mut sessions = self
            .0
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if sessions
            .get(thread_id)
            .is_some_and(|(held, _)| held == session_id)
        {
            sessions.remove(thread_id);
        }
    }

    /// How many voice conversations are held right now.
    pub fn held(&self) -> usize {
        self.0
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }
}
