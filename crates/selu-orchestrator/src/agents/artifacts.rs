use anyhow::{Result, anyhow};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{debug, info, warn};
use uuid::Uuid;

const ARTIFACT_TTL: Duration = Duration::from_secs(60 * 60 * 6);

/// The largest file a skill may hand over. Larger ones are refused while
/// they are fetched, so they never sit in memory whole.
pub const MAX_ARTIFACT_BYTES: usize = 40 * 1024 * 1024;
/// How many files one tool result may hand over.
pub const MAX_ARTIFACTS_PER_RESULT: usize = 12;
/// What one conversation may hold in memory at a time: the oldest files
/// make room. What a reply showed is kept on disk and found there again.
const MAX_THREAD_FILES: usize = 60;
const MAX_THREAD_BYTES: usize = 200 * 1024 * 1024;

/// What a skill is told when a file is no longer there. A skill's own id
/// in place of the conversation's is the commonest slip, so it is named.
fn not_available(artifact_id: &str) -> anyhow::Error {
    anyhow!(
        "The file '{artifact_id}' is not available: it is not a file of this person's conversations, \
         or it is no longer kept. Pass the artifact_id exactly as a tool result or the person's \
         message gave it; if it is gone, get the file again from where it came from."
    )
}

/// The kind of picture these bytes are, by how they begin: the types the
/// chat shows as pictures. Never by name or by what a skill says.
pub fn picture_type(data: &[u8]) -> Option<&'static str> {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("image/png")
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        Some("image/gif")
    } else if data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if data.get(4..8) == Some(b"ftyp")
        && matches!(
            data.get(8..12),
            Some(b"heic" | b"heix" | b"mif1" | b"msf1" | b"heim" | b"heis" | b"hevc" | b"hevx")
        )
    {
        Some("image/heic")
    } else {
        None
    }
}

/// The type a file from a skill is kept under. A skill's word is taken for
/// everything but pictures: what is called a picture and is not one of the
/// kinds above (an SVG, a web page under a picture's name) is kept as
/// plain data, so no client ever tries to show it; what is one is kept
/// under its real kind.
pub fn kept_mime_type(declared: &str, data: &[u8]) -> String {
    let declared = declared.trim().to_ascii_lowercase();
    let declared = declared.split(';').next().unwrap_or("").trim();
    match picture_type(data) {
        Some(kind) if declared.starts_with("image/") || declared == "application/octet-stream" => {
            kind.to_string()
        }
        _ if declared.starts_with("image/") => "application/octet-stream".to_string(),
        _ if declared.is_empty() || !declared.contains('/') => {
            "application/octet-stream".to_string()
        }
        _ => declared.to_string(),
    }
}

/// A file name as it is kept: its last part, without control characters,
/// of a sane length.
pub fn kept_filename(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last.chars().filter(|c| !c.is_control()).take(120).collect();
    let clean = clean.trim().trim_matches('.').to_string();
    if clean.is_empty() {
        "file".to_string()
    } else {
        clean
    }
}

/// Put a file into the store, and make room in its conversation first.
async fn keep(store: &ArtifactStore, artifact_id: &str, artifact: StoredArtifact) {
    let mut lock = store.write().await;
    lock.retain(|_, v| v.created_at.elapsed() <= ARTIFACT_TTL);
    let mut held: Vec<(String, Instant, usize)> = lock
        .iter()
        .filter(|(_, a)| a.user_id == artifact.user_id && a.thread_id == artifact.thread_id)
        .map(|(id, a)| (id.clone(), a.created_at, a.data.len()))
        .collect();
    held.sort_by_key(|(_, created_at, _)| *created_at);
    let mut bytes: usize =
        held.iter().map(|(_, _, size)| size).sum::<usize>() + artifact.data.len();
    let mut files = held.len() + 1;
    for (id, _, size) in held {
        if files <= MAX_THREAD_FILES && bytes <= MAX_THREAD_BYTES {
            break;
        }
        lock.remove(&id);
        files -= 1;
        bytes -= size;
        info!(artifact_id = %id, "A conversation's oldest file made room in memory");
    }
    lock.insert(artifact_id.to_string(), artifact);
}

