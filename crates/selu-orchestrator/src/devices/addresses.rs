//! The addresses this Selu can be reached at, and what phones found when
//! they tried them.
//!
//! A phone talks to the machine directly. At home the address it paired
//! with is enough; away from home it needs another one — a Tailscale name,
//! or an address of the user's own. The administrator lists those here,
//! phones learn them from the pairing code and from `GET /api/v1/instance`,
//! try them in order, and report what answered.

use anyhow::Result;
use serde::{Deserialize, Serialize};
use sqlx::SqlitePool;

const META_KEY: &str = "extra_addresses";
/// More than a handful only slows a phone down: it tries them in order.
pub const MAX_ADDRESSES: usize = 5;
const MAX_ADDRESS_CHARS: usize = 200;
const MAX_RESULTS: usize = 8;

#[derive(Debug, PartialEq, Eq)]
pub enum AddressError {
    /// Not an `http://` or `https://` address with a host.
    Invalid(String),
    TooMany,
}

/// An address as it is stored and compared: scheme and host in lower case,
/// no trailing slash, no query. `None` when it is not a web address.
pub fn normalize(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() || raw.chars().count() > MAX_ADDRESS_CHARS {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none_or(str::is_empty)
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    Some(url.as_str().trim_end_matches('/').to_string())
}

/// The addresses the administrator added, in the order phones try them.
pub async fn extra(db: &SqlitePool) -> Vec<String> {
    sqlx::query_scalar!("SELECT value FROM instance_meta WHERE key = ?", META_KEY)
        .fetch_optional(db)
        .await
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<Vec<String>>(&value).ok())
        .unwrap_or_default()
}

/// Replace the list. Addresses are normalised, doubles dropped; one that is
/// not a web address refuses the whole change and is named in the error.
pub async fn set_extra(
    db: &SqlitePool,
    addresses: Vec<String>,
) -> Result<Result<Vec<String>, AddressError>> {
    let mut cleaned: Vec<String> = Vec::new();
    for raw in addresses {
        if raw.trim().is_empty() {
            continue;
        }
        let Some(address) = normalize(&raw) else {
            let shown = raw.trim().chars().take(MAX_ADDRESS_CHARS).collect();
            return Ok(Err(AddressError::Invalid(shown)));
        };
        if !cleaned.contains(&address) {
            cleaned.push(address);
        }
    }
    if cleaned.len() > MAX_ADDRESSES {
        return Ok(Err(AddressError::TooMany));
    }
    let value = serde_json::to_string(&cleaned)?;
    sqlx::query!(
        "INSERT INTO instance_meta (key, value) VALUES (?, ?)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        META_KEY,
        value
    )
    .execute(db)
    .await?;
    Ok(Ok(cleaned))
}

/// What one address did when a phone tried it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tried {
    pub address: String,
    pub ok: bool,
    /// How long the answer took, in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ms: Option<u32>,
}

/// What a phone last found, for the page that shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PhoneReach {
    pub id: String,
    pub name: String,
    pub last_seen_at: Option<String>,
    /// When the phone last tried its addresses; `None`: never.
    pub tested_at: Option<String>,
    pub results: Vec<Tried>,
}

/// Keep what a phone found. `false` when the device is not the caller's.
pub async fn record(
    db: &SqlitePool,
    user_id: &str,
    device_id: &str,
    results: Vec<Tried>,
) -> Result<bool> {
    let results: Vec<Tried> = results
        .into_iter()
        .filter_map(|tried| {
            Some(Tried {
                address: normalize(&tried.address)?,
                ok: tried.ok,
                ms: tried.ms.map(|ms| ms.min(120_000)),
            })
        })
        .take(MAX_RESULTS)
        .collect();
    let json = serde_json::to_string(&results)?;
    let changed = sqlx::query!(
        "UPDATE devices SET reach_json = ?, reach_at = datetime('now')
         WHERE id = ? AND user_id = ? AND revoked_at IS NULL",
        json,
        device_id,
        user_id
    )
    .execute(db)
    .await?
    .rows_affected();
    Ok(changed > 0)
}

