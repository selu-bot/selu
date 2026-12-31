use anyhow::{Result, anyhow};
use async_trait::async_trait;
use eventsource_stream::Eventsource;
use futures::StreamExt;
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::debug;

use super::model_capabilities::ReasoningControl;
use super::provider::{
    CallOptions, ChatMessage, ChunkStream, ImageConstraints, LlmProvider, LlmResponse,
    MessageContent, StreamChunk, TokenUsage, ToolCall, ToolSpec,
};

pub struct OpenAiProvider {
    client: Client,
    provider_id: &'static str,
    api_key: String,
    base_url: String,
    default_model: String,
    /// When true, send `think: false` to suppress reasoning tokens and
    /// strip any residual `<think>…</think>` blocks from responses.
    strip_think_tags: bool,
}

impl OpenAiProvider {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model_str = model.into();
        Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .build()
                .expect("Failed to build HTTP client"),
            provider_id: "openai",
            api_key: api_key.into(),
            base_url: "https://api.openai.com".into(),
            default_model: if model_str.is_empty() {
                "gpt-4o".into()
            } else {
                model_str
            },
            strip_think_tags: false,
        }
    }

    /// A server on the user's own machine or network that speaks the OpenAI
    /// chat API: Ollama, LM Studio, llama.cpp, Pico. Most need no key.
    pub fn local(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let api_key = api_key.into();
        Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .build()
                .expect("Failed to build HTTP client"),
            provider_id: "local",
            // Some servers refuse a request without any key at all.
            api_key: if api_key.trim().is_empty() {
                "local".into()
            } else {
                api_key
            },
            base_url: base_url.into(),
            default_model: model.into(),
            strip_think_tags: true,
        }
    }

    /// Construct an xAI Grok provider (OpenAI-compatible API)
    pub fn grok(
        api_key: impl Into<String>,
        base_url: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        let model_str = model.into();
        Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .build()
                .expect("Failed to build HTTP client"),
            provider_id: "grok",
            api_key: api_key.into(),
            base_url: base_url.into(),
            default_model: if model_str.is_empty() {
                "grok-3".into()
            } else {
                model_str
            },
            strip_think_tags: false,
        }
    }

    fn build_body(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
        stream: bool,
    ) -> Value {
        let mut body = json!({
            "model": self.default_model,
            "messages": messages_to_openai(messages),
        });

        if super::model_capabilities::supports_configurable_temperature(
            self.provider_id,
            &self.default_model,
        ) {
            body["temperature"] = json!(temperature);
        }

        if stream {
            body["stream"] = json!(true);
            // Ask for the usage chunk at the end of the stream. Only OpenAI
            // itself is known to accept the option; the compatible servers
            // (Grok, local models) are left alone and their usage is read
            // whenever they send it on their own.
            if self.provider_id == "openai" {
                body["stream_options"] = json!({"include_usage": true});
            }
        }

        if !tools.is_empty() {
            body["tools"] = json!(tools_to_openai(tools));
        }

        // Local models: no thinking out loud (servers that do not know the field ignore it)
        if self.strip_think_tags {
            body["think"] = json!(false);
        }

        body
    }
}

impl OpenAiProvider {
    /// Tell a reasoning model how hard to think. Only OpenAI's own reasoning
    /// models are known to take `reasoning_effort`; everything else that
    /// speaks this protocol is left alone.
    fn apply_reasoning_effort(&self, body: &mut Value, options: &CallOptions) {
        let Some(effort) = options.reasoning_effort else {
            return;
        };
        if super::model_capabilities::reasoning_control(self.provider_id, &self.default_model)
            == Some(ReasoningControl::ReasoningEffort)
        {
            body["reasoning_effort"] = json!(effort.as_str());
        }
    }
}

