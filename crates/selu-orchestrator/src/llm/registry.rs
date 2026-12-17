use anyhow::{Result, anyhow};
use sqlx::SqlitePool;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

use super::{
    anthropic::AnthropicProvider, bedrock::BedrockProvider, openai::OpenAiProvider,
    provider::LlmProvider,
};
use crate::llm::image_provider::{ImageApiFlavor, ImageProvider, OpenAiCompatibleImageProvider};
use crate::permissions::store::CredentialStore;

/// Cache key for provider instances: (provider_id, model_id)
type ProviderCacheKey = (String, String);

/// Thread-safe cache for LLM provider instances.
///
/// Providers are keyed by (provider_id, model_id). Since the API key is
/// encrypted in the DB and decryption is not free, caching avoids repeated
/// DB lookups and decryption on every turn.
///
/// The cache is invalidated when the user changes provider settings (see
/// `invalidate` method).
#[derive(Clone)]
pub struct ProviderCache {
    inner: Arc<Mutex<HashMap<ProviderCacheKey, Arc<dyn LlmProvider>>>>,
}

impl ProviderCache {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Get a cached provider or load and cache a new one.
    pub async fn get_or_load(
        &self,
        db: &SqlitePool,
        provider_id: &str,
        model_id: &str,
        cred_store: &CredentialStore,
    ) -> Result<Arc<dyn LlmProvider>> {
        let key = (provider_id.to_string(), model_id.to_string());

        // Fast path: check cache
        {
            let cache = self.inner.lock().await;
            if let Some(provider) = cache.get(&key) {
                return Ok(provider.clone());
            }
        }

        // Slow path: load from DB, then cache
        let provider = load_provider_from_db(db, provider_id, model_id, cred_store).await?;

        {
            let mut cache = self.inner.lock().await;
            cache.insert(key, provider.clone());
        }

        Ok(provider)
    }

    /// Put a provider into the cache directly, so real turns can run against
    /// a scripted model (tests) or a recorded one (the replay harness).
    pub async fn put(&self, provider_id: &str, model_id: &str, provider: Arc<dyn LlmProvider>) {
        self.inner
            .lock()
            .await
            .insert((provider_id.to_string(), model_id.to_string()), provider);
    }

    /// Invalidate all cached providers. Call this when provider settings
    /// (API keys, base URLs) are changed.
    pub async fn invalidate(&self) {
        let mut cache = self.inner.lock().await;
        cache.clear();
        tracing::debug!("LLM provider cache invalidated");
    }

    /// Invalidate a specific provider+model combo.
    #[allow(dead_code)]
    pub async fn invalidate_provider(&self, provider_id: &str, model_id: &str) {
        let mut cache = self.inner.lock().await;
        cache.remove(&(provider_id.to_string(), model_id.to_string()));
    }
}

/// Loads an LLM provider from the database by provider ID.
/// API keys are stored encrypted in llm_providers table using AES-256-GCM.
/// The `model_id` parameter overrides the default model for the provider.
///
/// Prefer using `ProviderCache::get_or_load` instead of calling this directly.
pub async fn load_provider(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
    cred_store: &CredentialStore,
) -> Result<Arc<dyn LlmProvider>> {
    load_provider_from_db(db, provider_id, model_id, cred_store).await
}

/// Loads an image provider from the database by provider ID and model ID.
///
/// Image providers are optional and currently use an OpenAI-compatible API.
pub async fn load_image_provider(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
    cred_store: &CredentialStore,
) -> Result<Arc<dyn ImageProvider>> {
    let row = sqlx::query!(
        "SELECT id, api_key_encrypted, base_url FROM llm_providers WHERE id = ? AND active = 1",
        provider_id
    )
    .fetch_optional(db)
    .await?
    .ok_or_else(|| anyhow!("Image provider '{}' not found or inactive", provider_id))?;

    let api_key = match row.api_key_encrypted {
        Some(ref encrypted) if !encrypted.is_empty() => {
            let plaintext_bytes = cred_store.decrypt_raw(encrypted)?;
            String::from_utf8(plaintext_bytes)
                .map_err(|_| anyhow!("Image API key for '{}' is not valid UTF-8", provider_id))?
        }
        _ => String::new(),
    };

    let base_url = row.base_url.unwrap_or_default();

    let provider: Arc<dyn ImageProvider> = match provider_id {
        "openai" => {
            let url = if base_url.is_empty() {
                "https://api.openai.com".to_string()
            } else {
                base_url.trim_end_matches('/').to_string()
            };
            Arc::new(OpenAiCompatibleImageProvider::new(
                api_key,
                url,
                model_id,
                ImageApiFlavor::OpenAi,
            ))
        }
        "grok" => {
            let url = if base_url.is_empty() {
                "https://api.x.ai".to_string()
            } else {
                base_url.trim_end_matches('/').to_string()
            };
            Arc::new(OpenAiCompatibleImageProvider::new(
                api_key,
                url,
                model_id,
                ImageApiFlavor::Xai,
            ))
        }
        other => {
            return Err(anyhow!(
                "Image provider '{}' is not supported for image operations",
                other
            ));
        }
    };

    Ok(provider)
}