#[derive(Clone)]
pub struct StoredArtifact {
    pub user_id: String,
    /// Thread that owns this artifact. It is only listed for turns running in
    /// the same thread — preventing cross-thread leaks.
    pub thread_id: String,
    pub filename: String,
    pub mime_type: String,
    pub data: Vec<u8>,
    pub created_at: Instant,
}

pub type ArtifactStore = Arc<RwLock<HashMap<String, StoredArtifact>>>;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ArtifactRef {
    pub artifact_id: String,
    pub filename: String,
    pub mime_type: String,
    pub size_bytes: usize,
    /// How many pages a document has, once Selu has read it (a PDF the
    /// person sent). Left out for everything else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_count: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct PersistedArtifact {
    pub user_id: String,
    pub filename: String,
    pub mime_type: String,
    pub data: Vec<u8>,
}

pub fn new_store() -> ArtifactStore {
    Arc::new(RwLock::new(HashMap::new()))
}

/// List the artifacts one user has in one thread, newest first.
///
/// Artifacts uploaded or produced in Thread A never show up in Thread B.
pub async fn list_thread_artifacts(
    store: &ArtifactStore,
    user_id: &str,
    thread_id: &str,
    limit: usize,
) -> Vec<ArtifactRef> {
    let lock = store.read().await;
    let mut out: Vec<(String, StoredArtifact)> = lock
        .iter()
        .filter(|(_, a)| a.user_id == user_id && a.thread_id == thread_id)
        .map(|(id, a)| (id.clone(), a.clone()))
        .collect();
    out.sort_by_key(|(_, a)| std::cmp::Reverse(a.created_at));
    out.into_iter()
        .take(limit)
        .map(|(artifact_id, a)| ArtifactRef {
            artifact_id,
            filename: a.filename,
            mime_type: a.mime_type,
            size_bytes: a.data.len(),
            page_count: None,
        })
        .collect()
}

pub async fn get_for_user(
    store: &ArtifactStore,
    artifact_id: &str,
    user_id: &str,
) -> Option<StoredArtifact> {
    let lock = store.read().await;
    let artifact = lock.get(artifact_id)?;
    if artifact.user_id != user_id {
        return None;
    }
    Some(artifact.clone())
}

pub async fn get_by_id(store: &ArtifactStore, artifact_id: &str) -> Option<StoredArtifact> {
    let lock = store.read().await;
    lock.get(artifact_id).cloned()
}

pub async fn get_persisted_by_id(
    db: &sqlx::SqlitePool,
    artifact_id: &str,
) -> Result<Option<PersistedArtifact>> {
    let row = sqlx::query!(
        "SELECT id, user_id, filename, mime_type, file_path
         FROM thread_artifacts
         WHERE id = ?
         LIMIT 1",
        artifact_id
    )
    .fetch_optional(db)
    .await?;

    let Some(row) = row else {
        return Ok(None);
    };

    let data = match tokio::fs::read(&row.file_path).await {
        Ok(bytes) => bytes,
        Err(_) => return Ok(None),
    };
    let artifact_id = row.id.unwrap_or_default();
    if artifact_id.is_empty() {
        return Ok(None);
    }

    Ok(Some(PersistedArtifact {
        user_id: row.user_id,
        filename: row.filename,
        mime_type: row.mime_type,
        data,
    }))
}

pub async fn persist_refs_for_thread(
    db: &sqlx::SqlitePool,
    store: &ArtifactStore,
    database_url: &str,
    thread_id: &str,
    user_id: &str,
    refs: &[ArtifactRef],
) {
    for r in refs {
        let Some(artifact) = get_for_user(store, &r.artifact_id, user_id).await else {
            continue;
        };
        if let Err(e) =
            persist_one_for_thread(db, database_url, thread_id, &r.artifact_id, &artifact).await
        {
            warn!(
                thread_id = %thread_id,
                artifact_id = %r.artifact_id,
                "Failed to persist artifact to storage: {e}"
            );
        }
    }
}

