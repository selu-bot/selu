//! Everything that leaves towards the user: the web UI and a phone.
//!
//! The server delivers. A phone is never a requirement: without one, what
//! there is to say waits in the web.

pub mod activity;
pub mod answer;
pub mod badge;
pub mod crypto;
pub mod lock_screen;
pub mod outbox;
pub mod own_key;
pub mod payload;
pub mod reach;
pub mod relay;
pub mod settings;
pub mod signing;
pub mod sync_hint;
pub mod widgets;
pub mod withdraw;
