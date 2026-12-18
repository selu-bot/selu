//! Who carries out a verb of a shared concept.
//!
//! The router names no provider. It reads what the loaded skills and the
//! user's device connectors declared under `serves` and picks among them by
//! five rules:
//!
//! 1. **Reading** is answered from the context store, whoever filled it,
//!    with how old it is. When the store is older than the concept's limit
//!    and a provider on the server feeds it, that provider is asked first.
//! 2. **Changing or deleting an item** goes to the provider that owns it.
//! 3. **Creating** goes to the provider the user chose for the concept; with
//!    more than one and no choice yet, the user is asked once. A chosen
//!    device that is not reachable does not hide a provider on the server
//!    that could do it instead.
//! 4. **Acting unattended** prefers providers on the server: a device may
//!    wait for a wake or a tap.
//! 5. **Nobody serves the verb** — it is not offered, or that is said.

use anyhow::Result;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use sqlx::SqlitePool;

use crate::devices::commands;
use crate::proactive::context_store::ContextRow;
use crate::providers::concepts::{self, Concept};
use crate::providers::contract::{Label, Origin};
use crate::providers::registry;
use crate::providers::serve::{self, How, OwnTool};
use crate::providers::wording::Variant;
use crate::services::timestamps::to_rfc3339_utc;
use crate::state::AppState;

/// A provider that can carry out a verb for this user right now.
#[derive(Debug, Clone, PartialEq)]
pub struct Server {
    pub provider_id: String,
    pub origin: Origin,
    pub label: Label,
    pub how: How,
    /// How the provider words the verb, where it said so.
    pub wording: Vec<Variant>,
}

impl Server {
    /// Runs on the server: reachable whether or not a phone is.
    pub fn on_server(&self) -> bool {
        self.origin != Origin::Device
    }
}

/// The part of a provider id after the origin: a capability or a connector.
pub fn provider_key(provider_id: &str) -> &str {
    provider_id
        .split_once(':')
        .map_or(provider_id, |(_, key)| key)
}

/// Whether a provider is there for this user: a skill that is loaded, a
/// connector one of the user's devices offers.
async fn present(state: &AppState, user_id: &str, origin: Origin, provider_id: &str) -> bool {
    match origin {
        // A skill that is loaded and that this person has. When that cannot
        // be read, it is not there.
        Origin::Skill => crate::agents::access::skills_of(state, user_id)
            .await
            .is_ok_and(|skills| crate::providers::skills::find(&skills, provider_id).is_some()),
        Origin::Device => {
            commands::devices_for(&state.db, user_id, None, provider_key(provider_id))
                .await
                .is_ok_and(|devices| !devices.is_empty())
        }
        Origin::Core => false,
    }
}

/// Everybody who serves `<concept>.<verb>` for this user, providers on the
/// server first, then by id — the same order every time.
pub async fn servers(
    state: &AppState,
    user_id: &str,
    concept: &str,
    verb: &str,
) -> Result<Vec<Server>> {
    let mut found = Vec::new();
    for origin in [Origin::Skill, Origin::Device] {
        for provider in registry::list(&state.db, origin).await? {
            let Some(declaration) = provider.declaration else {
                continue;
            };
            let Some(served) = serve::serves(origin, &declaration)
                .into_iter()
                .find(|served| served.concept == concept && served.verb == verb)
            else {
                continue;
            };
            if present(state, user_id, origin, &provider.id).await {
                found.push(Server {
                    provider_id: provider.id,
                    origin,
                    label: declaration.label,
                    how: served.how,
                    wording: served.wording,
                });
            }
        }
    }
    Ok(found)
}

/// A device connector's tool outside any concept, for this user.
#[derive(Debug, Clone, PartialEq)]
pub struct OfferedTool {
    pub provider_id: String,
    pub label: Label,
    pub tool: OwnTool,
}

/// The tools outside any concept the user's device connectors offer.
pub async fn own_tools(state: &AppState, user_id: &str) -> Result<Vec<OfferedTool>> {
    let mut found = Vec::new();
    for provider in registry::list(&state.db, Origin::Device).await? {
        let Some(declaration) = provider.declaration else {
            continue;
        };
        let tools = serve::own_tools(Origin::Device, &declaration);
        if tools.is_empty() || !present(state, user_id, Origin::Device, &provider.id).await {
            continue;
        }
        found.extend(tools.into_iter().map(|tool| OfferedTool {
            provider_id: provider.id.clone(),
            label: declaration.label.clone(),
            tool,
        }));
    }
    Ok(found)
}

/// Whether one of the user's devices that offers the connector is listening
/// right now.
pub async fn reachable_now(state: &AppState, user_id: &str, server: &Server) -> bool {
    if server.on_server() {
        return true;
    }
    commands::devices_for(&state.db, user_id, None, provider_key(&server.provider_id))
        .await
        .is_ok_and(|devices| devices.iter().any(|id| state.commands.is_listening(id)))
}

