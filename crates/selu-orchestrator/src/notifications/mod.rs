//! Everything that leaves towards the user: the web UI, a phone or a
//! messaging channel.
//!
//! The server delivers. A phone is one destination among several and never a
//! requirement.

pub mod activity;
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
