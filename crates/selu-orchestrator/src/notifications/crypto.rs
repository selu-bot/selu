//! Notifications only the phone can read.
//!
//! Each device gets a 256-bit key when it is paired (`payload_key` in the
//! answer to `POST /api/v1/devices`, stored here encrypted). What a card says
//! is sealed with it — AES-256-GCM — so the relay and the push service carry
//! ciphertext, and the phone's notification extension opens it.
//!
//! The sealed form, `enc`, is standard base64 (with padding) of
//! `nonce (12 bytes) || ciphertext || tag (16 bytes)`, with no associated
//! data: exactly what CryptoKit calls the combined representation of a
//! sealed box.

use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use sqlx::SqlitePool;

use crate::permissions::store::{self, CredentialStore};

/// Seal `plaintext` for one device.
pub fn seal(key: &[u8; 32], plaintext: &[u8]) -> Result<String> {
    store::encrypt(key, plaintext)
}

/// What a device does with `enc`.
#[cfg(test)]
pub fn open(key: &[u8; 32], enc: &str) -> Result<Vec<u8>> {
    store::decrypt(key, enc)
}

/// The key a device was given when it was paired.
pub async fn device_key(
    db: &SqlitePool,
    credentials: &CredentialStore,
    device_id: &str,
) -> Result<[u8; 32]> {
    let stored = sqlx::query_scalar!(
        "SELECT payload_key_enc FROM devices WHERE id = ? AND revoked_at IS NULL",
        device_id
    )
    .fetch_optional(db)
    .await?
    .ok_or_else(|| anyhow!("the device is gone"))?;
    // At rest the key is the base64 text the device received, encrypted.
    let text = credentials
        .decrypt_raw(&stored)
        .context("the device's key could not be read")?;
    let key = STANDARD
        .decode(text)
        .map_err(|_| anyhow!("the device's key is not base64"))?;
    key.try_into()
        .map_err(|_| anyhow!("the device's key has the wrong length"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::registry::{self, NewDevice};

    #[tokio::test]
    async fn what_is_sealed_for_a_device_opens_with_the_key_it_was_given_and_no_other() {
        let app = crate::proactive::test_support::test_app().await;
        let registered = registry::register(
            &app.state.db,
            &app.state.credentials,
            &app.user_id,
            NewDevice {
                name: "Phone".into(),
                platform: "ios".into(),
                model: None,
                os_version: None,
                app_version: None,
            },
        )
        .await
        .unwrap();
        let key = device_key(&app.state.db, &app.state.credentials, &registered.device_id)
            .await
            .unwrap();
        // The key the server seals with is the one the phone holds.
        let phone_key: [u8; 32] = STANDARD
            .decode(&registered.payload_key)
            .unwrap()
            .try_into()
            .unwrap();
        assert_eq!(key, phone_key);

        let enc = seal(&key, "Zahnarzt um 10:30".as_bytes()).unwrap();
        let blob = STANDARD.decode(&enc).unwrap();
        // nonce || ciphertext || tag
        assert_eq!(blob.len(), 12 + "Zahnarzt um 10:30".len() + 16);
        assert!(!blob.windows(8).any(|window| window == b"Zahnarzt"));
        assert_eq!(
            open(&phone_key, &enc).unwrap(),
            "Zahnarzt um 10:30".as_bytes()
        );
        // Sealed twice, it never looks the same.
        assert_ne!(seal(&key, b"x").unwrap(), seal(&key, b"x").unwrap());
        // Another key, or a changed byte, opens nothing.
        assert!(open(&[1u8; 32], &enc).is_err());
        let mut tampered = blob.clone();
        tampered[14] ^= 1;
        assert!(open(&phone_key, &STANDARD.encode(tampered)).is_err());

        assert!(
            device_key(&app.state.db, &app.state.credentials, "nobody")
                .await
                .is_err()
        );
    }
}