// ── Where new things go ──────────────────────────────────────────────────────

/// The provider the user chose for new items of a concept.
pub async fn destination(db: &SqlitePool, user_id: &str, concept: &str) -> Result<Option<String>> {
    Ok(sqlx::query_scalar!(
        "SELECT provider_id FROM concept_destinations WHERE user_id = ? AND concept = ?",
        user_id,
        concept
    )
    .fetch_optional(db)
    .await?)
}

pub async fn set_destination(
    db: &SqlitePool,
    user_id: &str,
    concept: &str,
    provider_id: &str,
) -> Result<()> {
    let now = to_rfc3339_utc(Utc::now());
    sqlx::query!(
        "INSERT INTO concept_destinations (user_id, concept, provider_id, chosen_at)
         VALUES (?, ?, ?, ?)
         ON CONFLICT(user_id, concept) DO UPDATE SET
            provider_id = excluded.provider_id, chosen_at = excluded.chosen_at",
        user_id,
        concept,
        provider_id,
        now
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn clear_destination(db: &SqlitePool, user_id: &str, concept: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM concept_destinations WHERE user_id = ? AND concept = ?",
        user_id,
        concept
    )
    .execute(db)
    .await?;
    Ok(())
}

/// The verb that makes a new item of a concept, if the concept has one.
pub fn making_verb(concept: &Concept) -> Option<&'static str> {
    concept.verbs.iter().copied().find(|verb| *verb == "create")
}

// ── The rules ────────────────────────────────────────────────────────────────

/// Where a call goes.
#[derive(Debug, Clone, PartialEq)]
pub enum Route {
    To(Server),
    /// More than one provider could take it and the user has not said
    /// which: they are asked, once.
    Choose(Vec<Server>),
    /// The chosen provider is a device nobody can reach right now, and one
    /// on the server could do it instead.
    Unreachable {
        chosen: Server,
        instead: Server,
    },
    /// Nobody serves it.
    Nobody,
}

fn named<'a>(candidates: &'a [Server], name: &str) -> Option<&'a Server> {
    let wanted = name.trim().to_lowercase();
    candidates.iter().find(|server| {
        server.provider_id == wanted
            || provider_key(&server.provider_id) == wanted
            || server.label.en.to_lowercase() == wanted
            || server.label.de.to_lowercase() == wanted
    })
}

/// Rules 3 and 4: something new, or an act that belongs to no stored item.
///
/// `wanted` is what the user said about where it should go this time, if
/// anything; `unattended` is a run nobody is watching.
pub async fn route_new(
    state: &AppState,
    user_id: &str,
    concept: &str,
    verb: &str,
    wanted: Option<&str>,
    unattended: bool,
) -> Result<Route> {
    let candidates = servers(state, user_id, concept, verb).await?;
    if candidates.is_empty() {
        return Ok(Route::Nobody);
    }
    let stored = destination(&state.db, user_id, concept).await?;
    let chosen = stored
        .as_deref()
        .and_then(|id| candidates.iter().find(|server| server.provider_id == id));

    // What the user says goes — and is remembered when nothing was yet.
    if let Some(name) = wanted {
        if let Some(server) = named(&candidates, name) {
            if chosen.is_none() && candidates.len() > 1 {
                set_destination(&state.db, user_id, concept, &server.provider_id).await?;
            }
            return Ok(Route::To(server.clone()));
        }
    }
    // Rule 4: nobody is at the phone.
    if unattended {
        if let Some(server) = chosen
            .filter(|server| server.on_server())
            .or_else(|| candidates.iter().find(|server| server.on_server()))
        {
            return Ok(Route::To(server.clone()));
        }
    }
    if candidates.len() == 1 {
        return Ok(Route::To(candidates[0].clone()));
    }
    // Rule 3.
    let Some(chosen) = chosen else {
        return Ok(Route::Choose(candidates));
    };
    if !reachable_now(state, user_id, chosen).await {
        if let Some(instead) = candidates.iter().find(|server| server.on_server()) {
            return Ok(Route::Unreachable {
                chosen: chosen.clone(),
                instead: instead.clone(),
            });
        }
    }
    Ok(Route::To(chosen.clone()))
}

/// A stored item of a concept, as the tools hand it around.
#[derive(Debug, Clone)]
pub struct Item {
    pub source_id: String,
    pub provider_id: String,
    pub device_id: Option<String>,
    pub external_id: String,
    pub match_key: Option<String>,
    pub row: ContextRow,
}

impl Item {
    /// What a model passes back to say "this one".
    pub fn reference(&self) -> String {
        format!("{}:{}", self.source_id, self.external_id)
    }