async fn persist_one_for_thread(
    db: &sqlx::SqlitePool,
    database_url: &str,
    thread_id: &str,
    artifact_id: &str,
    artifact: &StoredArtifact,
) -> Result<()> {
    let root = artifacts_root_from_db_url(database_url);
    tokio::fs::create_dir_all(&root).await?;

    let path = root.join(safe_storage_name(artifact_id, &artifact.filename));
    tokio::fs::write(&path, &artifact.data).await?;

    let file_path = path.to_string_lossy().to_string();
    let size_bytes = artifact.data.len() as i64;
    sqlx::query!(
        "INSERT INTO thread_artifacts (id, thread_id, user_id, filename, mime_type, size_bytes, file_path)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(id) DO UPDATE SET
            thread_id = excluded.thread_id,
            user_id = excluded.user_id,
            filename = excluded.filename,
            mime_type = excluded.mime_type,
            size_bytes = excluded.size_bytes,
            file_path = excluded.file_path",
        artifact_id,
        thread_id,
        artifact.user_id,
        artifact.filename,
        artifact.mime_type,
        size_bytes,
        file_path
    )
    .execute(db)
    .await?;

    Ok(())
}

fn artifacts_root_from_db_url(database_url: &str) -> PathBuf {
    let path_without_query = database_url.split('?').next().unwrap_or(database_url);
    let db_path = if let Some(rest) = path_without_query.strip_prefix("sqlite:///") {
        PathBuf::from(format!("/{}", rest.trim_start_matches('/')))
    } else if let Some(rest) = path_without_query.strip_prefix("sqlite://") {
        PathBuf::from(rest)
    } else {
        PathBuf::from("selu.db")
    };

    if db_path == Path::new(":memory:") {
        return PathBuf::from("./artifacts");
    }
    db_path
        .parent()
        .map(|p| p.join("artifacts"))
        .unwrap_or_else(|| PathBuf::from("./artifacts"))
}

fn safe_storage_name(artifact_id: &str, filename: &str) -> String {
    let ext = filename
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| !e.is_empty() && e.len() <= 12 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .map(|e| format!(".{}", e.to_ascii_lowercase()))
        .unwrap_or_default();
    format!("{artifact_id}{ext}")
}

pub async fn prepare_attachment_artifacts_for_capability<F, Fut>(
    store: &ArtifactStore,
    db: &sqlx::SqlitePool,
    user_id: &str,
    thread_id: &str,
    args: &Value,
    mut upload_to_capability: F,
) -> Result<Value>
where
    F: FnMut(&StoredArtifact) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let mut value = args.clone();
    let Some(obj) = value.as_object_mut() else {
        return Ok(value);
    };

    let Some(attachments_value) = obj.get_mut("attachments") else {
        return Ok(value);
    };
    let Some(attachments) = attachments_value.as_array_mut() else {
        return Ok(value);
    };

    cleanup_expired_force(store).await;
    debug!(
        user_id = %user_id,
        thread_id = %thread_id,
        attachments_count = attachments.len(),
        "Preparing attachment artifact references for capability invocation"
    );

    for (idx, attachment) in attachments.iter_mut().enumerate() {
        let Some(att_obj) = attachment.as_object_mut() else {
            continue;
        };
        if att_obj.contains_key("data_base64") {
            return Err(anyhow!(
                "attachments[{}] contains inline data_base64, which is no longer supported",
                idx
            ));
        }
        if att_obj.contains_key("capability_artifact_id") {
            continue;
        }

        let Some(artifact_id) = att_obj.get("artifact_id").and_then(|v| v.as_str()) else {
            continue;
        };
        let artifact = get_authorized(store, db, artifact_id, user_id).await?;
        debug!(
            user_id = %user_id,
            thread_id = %thread_id,
            attachment_index = idx,
            artifact_id = %artifact_id,
            filename = %artifact.filename,
            mime_type = %artifact.mime_type,
            size_bytes = artifact.data.len(),
            "Resolved orchestrator artifact for attachment handoff"
        );
        let capability_artifact_id = upload_to_capability(&artifact).await?;
        info!(
            user_id = %user_id,
            thread_id = %thread_id,
            attachment_index = idx,
            artifact_id = %artifact_id,
            capability_artifact_id = %capability_artifact_id,
            "Attachment artifact handoff completed"
        );
        debug!(
            user_id = %user_id,
            thread_id = %thread_id,
            attachment_index = idx,
            artifact_id = %artifact_id,
            capability_artifact_id = %capability_artifact_id,
            "Uploaded attachment artifact into capability runtime"
        );
        att_obj.remove("artifact_id");
        att_obj.insert(
            "filename".to_string(),
            Value::String(artifact.filename.clone()),
        );
        att_obj.insert(
            "mime_type".to_string(),
            Value::String(artifact.mime_type.clone()),
        );
        att_obj.insert(
            "size_bytes".to_string(),
            Value::Number((artifact.data.len() as u64).into()),
        );
        att_obj.insert(
            "capability_artifact_id".to_string(),
            Value::String(capability_artifact_id),
        );
    }

    Ok(value)
}

