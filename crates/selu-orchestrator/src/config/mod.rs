use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub database: DatabaseConfig,
    /// URL of the agent marketplace catalogue JSON
    pub marketplace_url: String,
    /// Directory where installed agents are stored (Docker volume mount)
    pub installed_agents_dir: String,
    pub encryption_key: String, // base64-encoded 32-byte key
    /// Address the egress proxy listens on.
    /// Listens on 0.0.0.0:<port> so it is reachable from all Docker bridge networks.
    /// The port is injected into containers as HTTP_PROXY with the per-network gateway IP.
    /// Default: "0.0.0.0:8888"
    pub egress_proxy_addr: String,
    /// Optional startup fallback for the public web address Selu shares with
    /// external services. Admin users can override this in the UI.
    /// When not set, defaults to `http://localhost:{server.port}`.
    #[serde(default)]
    pub external_url: Option<String>,
    /// Optional URL path prefix for running behind a reverse proxy with a
    /// sub-path (e.g. `/selu`).  When set, all generated links, redirects,
    /// and cookie paths include this prefix.  The value must start with `/`
    /// and must **not** end with `/`.
    /// Set via `SELU__BASE_PATH`.
    #[serde(default)]
    pub base_path: Option<String>,
    /// Release metadata endpoint used for server update checks.
    /// Example: https://selu.bot/api/releases/selu
    pub release_metadata_url: String,
    /// Sidecar updater base URL.
    pub updater_url: String,
    /// Shared secret used to authenticate orchestrator -> updater calls.
    pub updater_shared_secret: String,
    /// Request timeout for updater sidecar calls.
    pub updater_request_timeout_secs: u64,
    /// The most skill containers held open for listening at once. Selu
    /// holds one for every person and skill that reports by itself; this is
    /// the ceiling on that. Set via `SELU__LISTENERS_MAX`; without it the
    /// ceiling is 32.
    #[serde(default)]
    pub listeners_max: Option<i64>,
    /// How many days what came from outside is kept: the items skills and
    /// phones report, and the text of the cards, entries of "What I did",
    /// questions and notifications made from them. Set via
    /// `SELU__RETENTION_DAYS`; without it, 30.
    #[serde(default)]
    pub retention_days: Option<i64>,
    /// Push notification settings.
    #[serde(default)]
    pub push: PushConfig,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct PushConfig {
    /// Base URL of the push relay that forwards notifications to phones.
    /// Set via `SELU__PUSH__RELAY_URL`.
    #[serde(default = "default_push_relay_url")]
    pub relay_url: String,
    /// Which protocol the relay is spoken to in: `v2` (signed requests,
    /// notifications sealed for the one phone, sandbox or production named
    /// per request) or `v1` (the relay as first released, told title and
    /// text in the clear). Set via `SELU__PUSH__RELAY_PROTOCOL`.
    /// `v2` unless `v1` is set explicitly.
    #[serde(default = "default_push_relay_protocol")]
    pub relay_protocol: String,
    /// How many silent "please sync" hints one phone is sent per hour at
    /// most. A phone's system only lets a few through, so more are wasted
    /// and can make it ignore all of them. `0` sends none.
    /// Set via `SELU__PUSH__SYNC_HINTS_PER_HOUR`.
    #[serde(default = "default_sync_hints_per_hour")]
    pub sync_hints_per_hour: u32,
    /// For people who build the phone app themselves: the path of their
    /// push key (`.p8`). With this and the three settings below, phones are
    /// notified straight from this server and the relay is not used.
    /// Set via `SELU__PUSH__APNS_KEY_PATH`.
    #[serde(default)]
    pub apns_key_path: Option<String>,
    /// The key's id (ten characters). `SELU__PUSH__APNS_KEY_ID`.
    #[serde(default)]
    pub apns_key_id: Option<String>,
    /// The developer team's id. `SELU__PUSH__APNS_TEAM_ID`.
    #[serde(default)]
    pub apns_team_id: Option<String>,
    /// The bundle id of the self-built app. `SELU__PUSH__APNS_TOPIC`.
    #[serde(default)]
    pub apns_topic: Option<String>,
}

impl Default for PushConfig {
    fn default() -> Self {
        Self {
            relay_url: default_push_relay_url(),
            relay_protocol: default_push_relay_protocol(),
            sync_hints_per_hour: default_sync_hints_per_hour(),
            apns_key_path: None,
            apns_key_id: None,
            apns_team_id: None,
            apns_topic: None,
        }
    }
}

fn default_push_relay_url() -> String {
    "https://selu.bot/api/relay".to_string()
}

fn default_push_relay_protocol() -> String {
    "v2".to_string()
}

fn default_sync_hints_per_hour() -> u32 {
    2
}

impl AppConfig {
    /// The URL path prefix for reverse-proxy sub-path deployments.
    /// Returns an empty string when no prefix is configured.
    /// Always starts with `/` (when set) and never ends with `/`.
    pub fn base_path(&self) -> &str {
        match &self.base_path {
            Some(p) => p.trim_end_matches('/'),
            None => "",
        }
    }
}

