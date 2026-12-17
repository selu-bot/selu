//! This instance's signing key for the push relay.
//!
//! An Ed25519 key pair made on first use. The relay pins the public half
//! the first time it hears from this instance and from then on only forwards
//! what carries a valid signature. The private half is stored encrypted and
//! never leaves this module: nothing here can print or return it.

use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::signature::{Ed25519KeyPair, KeyPair};
use sqlx::SqlitePool;

use crate::permissions::store::CredentialStore;

/// Where the encrypted key lives in `instance_meta`.
const META_KEY: &str = "relay_signing_key_enc";

pub struct InstanceKey {
    pair: Ed25519KeyPair,
}

impl InstanceKey {
    /// The public key, base64: what the relay pins.
    pub fn public_key(&self) -> String {
        STANDARD.encode(self.pair.public_key().as_ref())
    }

    /// The signature over `message`, base64.
    pub fn sign(&self, message: &[u8]) -> String {
        STANDARD.encode(self.pair.sign(message).as_ref())
    }
}

/// The instance's key: read from the database, or made and stored now.
pub async fn load_or_create(db: &SqlitePool, credentials: &CredentialStore) -> Result<InstanceKey> {
    if let Some(key) = load(db, credentials).await? {
        return Ok(key);
    }
    let pkcs8 = Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
        .map_err(|_| anyhow!("could not make a signing key"))?;
    let encrypted = credentials.encrypt_raw(pkcs8.as_ref())?;
    // Two starts at once must end up with one key: the first write wins and
    // both read it back.
    sqlx::query!(
        "INSERT OR IGNORE INTO instance_meta (key, value) VALUES (?, ?)",
        META_KEY,
        encrypted
    )
    .execute(db)
    .await
    .context("store the signing key")?;
    load(db, credentials)
        .await?
        .ok_or_else(|| anyhow!("the signing key was not stored"))
}

async fn load(db: &SqlitePool, credentials: &CredentialStore) -> Result<Option<InstanceKey>> {
    let Some(encrypted) =
        sqlx::query_scalar!("SELECT value FROM instance_meta WHERE key = ?", META_KEY)
            .fetch_optional(db)
            .await?
    else {
        return Ok(None);
    };
    let pkcs8 = credentials
        .decrypt_raw(&encrypted)
        .context("the signing key could not be read with this encryption key")?;
    let pair = Ed25519KeyPair::from_pkcs8(&pkcs8)
        .map_err(|_| anyhow!("the stored signing key is not usable"))?;
    Ok(Some(InstanceKey { pair }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{ED25519, UnparsedPublicKey};

    #[tokio::test]
    async fn the_key_is_made_once_stored_encrypted_and_signs_verifiably() {
        let app = crate::proactive::test_support::test_app().await;
        let db = app.state.db.clone();
        let credentials = CredentialStore::new(db.clone(), [7u8; 32]);
        let first = load_or_create(&db, &credentials).await.unwrap();
        let second = load_or_create(&db, &credentials).await.unwrap();
        assert_eq!(first.public_key(), second.public_key());

        // What is stored is neither the key nor anything that contains it.
        let stored: String = sqlx::query_scalar(
            "SELECT value FROM instance_meta WHERE key = 'relay_signing_key_enc'",
        )
        .fetch_one(&db)
        .await
        .unwrap();
        let plain = credentials.decrypt_raw(&stored).unwrap();
        assert!(Ed25519KeyPair::from_pkcs8(&plain).is_ok());
        let stored_bytes = STANDARD.decode(&stored).unwrap();
        assert!(
            !stored_bytes
                .windows(plain.len())
                .any(|window| window == plain)
        );
        // Another encryption key cannot read it.
        let other = CredentialStore::new(db.clone(), [8u8; 32]);
        assert!(load_or_create(&db, &other).await.is_err());

        let public = STANDARD.decode(first.public_key()).unwrap();
        assert_eq!(public.len(), 32);
        let signature = STANDARD.decode(first.sign(b"1700000000.{}")).unwrap();
        assert_eq!(signature.len(), 64);
        let key = UnparsedPublicKey::new(&ED25519, &public);
        assert!(key.verify(b"1700000000.{}", &signature).is_ok());
        assert!(key.verify(b"1700000001.{}", &signature).is_err());
    }
}
