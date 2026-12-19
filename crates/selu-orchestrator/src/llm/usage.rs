//! Usage accounting: one `llm_usage` row per model call.
//!
//! Nothing calls a model directly. A caller resolves its model, loads the
//! provider and wraps it with [`metered`]; from then on every `chat` and
//! every `chat_stream` on that provider writes exactly one row when the call
//! ends — including each iteration of the tool loop, which only ever sees the
//! wrapped provider. A call whose response carries no usage is recorded with
//! zeros (it still counts as a call); a call that fails before any response
//! is not recorded. Writing the row can never fail the call.

use std::sync::Arc;

use anyhow::Result;
use async_trait::async_trait;
use futures::StreamExt;
use sqlx::SqlitePool;
use tracing::{debug, warn};

use super::provider::{
    CallOptions, ChatMessage, ChunkStream, ImageConstraints, LlmProvider, LlmResponse, StreamChunk,
    TokenUsage, ToolSpec,
};
use crate::agents::model::{ModelRole, ResolvedModel};
use crate::permissions::store::CredentialStore;

/// Why a model was called. Short stable codes; budgets and the usage summary
/// group by them, so do not rename one without a migration.
pub mod purpose {
    /// A chat turn the user started (every tool-loop iteration is one call).
    pub const CHAT: &str = "chat";
    /// A proactive run: the Selu looking around on its own.
    pub const DELIBERATE: &str = "deliberate";
    /// The cheap tier judging a batch of signals.
    pub const TRIAGE: &str = "triage";
    /// Naming a new conversation.
    pub const TITLE: &str = "title";
    /// Extracting profile facts after a turn.
    pub const EXTRACT: &str = "extract";
    /// Reflecting on turn signals to learn a behavioural lesson.
    pub const REFLECT: &str = "reflect";
    /// Tidying up the user's profile facts.
    pub const PROFILE_DEDUPE: &str = "profile_dedupe";
    /// Folding the older part of the Selu chat into its rolling summary.
    pub const SUMMARY: &str = "summary";
}

/// Everything a usage row needs besides the token counts.
#[derive(Debug, Clone)]
pub struct UsageContext {
    pub user_id: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub role: ModelRole,
    pub purpose: &'static str,
    pub run_id: Option<String>,
    pub thread_id: Option<String>,
}

impl UsageContext {
    pub fn new(resolved: &ResolvedModel, role: ModelRole, purpose: &'static str) -> Self {
        Self {
            user_id: None,
            provider_id: resolved.provider_id.clone(),
            model_id: resolved.model_id.clone(),
            role,
            purpose,
            run_id: None,
            thread_id: None,
        }
    }

    pub fn user(mut self, user_id: impl Into<String>) -> Self {
        self.user_id = Some(user_id.into());
        self
    }

    pub fn run(mut self, run_id: Option<String>) -> Self {
        self.run_id = run_id;
        self
    }

    pub fn thread(mut self, thread_id: Option<String>) -> Self {
        self.thread_id = thread_id;
        self
    }
}

/// Write one usage row. Never fails the caller: a problem is logged (without
/// any prompt text) and the call goes on.
pub async fn record(db: &SqlitePool, ctx: &UsageContext, usage: TokenUsage) {
    let id = uuid::Uuid::new_v4().to_string();
    let role = ctx.role.as_str();
    let input = usage.input_tokens as i64;
    let output = usage.output_tokens as i64;
    let cache_read = usage.cache_read_tokens as i64;
    let cache_write = usage.cache_write_tokens as i64;
    let result = sqlx::query!(
        "INSERT INTO llm_usage
            (id, user_id, run_id, thread_id, role, purpose, provider_id, model_id,
             input_tokens, output_tokens, cached_input_tokens, cache_write_tokens)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        id,
        ctx.user_id,
        ctx.run_id,
        ctx.thread_id,
        role,
        ctx.purpose,
        ctx.provider_id,
        ctx.model_id,
        input,
        output,
        cache_read,
        cache_write,
    )
    .execute(db)
    .await;
    match result {
        Ok(_) => debug!(
            purpose = ctx.purpose,
            role,
            provider = %ctx.provider_id,
            model = %ctx.model_id,
            input_tokens = usage.input_tokens,
            output_tokens = usage.output_tokens,
            cache_read_tokens = usage.cache_read_tokens,
            cache_write_tokens = usage.cache_write_tokens,
            "Model call recorded"
        ),
        Err(error) => warn!(
            purpose = ctx.purpose,
            error = %error,
            "Could not record model usage"
        ),
    }
}

