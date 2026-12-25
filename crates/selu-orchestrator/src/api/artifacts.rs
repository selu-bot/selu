use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::state::AppState;

/// Cookie-authenticated download for native clients. Ownership is checked on
/// both the in-memory and persisted paths; IDs never grant access by themselves.
pub async fn download_authenticated(
    principal: crate::api::auth::ApiPrincipal,
    Path(artifact_id): Path<String>,
    State(state): State<AppState>,
) -> Response {
    let artifact = match owned_artifact(
        &state.artifacts,
        &state.db,
        &artifact_id,
        &principal.user_id,
    )
    .await
    {
        Ok(value) => value,
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };
    let Some((filename, mime_type, data)) = artifact else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (content_type, disposition) = served_as(&filename, &mime_type, &data);
    let mut response = Response::new(Body::from(data));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(&content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Ok(value) = HeaderValue::from_str(&disposition) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    // A file from a skill may come from anywhere (a web page, a mail).
    // Whatever it is, it runs nothing and loads nothing in Selu's name.
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("default-src 'none'; sandbox"),
    );
    response
}

/// The type and disposition a file is served with. Only what really is a
/// picture is shown in place, under the kind its bytes have; every other
/// file is a download, and one a browser could run (a page, an SVG, a
/// script) is served as plain data whatever it was stored as.
fn served_as(filename: &str, stored_type: &str, data: &[u8]) -> (String, String) {
    let name: String = crate::agents::artifacts::kept_filename(filename)
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | ' ') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stored = stored_type.trim().to_ascii_lowercase();
    if stored.starts_with("image/") {
        if let Some(kind) = crate::agents::artifacts::picture_type(data) {
            return (kind.to_string(), format!("inline; filename=\"{name}\""));
        }
    }
    let runs = stored.starts_with("image/")
        || stored.starts_with("text/")
        || stored.contains("html")
        || stored.contains("xml")
        || stored.contains("script")
        || stored.contains("svg");
    let content_type = if stored.starts_with("text/plain") || stored.starts_with("text/csv") {
        format!(
            "{}; charset=utf-8",
            stored.split(';').next().unwrap_or("text/plain")
        )
    } else if runs || stored.is_empty() {
        "application/octet-stream".to_string()
    } else {
        stored
    };
    (content_type, format!("attachment; filename=\"{name}\""))
}

async fn owned_artifact(
    store: &crate::agents::artifacts::ArtifactStore,
    db: &sqlx::SqlitePool,
    artifact_id: &str,
    user_id: &str,
) -> anyhow::Result<Option<(String, String, Vec<u8>)>> {
    if let Some(value) = crate::agents::artifacts::get_by_id(store, artifact_id).await {
        return Ok((value.user_id == user_id).then_some((
            value.filename,
            value.mime_type,
            value.data,
        )));
    }
    // Check ownership before reading the persisted file into memory.
    let owned: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM thread_artifacts WHERE id = ? AND user_id = ?)",
    )
    .bind(artifact_id)
    .bind(user_id)
    .fetch_one(db)
    .await?;
    if !owned {
        return Ok(None);
    }
    Ok(
        crate::agents::artifacts::get_persisted_by_id(db, artifact_id)
            .await?
            .filter(|value| value.user_id == user_id)
            .map(|value| (value.filename, value.mime_type, value.data)),
    )
}

#[cfg(test)]
mod authenticated_photo_tests {
    use super::*;

    #[test]
    fn only_a_real_picture_is_shown_in_place() {
        let jpeg = [0xff, 0xd8, 0xff, 0xe0, 0, 0];
        assert_eq!(
            served_as("cake.jpg", "image/jpeg", &jpeg),
            ("image/jpeg".into(), "inline; filename=\"cake.jpg\"".into())
        );
        // A PNG stored as a JPEG is served as what it is.
        assert_eq!(
            served_as("cake.jpg", "image/jpeg", b"\x89PNG\r\n\x1a\n....").0,
            "image/png"
        );
        // What a browser could run is plain data and a download.
        for (name, kind, data) in [
            ("drawing.svg", "image/svg+xml", &b"<svg onload='x()'/>"[..]),
            ("cake.jpg", "image/jpeg", &b"<html><script>x()</script>"[..]),
            ("page.html", "text/html", &b"<html></html>"[..]),
            ("page.xhtml", "application/xhtml+xml", &b"<html/>"[..]),
            ("code.js", "application/javascript", &b"x()"[..]),
            ("x", "", &b"x"[..]),
        ] {
            let (content_type, disposition) = served_as(name, kind, data);
            assert_eq!(content_type, "application/octet-stream", "{name}");
            assert!(disposition.starts_with("attachment;"), "{name}");
        }
        assert_eq!(
            served_as("list.pdf", "application/pdf", b"%PDF-1.7"),
            (
                "application/pdf".into(),
                "attachment; filename=\"list.pdf\"".into()
            )
        );
        assert_eq!(
            served_as("a\"b\r\n.txt", "text/plain", b"hello"),
            (
                "text/plain; charset=utf-8".into(),
                "attachment; filename=\"a_b.txt\"".into()
            )
        );
    }

    #[tokio::test]
    async fn memory_photo_requires_its_owner() {
        let store = crate::agents::artifacts::new_store();
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        let photo = crate::agents::artifacts::store_inbound_attachment(
            &store,
            "owner",
            "conversation",
            "photo.jpg",
            "image/jpeg",
            vec![1, 2, 3],
        )
        .await
        .unwrap();
        assert!(
            owned_artifact(&store, &db, &photo.artifact_id, "other")
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            owned_artifact(&store, &db, &photo.artifact_id, "owner")
                .await
                .unwrap()
                .unwrap()
                .2,
            vec![1, 2, 3]
        );
    }

    #[tokio::test]
    async fn persisted_foreign_photo_is_rejected_before_disk_read() {
        let store = crate::agents::artifacts::new_store();
        let db = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::query("CREATE TABLE thread_artifacts (id TEXT, user_id TEXT)")
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO thread_artifacts VALUES ('photo', 'owner')")
            .execute(&db)
            .await
            .unwrap();
        // No file_path column: reaching disk lookup would fail this test.
        assert!(
            owned_artifact(&store, &db, "photo", "other")
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            owned_artifact(&store, &db, "missing", "owner")
                .await
                .unwrap()
                .is_none()
        );
    }
}
