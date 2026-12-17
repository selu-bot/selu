//! Core's first own watch: a feed (RSS or Atom).
//!
//! Declared like a skill declares a watcher, and polled by the same runner.
//! The one thing that differs is where the tool runs: here, in core, instead
//! of in a skill's container.

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

use crate::providers::core::fetch::{self, Fetched, Validators};
use crate::providers::core::text::{self, Token};
use crate::providers::core::{CoreError, arg};
use crate::services::digest::sha256_hex;
use crate::services::timestamps::to_rfc3339_utc;

pub const NAME: &str = "feed";
pub const WATCHER: &str = "entries";
pub const TOOL: &str = "read_feed";

/// Entries taken from one look at a feed.
const MAX_ENTRIES: usize = 100;
/// Entries a feed is remembered by, so the same one is never reported twice.
const MAX_KNOWN: usize = 400;
const MAX_SUMMARY_CHARS: usize = 500;

/// What core declares about feeds — the same shape a skill's package has.
pub fn declaration() -> Value {
    json!({
        "contract": 1,
        "id": NAME,
        "label": { "en": "News feeds", "de": "Nachrichten-Feeds" },
        "signals": [{
            "kind": "entry",
            "label": { "en": "New entry", "de": "Neuer Eintrag" },
            "seen_in": { "en": "a feed you follow", "de": "einem Feed, dem du folgst" },
            "description": "A new entry appeared in a news feed that the user, or their Selu on their behalf, \
                chose to follow. It matters when it is what the user said they are waiting for or interested in; \
                most entries are routine and can wait for a briefing or be left out.",
            "importance": "normal",
            "urgency": "whenever",
            "item": {
                "id": "$.id",
                "title": "{{feed}}: {{title}}",
                "occurred_at": "$.published",
                "topic": ["$.title", "$.summary"],
                "refs": ["$.link"]
            }
        }],
        "watchers": [{
            "id": WATCHER,
            "label": { "en": "New entries", "de": "Neue Einträge" },
            "tool": TOOL,
            "args": {
                "url": "{{config.url}}",
                "known": "{{cursor.known}}",
                "etag": "{{cursor.etag}}",
                "modified": "{{cursor.modified}}"
            },
            "items": "$.items",
            "emits": "entry",
            "cursor": { "known": "$.known", "etag": "$.etag", "modified": "$.modified" },
            "min_interval_s": 900,
            "max_interval_s": 21600
        }]
    })
}

/// One entry of a feed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub link: Option<String>,
    pub summary: Option<String>,
    pub published: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Feed {
    pub title: Option<String>,
    pub entries: Vec<Entry>,
}

fn parse_date(raw: &str) -> Option<String> {
    let raw = raw.trim();
    DateTime::parse_from_rfc3339(raw)
        .or_else(|_| DateTime::parse_from_rfc2822(raw))
        .ok()
        .map(|at| to_rfc3339_utc(at.with_timezone(&Utc)))
}

