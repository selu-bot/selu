use anyhow::Result;
use async_trait::async_trait;
use futures::Stream;
use serde::{Deserialize, Serialize};
use std::pin::Pin;

// ── Shared message / tool types ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String, // "system" | "user" | "assistant" | "tool"
    pub content: MessageContent,
    /// Only set for role = "tool" responses
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// Tool calls requested by the assistant (role = "assistant" only).
    /// Providers use this to emit the correct toolUse / tool_use / tool_calls
    /// blocks so that subsequent toolResult messages are valid.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Structured error flag for tool results — set at dispatch time.
    /// Used for accurate failure counting (instead of substring matching on content).
    /// Skipped during serde so it doesn't affect DB persistence or LLM provider payloads.
    #[serde(skip)]
    pub is_error: bool,
    /// Marks a system message whose text changes from turn to turn (the
    /// current time, the user's location). Providers keep such messages
    /// behind the cacheable prefix so the stable part of the prompt can be
    /// reused. Never persisted and never sent as such.
    #[serde(skip)]
    pub volatile: bool,
}

impl ChatMessage {
    pub fn system(content: impl Into<String>) -> Self {
        Self {
            role: "system".into(),
            content: MessageContent::Text(content.into()),
            tool_call_id: None,
            tool_calls: vec![],
            is_error: false,
            volatile: false,
        }
    }
    /// A system message that changes every turn; see [`ChatMessage::volatile`].
    pub fn volatile_system(content: impl Into<String>) -> Self {
        Self {
            volatile: true,
            ..Self::system(content)
        }
    }
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: "user".into(),
            content: MessageContent::Text(content.into()),
            tool_call_id: None,
            tool_calls: vec![],
            is_error: false,
            volatile: false,
        }
    }
    pub fn assistant(content: impl Into<String>) -> Self {
        Self {
            role: "assistant".into(),
            content: MessageContent::Text(content.into()),
            tool_call_id: None,
            tool_calls: vec![],
            is_error: false,
            volatile: false,
        }
    }
    /// An assistant message that contains one or more tool calls.
    /// `text` may be empty if the assistant only emitted tool calls with no prose.
    pub fn assistant_with_tool_calls(text: impl Into<String>, calls: Vec<ToolCall>) -> Self {
        Self {
            role: "assistant".into(),
            content: MessageContent::Text(text.into()),
            tool_call_id: None,
            tool_calls: calls,
            is_error: false,
            volatile: false,
        }
    }
    pub fn tool_result(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: MessageContent::Text(content.into()),
            tool_call_id: Some(tool_call_id.into()),
            tool_calls: vec![],
            is_error: false,
            volatile: false,
        }
    }
    /// A tool result that represents a failure (blocked, denied, dispatch error, etc.).
    pub fn tool_error(tool_call_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            role: "tool".into(),
            content: MessageContent::Text(content.into()),
            tool_call_id: Some(tool_call_id.into()),
            tool_calls: vec![],
            is_error: true,
            volatile: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MessageContent {
    Text(String),
    Parts(Vec<ContentPart>),
}

impl MessageContent {
    pub fn as_text(&self) -> &str {
        match self {
            MessageContent::Text(s) => s,
            MessageContent::Parts(_) => "",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContentPart {
    #[serde(rename = "type")]
    pub part_type: String,
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_base64: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_url: Option<String>,
    /// A PDF, whole, for a service that reads PDFs itself (`part_type`
    /// "document"). Only put into a request for such a service; every
    /// other adapter says in words that a file was left out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<DocumentPart>,
}

/// A file given to the model as it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentPart {
    pub data_base64: String,
    pub filename: String,
    pub pages: u32,
}

/// What stands in place of a file an adapter cannot pass on.
pub fn document_left_out(document: &DocumentPart) -> String {
    format!(
        "[The file \"{}\" ({} pages) is not shown here. Read it with the document tools.]",
        document.filename, document.pages
    )
}

impl ContentPart {
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            part_type: "text".to_string(),
            text: Some(text.into()),
            image_base64: None,
            media_type: None,
            image_url: None,
            document: None,
        }
    }

    /// A PDF as the file it is.
    pub fn pdf(data_base64: impl Into<String>, filename: impl Into<String>, pages: u32) -> Self {
        Self {
            part_type: "document".to_string(),
            text: None,
            image_base64: None,
            media_type: Some("application/pdf".to_string()),
            image_url: None,
            document: Some(DocumentPart {
                data_base64: data_base64.into(),
                filename: filename.into(),
                pages,
            }),
        }
    }

    pub fn image_base64(media_type: impl Into<String>, image_base64: impl Into<String>) -> Self {
        Self {
            part_type: "image".to_string(),
            text: None,
            image_base64: Some(image_base64.into()),
            media_type: Some(media_type.into()),
            image_url: None,
            document: None,
        }
    }
}

/// Tool definition exposed to the LLM
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value, // JSON Schema
}