/// The user's phones with what each last found.
pub async fn phones(db: &SqlitePool, user_id: &str) -> Result<Vec<PhoneReach>> {
    let rows = sqlx::query!(
        r#"SELECT id as "id!", name, last_seen_at, reach_at, reach_json
           FROM devices WHERE user_id = ? AND revoked_at IS NULL
           ORDER BY created_at DESC, id"#,
        user_id
    )
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| PhoneReach {
            id: row.id,
            name: row.name,
            last_seen_at: row.last_seen_at,
            tested_at: row.reach_at,
            results: row
                .reach_json
                .and_then(|json| serde_json::from_str(&json).ok())
                .unwrap_or_default(),
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{
        self, NewDevice,
        tests::{seed_user, test_credentials, test_db},
    };

    #[test]
    fn an_address_is_a_web_address_without_extras() {
        assert_eq!(
            normalize(" https://Selu.Example.com/ ").as_deref(),
            Some("https://selu.example.com")
        );
        assert_eq!(
            normalize("http://mini.tail1234.ts.net:3000").as_deref(),
            Some("http://mini.tail1234.ts.net:3000")
        );
        assert_eq!(
            normalize("https://example.com/selu/").as_deref(),
            Some("https://example.com/selu")
        );
        for wrong in [
            "",
            "selu.example.com",
            "ftp://example.com",
            "https://",
            "https://example.com/?a=1",
            "https://user:secret@example.com",
        ] {
            assert_eq!(normalize(wrong), None, "{wrong}");
        }
    }

    #[tokio::test]
    async fn the_list_is_cleaned_kept_and_refuses_what_is_no_address() {
        let db = test_db().await;
        assert!(extra(&db).await.is_empty());

        let saved = set_extra(
            &db,
            vec![
                "https://mini.tail1234.ts.net/".into(),
                "  ".into(),
                "https://MINI.tail1234.ts.net".into(),
                "http://192.168.1.20:3000".into(),
            ],
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(
            saved,
            vec!["https://mini.tail1234.ts.net", "http://192.168.1.20:3000"]
        );
        assert_eq!(extra(&db).await, saved);

        let refused = set_extra(&db, vec!["mini".into()]).await.unwrap();
        assert_eq!(refused, Err(AddressError::Invalid("mini".into())));
        let many = (0..6).map(|n| format!("https://a{n}.example")).collect();
        assert_eq!(
            set_extra(&db, many).await.unwrap(),
            Err(AddressError::TooMany)
        );
        assert_eq!(extra(&db).await, saved, "a refused change changes nothing");

        assert_eq!(set_extra(&db, vec![]).await.unwrap(), Ok(vec![]));
        assert!(extra(&db).await.is_empty());
    }

    #[tokio::test]
    async fn what_a_phone_found_is_kept_for_its_owner_only() {
        let db = test_db().await;
        let user = seed_user(&db).await;
        let other = seed_user(&db).await;
        let phone = NewDevice {
            name: "Test phone".into(),
            platform: "ios".into(),
            model: None,
            os_version: None,
            app_version: None,
        };
        let device = registry::register(&db, &test_credentials(&db), &user, phone)
            .await
            .unwrap()
            .device_id;

        let before = phones(&db, &user).await.unwrap();
        assert_eq!(before.len(), 1);
        assert_eq!(before[0].tested_at, None);
        assert!(before[0].results.is_empty());

        let found = vec![
            Tried {
                address: "http://192.168.1.20:3000/".into(),
                ok: true,
                ms: Some(38),
            },
            Tried {
                address: "not an address".into(),
                ok: true,
                ms: None,
            },
            Tried {
                address: "https://mini.tail1234.ts.net".into(),
                ok: false,
                ms: None,
            },
        ];
        assert!(!record(&db, &other, &device, found.clone()).await.unwrap());
        assert!(record(&db, &user, &device, found).await.unwrap());

        let after = phones(&db, &user).await.unwrap();
        assert!(after[0].tested_at.is_some());
        assert_eq!(
            after[0].results,
            vec![
                Tried {
                    address: "http://192.168.1.20:3000".into(),
                    ok: true,
                    ms: Some(38)
                },
                Tried {
                    address: "https://mini.tail1234.ts.net".into(),
                    ok: false,
                    ms: None
                },
            ]
        );
        assert!(phones(&db, &other).await.unwrap().is_empty());
    }
}
