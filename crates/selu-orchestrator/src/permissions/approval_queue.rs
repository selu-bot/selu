/// Asynchronous tool-call approval queue.
///
/// When an "ask" policy fires on a non-interactive threaded channel, the
/// tool loop suspends and an approval prompt is sent to the user via the
/// channel's registered `ChannelSender`. The pending approval is tracked
/// in the `approvals` table and an in-memory oneshot channel
/// so that the user's inline-reply can resolve the waiting task.
use anyhow::Result;
use sqlx::{Row, SqlitePool};
use tracing::{debug, info, warn};

use crate::permissions::approvals;
use crate::state::AppState;

/// Create a pending approval in the database.
///
/// Returns the approval ID. The caller is responsible for also inserting
/// a `oneshot::Sender<bool>` into `state.pending_approvals` under this ID.
pub async fn create_pending(
    db: &SqlitePool,
    user_id: &str,
    thread_id: &str,
    pipe_id: &str,
    capability_id: &str,
    tool_name: &str,
    call_name: &str,
    args: &serde_json::Value,
    tool_label: &str,
    summary: &str,
    risk: &str,
) -> Result<String> {
    let approval = approvals::create(
        db,
        &approvals::NewApproval {
            user_id,
            run_id: None,
            thread_id: Some(thread_id),
            pipe_id: Some(pipe_id),
            mode: approvals::Mode::Chat,
            capability_id,
            tool_name,
            call_name,
            args,
            tool_label,
            summary,
            risk,
        },
        chrono::Utc::now(),
    )
    .await?;

    debug!(
        approval_id = %approval.id,
        thread_id = %thread_id,
        tool_name = %tool_name,
        "Created pending tool approval"
    );

    Ok(approval.id)
}

/// Try to resolve a pending approval for a thread.
///
/// Called by channel adapters when a message arrives on a thread that
/// has a pending approval. If a pending approval exists, it is marked
/// as approved and the in-memory oneshot is signalled.
///
/// Returns `true` if the message was consumed as an approval response
/// (caller should NOT proceed to `run_turn`).
pub async fn try_resolve_pending(state: &AppState, thread_id: &str) -> bool {
    // Check DB for a pending approval on this thread
    let pending = sqlx::query(
        "SELECT id FROM approvals
         WHERE thread_id = ? AND status = 'pending'
         ORDER BY created_at ASC LIMIT 1",
    )
    .bind(thread_id)
    .fetch_optional(&state.db)
    .await;

    let approval_id: String = match pending {
        Ok(Some(row)) => match row.try_get::<String, _>("id") {
            Ok(id) => id,
            Err(_) => return false,
        },
        _ => return false,
    };

    // Mark as approved in DB
    let _ = sqlx::query("UPDATE approvals SET status = 'approved', decided_via = 'channel', decided_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?")
        .bind(&approval_id)
        .execute(&state.db)
        .await;

    // Signal the in-memory oneshot
    let sender = {
        let mut pending = state.pending_approvals.lock().await;
        pending.remove(&approval_id)
    };

    if let Some(tx) = sender {
        let _ = tx.send(true);
        info!(approval_id = %approval_id, thread_id = %thread_id, "Tool approval resolved via thread reply");
        true
    } else {
        // Oneshot already gone (likely process restart or resolved another way)
        warn!(
            approval_id = %approval_id,
            "Pending approval found in DB but no in-memory oneshot"
        );
        false
    }
}

/// Try to resolve a pending approval by user+pipe when thread correlation
/// metadata is unavailable (e.g. plain "yes" reply without inline threading).
///
/// Fallback rule: resolve the oldest pending approval for this user+pipe.
/// This keeps non-threaded channels (like plain webhook/WhatsApp replies)
/// usable even when multiple prompts are queued.
pub async fn try_resolve_pending_for_user_pipe(
    state: &AppState,
    user_id: &str,
    pipe_id: &str,
) -> bool {
    let rows = match sqlx::query(
        "SELECT id FROM approvals
         WHERE user_id = ? AND pipe_id = ? AND status = 'pending'
         ORDER BY created_at ASC LIMIT 2",
    )
    .bind(user_id)
    .bind(pipe_id)
    .fetch_all(&state.db)
    .await
    {
        Ok(r) => r,
        Err(_) => return false,
    };

    if rows.is_empty() {
        return false;
    }

    if rows.len() > 1 {
        warn!(
            user_id = %user_id,
            pipe_id = %pipe_id,
            count = rows.len(),
            "Multiple pending approvals for user+pipe; resolving oldest pending approval"
        );
    }

    let approval_id = match rows[0].try_get::<String, _>("id") {
        Ok(id) => id,
        Err(_) => return false,
    };

    let _ = sqlx::query("UPDATE approvals SET status = 'approved', decided_via = 'channel', decided_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?")
        .bind(&approval_id)
        .execute(&state.db)
        .await;

    let sender = {
        let mut pending = state.pending_approvals.lock().await;
        pending.remove(&approval_id)
    };

    if let Some(tx) = sender {
        let _ = tx.send(true);
        info!(
            approval_id = %approval_id,
            user_id = %user_id,
            pipe_id = %pipe_id,
            "Tool approval resolved via user+pipe fallback"
        );
        true
    } else {
        warn!(
            approval_id = %approval_id,
            "Pending approval found for user+pipe but no in-memory oneshot"
        );
        false
    }
}
