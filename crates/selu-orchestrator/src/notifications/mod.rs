//! Everything that leaves towards the user: the web UI, a phone or a
//! messaging channel.
//!
//! The server delivers. A phone is one destination among several and never a
//! requirement.

pub mod outbox;
pub mod relay;
