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

pub struct AnthropicProvider {
    client: Client,
    api_key: String,
    base_url: String,
    model: String,
}

impl AnthropicProvider {
    pub fn new(api_key: impl Into<String>, model: impl Into<String>) -> Self {
        let model_str = model.into();
        Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .build()
                .expect("Failed to build HTTP client"),
            api_key: api_key.into(),
            base_url: "https://api.anthropic.com".into(),
            model: if model_str.is_empty() {
                "claude-sonnet-4-20250514".into()
            } else {
                model_str
            },
        }
    }
}

// ── Request / response shapes ─────────────────────────────────────────────────

/// The default prompt-cache marker (five minutes, refreshed on every read).
/// A prefix shorter than the model's minimum is simply not cached; the
/// request still succeeds.
fn cache_marker() -> Value {
    json!({"type": "ephemeral"})
}

/// A request may carry four cache markers; the system prompt and the tools
/// use three. Of the files in a request only the last keeps its marker:
/// everything up to it, the earlier files included, is then one cached
/// prefix.
fn keep_one_document_marker(messages: &mut [Value]) {
    let mut kept = false;
    for message in messages.iter_mut().rev() {
        let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) else {
            continue;
        };
        for block in blocks.iter_mut().rev() {
            if block["type"] != "document" {
                continue;
            }
            if kept {
                if let Some(object) = block.as_object_mut() {
                    object.remove("cache_control");
                }
            }
            kept = true;
        }
    }
}

/// The system prompt as text blocks: the stable messages first, in their
/// order, then the ones that change every turn. Cache markers go on the first
/// stable block (the base prompt) and on the last stable block (profile and
/// lessons included), so a changed profile still reuses the base prompt and
/// nothing volatile sits in front of a marker.
fn system_blocks(messages: &[ChatMessage]) -> Vec<Value> {
    let system = |volatile: bool| {
        messages
            .iter()
            .filter(move |m| m.role == "system" && m.volatile == volatile)
            .map(|m| m.content.as_text())
            .filter(|text| !text.trim().is_empty())
            .map(|text| json!({"type": "text", "text": text}))
    };
    let mut blocks: Vec<Value> = system(false).collect();
    let stable = blocks.len();
    if stable > 0 {
        blocks[0]["cache_control"] = cache_marker();
        blocks[stable - 1]["cache_control"] = cache_marker();
    }
    blocks.extend(system(true));
    blocks
}

/// Read a `usage` object of the Messages API. `input_tokens` there is only
/// the part that was neither read from nor written to the cache, so the
/// three are added up to the whole prompt.
fn parse_usage(usage: &Value) -> TokenUsage {
    let field = |name: &str| usage[name].as_u64().unwrap_or(0);
    let cache_read = field("cache_read_input_tokens");
    let cache_write = field("cache_creation_input_tokens");
    TokenUsage {
        input_tokens: field("input_tokens") + cache_read + cache_write,
        output_tokens: field("output_tokens"),
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    }
}

/// Collects usage over a stream: `message_start` carries the input side,
/// `message_delta` the running output count (and, on newer API versions, the
/// input side again). A field that is present replaces the earlier value.
#[derive(Default)]
struct StreamUsage {
    raw: serde_json::Map<String, Value>,
}

impl StreamUsage {
    fn apply(&mut self, usage: &Value) {
        if let Some(fields) = usage.as_object() {
            for (name, value) in fields {
                if value.is_u64() {
                    self.raw.insert(name.clone(), value.clone());
                }
            }
        }
    }

    fn total(&self) -> TokenUsage {
        parse_usage(&Value::Object(self.raw.clone()))
    }
}

