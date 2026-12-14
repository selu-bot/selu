//! Core's own watches: a feed and a page.
//!
//! Neither is tied to a product, and neither has a path of its own: each is
//! a `core:` provider that declares a kind and a watcher through the same
//! types a skill's package uses, is validated by the same rules, and is
//! polled, paced and listed by the same code. The one difference is where
//! the declared tool runs — here, in core, instead of in a container.

pub mod feed;
pub mod fetch;
pub mod text;
pub mod watches;
pub mod web_watch;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::SqlitePool;

use crate::providers::contract::Origin;
use crate::providers::declared::{RISK_READ, ToolInfo};
use crate::providers::registry;

/// Why one of core's tools could not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoreError {
    /// The watch has no usable address.
    BadTarget,
    /// The address may not be fetched, or did not answer.
    Fetch(fetch::FetchError),
    /// What came back is not what this watch reads.
    NotReadable,
    /// Not one of core's tools.
    UnknownTool,
}

impl From<fetch::FetchError> for CoreError {
    fn from(error: fetch::FetchError) -> Self {
        Self::Fetch(error)
    }
}

/// A non-empty text argument.
pub(crate) fn arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// The tools core's declarations may name. All of them only read.
pub fn tools() -> Vec<ToolInfo> {
    [feed::TOOL, web_watch::TOOL]
        .into_iter()
        .map(|name| ToolInfo {
            name: name.to_string(),
            risk: Some(RISK_READ.to_string()),
        })
        .collect()
}

pub fn feed_provider_id() -> String {
    registry::provider_id(Origin::Core, feed::NAME)
}

pub fn page_provider_id() -> String {
    registry::provider_id(Origin::Core, web_watch::NAME)
}

/// Whether a provider id is one of core's own watches.
pub fn is_own_watch(provider_id: &str) -> bool {
    provider_id == feed_provider_id() || provider_id == page_provider_id()
}

/// Store what core declares about its own watches, like any provider's
/// declaration. Cheap when nothing changed.
pub async fn ensure(db: &SqlitePool) -> Result<()> {
    let tools = tools();
    for declaration in [feed::declaration(), web_watch::declaration()] {
        registry::store_declaration_with_tools(db, Origin::Core, &declaration, Some(&tools))
            .await?
            .context("one of core's own watches could not be declared")?;
    }
    Ok(())
}

/// Call one of core's tools. The counterpart of invoking a skill's tool in
/// its container; the result has the same form.
pub async fn call(tool: &str, args: &Value) -> Result<Value, CoreError> {
    match tool {
        feed::TOOL => feed::read(args).await,
        web_watch::TOOL => web_watch::read(args).await,
        _ => Err(CoreError::UnknownTool),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::tests as fixtures;

    #[tokio::test]
    async fn cores_watches_are_stored_as_providers_like_any_other() {
        let db = fixtures::test_db().await;
        ensure(&db).await.unwrap();
        ensure(&db).await.unwrap();
        let stored = registry::list(&db, Origin::Core).await.unwrap();
        let ids: Vec<&str> = stored.iter().map(|provider| provider.id.as_str()).collect();
        assert!(ids.contains(&feed_provider_id().as_str()));
        assert!(ids.contains(&page_provider_id().as_str()));
        for provider in stored.iter().filter(|provider| is_own_watch(&provider.id)) {
            let declaration = provider.declaration.as_ref().unwrap();
            assert_eq!(declaration.watchers.len(), 1);
            assert_eq!(declaration.signals.len(), 1);
            // Every tool a watcher names is one core really has.
            assert!(
                tools()
                    .iter()
                    .any(|tool| tool.name == declaration.watchers[0].tool)
            );
        }
        let status: Vec<String> =
            sqlx::query_scalar("SELECT status FROM providers WHERE origin = 'core'")
                .fetch_all(&db)
                .await
                .unwrap();
        assert!(status.iter().all(|status| status == "ok"));
    }

    #[tokio::test]
    async fn only_cores_own_tools_can_be_called() {
        assert_eq!(
            call("something_else", &Value::Null).await,
            Err(CoreError::UnknownTool)
        );
        assert_eq!(
            call(feed::TOOL, &serde_json::json!({})).await,
            Err(CoreError::BadTarget)
        );
    }
}
