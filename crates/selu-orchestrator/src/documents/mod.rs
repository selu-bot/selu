//! Documents in a conversation: a PDF the person sent or a skill made.
//!
//! - [`pdf`] reads the file itself (pages, text, bookmarks, a page as a
//!   picture), with nothing but the bytes.
//! - [`store`] keeps what was read beside the file, and searches it.
//! - [`reading`] decides how a document reaches the model: the file, its
//!   text, or an overview to read from.
//! - [`tools`] are what the model reads, searches and looks at pages with.
pub mod pdf;
pub mod reading;
pub mod store;
pub mod tools;
