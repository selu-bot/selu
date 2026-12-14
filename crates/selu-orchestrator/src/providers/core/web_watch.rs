//! Core's second own watch: a page.
//!
//! Each look fetches the page under core's fetch policy, takes the text a
//! person would read, and compares it with what was there last time. The
//! page itself is not kept: what is remembered is a fingerprint of the whole
//! text and one of every line, which is enough to say *that* something
//! changed and to show the lines that are new.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::providers::core::fetch::{self, Fetched, Validators};
use crate::providers::core::text;
use crate::providers::core::{CoreError, arg};
use crate::services::digest::sha256_hex;

pub const NAME: &str = "page";
pub const WATCHER: &str = "changes";
pub const TOOL: &str = "read_page";

/// Lines of a page that are fingerprinted.
const MAX_LINES: usize = 3000;
/// How much of what is new is passed on.
const MAX_ADDED_CHARS: usize = 1500;

pub fn declaration() -> Value {
    json!({
        "contract": 1,
        "id": NAME,
        "label": { "en": "Pages", "de": "Seiten" },
        "signals": [{
            "kind": "change",
            "label": { "en": "A page changed", "de": "Eine Seite hat sich geändert" },
            "seen_in": { "en": "a page I watch for you", "de": "einer Seite, auf die ich für dich achte" },
            "description": "The text of a web page that the user, or their Selu on their behalf, chose to watch \
                has changed. `added` holds the lines that are new. It matters when the new text is what the \
                user was waiting for (something became available, a date or a price appeared); a changed \
                counter, date stamp or advert does not.",
            "importance": "normal",
            "urgency": "today",
            "item": {
                "id": "$.id",
                "title": "$.title",
                "topic": ["$.title", "$.added"],
                "refs": ["$.url"]
            }
        }],
        "watchers": [{
            "id": WATCHER,
            "label": { "en": "Changes", "de": "Änderungen" },
            "tool": TOOL,
            "args": {
                "url": "{{config.url}}",
                "seen": "{{cursor.seen}}",
                "lines": "{{cursor.lines}}",
                "etag": "{{cursor.etag}}",
                "modified": "{{cursor.modified}}"
            },
            "items": "$.items",
            "emits": "change",
            "cursor": { "seen": "$.seen", "lines": "$.lines", "etag": "$.etag", "modified": "$.modified" },
            "min_interval_s": 900,
            "max_interval_s": 21600
        }]
    })
}

fn line_hash(line: &str) -> String {
    sha256_hex(line.as_bytes()).chars().take(10).collect()
}

/// A line that says something: clocks, counters and rules made of
/// punctuation change all the time and mean nothing.
fn says_something(line: &str) -> bool {
    line.chars().filter(|ch| ch.is_alphabetic()).count() >= 3
}

/// What a page says right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub title: Option<String>,
    pub lines: Vec<String>,
}

impl Snapshot {
    pub fn of(html: &str) -> Self {
        let (title, lines) = text::page_text(html);
        Self {
            title,
            lines: lines
                .into_iter()
                .filter(|line| says_something(line))
                .take(MAX_LINES)
                .collect(),
        }
    }

    /// The fingerprint of the whole text.
    fn seen(&self) -> String {
        sha256_hex(self.lines.join("\n").as_bytes())
            .chars()
            .take(32)
            .collect()
    }
}

/// What one look found: nothing, or one item that says the page changed
/// and shows the new lines — and what to remember for the next look.
///
/// The first look reports nothing: it is what later looks compare with.
pub fn result(
    url: &str,
    snapshot: &Snapshot,
    seen: Option<&str>,
    lines: Option<&str>,
    validators: &Validators,
) -> Value {
    let now_seen = snapshot.seen();
    let hashes: Vec<String> = snapshot.lines.iter().map(|line| line_hash(line)).collect();
    let mut items = Vec::new();
    if let Some(before) = seen.filter(|before| *before != now_seen) {
        let known: HashSet<&str> = lines.unwrap_or_default().split(',').collect();
        let added: Vec<&str> = snapshot
            .lines
            .iter()
            .zip(&hashes)
            .filter(|(_, hash)| !known.contains(hash.as_str()))
            .map(|(line, _)| line.as_str())
            .collect();
        // Lines that only went away, or moved, are not worth a word.
        if !added.is_empty() {
            let added: String = added.join("\n").chars().take(MAX_ADDED_CHARS).collect();
            items.push(json!({
                // The same new text is one thing, however often the page
                // flips back and forth.
                "id": sha256_hex(format!("{before}>{added}").as_bytes()).chars().take(32).collect::<String>(),
                "title": snapshot.title.clone().unwrap_or_else(|| url.to_string()),
                "url": url,
                "added": added,
            }));
        }
    }
    let mut result = json!({
        "items": items,
        "seen": now_seen,
        "lines": if hashes.is_empty() { "-".to_string() } else { hashes.join(",") },
    });
    if let Some(etag) = &validators.etag {
        result["etag"] = json!(etag);
    }
    if let Some(modified) = &validators.modified {
        result["modified"] = json!(modified);
    }
    result
}

