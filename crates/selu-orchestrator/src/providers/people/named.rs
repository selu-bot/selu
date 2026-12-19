//! Who a signal names: the people fields of an item, as its provider wrote
//! them, resolved against `people`.
//!
//! Two kinds of match are kept apart. An address, a number or an account
//! that the user's own data confirmed for a person is a match on an
//! identifier and counts fully. A display name is free text anyone can
//! write: it only ever "looks like" someone. What a provider reports about
//! someone unknown is stored unconfirmed, with importance 0, and matching it
//! again later is no better than a name.

use anyhow::Result;
use serde_json::{Value, json};
use sqlx::SqlitePool;
use uuid::Uuid;

use super::{clip, normalise_identifier, normalise_name};

/// `people_json.match`: a confirmed identifier.
pub const MATCH_IDENTIFIER: &str = "identifier";
/// An identifier only a provider reported.
pub const MATCH_UNCONFIRMED: &str = "unconfirmed";
/// The display name alone.
pub const MATCH_NAME: &str = "name";

/// Field types that carry a name, not a way to reach someone. The second
/// group names an organisation.
const NAME_TYPES: &[&str] = &["name", "display_name"];
const ORG_TYPES: &[&str] = &["org", "organisation", "organization", "company"];

struct Found {
    person_id: String,
    name: String,
    matched: &'static str,
}

async fn by_identifier(
    db: &SqlitePool,
    user_id: &str,
    kind: &str,
    value: &str,
) -> Result<Option<Found>> {
    let row = sqlx::query!(
        r#"SELECT p.id as "id!", p.name,
                  COALESCE(json_extract(j.value, '$.confirmed'), 0) as "confirmed!: bool"
           FROM people p, json_each(p.identifiers_json) j
           WHERE p.user_id = ? AND json_extract(j.value, '$.type') = ?
             AND json_extract(j.value, '$.value') = ?
           ORDER BY 3 DESC, p.importance DESC, p.id LIMIT 1"#,
        user_id,
        kind,
        value
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(|row| Found {
        person_id: row.id,
        name: row.name,
        matched: if row.confirmed {
            MATCH_IDENTIFIER
        } else {
            MATCH_UNCONFIRMED
        },
    }))
}

async fn by_name(db: &SqlitePool, user_id: &str, name: &str) -> Result<Option<Found>> {
    let wanted = normalise_name(name);
    if wanted.is_empty() {
        return Ok(None);
    }
    let rows = sqlx::query!(
        r#"SELECT id as "id!", name, nickname FROM people WHERE user_id = ?
           ORDER BY importance DESC, id"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .find(|row| {
            normalise_name(&row.name) == wanted
                || row
                    .nickname
                    .as_deref()
                    .is_some_and(|nickname| normalise_name(nickname) == wanted)
        })
        .map(|row| Found {
            person_id: row.id,
            name: row.name,
            matched: MATCH_NAME,
        }))
}

/// Resolve what an item says about who it names (`[{type, value, name?,
/// role?}]`) into `signals.people_json`: `[{person_id, match, name, role}]`.
/// Someone nobody knows yet is created with importance 0.
pub async fn resolve(
    db: &SqlitePool,
    user_id: &str,
    provider_id: &str,
    named: &Value,
) -> Result<Value> {
    let mut resolved: Vec<Value> = Vec::new();
    for entry in named.as_array().into_iter().flatten() {
        let field = |key: &str| {
            entry
                .get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let (Some(kind), Some(value)) = (field("type"), field("value")) else {
            continue;
        };
        let kind = kind.to_ascii_lowercase();
        let is_org = ORG_TYPES.contains(&kind.as_str());
        let is_name = is_org || NAME_TYPES.contains(&kind.as_str());
        let identifier = if is_name {
            None
        } else {
            normalise_identifier(&kind, value)
        };
        let stated_name = field("name").or(is_name.then_some(value));

        let mut found = None;
        if let Some(identifier) = &identifier {
            found = by_identifier(db, user_id, &identifier.kind, &identifier.value).await?;
        }
        if found.is_none() {
            if let Some(name) = stated_name {
                found = by_name(db, user_id, name).await?;
            }
        }
        let found = match found {
            Some(found) => found,
            None => {
                // Nobody the user's Selu has met: remembered as reported,
                // mattering to nobody until the user says otherwise.
                let name = clip(stated_name.unwrap_or(value), 120);
                if name.is_empty() {
                    continue;
                }
                let id = Uuid::new_v4().to_string();
                let identifiers = match &identifier {
                    Some(identifier) => json!([{
                        "type": identifier.kind,
                        "value": identifier.value,
                        "provider_id": provider_id,
                        "confirmed": false,
                    }]),
                    None => json!([]),
                }
                .to_string();
                let person_kind = if is_org { "org" } else { "person" };
                sqlx::query!(
                    "INSERT INTO people (id, user_id, kind, name, importance, identifiers_json, source)
                     VALUES (?, ?, ?, ?, 0, ?, ?)",
                    id,
                    user_id,
                    person_kind,
                    name,
                    identifiers,
                    provider_id
                )
                .execute(db)
                .await?;
                Found {
                    person_id: id,
                    name,
                    matched: if identifier.is_some() {
                        MATCH_UNCONFIRMED
                    } else {
                        MATCH_NAME
                    },
                }
            }
        };
        if resolved
            .iter()
            .any(|known| known["person_id"] == found.person_id.as_str())
        {
            continue;
        }
        resolved.push(json!({
            "person_id": found.person_id,
            "match": found.matched,
            "name": found.name,
            "stated_name": stated_name.filter(|stated| *stated != found.name),
            // The source told them apart by a number, an address or an
            // account, whoever they turned out to be.
            "identified": identifier.is_some(),
            "role": field("role"),
        }));
    }
    Ok(Value::Array(resolved))
}