    /// The item as its provider knows it: the stored fields under the
    /// provider's own id.
    pub fn as_provider_knows_it(&self) -> Value {
        let mut item = self.row.data.clone();
        if let Some(object) = item.as_object_mut() {
            object.insert("id".into(), json!(self.external_id));
            object.insert("title".into(), json!(self.row.title));
        }
        item
    }
}

struct ItemRow {
    source_id: String,
    provider_id: String,
    device_id: Option<String>,
    external_id: String,
    match_key: Option<String>,
    title: String,
    starts_at: Option<String>,
    ends_at: Option<String>,
    data_json: String,
    observed_at: String,
    source_name: String,
}

impl From<ItemRow> for Item {
    fn from(row: ItemRow) -> Self {
        Item {
            source_id: row.source_id,
            provider_id: row.provider_id,
            device_id: row.device_id,
            external_id: row.external_id,
            match_key: row.match_key.clone(),
            row: ContextRow {
                match_key: row.match_key.unwrap_or_default(),
                title: row.title,
                starts_at: row.starts_at,
                ends_at: row.ends_at,
                data: serde_json::from_str(&row.data_json).unwrap_or(Value::Null),
                observed_at: row.observed_at,
                source_name: row.source_name,
            },
        }
    }
}

/// The item a reference points at, if it is the user's and still there.
pub async fn item(
    db: &SqlitePool,
    user_id: &str,
    concept: &str,
    reference: &str,
) -> Result<Option<Item>> {
    let Some((source_id, external_id)) = reference.trim().split_once(':') else {
        return Ok(None);
    };
    let row = sqlx::query_as!(
        ItemRow,
        "SELECT c.source_id, s.provider_id, c.device_id, c.external_id, c.match_key, c.title,
                c.starts_at, c.ends_at, c.data_json, c.observed_at, s.name AS source_name
         FROM context_items c JOIN sources s ON s.id = c.source_id
         WHERE c.user_id = ? AND c.concept = ? AND c.source_id = ? AND c.external_id = ?
           AND c.deleted = 0",
        user_id,
        concept,
        source_id,
        external_id
    )
    .fetch_optional(db)
    .await?;
    Ok(row.map(Item::from))
}

/// Rule 2: a change to a stored item goes to the provider that owns it.
/// The same thing held by two providers may be changed through either: the
/// one the reference names first, then whoever else holds it.
pub async fn route_item(
    state: &AppState,
    user_id: &str,
    concept: &str,
    verb: &str,
    item: &Item,
) -> Result<Option<(Server, Item)>> {
    let candidates = servers(state, user_id, concept, verb).await?;
    if let Some(server) = candidates
        .iter()
        .find(|server| server.provider_id == item.provider_id)
    {
        return Ok(Some((server.clone(), item.clone())));
    }
    let Some(match_key) = item.match_key.as_deref() else {
        return Ok(None);
    };
    let twins = sqlx::query_as!(
        ItemRow,
        "SELECT c.source_id, s.provider_id, c.device_id, c.external_id, c.match_key, c.title,
                c.starts_at, c.ends_at, c.data_json, c.observed_at, s.name AS source_name
         FROM context_items c JOIN sources s ON s.id = c.source_id
         WHERE c.user_id = ? AND c.concept = ? AND c.match_key = ? AND c.deleted = 0
         ORDER BY c.observed_at DESC",
        user_id,
        concept,
        match_key
    )
    .fetch_all(&state.db)
    .await?;
    for twin in twins.into_iter().map(Item::from) {
        if let Some(server) = candidates
            .iter()
            .find(|server| server.provider_id == twin.provider_id)
        {
            return Ok(Some((server.clone(), twin)));
        }
    }
    Ok(None)
}

/// What a read asks for.
#[derive(Debug, Clone, Default)]
pub struct Search {
    pub from: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    /// Words that must appear in the item.
    pub text: Option<String>,
    pub limit: usize,
}