pub async fn capture_artifacts_from_result<F, Fut>(
    store: &ArtifactStore,
    user_id: &str,
    thread_id: &str,
    result: &str,
    mut fetch_from_capability: F,
) -> Result<String>
where
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let Ok(mut json) = serde_json::from_str::<Value>(result) else {
        return Ok(result.to_string());
    };
    let Some(obj) = json.as_object_mut() else {
        return Ok(result.to_string());
    };

    cleanup_expired_force(store).await;

    let mut changed = false;
    let mut taken = 0usize;

    if let Some(artifact_value) = obj.get_mut("artifact") {
        taken += 1;
        if let Some(summary) = capture_one(
            store,
            user_id,
            thread_id,
            artifact_value,
            &mut fetch_from_capability,
        )
        .await?
        {
            *artifact_value = summary;
            changed = true;
        }
    }

    if let Some(artifacts_value) = obj.get_mut("artifacts") {
        if let Some(artifacts) = artifacts_value.as_array_mut() {
            let mut any_replaced = false;
            for item in artifacts {
                taken += 1;
                if taken > MAX_ARTIFACTS_PER_RESULT {
                    // Named, not fetched: the model can say so.
                    if let Some(entry) = item.as_object_mut() {
                        if entry.remove("capability_artifact_id").is_some() {
                            entry.insert(
                                "not_handed_over".to_string(),
                                Value::String(format!(
                                    "One result hands over at most {MAX_ARTIFACTS_PER_RESULT} files."
                                )),
                            );
                            any_replaced = true;
                        }
                    }
                    continue;
                }
                if let Some(summary) =
                    capture_one(store, user_id, thread_id, item, &mut fetch_from_capability).await?
                {
                    *item = summary;
                    any_replaced = true;
                }
            }
            if any_replaced {
                changed = true;
            }
        }
    }

    if !changed {
        return Ok(result.to_string());
    }

    Ok(serde_json::to_string(&json)?)
}

/// Store a file that came in with (or was made during) a turn, tagged with
/// the thread it belongs to.
pub async fn store_inbound_attachment(
    store: &ArtifactStore,
    user_id: &str,
    thread_id: &str,
    filename: &str,
    mime_type: &str,
    data: Vec<u8>,
) -> Result<ArtifactRef> {
    if data.is_empty() {
        return Err(anyhow!("Attachment payload is empty"));
    }

    let artifact_id = Uuid::new_v4().to_string();
    let size_bytes = data.len();
    keep(
        store,
        &artifact_id,
        StoredArtifact {
            user_id: user_id.to_string(),
            thread_id: thread_id.to_string(),
            filename: filename.to_string(),
            mime_type: mime_type.to_string(),
            data,
            created_at: Instant::now(),
        },
    )
    .await;

    Ok(ArtifactRef {
        artifact_id,
        filename: filename.to_string(),
        mime_type: mime_type.to_string(),
        size_bytes,
        page_count: None,
    })
}