/// Read a Chat Completions `usage` object. `prompt_tokens` already includes
/// the cached part. Servers that leave usage out yield zeros.
fn parse_usage(usage: &Value) -> TokenUsage {
    let details = &usage["prompt_tokens_details"];
    TokenUsage {
        input_tokens: usage["prompt_tokens"].as_u64().unwrap_or(0),
        output_tokens: usage["completion_tokens"].as_u64().unwrap_or(0),
        cache_read_tokens: details["cached_tokens"].as_u64().unwrap_or(0),
        cache_write_tokens: details["cache_write_tokens"].as_u64().unwrap_or(0),
    }
}

/// Turn one streamed `data:` payload into the chunks the tool loop
/// understands. The usage chunk has an empty `choices` array; some compatible
/// servers put usage on the last content chunk instead, so both are read.
fn stream_data_chunks(payload: &str) -> Vec<StreamChunk> {
    if payload == "[DONE]" {
        return vec![StreamChunk::Done];
    }
    let Ok(data) = serde_json::from_str::<Value>(payload) else {
        return vec![];
    };
    let mut chunks = Vec::new();
    let delta = &data["choices"][0]["delta"];

    if let Some(tool_calls) = delta["tool_calls"].as_array() {
        if let Some(first) = tool_calls.first() {
            chunks.push(StreamChunk::ToolCallDelta {
                index: first["index"].as_u64().unwrap_or(0) as usize,
                id: first["id"].as_str().map(|s| s.to_string()),
                name: first["function"]["name"].as_str().map(|s| s.to_string()),
                arguments_delta: first["function"]["arguments"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            });
        }
    } else if let Some(text) = delta["content"].as_str() {
        chunks.push(StreamChunk::Text(text.to_string()));
    }

    if data["usage"].is_object() {
        chunks.push(StreamChunk::Usage(parse_usage(&data["usage"])));
    }
    chunks
}

/// Strip `<think>...</think>` blocks from text (safety net for non-streaming).
fn strip_think_blocks(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<think>") {
        result.push_str(&rest[..start]);
        match rest[start..].find("</think>") {
            Some(end) => rest = &rest[start + end + 8..],
            None => return result,
        }
    }
    result.push_str(rest);
    result
}

fn messages_to_openai(messages: &[ChatMessage]) -> Vec<Value> {
    // Whatever the caller hands in, a result follows its call.
    let messages = super::pairing::for_request(messages, "openai");
    messages
        .iter()
        .map(|m| {
            let content = match &m.content {
                MessageContent::Text(t) => json!(t),
                MessageContent::Parts(parts) => {
                    let p: Vec<Value> = parts
                        .iter()
                        .filter_map(|p| {
                            if p.part_type == "text" {
                                return p.text.as_ref().map(|t| json!({"type": "text", "text": t}));
                            }

                            if let Some(data) = p.image_base64.as_ref() {
                                let media_type = p.media_type.as_deref().unwrap_or("image/png");
                                return Some(json!({
                                    "type": "image_url",
                                    "image_url": {
                                        "url": format!("data:{};base64,{}", media_type, data)
                                    }
                                }));
                            }

                            // No file goes to these servers: Selu reads
                            // a PDF itself for them (see `documents`).
                            if let Some(document) = p.document.as_ref() {
                                return Some(json!({
                                    "type": "text",
                                    "text": super::provider::document_left_out(document)
                                }));
                            }

                            p.image_url.as_ref().map(|url| {
                                json!({
                                    "type": "image_url",
                                    "image_url": { "url": url }
                                })
                            })
                        })
                        .collect();
                    json!(p)
                }
            };
            let mut msg = json!({"role": m.role, "content": content});
            if let Some(id) = &m.tool_call_id {
                msg["tool_call_id"] = json!(id);
            }
            // Emit tool_calls array for assistant messages that contain them
            if m.role == "assistant" && !m.tool_calls.is_empty() {
                let tc: Vec<Value> = m.tool_calls.iter().map(|tc| {
                    json!({
                        "id": tc.id,
                        "type": "function",
                        "function": {
                            "name": tc.name,
                            "arguments": serde_json::to_string(&tc.arguments).unwrap_or_default()
                        }
                    })
                }).collect();
                msg["tool_calls"] = json!(tc);
            }
            msg
        })
        .collect()
}