/// Turn one server-sent event into the chunks the tool loop understands.
fn stream_event_chunks(
    data: &Value,
    tool_call_index: &mut usize,
    usage: &mut StreamUsage,
) -> Vec<StreamChunk> {
    match data["type"].as_str() {
        Some("message_start") => {
            usage.apply(&data["message"]["usage"]);
            vec![]
        }
        Some("message_delta") => {
            usage.apply(&data["usage"]);
            vec![]
        }
        Some("content_block_delta") => match data["delta"]["type"].as_str() {
            Some("text_delta") => data["delta"]["text"]
                .as_str()
                .map(|text| vec![StreamChunk::Text(text.to_string())])
                .unwrap_or_default(),
            Some("input_json_delta") => vec![StreamChunk::ToolCallDelta {
                index: tool_call_index.saturating_sub(1),
                id: None,
                name: None,
                arguments_delta: data["delta"]["partial_json"]
                    .as_str()
                    .unwrap_or("")
                    .to_string(),
            }],
            _ => vec![],
        },
        Some("content_block_start") => {
            let block = &data["content_block"];
            let name = block["name"].as_str().map(|s| s.to_string());
            if block["type"].as_str() != Some("tool_use") || name.is_none() {
                return vec![];
            }
            let index = *tool_call_index;
            *tool_call_index += 1;
            vec![StreamChunk::ToolCallDelta {
                index,
                id: block["id"].as_str().map(|s| s.to_string()),
                name,
                arguments_delta: String::new(),
            }]
        }
        Some("message_stop") => vec![StreamChunk::Usage(usage.total()), StreamChunk::Done],
        _ => vec![],
    }
}

fn build_request(
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    model: &str,
    temperature: f32,
    stream: bool,
) -> Value {
    // Whatever the caller hands in, a result follows its call.
    let messages = super::pairing::for_request(messages, "anthropic");
    let messages = messages.as_ref();
    // Anthropic separates the system prompt from the messages array.
    let system_blocks = system_blocks(messages);

    let msgs: Vec<Value> = {
        let non_system: Vec<&ChatMessage> =
            messages.iter().filter(|m| m.role != "system").collect();

        let mut result = Vec::new();
        let mut i = 0;
        while i < non_system.len() {
            let m = non_system[i];

            if m.role == "assistant" && !m.tool_calls.is_empty() {
                // Assistant message with tool calls → emit tool_use content blocks
                let mut content_blocks: Vec<Value> = Vec::new();
                let text = m.content.as_text();
                if !text.is_empty() {
                    content_blocks.push(json!({"type": "text", "text": text}));
                }
                for tc in &m.tool_calls {
                    content_blocks.push(json!({
                        "type": "tool_use",
                        "id": tc.id,
                        "name": tc.name,
                        "input": tc.arguments
                    }));
                }
                result.push(json!({"role": "assistant", "content": content_blocks}));
            } else if m.role == "tool" {
                // Collect all consecutive tool-result messages into one "user" message
                let mut tool_result_blocks: Vec<Value> = Vec::new();
                while i < non_system.len() && non_system[i].role == "tool" {
                    let tr = non_system[i];
                    tool_result_blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tr.tool_call_id,
                        "content": tr.content.as_text()
                    }));
                    i += 1;
                }
                result.push(json!({"role": "user", "content": tool_result_blocks}));
                continue; // skip i += 1 below
            } else {
                let content = match &m.content {
                    MessageContent::Text(t) => json!(t),
                    MessageContent::Parts(parts) => {
                        let p: Vec<Value> = parts
                            .iter()
                            .filter_map(|p| {
                                if p.part_type == "text" {
                                    return p
                                        .text
                                        .as_ref()
                                        .map(|t| json!({"type": "text", "text": t}));
                                }

                                if let Some(data) = p.image_base64.as_ref() {
                                    let media_type = p.media_type.as_deref().unwrap_or("image/png");
                                    return Some(json!({
                                        "type": "image",
                                        "source": {
                                            "type": "base64",
                                            "media_type": media_type,
                                            "data": data
                                        }
                                    }));
                                }

                                // A PDF as the file it is: the service
                                // reads each page as text and as a picture.
                                // Marked for the cache, so the steps of a
                                // request and the next question pay for it
                                // once.
                                if let Some(document) = p.document.as_ref() {
                                    return Some(json!({
                                        "type": "document",
                                        "source": {
                                            "type": "base64",
                                            "media_type": "application/pdf",
                                            "data": document.data_base64
                                        },
                                        "title": document.filename,
                                        "cache_control": cache_marker()
                                    }));
                                }

                                p.image_url
                                    .as_ref()
                                    .map(|url| json!({"type": "text", "text": url}))
                            })
                            .collect();
                        json!(p)
                    }
                };
                result.push(json!({"role": m.role, "content": content}));
            }

            i += 1;
        }
        let mut merged =
            super::pairing::merge_same_role(result, |text| json!({"type": "text", "text": text}));
        keep_one_document_marker(&mut merged);
        merged
    };

    let mut tools_json: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            })
        })
        .collect();
    // Tools render first in the prompt: a marker on the last one lets the
    // whole tool list be reused even when the system prompt changes.
    if let Some(last) = tools_json.last_mut() {
        last["cache_control"] = cache_marker();
    }

    let mut req = json!({
        "model": model,
        "max_tokens": 16384,
        "messages": msgs,
        "stream": stream,
    });

    if super::model_capabilities::supports_configurable_temperature("anthropic", model) {
        req["temperature"] = json!(temperature);
    }

    if !system_blocks.is_empty() {
        req["system"] = json!(system_blocks);
    }
    if !tools_json.is_empty() {
        req["tools"] = json!(tools_json);
    }

    req
}