async fn capture_one<F, Fut>(
    store: &ArtifactStore,
    user_id: &str,
    thread_id: &str,
    artifact_value: &Value,
    fetch_from_capability: &mut F,
) -> Result<Option<Value>>
where
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<Vec<u8>>>,
{
    let Some(obj) = artifact_value.as_object() else {
        return Ok(None);
    };
    if obj.contains_key("data_base64") {
        return Err(anyhow!(
            "Capability returned inline artifact data_base64, which is no longer supported"
        ));
    }
    let Some(capability_artifact_id) = obj.get("capability_artifact_id").and_then(|v| v.as_str())
    else {
        return Ok(None);
    };

    let filename = kept_filename(
        obj.get("filename")
            .and_then(|v| v.as_str())
            .unwrap_or("document.bin"),
    );
    let declared = obj
        .get("mime_type")
        .and_then(|v| v.as_str())
        .unwrap_or("application/octet-stream");

    let data = fetch_from_capability(capability_artifact_id).await?;
    if data.is_empty() {
        return Err(anyhow!("Artifact payload is empty"));
    }
    if data.len() > MAX_ARTIFACT_BYTES {
        return Err(anyhow!(
            "The file is larger than a skill may hand over ({} MB at most)",
            MAX_ARTIFACT_BYTES / (1024 * 1024)
        ));
    }
    // By what the bytes are, not by what the skill calls them.
    let mime_type = kept_mime_type(declared, &data);
    if mime_type != declared {
        info!(
            declared = %declared,
            kept_as = %mime_type,
            "A skill's file is kept under the type its content has"
        );
    }
    let size_bytes = data.len();

    let artifact_id = Uuid::new_v4().to_string();
    keep(
        store,
        &artifact_id,
        StoredArtifact {
            user_id: user_id.to_string(),
            thread_id: thread_id.to_string(),
            filename: filename.clone(),
            mime_type: mime_type.clone(),
            data,
            created_at: Instant::now(),
        },
    )
    .await;
    info!(
        user_id = %user_id,
        thread_id = %thread_id,
        artifact_id = %artifact_id,
        mime_type = %mime_type,
        size_bytes,
        "Thread artifact stored"
    );

    // What the skill said about the file beside its name and type (what it
    // shows, where it is from) stays in the result for the model.
    let mut summary = obj.clone();
    summary.remove("capability_artifact_id");
    summary.insert("artifact_id".to_string(), Value::String(artifact_id));
    summary.insert("filename".to_string(), Value::String(filename));
    summary.insert("mime_type".to_string(), Value::String(mime_type));
    summary.insert(
        "size_bytes".to_string(),
        Value::Number((size_bytes as u64).into()),
    );
    Ok(Some(Value::Object(summary)))
}

/// Retrieve an artifact after verifying it belongs to `user_id`.
///
/// The thread is intentionally **not** checked: a user may hand a file from
/// one conversation to a tool in another by its id.
///
/// A file that is no longer in memory (six hours have passed, or Selu was
/// started again) is taken from where the conversation keeps what its
/// messages show, so a picture the person still sees can still be passed on.
async fn get_authorized(
    store: &ArtifactStore,
    db: &sqlx::SqlitePool,
    artifact_id: &str,
    user_id: &str,
) -> Result<StoredArtifact> {
    if let Some(artifact) = store.read().await.get(artifact_id) {
        if artifact.user_id != user_id {
            return Err(not_available(artifact_id));
        }
        return Ok(artifact.clone());
    }
    let owner: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT user_id, thread_id FROM thread_artifacts WHERE id = ? LIMIT 1")
            .bind(artifact_id)
            .fetch_optional(db)
            .await
            .unwrap_or(None);
    let Some((owner, thread_id)) = owner.filter(|(owner, _)| owner == user_id) else {
        return Err(not_available(artifact_id));
    };
    match get_persisted_by_id(db, artifact_id).await {
        Ok(Some(kept)) if kept.user_id == owner => Ok(StoredArtifact {
            user_id: kept.user_id,
            thread_id: thread_id.unwrap_or_default(),
            filename: kept.filename,
            mime_type: kept.mime_type,
            data: kept.data,
            created_at: Instant::now(),
        }),
        _ => Err(not_available(artifact_id)),
    }
}

