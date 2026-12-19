//! Providers: one contract for everything that reports to the Selu.
//!
//! A provider declares; core handles. A skill declares in its manifest, a
//! device connector in the descriptor the app sends, and core's own doors
//! through the same types. `ingest` takes a declared entry and items and does
//! not know which origin it is serving.
//!
//! No file here is named after a skill or a connector, and none handles one.

pub mod concepts;
pub mod connection;
pub mod contract;
pub mod core;
pub mod declared;
pub mod envelope;
pub mod inbound;
pub mod ingest;
pub mod listen;
pub mod paths;
pub mod people;
pub mod registry;
pub mod routing;
pub mod serve;
pub mod skills;
pub mod tools;
pub mod watch;
pub mod wording;