/// Tell a model that can be told how hard to think. Thinking and a chosen
/// temperature do not go together, so the temperature is left to the model.
fn apply_reasoning_effort(body: &mut Value, model: &str, options: &CallOptions) {
    let Some(effort) = options.reasoning_effort else {
        return;
    };
    if super::model_capabilities::reasoning_control("anthropic", model)
        != Some(ReasoningControl::AdaptiveThinking)
    {
        return;
    }
    body["thinking"] = json!({ "type": "adaptive" });
    body["output_config"] = json!({ "effort": effort.as_str() });
    if let Some(fields) = body.as_object_mut() {
        fields.remove("temperature");
    }
}

#[async_trait]
impl LlmProvider for AnthropicProvider {
    fn id(&self) -> &str {
        "anthropic"
    }

    fn max_context_tokens(&self) -> usize {
        200_000
    }

    fn image_constraints(&self) -> Option<ImageConstraints> {
        Some(ImageConstraints {
            max_image_bytes: 5 * 1024 * 1024,
        })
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
        let mut body = build_request(messages, tools, &self.model, temperature, false);
        apply_reasoning_effort(&mut body, &self.model, options);
        debug!(provider = "anthropic", "Sending chat request");

        let resp = self
            .client
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .timeout(std::time::Duration::from_secs(120))
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Anthropic API error {}: {}", status, text));
        }

        #[derive(Deserialize)]
        struct ContentBlock {
            #[serde(rename = "type")]
            block_type: String,
            text: Option<String>,
            id: Option<String>,
            name: Option<String>,
            input: Option<Value>,
        }
        #[derive(Deserialize)]
        struct Resp {
            content: Vec<ContentBlock>,
            #[serde(default)]
            usage: Value,
        }

        let parsed: Resp = resp.json().await?;
        let usage = parse_usage(&parsed.usage);

        let tool_calls: Vec<ToolCall> = parsed
            .content
            .iter()
            .filter(|b| b.block_type == "tool_use")
            .map(|b| ToolCall {
                id: b.id.clone().unwrap_or_default(),
                name: b.name.clone().unwrap_or_default(),
                arguments: b.input.clone().unwrap_or(json!({})),
            })
            .collect();

        if !tool_calls.is_empty() {
            return Ok((LlmResponse::ToolCalls(tool_calls), usage));
        }

        let text = parsed
            .content
            .iter()
            .filter(|b| b.block_type == "text")
            .filter_map(|b| b.text.as_deref())
            .collect::<Vec<_>>()
            .join("");

        Ok((LlmResponse::Text(text), usage))
    }

    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<ChunkStream> {
        let body = build_request(messages, tools, &self.model, temperature, true);

        let resp = self
            .client
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", &self.api_key)
            .header("anthropic-version", "2023-06-01")
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Anthropic API error {}: {}", status, text));
        }

        let mut tool_call_index: usize = 0;
        let mut usage = StreamUsage::default();

        let stream = resp.bytes_stream().eventsource().flat_map(move |event| {
            let chunks = event
                .ok()
                .and_then(|event| serde_json::from_str::<Value>(&event.data).ok())
                .map(|data| stream_event_chunks(&data, &mut tool_call_index, &mut usage))
                .unwrap_or_default();
            futures::stream::iter(chunks.into_iter().map(Ok))
        });

        Ok(Box::pin(stream))
    }
}

