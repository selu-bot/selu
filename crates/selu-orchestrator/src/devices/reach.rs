//! Reaching a phone that is not listening.
//!
//! This is the one seam between the command queue and the push side of
//! `notifications/`. The queue calls it on two rungs of its ladder
//! (`devices::commands`):
//!
//! - [`PhoneReach::hint`] — a silent push that carries nothing. A phone that
//!   wakes calls `sync` and is handed what waits for it.
//! - [`PhoneReach::offer`] — a notification the user sees, with the command
//!   inside its encrypted payload and a button. A tap lets the app do it
//!   from the payload, without a connection to this server; the result
//!   comes with the next sync.
//!
//! The push side is `notifications::reach::ThroughOutbox`, handed to
//! `CommandHub::new` in `AppState::new`. [`NotConnected`] sends nothing: a
//! command then simply waits for the next sync.

use async_trait::async_trait;
use serde_json::Value;

use crate::state::AppState;

/// A command offered to the user as a notification they can tap.
#[derive(Debug, Clone, PartialEq)]
pub struct CommandOffer {
    pub user_id: String,
    /// `None`: any of the user's phones.
    pub device_id: Option<String>,
    /// The command exactly as a sync would hand it over
    /// (`{ id, action, args, expires_at, needs_unlock }`). It belongs inside
    /// the encrypted payload, never in the visible text.
    pub command: Value,
    /// One plain sentence in the user's language: what a tap will do.
    pub summary: String,
    /// The phone must be unlocked for it.
    pub needs_unlock: bool,
}

#[async_trait]
pub trait PhoneReach: Send + Sync {
    /// Wake the user's phone — or one phone — without showing anything.
    /// `true` when a hint was sent.
    async fn hint(&self, state: &AppState, user_id: &str, device_id: Option<&str>) -> bool;

    /// Show the offer. `true` when a notification was sent.
    async fn offer(&self, state: &AppState, offer: &CommandOffer) -> bool;
}

/// No push side: nothing is sent.
pub struct NotConnected;

#[async_trait]
impl PhoneReach for NotConnected {
    async fn hint(&self, _state: &AppState, _user_id: &str, _device_id: Option<&str>) -> bool {
        false
    }

    async fn offer(&self, _state: &AppState, _offer: &CommandOffer) -> bool {
        false
    }
}

/// The test double: remembers what it was asked to send.
#[cfg(test)]
#[derive(Default)]
pub struct Recording {
    pub hints: std::sync::Mutex<Vec<(String, Option<String>)>>,
    pub offers: std::sync::Mutex<Vec<CommandOffer>>,
}

#[cfg(test)]
#[async_trait]
impl PhoneReach for Recording {
    async fn hint(&self, _state: &AppState, user_id: &str, device_id: Option<&str>) -> bool {
        self.hints
            .lock()
            .unwrap()
            .push((user_id.to_string(), device_id.map(str::to_string)));
        true
    }

    async fn offer(&self, _state: &AppState, offer: &CommandOffer) -> bool {
        self.offers.lock().unwrap().push(offer.clone());
        true
    }
}
