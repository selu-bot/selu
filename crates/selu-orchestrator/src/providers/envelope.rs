//! From one item a provider returned to the signal envelope, by nothing but
//! the declared `item` block: which fields are the id and the title, which
//! name people, what it is about, which references and times it carries and
//! what the provider itself thinks of it.

use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

use crate::providers::concepts;
use crate::providers::declared::{IMPORTANCE_LEVELS, SignalKind, URGENCY_LEVELS};
use crate::providers::ingest::SignalEnvelope;
use crate::providers::paths::{Path, ValueSpec, scalar_text};
use crate::services::digest::sha256_hex;
use crate::services::timestamps::to_rfc3339_utc;

const MAX_PEOPLE: usize = 10;
const MAX_REFS: usize = 8;
const MAX_TOPIC_CHARS: usize = 400;
/// An item larger than this is not kept with the signal; the run reads it
/// with the declared detail tool instead.
const MAX_ITEM_BYTES: usize = 16 * 1024;

/// A declared kind with its paths parsed.
#[derive(Debug, Clone)]
pub struct CompiledKind {
    pub declared: SignalKind,
    id: ValueSpec,
    title: ValueSpec,
    occurred_at: Option<Path>,
    people: Vec<(Path, String, Option<Path>, Option<String>)>,
    topic: Vec<Path>,
    refs: Vec<Path>,
    times: Vec<(Path, Option<String>)>,
    hint_importance: Option<Path>,
    hint_urgency: Option<Path>,
}

impl CompiledKind {
    /// Parse the stored strings again. A stored kind passed validation, so
    /// this only fails if the stored copy was damaged.
    pub fn compile(declared: &SignalKind) -> Option<Self> {
        let path = |raw: &String| Path::parse(raw).ok();
        let item = &declared.item;
        Some(Self {
            id: ValueSpec::parse(&item.id).ok()?,
            title: ValueSpec::parse(&item.title).ok()?,
            occurred_at: match &item.occurred_at {
                Some(raw) => Some(path(raw)?),
                None => None,
            },
            people: item
                .people
                .iter()
                .map(|field| {
                    Some((
                        path(&field.path)?,
                        field.kind.clone(),
                        match &field.name {
                            Some(name) => Some(path(name)?),
                            None => None,
                        },
                        field.role.clone(),
                    ))
                })
                .collect::<Option<_>>()?,
            topic: item.topic.iter().map(path).collect::<Option<_>>()?,
            refs: item.refs.iter().map(path).collect::<Option<_>>()?,
            times: item
                .times
                .iter()
                .map(|field| Some((path(&field.path)?, field.role.clone())))
                .collect::<Option<_>>()?,
            hint_importance: match &item.hints.importance {
                Some(raw) => Some(path(raw)?),
                None => None,
            },
            hint_urgency: match &item.hints.urgency {
                Some(raw) => Some(path(raw)?),
                None => None,
            },
            declared: declared.clone(),
        })
    }

    /// Read one item. `None` when it lacks the declared id or title.
    pub fn read(
        &self,
        provider_id: &str,
        source_id: &str,
        item: &Value,
        tz: Tz,
        now: DateTime<Utc>,
    ) -> Option<SignalEnvelope> {
        let clip = |text: String, max: usize| text.chars().take(max).collect::<String>();
        let external_id = clip(self.id.text(item)?, 255);
        let title = clip(self.title.text(item)?, 200);

        // Who the item names, as the provider wrote it: not resolved yet.
        let mut people = Vec::new();
        for (path, kind, name, role) in &self.people {
            for found in path.all(item) {
                let Some(value) = scalar_text(found).filter(|value| !value.is_empty()) else {
                    continue;
                };
                if people.len() >= MAX_PEOPLE {
                    break;
                }
                let name = name
                    .as_ref()
                    .and_then(|path| path.first(item))
                    .and_then(scalar_text)
                    .filter(|name| !name.is_empty())
                    .map(|name| clip(name, 200));
                people.push(json!({
                    "type": kind,
                    "value": clip(value, 200),
                    "name": name,
                    "role": role,
                }));
            }
        }
        let texts = |paths: &[Path]| -> Vec<String> {
            paths
                .iter()
                .flat_map(|path| path.all(item))
                .filter_map(scalar_text)
                .filter(|text| !text.is_empty())
                .collect()
        };
        // A reference means something inside its provider: the same number
        // from another provider is another thing.
        let mut refs: Vec<String> = texts(&self.refs)
            .into_iter()
            .map(|reference| format!("{provider_id}:{}", clip(reference, 200)))
            .collect();
        refs.dedup();
        refs.truncate(MAX_REFS);
        let topic = clip(texts(&self.topic).join(" · "), MAX_TOPIC_CHARS);

        let times: Vec<(Option<String>, DateTime<Utc>)> = self
            .times
            .iter()
            .filter_map(|(path, role)| {
                Some((role.clone(), concepts::parse_time(path.first(item)?, tz)?))
            })
            .collect();
        let hint = |path: &Option<Path>, allowed: &[&str], default: &Option<String>| {
            path.as_ref()
                .and_then(|path| path.first(item))
                .and_then(scalar_text)
                .map(|value| value.to_ascii_lowercase())
                .filter(|value| allowed.contains(&value.as_str()))
                .or_else(|| default.clone())
        };
        let occurred_at = self
            .occurred_at
            .as_ref()
            .and_then(|path| path.first(item))
            .and_then(|value| concepts::parse_time(value, tz))
            .filter(|at| *at <= now)
            .unwrap_or(now);

        let mut payload = json!({
            "declared_kind": self.declared.kind,
            "external_id": external_id,
            "times": times
                .iter()
                .map(|(role, at)| json!({ "role": role, "at": to_rfc3339_utc(*at) }))
                .collect::<Vec<_>>(),
        });
        if item.to_string().len() <= MAX_ITEM_BYTES {
            payload["item"] = item.clone();
        } else {
            payload["item_too_large"] = json!(true);
        }

        Some(SignalEnvelope {
            kind: format!("{provider_id}.{}", self.declared.kind),
            dedup_key: format!(
                "item:{source_id}:{}:{}",
                self.declared.kind,
                &sha256_hex(external_id.as_bytes())[..24]
            ),
            title,
            people: Value::Array(people),
            refs: json!(refs),
            topic: (!topic.is_empty()).then_some(topic),
            hint_importance: hint(
                &self.hint_importance,
                IMPORTANCE_LEVELS,
                &self.declared.importance,
            ),
            hint_urgency: hint(&self.hint_urgency, URGENCY_LEVELS, &self.declared.urgency),
            payload,
            occurred_at,
            expires_at: None,
        })
    }
}