/// Wrap a provider so that every call made through it is recorded.
pub fn metered(
    provider: Arc<dyn LlmProvider>,
    db: &SqlitePool,
    ctx: UsageContext,
) -> Arc<dyn LlmProvider> {
    Arc::new(MeteredProvider {
        inner: provider,
        db: db.clone(),
        ctx,
    })
}

/// Everything a helper call (titles, extraction, reflection, …) needs: the
/// utility model (or the main model while none is chosen), its provider, metered.
pub async fn utility_provider(
    db: &SqlitePool,
    creds: &CredentialStore,
    purpose: &'static str,
    user_id: Option<&str>,
    thread_id: Option<&str>,
) -> Result<Arc<dyn LlmProvider>> {
    let resolved = crate::agents::model::resolve_model_for_role(db, ModelRole::Utility).await?;
    let provider =
        super::registry::load_provider(db, &resolved.provider_id, &resolved.model_id, creds)
            .await?;
    let ctx = UsageContext {
        user_id: user_id.map(str::to_string),
        thread_id: thread_id.map(str::to_string),
        ..UsageContext::new(&resolved, ModelRole::Utility, purpose)
    };
    Ok(metered(provider, db, ctx))
}

struct MeteredProvider {
    inner: Arc<dyn LlmProvider>,
    db: SqlitePool,
    ctx: UsageContext,
}

#[async_trait]
impl LlmProvider for MeteredProvider {
    fn id(&self) -> &str {
        self.inner.id()
    }

    fn max_context_tokens(&self) -> usize {
        self.inner.max_context_tokens()
    }

    fn image_constraints(&self) -> Option<ImageConstraints> {
        self.inner.image_constraints()
    }