fn tools_to_openai(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            })
        })
        .collect()
}

#[async_trait]
impl LlmProvider for OpenAiProvider {
    fn id(&self) -> &str {
        self.provider_id
    }

    fn image_constraints(&self) -> Option<ImageConstraints> {
        let max_image_bytes = if self.provider_id == "openai" {
            20 * 1024 * 1024
        } else {
            5 * 1024 * 1024
        };
        Some(ImageConstraints { max_image_bytes })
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
        self.chat_with_options(messages, tools, temperature, &CallOptions::default())
            .await
    }

    async fn chat_with_options(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
        options: &CallOptions,
    ) -> Result<(LlmResponse, TokenUsage)> {
        debug!(provider = self.id(), "Sending chat request");

        let mut body = self.build_body(messages, tools, temperature, false);
        self.apply_reasoning_effort(&mut body, options);

        let resp = self
            .client
            .post(format!("{}/v1/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .timeout(std::time::Duration::from_secs(120))
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("{} API error {}: {}", self.id(), status, text));
        }

        #[derive(Deserialize)]
        struct FunctionCall {
            name: String,
            arguments: String,
        }
        #[derive(Deserialize)]
        struct OaiToolCall {
            id: String,
            function: FunctionCall,
        }
        #[derive(Deserialize)]
        struct Message {
            content: Option<String>,
            tool_calls: Option<Vec<OaiToolCall>>,
        }
        #[derive(Deserialize)]
        struct Choice {
            message: Message,
        }
        #[derive(Deserialize)]
        struct Resp {
            choices: Vec<Choice>,
            #[serde(default)]
            usage: Value,
        }

        let parsed: Resp = resp.json().await?;
        let usage = parse_usage(&parsed.usage);
        let choice = parsed
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("No choices in response"))?;

        if let Some(tool_calls) = choice.message.tool_calls {
            let calls = tool_calls
                .into_iter()
                .map(|tc| {
                    let args: Value =
                        serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                    ToolCall {
                        id: tc.id,
                        name: tc.function.name,
                        arguments: args,
                    }
                })
                .collect();
            return Ok((LlmResponse::ToolCalls(calls), usage));
        }

        let text = choice.message.content.unwrap_or_default();
        let text = if self.strip_think_tags {
            strip_think_blocks(&text)
        } else {
            text
        };
        Ok((LlmResponse::Text(text), usage))
    }

    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<ChunkStream> {
        let body = self.build_body(messages, tools, temperature, true);

        let resp = self
            .client
            .post(format!("{}/v1/chat/completions", self.base_url))
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("{} API error {}: {}", self.id(), status, text));
        }

        let stream = resp.bytes_stream().eventsource().flat_map(|event| {
            let chunks = event
                .map(|event| stream_data_chunks(&event.data))
                .unwrap_or_default();
            futures::stream::iter(chunks.into_iter().map(Ok))
        });

        Ok(Box::pin(stream))
    }
}

/// What OpenAI and the servers that speak its protocol would refuse in a
/// request, for tests: the rules for tool calls and their results.
#[cfg(test)]
pub(crate) mod wire_check {
    use super::*;