/// Read a feed. `None` when the text is neither RSS nor Atom.
pub fn parse(xml: &str) -> Option<Feed> {
    let tokens = text::tokens(xml);
    // Is this a feed at all? The first element says.
    let root = tokens.iter().find_map(|token| match token {
        Token::Open { name, .. } => Some(name.as_str()),
        _ => None,
    })?;
    if !matches!(root, "rss" | "feed" | "rdf:rdf") {
        return None;
    }

    let mut feed = Feed::default();
    let mut entry: Option<Entry> = None;
    // The element whose text is being read, and the text so far.
    let mut field: Option<String> = None;
    let mut buffer = String::new();
    // How deep inside an entry (or the feed's head) the reader is; fields
    // are only read directly below.
    let mut depth_in_entry = 0usize;
    let mut depth = 0usize;

    for token in tokens {
        match token {
            Token::Open {
                name,
                attributes,
                closed,
            } => {
                if !closed {
                    depth += 1;
                }
                if matches!(name.as_str(), "item" | "entry") && entry.is_none() {
                    entry = Some(Entry::default());
                    depth_in_entry = depth;
                    continue;
                }
                let attribute = |key: &str| {
                    attributes
                        .iter()
                        .find(|(name, _)| name == key)
                        .map(|(_, value)| value.trim().to_string())
                };
                if let Some(current) = entry.as_mut() {
                    if depth != depth_in_entry + usize::from(!closed) {
                        continue;
                    }
                    // Atom: `<link href="…"/>`; the one without `rel`, or
                    // `rel="alternate"`, is the entry itself.
                    if name == "link" {
                        let rel = attribute("rel");
                        if let Some(href) = attribute("href").filter(|href| !href.is_empty()) {
                            if rel.as_deref().is_none_or(|rel| rel == "alternate")
                                || current.link.is_none()
                            {
                                current.link = Some(href);
                            }
                            continue;
                        }
                    }
                    if !closed {
                        field = Some(name);
                        buffer.clear();
                    }
                } else if !closed && name == "title" && feed.title.is_none() && depth <= 3 {
                    field = Some(name);
                    buffer.clear();
                }
            }
            Token::Text(text) => {
                if field.is_some() {
                    buffer.push_str(&text);
                }
            }
            Token::Close(name) => {
                depth = depth.saturating_sub(1);
                if matches!(name.as_str(), "item" | "entry") && depth < depth_in_entry {
                    if let Some(mut done) = entry.take() {
                        if done.id.is_empty() {
                            done.id = done.link.clone().unwrap_or_else(|| done.title.clone());
                        }
                        if !done.id.is_empty()
                            && !done.title.is_empty()
                            && feed.entries.len() < MAX_ENTRIES
                        {
                            feed.entries.push(done);
                        }
                    }
                    field = None;
                    continue;
                }
                if field.as_deref() != Some(name.as_str()) {
                    continue;
                }
                field = None;
                let value = buffer.trim().to_string();
                buffer.clear();
                if value.is_empty() {
                    continue;
                }
                match entry.as_mut() {
                    None => feed.title = Some(text::plain(&value, 120)),
                    Some(current) => match name.as_str() {
                        "title" => current.title = text::plain(&value, 200),
                        "guid" | "id" => current.id = value.chars().take(400).collect(),
                        "link" => {
                            current.link.get_or_insert(value);
                        }
                        "description" | "summary" => {
                            current.summary = Some(text::plain(&value, MAX_SUMMARY_CHARS));
                        }
                        "content" | "content:encoded" => {
                            current
                                .summary
                                .get_or_insert_with(|| text::plain(&value, MAX_SUMMARY_CHARS));
                        }
                        "pubdate" | "published" | "dc:date" => {
                            current.published = parse_date(&value).or(current.published.take());
                        }
                        "updated" => {
                            if current.published.is_none() {
                                current.published = parse_date(&value);
                            }
                        }
                        _ => {}
                    },
                }
            }
        }
    }
    Some(feed)
}

fn short_hash(id: &str) -> String {
    sha256_hex(id.as_bytes()).chars().take(12).collect()
}

/// What one look at a feed found: the entries that were not there last
/// time, and what to remember for the next look.
///
/// The first look reports nothing — what is already in a feed when it is
/// added is not news.
pub fn result(feed: &Feed, known: Option<&str>, validators: &Validators) -> Value {
    let known_now: Vec<String> = feed
        .entries
        .iter()
        .map(|entry| short_hash(&entry.id))
        .collect();
    let name = feed.title.clone().unwrap_or_default();
    let items: Vec<Value> = match known {
        None => Vec::new(),
        Some(known) => {
            let before: std::collections::HashSet<&str> = known.split(',').collect();
            feed.entries
                .iter()
                .zip(&known_now)
                .filter(|(_, hash)| !before.contains(hash.as_str()))
                .map(|(entry, _)| {
                    json!({
                        "id": entry.id,
                        "feed": name,
                        "title": entry.title,
                        "link": entry.link,
                        "summary": entry.summary,
                        "published": entry.published,
                    })
                })
                .collect()
        }
    };
    // Entries that scrolled out of the feed are remembered a while longer,
    // so one that comes back is not new again.
    let mut remembered = known_now;
    if let Some(known) = known {
        for hash in known.split(',') {
            if remembered.len() >= MAX_KNOWN {
                break;
            }
            if !hash.is_empty() && hash != "-" && !remembered.iter().any(|kept| kept == hash) {
                remembered.push(hash.to_string());
            }
        }
    }
    let mut result = json!({
        "items": items,
        // Never empty: an empty text would read as "never looked".
        "known": if remembered.is_empty() { "-".to_string() } else { remembered.join(",") },
    });
    if let Some(etag) = &validators.etag {
        result["etag"] = json!(etag);
    }
    if let Some(modified) = &validators.modified {
        result["modified"] = json!(modified);
    }
    result
}