/// Rule 1: read a concept from the context store, whoever filled it. The
/// same thing reported twice is returned once, as it was last observed.
pub async fn read(
    state: &AppState,
    user_id: &str,
    concept: &Concept,
    search: &Search,
    now: DateTime<Utc>,
) -> Result<Vec<Item>> {
    refresh_stale(state, user_id, concept, now).await;
    let from = search.from.map(to_rfc3339_utc);
    let until = search.until.map(to_rfc3339_utc);
    let rows = sqlx::query_as!(
        ItemRow,
        "SELECT c.source_id, s.provider_id, c.device_id, c.external_id, c.match_key, c.title,
                c.starts_at, c.ends_at, c.data_json, c.observed_at, s.name AS source_name
         FROM context_items c JOIN sources s ON s.id = c.source_id
         WHERE c.user_id = ?1 AND c.concept = ?2 AND c.deleted = 0
           AND s.enabled = 1 AND s.stopped_by_user = 0
           AND (?3 IS NULL OR (c.starts_at IS NOT NULL AND c.starts_at < ?3))
           AND (?4 IS NULL OR (c.starts_at IS NOT NULL AND COALESCE(c.ends_at, c.starts_at) >= ?4))
         ORDER BY c.starts_at IS NULL, c.starts_at, c.observed_at DESC
         LIMIT 2000",
        user_id,
        concept.name,
        until,
        from
    )
    .fetch_all(&state.db)
    .await?;
    let words: Vec<String> = search
        .text
        .as_deref()
        .unwrap_or_default()
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();
    for row in rows {
        let haystack = format!("{} {}", row.title, row.data_json).to_lowercase();
        if !words.iter().all(|word| haystack.contains(word)) {
            continue;
        }
        let key = row
            .match_key
            .clone()
            .unwrap_or_else(|| format!("{}:{}", row.source_id, row.external_id));
        if !seen.insert(key) {
            continue;
        }
        items.push(Item::from(row));
        if items.len() >= search.limit.max(1) {
            break;
        }
    }
    Ok(items)
}

/// Ask the providers on the server that feed a concept again when what is
/// stored from them is older than the concept's limit. A device's part of
/// the store is as old as its last sync; that is shown, not hidden.
async fn refresh_stale(state: &AppState, user_id: &str, concept: &Concept, now: DateTime<Utc>) {
    let limit = to_rfc3339_utc(now - Duration::seconds(concept.fresh_for_s()));
    let sources = match sqlx::query!(
        r#"SELECT id as "id!", provider_id, decl_id FROM sources
           WHERE user_id = ? AND mode = 'watch' AND enabled = 1 AND stopped_by_user = 0
             AND (last_ok_at IS NULL OR last_ok_at < ?)"#,
        user_id,
        limit
    )
    .fetch_all(&state.db)
    .await
    {
        Ok(sources) => sources,
        Err(error) => {
            tracing::warn!("Could not look for stale sources: {error:#}");
            return;
        }
    };
    for source in sources {
        let feeds_it = registry::get_declaration(&state.db, &source.provider_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|declaration| {
                declaration
                    .context
                    .iter()
                    .any(|feed| feed.id == source.decl_id && feed.concept == concept.name)
            });
        if !feeds_it {
            continue;
        }
        if let Err(error) = crate::providers::watch::poll(state, &source.id, now).await {
            tracing::warn!(source_id = %source.id, "Could not refresh a source before reading: {error:#}");
        }
    }
}

/// Whether anything fills a concept for this user: then reading it is
/// worth offering.
pub async fn is_filled(db: &SqlitePool, user_id: &str, concept: &str) -> Result<bool> {
    Ok(sqlx::query_scalar!(
        r#"SELECT EXISTS(
             SELECT 1 FROM context_items c JOIN sources s ON s.id = c.source_id
             WHERE c.user_id = ? AND c.concept = ? AND c.deleted = 0
               AND s.enabled = 1 AND s.stopped_by_user = 0) as "filled!: bool""#,
        user_id,
        concept
    )
    .fetch_one(db)
    .await?)
}

/// One concept's destination, as the user is shown it.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct Destination {
    pub concept: &'static str,
    /// The provider new items go to; `None` until the user chose, unless
    /// only one could take them.
    pub chosen: Option<String>,
    pub options: Vec<DestinationOption>,
}

#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct DestinationOption {
    pub provider_id: String,
    pub name: String,
    /// On the user's phone rather than on the server.
    pub on_device: bool,
}

/// Where new items of each concept can go for this user. Concepts nobody
/// can make anything of are left out.
pub async fn destinations(
    state: &AppState,
    user_id: &str,
    language: &str,
) -> Result<Vec<Destination>> {
    let mut found = Vec::new();
    for concept in concepts::all() {
        let Some(verb) = making_verb(concept) else {
            continue;
        };
        let candidates = servers(state, user_id, concept.name, verb).await?;
        if candidates.is_empty() {
            continue;
        }
        let stored = destination(&state.db, user_id, concept.name).await?;
        let chosen = stored
            .filter(|id| candidates.iter().any(|server| &server.provider_id == id))
            .or_else(|| (candidates.len() == 1).then(|| candidates[0].provider_id.clone()));
        found.push(Destination {
            concept: concept.name,
            chosen,
            options: candidates
                .iter()
                .map(|server| DestinationOption {
                    provider_id: server.provider_id.clone(),
                    name: server.label.for_language(language).to_string(),
                    on_device: !server.on_server(),
                })
                .collect(),
        });
    }
    Ok(found)
}

/// The user's time zone, for whoever shows items.
pub async fn zone(db: &SqlitePool, user_id: &str) -> Tz {
    crate::proactive::user_time_zone(db, user_id).await
}
