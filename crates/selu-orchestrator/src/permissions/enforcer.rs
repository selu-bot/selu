/// Permission enforcer.
///
/// Before a capability tool call is dispatched, the enforcer:
///   1. Iterates the capability's `credentials[]` manifest declarations.
///   2. For each declared credential, retrieves the value from the store
///      (user-scoped or system-scoped as declared).
///   3. If a **required** credential is missing:
///      - For user-scoped creds: returns a `MissingCredential` error that
///        the caller surfaces to the user as an "I need your X before I can
///        do this" message.
///      - For system-scoped creds: returns an error directing the admin to
///        set it via the management API.
///   4. Builds a `serde_json::Value` object of `{ name: plaintext_value }`
///      — this is what gets serialised into `config_json` in the gRPC request.
///
/// Only credentials explicitly declared in the manifest are injected;
/// nothing else from the store is ever passed to a container.
use anyhow::Result;
use serde_json::{Map, Value};
use thiserror::Error;

use crate::capabilities::manifest::{CapabilityManifest, CredentialScope};
use crate::permissions::store::CredentialStore;

#[derive(Debug, Error)]
pub enum PermissionError {
    /// A required user-scoped credential is not yet set. The message is what
    /// the Selu reads as the tool's answer: it names no key and no part of
    /// the skill, and says where the person connects it themselves.
    #[error(
        "This skill is not connected for this person yet: it still needs something only they can give. Tell them they can connect it themselves under Your Selu → What I can do (in German: Dein Selu → Was ich kann), in the app or on the web. Do not ask them to type passwords or keys into the chat."
    )]
    MissingUserCredential {
        capability_id: String,
        credential_name: String,
    },

    /// A required system-scoped credential is not set.
    /// This is an admin/deployment error.
    #[error(
        "This skill is not ready on this Selu yet: something everyone shares is still missing, and only the person who looks after this Selu can add it (under System → Skills). Tell the person that; there is nothing they can do about it themselves."
    )]
    MissingSystemCredential {
        capability_id: String,
        credential_name: String,
    },

    /// The capability drives its own connect step and this person has not
    /// gone through it, or the other side ended the link since.
    #[error(
        "This skill is not connected for this person: they have to connect it themselves first, or connect it again. Tell them they can do that under Your Selu → What I can do (in German: Dein Selu → Was ich kann), in the app or on the web. Do not ask them to type passwords, numbers or codes into the chat."
    )]
    NotConnected { capability_id: String },

    /// A database error occurred while resolving credentials.
    #[error(
        "Database error resolving credential '{credential_name}' for '{capability_id}': {source}"
    )]
    DatabaseError {
        capability_id: String,
        credential_name: String,
        source: anyhow::Error,
    },
}

/// Resolve what a call for `user_id` needs: every declared credential, and
/// — for a capability that drives its own connect step — that the person is
/// connected. This is what "set up" means everywhere.
pub async fn resolve_credentials(
    store: &CredentialStore,
    manifest: &CapabilityManifest,
    user_id: &str,
) -> Result<Value, PermissionError> {
    let credentials = declared_credentials(store, manifest, user_id).await?;
    if manifest.connect.is_some() {
        let connected =
            crate::permissions::connection::is_connected(store.db(), user_id, &manifest.id)
                .await
                .map_err(|source| PermissionError::DatabaseError {
                    capability_id: manifest.id.clone(),
                    credential_name: "connection".to_string(),
                    source,
                })?;
        if !connected {
            return Err(PermissionError::NotConnected {
                capability_id: manifest.id.clone(),
            });
        }
    }
    Ok(credentials)
}

/// Resolve and return all credentials declared in `manifest` for `user_id`,
/// without asking whether the person is connected: what the connect step
/// itself is called with.
///
/// Returns a JSON object `{ "credential_name": "plaintext_value", … }` that
/// is safe to inject into the capability container's `config_json`.
///
/// # Errors
/// Returns `PermissionError::MissingUserCredential` or
/// `PermissionError::MissingSystemCredential` if a required credential
/// has not been set.
pub async fn declared_credentials(
    store: &CredentialStore,
    manifest: &CapabilityManifest,
    user_id: &str,
) -> Result<Value, PermissionError> {
    let mut map = Map::new();

    for decl in &manifest.credentials {
        let value =
            match decl.scope {
                CredentialScope::User => store
                    .get_user(user_id, &manifest.id, &decl.name)
                    .await
                    .map_err(|e| PermissionError::DatabaseError {
                        capability_id: manifest.id.clone(),
                        credential_name: decl.name.clone(),
                        source: e,
                    })?,
                CredentialScope::System => store
                    .get_system(&manifest.id, &decl.name)
                    .await
                    .map_err(|e| PermissionError::DatabaseError {
                        capability_id: manifest.id.clone(),
                        credential_name: decl.name.clone(),
                        source: e,
                    })?,
            };

        match value {
            Some(v) => {
                map.insert(decl.name.clone(), Value::String(v));
            }
            None if decl.required => {
                return Err(match decl.scope {
                    CredentialScope::User => PermissionError::MissingUserCredential {
                        capability_id: manifest.id.clone(),
                        credential_name: decl.name.clone(),
                    },
                    CredentialScope::System => PermissionError::MissingSystemCredential {
                        capability_id: manifest.id.clone(),
                        credential_name: decl.name.clone(),
                    },
                });
            }
            None => {
                // Optional credential not set — omit from config_json
            }
        }
    }

    Ok(Value::Object(map))
}