/// The tool behind the watcher: fetch the feed and say what is new.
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
        } => {
            let feed = parse(&text).ok_or(CoreError::NotReadable)?;
            Ok(result(&feed, arg(args, "known"), &validators))
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) const RSS: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<rss version="2.0" xmlns:content="http://purl.org/rss/1.0/modules/content/">
 <channel>
  <title>Harbour &amp; Tide News</title>
  <link>https://news.example/</link>
  <image><title>logo</title><url>https://news.example/logo.png</url></image>
  <item>
   <title>Ferry timetable changes in March</title>
   <link>https://news.example/ferry</link>
   <guid isPermaLink="false">post-41</guid>
   <pubDate>Mon, 14 Dec 2026 08:30:00 +0100</pubDate>
   <description><![CDATA[<p>The <b>early ferry</b> leaves ten minutes sooner.</p>]]></description>
  </item>
  <item>
   <title>Harbour festival announced</title>
   <link>https://news.example/festival</link>
   <description>Three days in July.</description>
  </item>
 </channel>
</rss>"#;

    const ATOM: &str = r#"<feed xmlns="http://www.w3.org/2005/Atom">
  <title type="text">Release notes</title>
  <link rel="self" href="https://rel.example/feed.atom"/>
  <entry>
    <title>Version 2.4</title>
    <id>tag:rel.example,2026:2.4</id>
    <link rel="enclosure" href="https://rel.example/2.4.zip"/>
    <link rel="alternate" href="https://rel.example/2.4"/>
    <updated>2026-12-13T10:00:00Z</updated>
    <author><name>Build</name><title>ignored</title></author>
    <content type="html">&lt;p&gt;Fixes &amp;amp; speed-ups.&lt;/p&gt;</content>
  </entry>
</feed>"#;

    #[test]
    fn rss_and_atom_are_read_into_the_same_entries() {
        let feed = parse(RSS).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Harbour & Tide News"));
        assert_eq!(feed.entries.len(), 2);
        assert_eq!(
            feed.entries[0],
            Entry {
                id: "post-41".into(),
                title: "Ferry timetable changes in March".into(),
                link: Some("https://news.example/ferry".into()),
                summary: Some("The early ferry leaves ten minutes sooner.".into()),
                published: Some("2026-12-14T07:30:00.000Z".into()),
            }
        );
        // Without an id of its own an entry goes by its address.
        assert_eq!(feed.entries[1].id, "https://news.example/festival");

        let feed = parse(ATOM).unwrap();
        assert_eq!(feed.title.as_deref(), Some("Release notes"));
        assert_eq!(
            feed.entries,
            vec![Entry {
                id: "tag:rel.example,2026:2.4".into(),
                title: "Version 2.4".into(),
                link: Some("https://rel.example/2.4".into()),
                summary: Some("Fixes & speed-ups.".into()),
                published: Some("2026-12-13T10:00:00.000Z".into()),
            }]
        );

        assert!(parse("<html><body>A page</body></html>").is_none());
        assert!(parse("not markup at all").is_none());
    }

    #[test]
    fn the_first_look_reports_nothing_and_later_ones_only_what_is_new() {
        let mut feed = parse(RSS).unwrap();
        let first = result(&feed, None, &Validators::default());
        assert_eq!(first["items"], json!([]));
        let known = first["known"].as_str().unwrap().to_string();
        assert_eq!(known.split(',').count(), 2);

        // Nothing new: nothing reported.
        assert_eq!(
            result(&feed, Some(&known), &Validators::default())["items"],
            json!([])
        );

        // One new entry, and an old one scrolls out.
        feed.entries.remove(1);
        feed.entries.insert(
            0,
            Entry {
                id: "post-42".into(),
                title: "Storm warning".into(),
                ..Entry::default()
            },
        );
        let second = result(
            &feed,
            Some(&known),
            &Validators {
                etag: Some("\"e2\"".into()),
                modified: None,
            },
        );
        assert_eq!(second["items"].as_array().unwrap().len(), 1);
        assert_eq!(second["items"][0]["id"], "post-42");
        assert_eq!(second["items"][0]["feed"], "Harbour & Tide News");
        assert_eq!(second["etag"], "\"e2\"");
        // The entry that scrolled out is still known, so it cannot come back as new.
        assert_eq!(second["known"].as_str().unwrap().split(',').count(), 3);

        // An empty feed is still "looked at".
        let empty = result(&Feed::default(), None, &Validators::default());
        assert_eq!(empty["known"], "-");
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