/// A file of this person's conversations, from memory or from where the
/// conversation keeps it. `None` when there is none, or it is someone
/// else's.
pub async fn find_for_user(
    store: &ArtifactStore,
    db: &sqlx::SqlitePool,
    artifact_id: &str,
    user_id: &str,
) -> Option<StoredArtifact> {
    get_authorized(store, db, artifact_id, user_id).await.ok()
}

/// Keep one file of a conversation on disk right away (a file the person
/// uploaded: it must be there when the message that carries it is sent,
/// however long that takes).
pub async fn persist_now(
    db: &sqlx::SqlitePool,
    store: &ArtifactStore,
    database_url: &str,
    thread_id: &str,
    user_id: &str,
    artifact: &ArtifactRef,
) -> Result<()> {
    let stored = get_for_user(store, &artifact.artifact_id, user_id)
        .await
        .ok_or_else(|| anyhow!("The file is no longer in memory"))?;
    persist_one_for_thread(db, database_url, thread_id, &artifact.artifact_id, &stored).await
}

/// Take a file out of memory and off the disk (one the person chose and
/// then removed before sending). Only the owner's own file goes.
pub async fn discard(
    db: &sqlx::SqlitePool,
    store: &ArtifactStore,
    artifact_id: &str,
    user_id: &str,
) -> Result<()> {
    {
        let mut lock = store.write().await;
        if lock.get(artifact_id).is_some_and(|a| a.user_id == user_id) {
            lock.remove(artifact_id);
        }
    }
    let path: Option<String> =
        sqlx::query_scalar("SELECT file_path FROM thread_artifacts WHERE id = ? AND user_id = ?")
            .bind(artifact_id)
            .bind(user_id)
            .fetch_optional(db)
            .await?;
    if let Some(path) = path {
        sqlx::query("DELETE FROM thread_artifacts WHERE id = ? AND user_id = ?")
            .bind(artifact_id)
            .bind(user_id)
            .execute(db)
            .await?;
        let _ = tokio::fs::remove_file(path).await;
    }
    Ok(())
}