/// What Anthropic would refuse in a request, for tests: the rules it
/// applies to tool calls and their results.
#[cfg(test)]
pub(crate) mod wire_check {
    use super::*;

    fn ids(message: &Value, kind: &str, field: &str) -> Vec<String> {
        message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == kind)
            .filter_map(|part| part[field].as_str().map(str::to_string))
            .collect()
    }

    pub fn fault_in(messages: &[Value]) -> Option<String> {
        let mut seen = std::collections::HashSet::new();
        for (i, message) in messages.iter().enumerate() {
            let results = ids(message, "tool_result", "tool_use_id");
            let uses_before = match i.checked_sub(1) {
                Some(before) => ids(&messages[before], "tool_use", "id"),
                None => Vec::new(),
            };
            if let Some(stray) = results.iter().find(|id| !uses_before.contains(id)) {
                return Some(format!(
                    "messages.{i}: unexpected tool_use_id {stray} in tool_result blocks"
                ));
            }
            if results.len() != uses_before.len() {
                return Some(format!(
                    "messages.{i}: tool_use ids were found without tool_result blocks immediately after"
                ));
            }
            if !results.is_empty() {
                // Results stand first in the user's message.
                let first_other = message["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .position(|part| part["type"] != "tool_result")
                    .unwrap_or(usize::MAX);
                if message["role"] != "user" || first_other < results.len() {
                    return Some(format!("messages.{i}: tool_result blocks out of place"));
                }
            }
            let uses = ids(message, "tool_use", "id");
            if !uses.is_empty() && (message["role"] != "assistant" || i + 1 == messages.len()) {
                return Some(format!("messages.{i}: tool_use out of place"));
            }
            for id in uses {
                if !seen.insert(id.clone()) {
                    return Some(format!("messages.{i}: tool_use ids must be unique ({id})"));
                }
            }
            if i > 0 && messages[i - 1]["role"] == message["role"] {
                return Some(format!(
                    "messages.{i}: two {} turns in a row",
                    message["role"]
                ));
            }
        }
        None
    }

    /// The fault in the request the adapter builds from these messages.
    pub fn request_fault(messages: &[ChatMessage]) -> Option<String> {
        let request = build_request(messages, &[], "claude-sonnet-4-6", 0.7, false);
        fault_in(request["messages"].as_array().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pdf_goes_as_a_document_block_and_only_the_last_one_is_marked_for_the_cache() {
        use crate::llm::provider::{ContentPart, MessageContent};
        let with_files = |names: &[&str]| ChatMessage {
            content: MessageContent::Parts(
                std::iter::once(ContentPart::text("What does it say?"))
                    .chain(
                        names
                            .iter()
                            .map(|name| ContentPart::pdf("JVBERi0=", *name, 3)),
                    )
                    .collect(),
            ),
            ..ChatMessage::user("")
        };
        let messages = vec![
            ChatMessage::system("You are a Selu."),
            with_files(&["a.pdf"]),
            ChatMessage::assistant("It says hello."),
            with_files(&["b.pdf", "c.pdf"]),
        ];
        let request = build_request(&messages, &[], "claude-sonnet-5-5", 0.7, false);
        let sent = request["messages"].as_array().unwrap();
        let documents = sent
            .iter()
            .flat_map(|message| message["content"].as_array().cloned().unwrap_or_default())
            .filter(|block| block["type"] == "document")
            .count();
        assert_eq!(documents, 3);
        let first = &sent[0]["content"][1];
        assert_eq!(first["type"], "document");
        assert_eq!(first["source"]["type"], "base64");
        assert_eq!(first["source"]["media_type"], "application/pdf");
        assert_eq!(first["source"]["data"], "JVBERi0=");
        assert_eq!(first["title"], "a.pdf");
        assert!(first.get("cache_control").is_none());
        assert!(sent[2]["content"][1].get("cache_control").is_none());
        assert_eq!(sent[2]["content"][2]["cache_control"]["type"], "ephemeral");
        // System prompt, and this one file: never more than four in all.
        assert!(request.to_string().matches("cache_control").count() <= 4);
    }

    #[test]
    fn a_picture_from_a_tool_follows_the_tool_result_in_the_same_user_message() {
        let messages = crate::llm::tool_pictures::tests::a_step_with_a_picture();
        let request = build_request(&messages, &[], "claude-sonnet-4-6", 0.7, false);
        let sent = request["messages"].as_array().unwrap();
        assert_eq!(
            sent.len(),
            3,
            "question, call, and one message for result and picture"
        );
        let last = sent[2]["content"].as_array().unwrap();
        // Anthropic wants tool results first in the message; pictures may follow.
        assert_eq!(last[0]["type"], "tool_result");
        assert_eq!(last[0]["tool_use_id"], "c1");
        assert_eq!(last[1]["type"], "text");
        assert!(
            last[1]["text"]
                .as_str()
                .unwrap()
                .contains("content from outside")
        );
        assert_eq!(
            last[2]["text"],
            "Picture 1 of 1, from reader__read: the table"
        );
        assert_eq!(last[3]["type"], "image");
        assert_eq!(last[3]["source"]["media_type"], "image/png");
        assert_eq!(last[3]["source"]["data"], "AAAA");
    }
    use crate::llm::provider::ReasoningEffort;

    #[test]
    fn a_requested_effort_becomes_adaptive_thinking_where_the_model_takes_it() {
        let messages = vec![ChatMessage::user("hello")];
        let low = CallOptions {
            reasoning_effort: Some(ReasoningEffort::Low),
        };

        let mut told = build_request(&messages, &[], "claude-sonnet-4-6", 0.0, false);
        assert!(told.get("temperature").is_some());
        apply_reasoning_effort(&mut told, "claude-sonnet-4-6", &low);
        assert_eq!(told["thinking"], json!({ "type": "adaptive" }));
        assert_eq!(told["output_config"], json!({ "effort": "low" }));
        assert!(told.get("temperature").is_none());

        // Nothing asked for, or a model that cannot be told: as before.
        let before = build_request(&messages, &[], "claude-haiku-5-5", 0.0, false);
        let mut same = before.clone();
        apply_reasoning_effort(&mut same, "claude-haiku-5-5", &CallOptions::default());
        assert_eq!(same, before);
        let before = build_request(&messages, &[], "claude-haiku-4-5", 0.0, false);
        let mut same = before.clone();
        apply_reasoning_effort(&mut same, "claude-haiku-4-5", &low);
        assert_eq!(same, before);
    }

    #[test]
    fn omits_temperature_for_managed_sampling_models() {
        let messages = vec![ChatMessage::user("hello")];

        let fable = build_request(&messages, &[], "claude-fable-5-1", 0.7, false);
        assert!(fable.get("temperature").is_none());

        let sonnet = build_request(&messages, &[], "claude-sonnet-4-20250514", 0.7, false);
        assert!(sonnet.get("temperature").is_some());
    }

    #[test]
    fn parses_usage_from_a_recorded_response() {
        let response: Value = serde_json::from_str(
            r#"{"id":"msg_01","type":"message","role":"assistant","model":"claude-sonnet-4-6",
                "content":[{"type":"text","text":"Hi"}],"stop_reason":"end_turn",
                "usage":{"input_tokens":21,"cache_creation_input_tokens":188,
                         "cache_read_input_tokens":4096,"output_tokens":57,
                         "cache_creation":{"ephemeral_5m_input_tokens":188,"ephemeral_1h_input_tokens":0}}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_usage(&response["usage"]),
            TokenUsage {
                input_tokens: 21 + 188 + 4096,
                output_tokens: 57,
                cache_read_tokens: 4096,
                cache_write_tokens: 188,
            }
        );
        assert_eq!(parse_usage(&Value::Null), TokenUsage::default());
    }

    #[test]
    fn collects_usage_across_a_recorded_stream() {
        let events = [
            r#"{"type":"message_start","message":{"id":"msg_01","type":"message","role":"assistant","content":[],"usage":{"input_tokens":12,"cache_creation_input_tokens":0,"cache_read_input_tokens":2048,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hello"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"lookup","input":{}}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"q\":1}"}}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":34}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let mut index = 0;
        let mut usage = StreamUsage::default();
        let chunks: Vec<StreamChunk> = events
            .iter()
            .flat_map(|event| {
                stream_event_chunks(
                    &serde_json::from_str(event).unwrap(),
                    &mut index,
                    &mut usage,
                )
            })
            .collect();

        assert!(matches!(&chunks[0], StreamChunk::Text(text) if text == "Hello"));
        assert!(
            matches!(&chunks[1], StreamChunk::ToolCallDelta { index: 0, name: Some(name), .. } if name == "lookup")
        );
        assert!(
            matches!(&chunks[2], StreamChunk::ToolCallDelta { index: 0, name: None, arguments_delta, .. } if arguments_delta == "{\"q\":1}")
        );
        assert!(matches!(
            &chunks[3],
            StreamChunk::Usage(TokenUsage {
                input_tokens: 2060,
                output_tokens: 34,
                cache_read_tokens: 2048,
                cache_write_tokens: 0,
            })
        ));
        assert!(matches!(chunks[4], StreamChunk::Done));
        assert_eq!(chunks.len(), 5);
    }

    #[test]
    fn marks_the_stable_prefix_and_keeps_volatile_text_behind_it() {
        let messages = vec![
            ChatMessage::system("base prompt"),
            ChatMessage::system("profile"),
            ChatMessage::volatile_system("it is 10:42"),
            ChatMessage::user("hello"),
        ];
        let tools = vec![
            ToolSpec {
                name: "a".into(),
                description: "first".into(),
                parameters: json!({"type": "object"}),
            },
            ToolSpec {
                name: "b".into(),
                description: "second".into(),
                parameters: json!({"type": "object"}),
            },
        ];
        let request = build_request(&messages, &tools, "claude-sonnet-4-6", 0.7, true);

        let system = request["system"].as_array().unwrap();
        assert_eq!(system.len(), 3);
        assert_eq!(system[0]["text"], "base prompt");
        assert_eq!(system[0]["cache_control"]["type"], "ephemeral");
        assert_eq!(system[1]["cache_control"]["type"], "ephemeral");
        assert_eq!(system[2]["text"], "it is 10:42");
        assert!(system[2].get("cache_control").is_none());

        let tools = request["tools"].as_array().unwrap();
        assert!(tools[0].get("cache_control").is_none());
        assert_eq!(tools[1]["cache_control"]["type"], "ephemeral");

        // At most four markers are allowed per request.
        let markers = request.to_string().matches("cache_control").count();
        assert!(markers <= 4, "{markers} cache markers");

        // A prompt with only a volatile system message gets no marker at all.
        let only_volatile = build_request(
            &[ChatMessage::volatile_system("now"), ChatMessage::user("hi")],
            &[],
            "claude-sonnet-4-6",
            0.7,
            false,
        );
        assert!(!only_volatile.to_string().contains("cache_control"));
    }

    #[test]
    fn every_malformed_history_becomes_a_request_anthropic_accepts() {
        for (name, messages) in crate::llm::pairing::shapes::all() {
            assert_eq!(wire_check::request_fault(&messages), None, "{name}");
        }
    }

    #[test]
    fn the_checker_refuses_what_anthropic_refuses() {
        let stray = json!([
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": "One moment."},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "a", "content": "A"}]},
        ]);
        assert!(wire_check::fault_in(stray.as_array().unwrap()).is_some());
        let open = json!([
            {"role": "user", "content": "Hi"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "a", "name": "look", "input": {}}]},
            {"role": "user", "content": "Well?"},
        ]);
        assert!(wire_check::fault_in(open.as_array().unwrap()).is_some());
    }

    #[test]
    fn a_plain_conversation_is_sent_as_it_was() {
        let request = build_request(
            &[ChatMessage::user("Hi"), ChatMessage::assistant("Hello.")],
            &[],
            "claude-sonnet-4-6",
            0.7,
            false,
        );
        assert_eq!(
            request["messages"],
            json!([
                {"role": "user", "content": "Hi"},
                {"role": "assistant", "content": "Hello."},
            ])
        );
    }
}