    async fn chat(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<LlmResponse> {
        Ok(self.chat_with_usage(messages, tools, temperature).await?.0)
    }

    async fn chat_with_usage(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<(LlmResponse, TokenUsage)> {
        let (response, usage) = self
            .inner
            .chat_with_usage(messages, tools, temperature)
            .await?;
        record(&self.db, &self.ctx, usage).await;
        Ok((response, usage))
    }

    async fn chat_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
        options: &CallOptions,
    ) -> Result<(LlmResponse, TokenUsage)> {
        let (response, usage) = self
            .inner
            .chat_with_options(messages, tools, temperature, options)
            .await?;
        record(&self.db, &self.ctx, usage).await;
        Ok((response, usage))
    }

    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<ChunkStream> {
        let inner = self.inner.chat_stream(messages, tools, temperature).await?;
        let state = MeteredStream {
            inner,
            pending: PendingRecord {
                db: self.db.clone(),
                ctx: self.ctx.clone(),
                usage: TokenUsage::default(),
                recorded: false,
            },
        };
        let stream = futures::stream::unfold(state, |mut state| async move {
            loop {
                match state.inner.next().await {
                    // Usage is for the books, not for the tool loop.
                    Some(Ok(StreamChunk::Usage(usage))) => state.pending.usage = usage,
                    Some(Ok(StreamChunk::Done)) => {
                        state.pending.flush().await;
                        return Some((Ok(StreamChunk::Done), state));
                    }
                    Some(item) => return Some((item, state)),
                    None => {
                        state.pending.flush().await;
                        return None;
                    }
                }
            }
        });
        Ok(Box::pin(stream))
    }
}

struct MeteredStream {
    inner: ChunkStream,
    pending: PendingRecord,
}

/// The row a streamed call still owes. It is written when the stream ends;
/// if the reader walks away first (an error, a timeout, a cancelled turn) the
/// call was still made, so the row is written in the background on drop.
struct PendingRecord {
    db: SqlitePool,
    ctx: UsageContext,
    usage: TokenUsage,
    recorded: bool,
}

impl PendingRecord {
    async fn flush(&mut self) {
        if !self.recorded {
            self.recorded = true;
            record(&self.db, &self.ctx, self.usage).await;
        }
    }
}

impl Drop for PendingRecord {
    fn drop(&mut self) {
        if self.recorded {
            return;
        }
        self.recorded = true;
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            let (db, ctx, usage) = (self.db.clone(), self.ctx.clone(), self.usage);
            runtime.spawn(async move { record(&db, &ctx, usage).await });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proactive::test_support::test_app;

    struct FixedModel {
        usage: TokenUsage,
        stream: Vec<StreamChunk>,
    }

    #[async_trait]
    impl LlmProvider for FixedModel {
        fn id(&self) -> &str {
            "fixed"
        }

        async fn chat(&self, _: &[ChatMessage], _: &[ToolSpec], _: f32) -> Result<LlmResponse> {
            Ok(LlmResponse::Text("ok".into()))
        }

        async fn chat_with_usage(
            &self,
            messages: &[ChatMessage],
            tools: &[ToolSpec],
            temperature: f32,
        ) -> Result<(LlmResponse, TokenUsage)> {
            Ok((self.chat(messages, tools, temperature).await?, self.usage))
        }

        async fn chat_stream(
            &self,
            _: &[ChatMessage],
            _: &[ToolSpec],
            _: f32,
        ) -> Result<ChunkStream> {
            Ok(Box::pin(futures::stream::iter(
                self.stream.clone().into_iter().map(Ok),
            )))
        }
    }

    fn context(purpose: &'static str) -> UsageContext {
        UsageContext {
            user_id: None,
            provider_id: "fixed".into(),
            model_id: "fixed-1".into(),
            role: ModelRole::Utility,
            purpose,
            run_id: Some("run-1".into()),
            thread_id: None,
        }
    }

    type Row = (
        Option<String>,
        Option<String>,
        String,
        String,
        String,
        String,
        i64,
        i64,
        i64,
        i64,
    );

    async fn rows(db: &SqlitePool) -> Vec<Row> {
        sqlx::query_as(
            "SELECT user_id, run_id, role, purpose, provider_id, model_id,
                    input_tokens, output_tokens, cached_input_tokens, cache_write_tokens
             FROM llm_usage ORDER BY rowid",
        )
        .fetch_all(db)
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn record_writes_one_row_with_every_field() {
        let app = test_app().await;
        let ctx = context(purpose::EXTRACT).user(app.user_id.clone());
        record(
            &app.state.db,
            &ctx,
            TokenUsage {
                input_tokens: 1200,
                output_tokens: 80,
                cache_read_tokens: 1000,
                cache_write_tokens: 150,
            },
        )
        .await;

        let rows = rows(&app.state.db).await;
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.0.as_deref(), Some(app.user_id.as_str()));
        assert_eq!(row.1.as_deref(), Some("run-1"));
        assert_eq!(
            (row.2.as_str(), row.3.as_str()),
            ("utility", purpose::EXTRACT)
        );
        assert_eq!((row.4.as_str(), row.5.as_str()), ("fixed", "fixed-1"));
        assert_eq!((row.6, row.7, row.8, row.9), (1200, 80, 1000, 150));
    }

    #[tokio::test]
    async fn a_failed_write_does_not_fail_the_call() {
        let app = test_app().await;
        sqlx::query("DROP TABLE llm_usage")
            .execute(&app.state.db)
            .await
            .unwrap();
        let provider = metered(
            Arc::new(FixedModel {
                usage: TokenUsage::default(),
                stream: vec![],
            }),
            &app.state.db,
            context(purpose::TITLE),
        );
        let response = provider.chat(&[ChatMessage::user("hi")], &[], 0.0).await;
        assert!(matches!(response, Ok(LlmResponse::Text(text)) if text == "ok"));
    }

    #[tokio::test]
    async fn metered_chat_records_what_the_provider_reported() {
        let app = test_app().await;
        let usage = TokenUsage {
            input_tokens: 40,
            output_tokens: 9,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };
        let provider = metered(
            Arc::new(FixedModel {
                usage,
                stream: vec![],
            }),
            &app.state.db,
            context(purpose::EXTRACT),
        );
        provider
            .chat(&[ChatMessage::user("hi")], &[], 0.0)
            .await
            .unwrap();
        provider
            .chat(&[ChatMessage::user("again")], &[], 0.0)
            .await
            .unwrap();

        let rows = rows(&app.state.db).await;
        assert_eq!(rows.len(), 2, "one row per call");
        assert_eq!((rows[0].6, rows[0].7), (40, 9));
    }

    #[tokio::test]
    async fn metered_stream_records_once_and_hides_usage_chunks() {
        let app = test_app().await;
        let provider = metered(
            Arc::new(FixedModel {
                usage: TokenUsage::default(),
                stream: vec![
                    StreamChunk::Text("Hel".into()),
                    StreamChunk::Usage(TokenUsage {
                        input_tokens: 10,
                        output_tokens: 1,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                    }),
                    StreamChunk::Text("lo".into()),
                    StreamChunk::Usage(TokenUsage {
                        input_tokens: 10,
                        output_tokens: 5,
                        cache_read_tokens: 4,
                        cache_write_tokens: 0,
                    }),
                    StreamChunk::Done,
                ],
            }),
            &app.state.db,
            context(purpose::CHAT),
        );
        let mut stream = provider
            .chat_stream(&[ChatMessage::user("hi")], &[], 0.0)
            .await
            .unwrap();
        let mut seen = Vec::new();
        while let Some(chunk) = stream.next().await {
            seen.push(chunk.unwrap());
        }
        drop(stream);

        assert_eq!(seen.len(), 3);
        assert!(!seen.iter().any(|c| matches!(c, StreamChunk::Usage(_))));
        assert!(matches!(seen[2], StreamChunk::Done));
        let rows = rows(&app.state.db).await;
        assert_eq!(rows.len(), 1, "Done and the end of the stream record once");
        assert_eq!((rows[0].6, rows[0].7, rows[0].8), (10, 5, 4));
    }

    #[tokio::test]
    async fn a_stream_without_usage_still_counts_as_a_call() {
        let app = test_app().await;
        let provider = metered(
            Arc::new(FixedModel {
                usage: TokenUsage::default(),
                stream: vec![StreamChunk::Text("Hi".into()), StreamChunk::Done],
            }),
            &app.state.db,
            context(purpose::CHAT),
        );
        let mut stream = provider
            .chat_stream(&[ChatMessage::user("hi")], &[], 0.0)
            .await
            .unwrap();
        // The tool loop stops reading at `Done`.
        while let Some(chunk) = stream.next().await {
            if matches!(chunk.unwrap(), StreamChunk::Done) {
                break;
            }
        }
        drop(stream);

        let rows = rows(&app.state.db).await;
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].6, rows[0].7), (0, 0));
    }

    #[tokio::test]
    async fn an_abandoned_stream_is_recorded_in_the_background() {
        let app = test_app().await;
        let provider = metered(
            Arc::new(FixedModel {
                usage: TokenUsage::default(),
                stream: vec![
                    StreamChunk::Text("Hel".into()),
                    StreamChunk::Text("lo".into()),
                    StreamChunk::Done,
                ],
            }),
            &app.state.db,
            context(purpose::CHAT),
        );
        let mut stream = provider
            .chat_stream(&[ChatMessage::user("hi")], &[], 0.0)
            .await
            .unwrap();
        stream.next().await.unwrap().unwrap();
        drop(stream);

        for _ in 0..100 {
            if !rows(&app.state.db).await.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(rows(&app.state.db).await.len(), 1);
    }

    /// A chat turn with one tool round makes two calls on the main model:
    /// two rows, both `main` / `chat`.
    #[tokio::test]
    async fn a_chat_turn_records_every_call_with_its_role() {
        use crate::agents::engine::{ChannelKind, TurnParams, noop_sender, run_turn};

        let app = test_app().await;
        let pipe_id: String = sqlx::query_scalar("SELECT id FROM pipes WHERE user_id = ?")
            .bind(&app.user_id)
            .fetch_one(&app.state.db)
            .await
            .unwrap();

        app.model
            .push_tool_call("memory_search", serde_json::json!({"query": "garden"}))
            .await;
        app.model
            .push(LlmResponse::Text("You like tomatoes.".into()))
            .await;
        let thread = crate::agents::thread::create_thread(&app.state.db, &pipe_id, &app.user_id)
            .await
            .unwrap();
        run_turn(
            &app.state,
            TurnParams {
                pipe_id,
                user_id: app.user_id.clone(),
                message: "What do you know about my garden?".into(),
                thread_id: thread.id.to_string(),
                channel_kind: ChannelKind::NonInteractive,
                skip_user_persist: false,
                client_message_id: None,
                enable_streaming: false,
                inbound_attachments: Vec::new(),
                location_context: None,
                proactive: None,
                run_id: None,
                trail: Default::default(),
                extras: Default::default(),
            },
            noop_sender(),
        )
        .await
        .unwrap();

        // The fact extractor runs in the background after the reply. It
        // loads its provider from the database, where the scripted model
        // does not exist, so it never reaches a model here.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        let recorded = rows(&app.state.db).await;
        assert_eq!(app.model.calls().await.len(), 2);
        assert_eq!(recorded.len(), 2, "one row per model call");
        for row in &recorded {
            assert_eq!(row.0.as_deref(), Some(app.user_id.as_str()));
            assert_eq!((row.2.as_str(), row.3.as_str()), ("main", purpose::CHAT));
            assert_eq!((row.4.as_str(), row.5.as_str()), ("scripted", "scripted"));
        }
    }
}