/// A tool call the LLM wants to make
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: serde_json::Value,
}

/// Synchronous response from the LLM
#[derive(Debug, Clone)]
pub enum LlmResponse {
    Text(String),
    ToolCalls(Vec<ToolCall>),
}

/// Token counts one model call reported, in one shape for every provider.
///
/// `input_tokens` is the whole prompt, including the parts read from or
/// written to the provider's prompt cache; `cache_read_tokens` and
/// `cache_write_tokens` are those parts. A provider that reports nothing
/// leaves everything at zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
}

/// A streaming token chunk
#[derive(Debug, Clone)]
pub enum StreamChunk {
    /// A text delta token
    Text(String),
    /// A tool-use input JSON delta for the tool call currently being built.
    /// Providers emit these as the LLM streams the arguments incrementally.
    ToolCallDelta {
        /// Index of the tool call in the current turn (0-based).
        index: usize,
        /// Set once at the start of a new tool-call block.
        id: Option<String>,
        /// Set once at the start of a new tool-call block.
        name: Option<String>,
        /// Incremental JSON fragment for the arguments.
        arguments_delta: String,
    },
    /// What the call cost so far. Providers send it at most a few times and
    /// always before `Done`; the latest one is the total for the call.
    Usage(TokenUsage),
    /// The stream has ended. If tool calls were being built, this signals
    /// that all deltas have been received and the caller can parse the
    /// accumulated argument strings.
    Done,
}

pub type ChunkStream = Pin<Box<dyn Stream<Item = Result<StreamChunk>> + Send>>;

#[derive(Debug, Clone, Copy)]
pub struct ImageConstraints {
    pub max_image_bytes: usize,
}

/// Provider-agnostic LLM interface
/// How much thought a call is worth, for models that can be told. It is a
/// request in the caller's words, not a provider parameter: each provider
/// turns it into its own setting, and a model that cannot be told ignores it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
}

impl ReasoningEffort {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// What a single call may ask for beyond messages, tools and temperature.
/// Everything is optional; the default asks for nothing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CallOptions {
    /// Think before answering, this hard. `None`: whatever the model does
    /// when nothing is said.
    pub reasoning_effort: Option<ReasoningEffort>,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    fn id(&self) -> &str;

    /// Maximum input context window in tokens for this provider/model.
    /// Used by the context budget trimmer to avoid exceeding the limit.
    /// Defaults to 128 000 (safe for most modern models).
    fn max_context_tokens(&self) -> usize {
        128_000
    }

    /// Optional provider-side image limits for multimodal requests.
    /// The shared image normalizer applies these constraints before dispatch.
    fn image_constraints(&self) -> Option<ImageConstraints> {
        None
    }

    /// Non-streaming chat
    async fn chat(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<LlmResponse>;

    /// Non-streaming chat that also returns what the call cost. Providers
    /// that can read usage from the response override this; the default
    /// reports zeros, which still counts as one call.
    async fn chat_with_usage(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<(LlmResponse, TokenUsage)> {
        Ok((
            self.chat(messages, tools, temperature).await?,
            TokenUsage::default(),
        ))
    }

    /// As `chat_with_usage`, with what the caller asks for on top. A
    /// provider that has nothing to map the options to answers as usual.
    async fn chat_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
        options: &CallOptions,
    ) -> Result<(LlmResponse, TokenUsage)> {
        let _ = options;
        self.chat_with_usage(messages, tools, temperature).await
    }

    /// Streaming chat — yields StreamChunk items
    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<ChunkStream>;
}