impl AppConfig {
    /// A line like `SELU__EXTERNAL_URL=` in `.env` means "not set", not
    /// "the address is empty".
    fn forget_empty_settings(&mut self) {
        let given = |value: &mut Option<String>| {
            if value.as_deref().is_some_and(|text| text.trim().is_empty()) {
                *value = None;
            }
        };
        given(&mut self.external_url);
        given(&mut self.base_path);
        given(&mut self.push.apns_key_path);
        given(&mut self.push.apns_key_id);
        given(&mut self.push.apns_team_id);
        given(&mut self.push.apns_topic);
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct DatabaseConfig {
    pub url: String,
}

impl AppConfig {
    pub fn load() -> Result<Self> {
        dotenvy::dotenv().ok();
        Self::from_environment(config::Environment::with_prefix("SELU"))
    }

    /// The settings as the environment gives them, over the defaults.
    fn from_environment(environment: config::Environment) -> Result<Self> {
        let cfg = config::Config::builder()
            .set_default("server.host", "0.0.0.0")?
            .set_default("server.port", 3000)?
            .set_default("database.url", "sqlite://selu.db?mode=rwc")?
            .set_default("marketplace_url", "https://selu.bot/api/marketplace/agents")?
            .set_default("installed_agents_dir", "./installed_agents")?
            .set_default("egress_proxy_addr", "0.0.0.0:8888")?
            .set_default("release_metadata_url", "https://selu.bot/api/releases/selu")?
            .set_default("updater_url", "http://selu-updater:8090")?
            .set_default("updater_shared_secret", "")?
            .set_default("updater_request_timeout_secs", 30)?
            .add_source(environment.separator("__").try_parsing(true))
            .build()?;

        let mut cfg: Self = cfg.try_deserialize()?;
        cfg.forget_empty_settings();
        Ok(cfg)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_line_in_the_settings_file_means_not_set() {
        let mut config = AppConfig {
            server: ServerConfig {
                host: "127.0.0.1".into(),
                port: 3000,
            },
            database: DatabaseConfig {
                url: "sqlite::memory:".into(),
            },
            marketplace_url: String::new(),
            installed_agents_dir: String::new(),
            encryption_key: String::new(),
            egress_proxy_addr: String::new(),
            external_url: Some("  ".into()),
            base_path: Some(String::new()),
            release_metadata_url: String::new(),
            updater_url: String::new(),
            updater_shared_secret: String::new(),
            updater_request_timeout_secs: 30,
            listeners_max: None,
            retention_days: None,
            push: PushConfig {
                apns_key_path: Some(String::new()),
                apns_topic: Some("com.example.selu".into()),
                ..PushConfig::default()
            },
        };
        config.forget_empty_settings();
        assert_eq!(config.external_url, None);
        assert_eq!(config.base_path, None);
        assert_eq!(config.base_path(), "");
        assert_eq!(config.push.apns_key_path, None);
        assert_eq!(config.push.apns_topic.as_deref(), Some("com.example.selu"));

        config.external_url = Some("https://selu.example.com".into());
        config.forget_empty_settings();
        assert_eq!(
            config.external_url.as_deref(),
            Some("https://selu.example.com")
        );
    }

    /// The installer hands the four settings of an own push key to Selu
    /// whether or not they are filled in. Each one left empty is "not set":
    /// with all four empty the relay is used as if they were not there, and
    /// with one empty that one is named as missing.
    #[test]
    fn each_setting_of_an_own_push_key_left_empty_is_not_set() {
        use crate::notifications::own_key::OwnKeySettings;
        const NAMES: [&str; 4] = [
            "SELU__PUSH__APNS_KEY_PATH",
            "SELU__PUSH__APNS_KEY_ID",
            "SELU__PUSH__APNS_TEAM_ID",
            "SELU__PUSH__APNS_TOPIC",
        ];
        let load = |empty: &[&str]| {
            let mut given: config::Map<String, String> = config::Map::new();
            given.insert("SELU__ENCRYPTION_KEY".into(), "k".repeat(64));
            for name in NAMES {
                let value = if empty.contains(&name) { "" } else { "value" };
                given.insert(name.into(), value.into());
            }
            AppConfig::from_environment(
                config::Environment::with_prefix("SELU").source(Some(given)),
            )
            .expect("the settings load")
        };

        let none = load(&NAMES);
        assert_eq!(none.push.apns_key_path, None);
        assert_eq!(none.push.apns_key_id, None);
        assert_eq!(none.push.apns_team_id, None);
        assert_eq!(none.push.apns_topic, None);
        assert_eq!(OwnKeySettings::from_config(&none.push), Ok(None));

        for name in NAMES {
            let one_missing = load(&[name]);
            assert_eq!(
                OwnKeySettings::from_config(&one_missing.push),
                Err(vec![name]),
                "{name} left empty"
            );
        }
        assert!(matches!(
            OwnKeySettings::from_config(&load(&[]).push),
            Ok(Some(_))
        ));
    }
}