/// Internal: loads a fresh provider from DB (no caching).
async fn load_provider_from_db(
    db: &SqlitePool,
    provider_id: &str,
    model_id: &str,
    cred_store: &CredentialStore,
) -> Result<Arc<dyn LlmProvider>> {
    let row = sqlx::query!(
        "SELECT id, api_key_encrypted, base_url FROM llm_providers WHERE id = ? AND active = 1",
        provider_id
    )
    .fetch_optional(db)
    .await?
    .ok_or_else(|| anyhow!("LLM provider '{}' not found or inactive", provider_id))?;

    // Decrypt the API key using the credential store's encryption key
    let api_key = match row.api_key_encrypted {
        Some(ref encrypted) if !encrypted.is_empty() => {
            let plaintext_bytes = cred_store.decrypt_raw(encrypted)?;
            String::from_utf8(plaintext_bytes)
                .map_err(|_| anyhow!("LLM API key for '{}' is not valid UTF-8", provider_id))?
        }
        _ => String::new(),
    };

    let base_url = row.base_url;

    let provider: Arc<dyn LlmProvider> = match provider_id {
        "anthropic" => Arc::new(AnthropicProvider::new(api_key, model_id)),
        "openai" => Arc::new(OpenAiProvider::new(api_key, model_id)),
        "grok" => {
            let url = base_url.unwrap_or_else(|| "https://api.x.ai".into());
            let url = url.trim_end_matches('/').to_string();
            Arc::new(OpenAiProvider::grok(api_key, url, model_id))
        }
        "bedrock" => {
            // base_url stores the AWS region (e.g. "us-east-1")
            let region = base_url
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| "us-east-1".into());
            Arc::new(BedrockProvider::new(api_key, region, model_id))
        }
        "local" => {
            let url = base_url
                .filter(|url| !url.trim().is_empty())
                .ok_or_else(|| anyhow!("The model on this machine has no address yet"))?;
            // Without a model the server answers with whatever it has loaded.
            Arc::new(OpenAiProvider::local(api_key, local_base(&url), model_id))
        }
        other => return Err(anyhow!("Unknown LLM provider: {}", other)),
    };

    Ok(provider)
}

/// Whether a model provider runs on the user's own machine or network:
/// its address is this computer, a private network or a `.local` name. A
/// provider with no address is local only if that is where it is looked for
/// by default. Used to keep what is marked private away from anyone else's
/// servers.
pub async fn runs_on_own_machine(db: &sqlx::SqlitePool, provider_id: &str) -> bool {
    let Ok(Some(row)) = sqlx::query!(
        "SELECT base_url FROM llm_providers WHERE id = ? AND active = 1",
        provider_id
    )
    .fetch_optional(db)
    .await
    else {
        return false;
    };
    match row.base_url.as_deref().map(str::trim) {
        Some(address) if !address.is_empty() => is_own_address(address),
        // Nothing without an address is known to be on this machine.
        _ => false,
    }
}

/// The address of a server that speaks the OpenAI chat API, as people paste
/// it: with or without a trailing slash and with or without `/v1`.
pub fn local_base(address: &str) -> String {
    let address = address.trim().trim_end_matches('/');
    address
        .strip_suffix("/v1")
        .unwrap_or(address)
        .trim_end_matches('/')
        .to_string()
}

fn is_own_address(address: &str) -> bool {
    let Some((_, rest)) = address.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or_default();
    let host = if let Some(bracketed) = authority.strip_prefix('[') {
        bracketed.split(']').next().unwrap_or_default()
    } else {
        authority.split(':').next().unwrap_or_default()
    }
    .to_ascii_lowercase();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        Ok(std::net::IpAddr::V6(ip)) => ip.is_loopback() || (ip.segments()[0] & 0xfe00) == 0xfc00,
        Err(_) => false,
    }
}

#[cfg(test)]
mod own_machine_tests {
    use super::is_own_address;

    #[test]
    fn only_this_machine_and_private_networks_count_as_own() {
        for own in [
            "http://localhost:8090",
            "http://127.0.0.1:11434/v1",
            "http://[::1]:8080",
            "http://192.168.1.20:1234",
            "http://10.0.0.5",
            "https://mini.local:8443/v1",
            "http://user@localhost:1",
        ] {
            assert!(is_own_address(own), "{own}");
        }
        for other in [
            "https://api.example.com",
            "https://localhost.example.com",
            "https://8.8.8.8",
            "us-east-1",
            "",
            "http://172.32.0.1",
        ] {
            assert!(!is_own_address(other), "{other}");
        }
    }

    #[test]
    fn a_local_address_is_taken_as_people_paste_it() {
        use super::local_base;
        for pasted in [
            "http://localhost:11434",
            "http://localhost:11434/",
            "http://localhost:11434/v1",
            " http://localhost:11434/v1/ ",
        ] {
            assert_eq!(local_base(pasted), "http://localhost:11434", "{pasted}");
        }
        assert_eq!(
            local_base("http://mini.local:1234/api/v1"),
            "http://mini.local:1234/api"
        );
    }
}