    pub fn fault_in(messages: &[Value]) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        let mut i = 0;
        while i < messages.len() {
            let message = &messages[i];
            if message["role"] == "tool" {
                return Some(format!(
                    "messages.[{i}].role: messages with role 'tool' must be a response to a preceeding message with 'tool_calls'"
                ));
            }
            let mut open: Vec<String> = message["tool_calls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|call| call["id"].as_str().map(str::to_string))
                .collect();
            for id in &open {
                if !seen.insert(id.clone()) {
                    return Some(format!("messages.[{i}]: tool call id {id} is used twice"));
                }
            }
            i += 1;
            while !open.is_empty() {
                let answered = messages
                    .get(i)
                    .filter(|next| next["role"] == "tool")
                    .and_then(|next| next["tool_call_id"].as_str())
                    .and_then(|id| open.iter().position(|open| open == id));
                match answered {
                    Some(at) => {
                        open.remove(at);
                    }
                    None => {
                        return Some(format!(
                            "An assistant message with 'tool_calls' must be followed by tool messages responding to each 'tool_call_id'. The following tool_call_ids did not have response messages: {open:?}"
                        ));
                    }
                }
                i += 1;
            }
        }
        None
    }

    /// The fault in the request the adapter builds from these messages.
    pub fn request_fault(messages: &[ChatMessage]) -> Option<String> {
        fault_in(&messages_to_openai(messages))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_from_a_tool_is_a_user_message_after_the_tool_message() {
        // Also the path of Grok and of local models, which share this adapter.
        let messages = crate::llm::tool_pictures::tests::a_step_with_a_picture();
        let sent = messages_to_openai(&messages);
        assert_eq!(sent.len(), 4);
        assert_eq!(sent[2]["role"], "tool");
        assert_eq!(sent[2]["tool_call_id"], "c1");
        // A tool message holds text only; the picture comes in a user message.
        assert!(sent[2]["content"].is_string());
        assert_eq!(sent[3]["role"], "user");
        let parts = sent[3]["content"].as_array().unwrap();
        assert!(
            parts[0]["text"]
                .as_str()
                .unwrap()
                .contains("content from outside")
        );
        assert_eq!(
            parts[1]["text"],
            "Picture 1 of 1, from reader__read: the table"
        );
        assert_eq!(parts[2]["type"], "image_url");
        assert_eq!(parts[2]["image_url"]["url"], "data:image/png;base64,AAAA");
    }
    use crate::llm::provider::ReasoningEffort;

    #[test]
    fn a_requested_effort_reaches_reasoning_models_only() {
        let messages = vec![ChatMessage::user("hello")];
        let low = CallOptions {
            reasoning_effort: Some(ReasoningEffort::Low),
        };

        let reasoning = OpenAiProvider::new("test-key", "gpt-5.6");
        let mut body = reasoning.build_body(&messages, &[], 0.0, false);
        reasoning.apply_reasoning_effort(&mut body, &low);
        assert_eq!(body["reasoning_effort"], "low");
        let mut body = reasoning.build_body(&messages, &[], 0.0, false);
        reasoning.apply_reasoning_effort(&mut body, &CallOptions::default());
        assert!(body.get("reasoning_effort").is_none());

        let plain = OpenAiProvider::new("test-key", "gpt-4o");
        let mut body = plain.build_body(&messages, &[], 0.0, false);
        plain.apply_reasoning_effort(&mut body, &low);
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn omits_temperature_for_openai_reasoning_models() {
        let messages = vec![ChatMessage::user("hello")];

        let reasoning = OpenAiProvider::new("test-key", "gpt-5.6");
        let reasoning_body = reasoning.build_body(&messages, &[], 0.7, false);
        assert!(reasoning_body.get("temperature").is_none());

        let configurable = OpenAiProvider::new("test-key", "gpt-4o");
        let configurable_body = configurable.build_body(&messages, &[], 0.7, false);
        assert!(configurable_body.get("temperature").is_some());
    }

    #[test]
    fn parses_usage_from_a_recorded_response() {
        let response: Value = serde_json::from_str(
            r#"{"id":"chatcmpl-1","object":"chat.completion","choices":[{"index":0,"message":{"role":"assistant","content":"Hi"},"finish_reason":"stop"}],
                "usage":{"prompt_tokens":2006,"completion_tokens":300,"total_tokens":2306,
                         "prompt_tokens_details":{"cached_tokens":1920,"audio_tokens":0},
                         "completion_tokens_details":{"reasoning_tokens":0}}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_usage(&response["usage"]),
            TokenUsage {
                input_tokens: 2006,
                output_tokens: 300,
                cache_read_tokens: 1920,
                cache_write_tokens: 0,
            }
        );
    }

    #[test]
    fn reads_the_usage_chunk_of_a_recorded_stream() {
        let payloads = [
            r#"{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"role":"assistant","content":"Hel"}}],"usage":null}"#,
            r#"{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{"content":"lo"}}],"usage":null}"#,
            r#"{"id":"c1","object":"chat.completion.chunk","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":null}"#,
            r#"{"id":"c1","object":"chat.completion.chunk","choices":[],"usage":{"prompt_tokens":19,"completion_tokens":10,"total_tokens":29,"prompt_tokens_details":{"cached_tokens":0}}}"#,
            "[DONE]",
        ];
        let chunks: Vec<StreamChunk> = payloads
            .iter()
            .flat_map(|payload| stream_data_chunks(payload))
            .collect();
        assert_eq!(chunks.len(), 4);
        assert!(matches!(&chunks[0], StreamChunk::Text(text) if text == "Hel"));
        assert!(matches!(
            &chunks[2],
            StreamChunk::Usage(TokenUsage {
                input_tokens: 19,
                output_tokens: 10,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            })
        ));
        assert!(matches!(chunks[3], StreamChunk::Done));
    }

    #[test]
    fn a_compatible_server_without_usage_still_streams() {
        let payloads = [
            r#"{"choices":[{"index":0,"delta":{"content":"Hi"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_1","function":{"name":"lookup","arguments":"{}"}}]}}]}"#,
            "not json",
            "[DONE]",
        ];
        let chunks: Vec<StreamChunk> = payloads
            .iter()
            .flat_map(|payload| stream_data_chunks(payload))
            .collect();
        assert_eq!(chunks.len(), 3);
        assert!(!chunks.iter().any(|c| matches!(c, StreamChunk::Usage(_))));
        assert_eq!(parse_usage(&Value::Null), TokenUsage::default());
    }

    #[test]
    fn only_openai_itself_is_asked_for_stream_usage() {
        let messages = vec![ChatMessage::user("hello")];
        let openai = OpenAiProvider::new("k", "gpt-4o").build_body(&messages, &[], 0.7, true);
        assert_eq!(openai["stream_options"]["include_usage"], true);
        let not_streaming =
            OpenAiProvider::new("k", "gpt-4o").build_body(&messages, &[], 0.7, false);
        assert!(not_streaming.get("stream_options").is_none());
        let pico = OpenAiProvider::local("", "http://localhost:8090", "m").build_body(
            &messages,
            &[],
            0.7,
            true,
        );
        assert!(pico.get("stream_options").is_none());
        let grok = OpenAiProvider::grok("k", "https://api.x.ai", "grok-3").build_body(
            &messages,
            &[],
            0.7,
            true,
        );
        assert!(grok.get("stream_options").is_none());
    }

    #[test]
    fn every_malformed_history_becomes_a_request_openai_accepts() {
        for (name, messages) in crate::llm::pairing::shapes::all() {
            assert_eq!(wire_check::request_fault(&messages), None, "{name}");
        }
    }

    #[test]
    fn the_checker_refuses_what_openai_refuses() {
        let stray = json!([
            {"role": "user", "content": "Hi"},
            {"role": "tool", "tool_call_id": "a", "content": "A"},
        ]);
        assert!(wire_check::fault_in(stray.as_array().unwrap()).is_some());
        let apart = json!([
            {"role": "assistant", "content": "", "tool_calls": [{"id": "a"}]},
            {"role": "user", "content": "Well?"},
            {"role": "tool", "tool_call_id": "a", "content": "A"},
        ]);
        assert!(wire_check::fault_in(apart.as_array().unwrap()).is_some());
    }
}
