//! Device identity and the one sync call.
//!
//! A device is an optional add-on: it offers more things to look at and more
//! tools. Nothing in the engine waits for one. A device connector's data is
//! handed to `providers::ingest` like any other provider's — there is no
//! handler per connector here.

pub mod addresses;
pub mod commands;
pub mod reach;
pub mod registry;
pub mod sync;
