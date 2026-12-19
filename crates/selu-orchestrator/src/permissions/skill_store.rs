//! A person's private store for one capability of a skill.
//!
//! A capability that opts in (`store.enabled: true`) gets a Docker volume
//! per person, mounted in that person's containers of the capability and in
//! no others, and a key with every call. The key is derived from the
//! instance's encryption key for this person and capability alone; core
//! keeps no copy of it and nothing but the call carries it. What the
//! capability writes into the volume it encrypts itself.
//!
//! This module is the bookkeeping: which stores exist, the key of each, and
//! which are to be removed. Removing the volume itself is the capability
//! engine's work (`CapabilityEngine::wipe_store`).

use anyhow::{Context, Result};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use ring::rand::{SecureRandom, SystemRandom};
use sqlx::SqlitePool;

use crate::permissions::store::CredentialStore;

pub const WIPING: &str = "wiping";

/// One store core knows of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Store {
    pub user_id: String,
    pub capability_id: String,
    pub salt: String,
    pub status: String,
}

impl Store {
    pub fn is_wiping(&self) -> bool {
        self.status == WIPING
    }
}

pub async fn get(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<Option<Store>> {
    Ok(sqlx::query_as!(
        Store,
        "SELECT user_id, capability_id, salt, status FROM skill_stores
         WHERE user_id = ? AND capability_id = ?",
        user_id,
        capability_id
    )
    .fetch_optional(db)
    .await?)
}

/// The store of a person for a capability, made if there is none yet. Only
/// for someone who exists: a call still under way for an account that was
/// just deleted must not make a new store nobody would ever remove.
pub async fn ensure(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<Store> {
    let mut salt = [0u8; 16];
    SystemRandom::new()
        .fill(&mut salt)
        .map_err(|_| anyhow::anyhow!("RNG failed"))?;
    let salt = B64.encode(salt);
    sqlx::query!(
        "INSERT OR IGNORE INTO skill_stores (user_id, capability_id, salt)
         SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM users WHERE id = ?1)",
        user_id,
        capability_id,
        salt
    )
    .execute(db)
    .await?;
    get(db, user_id, capability_id)
        .await?
        .context("there is no such person to keep a store for")
}

/// The key a person's container is handed for its store: base64 of 32
/// bytes, derived for this person, this capability and this store.
pub fn key(credentials: &CredentialStore, store: &Store) -> Result<String> {
    let key = credentials.derive_key(
        b"selu.skill-store.v1",
        &[&store.user_id, &store.capability_id, &store.salt],
    )?;
    Ok(B64.encode(key))
}

/// Nothing may use this store any more; it is to be removed. `false` when
/// the person has none.
pub async fn mark_wiping(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<bool> {
    Ok(sqlx::query!(
        "UPDATE skill_stores SET status = 'wiping' WHERE user_id = ? AND capability_id = ?",
        user_id,
        capability_id
    )
    .execute(db)
    .await?
    .rows_affected()
        > 0)
}

/// The volume is gone: so is what core knew of it.
pub async fn forget(db: &SqlitePool, user_id: &str, capability_id: &str) -> Result<()> {
    sqlx::query!(
        "DELETE FROM skill_stores WHERE user_id = ? AND capability_id = ? AND status = 'wiping'",
        user_id,
        capability_id
    )
    .execute(db)
    .await?;
    Ok(())
}

/// Every store that is still to be removed.
pub async fn wiping(db: &SqlitePool) -> Result<Vec<Store>> {
    Ok(sqlx::query_as!(
        Store,
        "SELECT user_id, capability_id, salt, status FROM skill_stores WHERE status = 'wiping'"
    )
    .fetch_all(db)
    .await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn db() -> SqlitePool {
        let db = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&db).await.unwrap();
        for name in ["anna", "ben"] {
            sqlx::query(
                "INSERT INTO users (id, username, display_name, password_hash) VALUES (?, ?, ?, 'x')",
            )
            .bind(name)
            .bind(name)
            .bind(name)
            .execute(&db)
            .await
            .unwrap();
        }
        db
    }

    #[tokio::test]
    async fn nobody_who_is_not_there_gets_a_store() {
        let db = db().await;
        assert!(ensure(&db, "gone", "fixture-cap").await.is_err());
        assert!(wiping(&db).await.unwrap().is_empty());
        assert!(get(&db, "gone", "fixture-cap").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn every_person_and_every_capability_has_a_key_of_its_own() {
        let db = db().await;
        let credentials = CredentialStore::new(db.clone(), [7u8; 32]);
        let anna = ensure(&db, "anna", "fixture-cap").await.unwrap();
        let ben = ensure(&db, "ben", "fixture-cap").await.unwrap();
        let annas_other = ensure(&db, "anna", "other-cap").await.unwrap();

        let key_of = |store: &Store| key(&credentials, store).unwrap();
        // 32 bytes, and the same every time it is asked for.
        assert_eq!(B64.decode(key_of(&anna)).unwrap().len(), 32);
        assert_eq!(
            key_of(&anna),
            key_of(&ensure(&db, "anna", "fixture-cap").await.unwrap())
        );
        // Nobody shares one.
        assert_ne!(key_of(&anna), key_of(&ben));
        assert_ne!(key_of(&anna), key_of(&annas_other));
        // Another instance — another encryption key — derives another.
        let elsewhere = CredentialStore::new(db.clone(), [8u8; 32]);
        assert_ne!(key_of(&anna), key(&elsewhere, &anna).unwrap());
        // The key is not the instance's and not stored anywhere.
        assert_ne!(B64.decode(key_of(&anna)).unwrap(), vec![7u8; 32]);
        let kept: Vec<String> = sqlx::query_scalar("SELECT salt FROM skill_stores")
            .fetch_all(&db)
            .await
            .unwrap();
        assert!(kept.iter().all(|salt| *salt != key_of(&anna)));
    }

    #[tokio::test]
    async fn a_store_that_was_wiped_comes_back_with_another_key() {
        let db = db().await;
        let credentials = CredentialStore::new(db.clone(), [7u8; 32]);
        let first = ensure(&db, "anna", "fixture-cap").await.unwrap();
        let before = key(&credentials, &first).unwrap();

        assert!(mark_wiping(&db, "anna", "fixture-cap").await.unwrap());
        assert!(
            get(&db, "anna", "fixture-cap")
                .await
                .unwrap()
                .unwrap()
                .is_wiping()
        );
        // Making it again does not bring a store back that is being removed.
        assert!(
            ensure(&db, "anna", "fixture-cap")
                .await
                .unwrap()
                .is_wiping()
        );
        assert_eq!(wiping(&db).await.unwrap().len(), 1);

        forget(&db, "anna", "fixture-cap").await.unwrap();
        assert_eq!(get(&db, "anna", "fixture-cap").await.unwrap(), None);
        let again = ensure(&db, "anna", "fixture-cap").await.unwrap();
        assert!(!again.is_wiping());
        assert_ne!(key(&credentials, &again).unwrap(), before);

        // Someone without a store has nothing to wipe.
        assert!(!mark_wiping(&db, "ben", "fixture-cap").await.unwrap());
    }
}