async fn cleanup_expired_force(store: &ArtifactStore) {
    let mut lock = store.write().await;
    lock.retain(|_, v| v.created_at.elapsed() <= ARTIFACT_TTL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn captures_and_prepares_attachment_artifact() {
        let store = new_store();
        let raw = serde_json::json!({
            "ok": true,
            "artifact": {
                "filename": "test.pdf",
                "mime_type": "application/pdf",
                "capability_artifact_id": "cap-a1"
            }
        })
        .to_string();

        let captured = capture_artifacts_from_result(&store, "u1", "t1", &raw, |cap_id| {
            let cap_id = cap_id.to_string();
            async move {
                assert_eq!(cap_id, "cap-a1");
                Ok(b"hello".to_vec())
            }
        })
        .await
        .unwrap();
        let captured_json: Value = serde_json::from_str(&captured).unwrap();
        let artifact_id = captured_json["artifact"]["artifact_id"].as_str().unwrap();

        let args = serde_json::json!({
            "to": "x@example.com",
            "subject": "x",
            "body": "x",
            "attachments": [{"artifact_id": artifact_id}]
        });
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let prepared = prepare_attachment_artifacts_for_capability(
            &store,
            &db,
            "u1",
            "t1",
            &args,
            |_a| async { Ok("cap-in-1".to_string()) },
        )
        .await
        .unwrap();
        assert_eq!(
            prepared["attachments"][0]["capability_artifact_id"]
                .as_str()
                .unwrap(),
            "cap-in-1"
        );
        assert!(prepared["attachments"][0]["artifact_id"].is_null());
    }

    #[test]
    fn a_file_is_kept_under_the_type_its_content_has() {
        let png = b"\x89PNG\r\n\x1a\n....";
        let jpeg = [0xff, 0xd8, 0xff, 0xe0];
        assert_eq!(kept_mime_type("image/jpeg", png), "image/png");
        assert_eq!(kept_mime_type("IMAGE/JPEG; charset=x", &jpeg), "image/jpeg");
        assert_eq!(
            kept_mime_type("application/octet-stream", &jpeg),
            "image/jpeg"
        );
        // Called a picture, and none of the kinds that are shown.
        for data in [&b"<svg onload='x()'/>"[..], b"<html>", b"", b"II*\0"] {
            assert_eq!(
                kept_mime_type("image/svg+xml", data),
                "application/octet-stream"
            );
            assert_eq!(
                kept_mime_type("image/png", data),
                "application/octet-stream"
            );
        }
        // Everything else keeps the skill's word; no word is plain data.
        assert_eq!(
            kept_mime_type("application/pdf", b"%PDF-1.7"),
            "application/pdf"
        );
        assert_eq!(kept_mime_type("application/pdf", &jpeg), "application/pdf");
        assert_eq!(kept_mime_type("", b"x"), "application/octet-stream");
        assert_eq!(kept_mime_type("nonsense", b"x"), "application/octet-stream");
        assert_eq!(kept_filename("../../etc/pass\nwd"), "passwd");
        assert_eq!(kept_filename("C:\\x\\cake.jpg"), "cake.jpg");
        assert_eq!(kept_filename(" .. "), "file");
    }

    #[tokio::test]
    async fn one_result_hands_over_a_bounded_number_of_files() {
        let store = new_store();
        let many: Vec<Value> = (0..MAX_ARTIFACTS_PER_RESULT + 2)
            .map(|n| serde_json::json!({"capability_artifact_id": format!("c{n}"), "filename": format!("{n}.txt"), "mime_type": "text/plain"}))
            .collect();
        let raw = serde_json::json!({ "artifacts": many }).to_string();
        let captured = capture_artifacts_from_result(&store, "u1", "t1", &raw, |_| async {
            Ok(b"x".to_vec())
        })
        .await
        .unwrap();
        let read: Value = serde_json::from_str(&captured).unwrap();
        let files = read["artifacts"].as_array().unwrap();
        assert_eq!(
            files
                .iter()
                .filter(|f| f.get("artifact_id").is_some())
                .count(),
            MAX_ARTIFACTS_PER_RESULT
        );
        let last = files.last().unwrap();
        assert!(last.get("capability_artifact_id").is_none());
        assert!(
            last["not_handed_over"]
                .as_str()
                .unwrap()
                .contains("at most")
        );
        assert_eq!(store.read().await.len(), MAX_ARTIFACTS_PER_RESULT);
    }

    #[tokio::test]
    async fn a_file_that_is_too_large_is_refused() {
        let store = new_store();
        let raw = serde_json::json!({"artifact": {"capability_artifact_id": "big", "filename": "big.bin"}}).to_string();
        let refused = capture_artifacts_from_result(&store, "u1", "t1", &raw, |_| async {
            Ok(vec![0u8; MAX_ARTIFACT_BYTES + 1])
        })
        .await;
        assert!(refused.unwrap_err().to_string().contains("larger than"));
        assert!(store.read().await.is_empty());
    }

    #[tokio::test]
    async fn a_conversations_oldest_files_make_room() {
        let store = new_store();
        let mut ids = Vec::new();
        for n in 0..MAX_THREAD_FILES + 3 {
            let kept = store_inbound_attachment(
                &store,
                "u1",
                "t1",
                &format!("{n}.txt"),
                "text/plain",
                vec![1],
            )
            .await
            .unwrap();
            ids.push(kept.artifact_id);
        }
        // Another conversation's file is not what makes room.
        let other = store_inbound_attachment(&store, "u1", "t2", "o.txt", "text/plain", vec![1])
            .await
            .unwrap();
        let lock = store.read().await;
        assert_eq!(lock.len(), MAX_THREAD_FILES + 1);
        assert!(!lock.contains_key(&ids[0]));
        assert!(lock.contains_key(ids.last().unwrap()));
        assert!(lock.contains_key(&other.artifact_id));
    }
}