/// The tool behind the watcher: fetch the page and say whether it changed.
pub async fn read(args: &Value) -> Result<Value, CoreError> {
    let url = arg(args, "url").ok_or(CoreError::BadTarget)?;
    let validators = Validators {
        etag: arg(args, "etag").map(str::to_string),
        modified: arg(args, "modified").map(str::to_string),
    };
    match fetch::get(url, &validators).await? {
        Fetched::Unchanged => Ok(json!({ "items": [] })),
        Fetched::Body {
            text, validators, ..
        } => Ok(result(
            url,
            &Snapshot::of(&text),
            arg(args, "seen"),
            arg(args, "lines"),
            &validators,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(body: &str) -> Snapshot {
        Snapshot::of(&format!(
            "<html><head><title>Tickets</title></head><body>{body}</body></html>"
        ))
    }

    #[test]
    fn a_change_is_reported_once_with_the_lines_that_are_new() {
        let url = "https://tickets.example/summer";
        let none = Validators::default();
        let before =
            page("<h1>Summer concert</h1><p>Tickets are not on sale yet.</p><p>12:04:55</p>");
        let first = result(url, &before, None, None, &none);
        // The first look is the baseline.
        assert_eq!(first["items"], json!([]));
        let (seen, lines) = (
            first["seen"].as_str().unwrap().to_string(),
            first["lines"].as_str().unwrap().to_string(),
        );

        // Only the clock moved: not a change.
        let clock =
            page("<h1>Summer concert</h1><p>Tickets are not on sale yet.</p><p>12:09:31</p>");
        let same = result(url, &clock, Some(&seen), Some(&lines), &none);
        assert_eq!(same["items"], json!([]));
        assert_eq!(same["seen"], seen.as_str());

        // New text: one item, with what is new and nothing else.
        let after =
            page("<h1>Summer concert</h1><p>Tickets are on sale now!</p><p>From 39 euros.</p>");
        let changed = result(url, &after, Some(&seen), Some(&lines), &none);
        let items = changed["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["title"], "Tickets");
        assert_eq!(items[0]["url"], url);
        assert_eq!(
            items[0]["added"],
            "Tickets are on sale now!\nFrom 39 euros."
        );
        // The same change seen again from the same starting point has the same id.
        let again = result(url, &after, Some(&seen), Some(&lines), &none);
        assert_eq!(again["items"][0]["id"], items[0]["id"]);

        // Looked at again with what was remembered: nothing new.
        let settled = result(
            url,
            &after,
            changed["seen"].as_str(),
            changed["lines"].as_str(),
            &none,
        );
        assert_eq!(settled["items"], json!([]));

        // Text that only went away is not announced.
        let shorter = page("<h1>Summer concert</h1><p>Tickets are on sale now!</p>");
        let removed = result(
            url,
            &shorter,
            changed["seen"].as_str(),
            changed["lines"].as_str(),
            &none,
        );
        assert_eq!(removed["items"], json!([]));
        assert_ne!(removed["seen"], changed["seen"]);
    }

    #[test]
    fn the_declaration_is_valid_by_the_same_rules_as_a_skills() {
        let tools = crate::providers::core::tools();
        let validated = crate::providers::contract::validate_with_tools(
            crate::providers::contract::Origin::Core,
            &declaration(),
            Some(&tools),
        );
        assert_eq!(validated.status, crate::providers::contract::Status::Ok);
        assert!(validated.problems.is_empty(), "{:?}", validated.problems);
    }
}
