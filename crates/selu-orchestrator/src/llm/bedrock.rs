/// Amazon Bedrock Converse API provider.
///
/// Uses the Bedrock Converse endpoint with Bearer token authentication.
/// Endpoint: POST https://bedrock-runtime.{region}.amazonaws.com/model/{model-id}/converse
///
/// The Bedrock Converse API has its own message format:
///   - Messages have `role` and `content` (array of content blocks)
///   - Content blocks: `{"text": "..."}` or `{"toolUse": {...}}` or `{"toolResult": {...}}`
///   - Tools are declared in a `toolConfig` object
///   - System prompts go in a separate `system` array
///
/// Streaming uses /converse-stream and returns AWS Event Stream binary frames.
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use aws_smithy_eventstream::frame::{DecodedFrame, MessageFrameDecoder};
use aws_smithy_types::event_stream::HeaderValue;
use base64::Engine;
use bytes::BytesMut;
use futures::{StreamExt, stream};
use reqwest::Client;
use serde::Deserialize;
use serde_json::{Value, json};
use tracing::{debug, trace, warn};

use super::model_capabilities::ReasoningControl;
use super::provider::{
    CallOptions, ChatMessage, ChunkStream, ImageConstraints, LlmProvider, LlmResponse,
    MessageContent, StreamChunk, TokenUsage, ToolCall, ToolSpec,
};

const BEDROCK_MAX_IMAGE_BYTES: usize = 5 * 1024 * 1024;

pub struct BedrockProvider {
    client: Client,
    api_key: String,
    region: String,
    model_id: String,
}

impl BedrockProvider {
    pub fn new(
        api_key: impl Into<String>,
        region: impl Into<String>,
        model_id: impl Into<String>,
    ) -> Self {
        let model = model_id.into();
        Self {
            client: Client::builder()
                .connect_timeout(std::time::Duration::from_secs(10))
                .pool_max_idle_per_host(4)
                .pool_idle_timeout(std::time::Duration::from_secs(90))
                .build()
                .expect("Failed to build HTTP client"),
            api_key: api_key.into(),
            region: region.into(),
            model_id: if model.is_empty() {
                "us.anthropic.claude-sonnet-4-20250514-v1:0".into()
            } else {
                model
            },
        }
    }

    fn converse_url(&self) -> String {
        format!(
            "https://bedrock-runtime.{}.amazonaws.com/model/{}/converse",
            self.region, self.model_id
        )
    }

    fn converse_stream_url(&self) -> String {
        format!(
            "https://bedrock-runtime.{}.amazonaws.com/model/{}/converse-stream",
            self.region, self.model_id
        )
    }
}

fn sanitize_bedrock_input_schema(schema: &Value) -> Value {
    let mut out = schema.clone();
    if let Some(obj) = out.as_object_mut() {
        let had_any_of = obj.remove("anyOf").is_some();
        let had_one_of = obj.remove("oneOf").is_some();
        let had_all_of = obj.remove("allOf").is_some();
        if had_any_of || had_one_of || had_all_of {
            warn!(
                had_any_of,
                had_one_of,
                had_all_of,
                "Bedrock tool input schema does not support top-level anyOf/oneOf/allOf; stripped unsupported keys"
            );
        }
    }
    out
}

fn bedrock_image_format(media_type: &str) -> &str {
    match media_type
        .split('/')
        .nth(1)
        .unwrap_or("png")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "jpeg",
        "png" => "png",
        "gif" => "gif",
        "webp" => "webp",
        _ => "png",
    }
}

fn estimate_base64_decoded_len(data: &str) -> usize {
    let trimmed = data.trim();
    if trimmed.is_empty() {
        return 0;
    }
    let padding = trimmed
        .as_bytes()
        .iter()
        .rev()
        .take_while(|&&b| b == b'=')
        .count();
    (trimmed.len() / 4) * 3usize - padding.min(2)
}

/// Whether Converse accepts `cachePoint` blocks in `system` and `tools` for
/// this model. Only the Claude models AWS lists for explicit prompt caching
/// in all three fields are named; every other model (Nova, OpenAI, older
/// Claude models, anything new) is sent without markers, because a model
/// that does not know them answers with a validation error.
fn supports_cache_points(model_id: &str) -> bool {
    const FAMILIES: &[&str] = &[
        "claude-fable-5",
        "claude-mythos-5",
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-haiku-5-5",
        "claude-opus-4-8",
        "claude-opus-4-7",
        "claude-opus-4-6",
        "claude-opus-4-5",
        "claude-sonnet-4-6",
        "claude-haiku-4-5",
    ];
    // Inference profiles put a region prefix in front (`eu.anthropic.…`).
    model_id
        .split_once("anthropic.")
        .is_some_and(|(_, name)| FAMILIES.iter().any(|family| name.starts_with(family)))
}

fn cache_point() -> Value {
    json!({"cachePoint": {"type": "default"}})
}

/// Read the `usage` object of a Converse response or of the stream's
/// `metadata` event. `inputTokens` there leaves out what was read from or
/// written to the cache, so the three are added up to the whole prompt.
fn parse_usage(usage: &Value) -> TokenUsage {
    let field = |name: &str| usage[name].as_u64().unwrap_or(0);
    let cache_read = field("cacheReadInputTokens");
    let cache_write = field("cacheWriteInputTokens");
    TokenUsage {
        input_tokens: field("inputTokens") + cache_read + cache_write,
        output_tokens: field("outputTokens"),
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_write,
    }
}

/// What one decoded stream event means for the tool loop.
///
/// `messageStop` is not passed on as `Done` right away: the `metadata` event
/// with the usage comes after it, and the tool loop stops reading at `Done`.
/// `stop_seen` remembers the stop so `Done` follows the usage, or is sent when
/// the stream ends without one.
fn stream_event_chunks(
    event_type: Option<&str>,
    payload: &Value,
    tool_call_index: &mut usize,
    stop_seen: &mut bool,
) -> Vec<StreamChunk> {
    match event_type {
        Some("contentBlockDelta") => {
            if let Some(text) = payload["delta"]["text"].as_str() {
                return vec![StreamChunk::Text(text.to_string())];
            }
            // Tool-use input delta (JSON fragment)
            if let Some(input_val) = payload["delta"]["toolUse"].get("input") {
                let input_frag = match input_val {
                    Value::String(s) => s.clone(),
                    // Some Bedrock models/providers emit tool input
                    // as structured JSON instead of a string fragment.
                    // Serialize to preserve content for the tool loop.
                    other => other.to_string(),
                };
                return vec![StreamChunk::ToolCallDelta {
                    index: tool_call_index.saturating_sub(1),
                    id: None,
                    name: None,
                    arguments_delta: input_frag,
                }];
            }
            vec![]
        }
        Some("contentBlockStart") => {
            let Some(tool_use) = payload["start"].get("toolUse") else {
                return vec![];
            };
            let name = tool_use["name"].as_str().map(|s| s.to_string());
            if name.is_none() {
                return vec![];
            }
            let index = *tool_call_index;
            *tool_call_index += 1;
            vec![StreamChunk::ToolCallDelta {
                index,
                id: tool_use["toolUseId"].as_str().map(|s| s.to_string()),
                name,
                arguments_delta: String::new(),
            }]
        }
        Some("messageStop") => {
            *stop_seen = true;
            vec![]
        }
        Some("metadata") => {
            let mut chunks = vec![StreamChunk::Usage(parse_usage(&payload["usage"]))];
            if std::mem::take(stop_seen) {
                chunks.push(StreamChunk::Done);
            }
            chunks
        }
        // messageStart, contentBlockStop, etc. — skip
        _ => vec![],
    }
}

/// The messages in Bedrock's format, as they are: consecutive tool results
/// become one "user" message, and nothing else is put right here (see
/// `pairing` for that).
fn converse_messages(messages: &[ChatMessage]) -> Vec<Value> {
    let non_system: Vec<&ChatMessage> = messages.iter().filter(|m| m.role != "system").collect();

    let mut bedrock_messages: Vec<Value> = Vec::new();
    let mut i = 0;
    while i < non_system.len() {
        let m = non_system[i];

        if m.role == "assistant" && !m.tool_calls.is_empty() {
            // Assistant message with tool calls → emit toolUse content blocks
            let mut content_blocks: Vec<Value> = Vec::new();
            let text = m.content.as_text();
            if !text.is_empty() {
                content_blocks.push(json!({"text": text}));
            }
            for tc in &m.tool_calls {
                content_blocks.push(json!({
                    "toolUse": {
                        "toolUseId": tc.id,
                        "name": tc.name,
                        "input": tc.arguments
                    }
                }));
            }
            bedrock_messages.push(json!({"role": "assistant", "content": content_blocks}));
        } else if m.role == "tool" {
            // Collect all consecutive tool-result messages into one "user" message
            let mut tool_result_blocks: Vec<Value> = Vec::new();
            while i < non_system.len() && non_system[i].role == "tool" {
                let tr = non_system[i];
                tool_result_blocks.push(json!({
                    "toolResult": {
                        "toolUseId": tr.tool_call_id.as_deref().unwrap_or("unknown"),
                        "content": [{"text": tr.content.as_text()}]
                    }
                }));
                i += 1;
            }
            bedrock_messages.push(json!({"role": "user", "content": tool_result_blocks}));
            continue; // skip the i += 1 at bottom since we advanced i in the inner loop
        } else {
            // Plain user or assistant text message
            let content = match &m.content {
                MessageContent::Text(t) => json!([{"text": t}]),
                MessageContent::Parts(parts) => {
                    let blocks: Vec<Value> = parts
                        .iter()
                        .filter_map(|p| {
                            if p.part_type == "text" {
                                return p.text.as_ref().map(|t| json!({"text": t}));
                            }
                            if let Some(data) = p.image_base64.as_ref() {
                                let media_type = p.media_type.as_deref().unwrap_or("image/png");
                                let image_size = base64::engine::general_purpose::STANDARD
                                    .decode(data)
                                    .map(|bytes| bytes.len())
                                    .unwrap_or_else(|_| estimate_base64_decoded_len(data));
                                if image_size > BEDROCK_MAX_IMAGE_BYTES {
                                    warn!(
                                        image_size,
                                        max_bytes = BEDROCK_MAX_IMAGE_BYTES,
                                        "Skipping oversized image for Bedrock request"
                                    );
                                    return None;
                                }
                                return Some(json!({
                                    "image": {
                                        "format": bedrock_image_format(media_type),
                                        "source": { "bytes": data }
                                    }
                                }));
                            }
                            // No file goes to Bedrock: Selu reads a PDF
                            // itself for it (see `documents`).
                            if let Some(document) = p.document.as_ref() {
                                return Some(
                                    json!({"text": super::provider::document_left_out(document)}),
                                );
                            }
                            p.image_url
                                .as_ref()
                                .map(|url| json!({"text": format!("Image URL: {}", url)}))
                        })
                        .collect();
                    json!(blocks)
                }
            };
            bedrock_messages.push(json!({"role": &m.role, "content": content}));
        }

        i += 1;
    }
    bedrock_messages
}

/// Build the Bedrock Converse request body from our internal message types.
fn build_converse_body(
    messages: &[ChatMessage],
    tools: &[ToolSpec],
    temperature: Option<f32>,
    cache_points: bool,
) -> Value {
    // Whatever the caller hands in, a result follows its call.
    let messages = super::pairing::for_request(messages, "bedrock");
    let messages = messages.as_ref();
    // System prompts: the stable ones first, then the ones that change every
    // turn, so a cache point can sit between them.
    let system_texts = |volatile: bool| {
        messages
            .iter()
            .filter(move |m| m.role == "system" && m.volatile == volatile)
            .map(|m| json!({"text": m.content.as_text()}))
    };
    let stable: Vec<Value> = system_texts(false).collect();
    let mut system: Vec<Value> = Vec::new();
    let stable_count = stable.len();
    for (index, block) in stable.into_iter().enumerate() {
        system.push(block);
        // After the base prompt and after the last stable block (profile and
        // lessons included): a changed profile still reuses the base prompt.
        if cache_points && (index == 0 || index + 1 == stable_count) {
            system.push(cache_point());
        }
    }
    system.extend(system_texts(true));

    let bedrock_messages = converse_messages(messages);
    let bedrock_messages =
        super::pairing::merge_same_role(bedrock_messages, |text| json!({"text": text}));

    let mut body = json!({
        "messages": bedrock_messages,
        "inferenceConfig": {
            "maxTokens": 16384,
        }
    });

    if let Some(temperature) = temperature {
        body["inferenceConfig"]["temperature"] = json!(temperature);
    }

    if !system.is_empty() {
        body["system"] = json!(system);
    }

    if !tools.is_empty() {
        let mut tool_defs: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "toolSpec": {
                        "name": t.name,
                        "description": t.description,
                        "inputSchema": {
                            "json": sanitize_bedrock_input_schema(&t.parameters)
                        }
                    }
                })
            })
            .collect();
        if cache_points {
            tool_defs.push(cache_point());
        }
        body["toolConfig"] = json!({"tools": tool_defs});
    }

    body
}

/// What Bedrock would refuse in a request, for tests: the rules it applies
/// to tool calls and their results, in its own words where it has some.
#[cfg(test)]
pub(crate) mod wire_check {
    use super::*;

    fn ids(message: &Value, block: &str) -> Vec<String> {
        message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| part[block]["toolUseId"].as_str().map(str::to_string))
            .collect()
    }

    pub fn fault_in(messages: &[Value]) -> Option<String> {
        let uses_before = |i: usize| match i.checked_sub(1) {
            Some(before) => ids(&messages[before], "toolUse"),
            None => Vec::new(),
        };
        // The rule Bedrock named when it refused a conversation; it is
        // looked for first, as that refusal shows it is.
        for (i, message) in messages.iter().enumerate() {
            if ids(message, "toolResult").len() > uses_before(i).len() {
                return Some(format!(
                    "The number of toolResult blocks at messages.{i}.content exceeds the number of toolUse blocks of previous turn."
                ));
            }
        }
        let mut seen = std::collections::HashSet::new();
        for (i, message) in messages.iter().enumerate() {
            let results = ids(message, "toolResult");
            let uses_before = uses_before(i);
            let mut missing: Vec<&String> = uses_before
                .iter()
                .filter(|id| !results.contains(id))
                .collect();
            missing.sort();
            if !missing.is_empty() {
                return Some(format!(
                    "Expected toolResult blocks at messages.{i}.content for the following Ids: {missing:?}"
                ));
            }
            if !results.is_empty() && message["role"] != "user" {
                return Some(format!("messages.{i}: toolResult outside a user message"));
            }
            let uses = ids(message, "toolUse");
            if !uses.is_empty() && message["role"] != "assistant" {
                return Some(format!(
                    "messages.{i}: toolUse outside an assistant message"
                ));
            }
            for id in &uses {
                if !seen.insert(id.clone()) {
                    return Some(format!("messages.{i}: toolUse id {id} is used twice"));
                }
            }
            if !uses.is_empty() && i + 1 == messages.len() {
                return Some(format!("messages.{i}: toolUse without a following turn"));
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
        let body = build_converse_body(messages, &[], None, false);
        fault_in(body["messages"].as_array().unwrap())
    }

    /// The fault in the request as it was built before anything was put
    /// right: the messages one to one in Bedrock's format.
    pub fn unrepaired_request_fault(messages: &[ChatMessage]) -> Option<String> {
        fault_in(&converse_messages(messages))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_from_a_tool_follows_the_tool_result_in_the_same_user_message() {
        let messages = crate::llm::tool_pictures::tests::a_step_with_a_picture();
        let body = build_converse_body(&messages, &[], None, false);
        let sent = body["messages"].as_array().unwrap();
        assert_eq!(
            sent.len(),
            3,
            "question, call, and one message for result and picture"
        );
        assert_eq!(sent[2]["role"], "user");
        let last = sent[2]["content"].as_array().unwrap();
        assert_eq!(last[0]["toolResult"]["toolUseId"], "c1");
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
        assert_eq!(last[3]["image"]["format"], "png");
        assert_eq!(last[3]["image"]["source"]["bytes"], "AAAA");
    }
    use crate::llm::provider::{
        ChatMessage, ContentPart, MessageContent, ReasoningEffort, ToolCall,
    };

    #[test]
    fn estimates_base64_length() {
        assert_eq!(estimate_base64_decoded_len(""), 0);
        assert_eq!(estimate_base64_decoded_len("TQ=="), 1);
        assert_eq!(estimate_base64_decoded_len("TWE="), 2);
        assert_eq!(estimate_base64_decoded_len("TWFu"), 3);
    }

    #[test]
    fn omits_oversized_images_from_bedrock_payload() {
        let too_big_b64 = "A".repeat(((BEDROCK_MAX_IMAGE_BYTES + 1).div_ceil(3)) * 4);
        let messages = vec![ChatMessage {
            role: "user".to_string(),
            content: MessageContent::Parts(vec![ContentPart::image_base64(
                "image/png",
                too_big_b64,
            )]),
            tool_call_id: None,
            tool_calls: vec![],
            is_error: false,
            volatile: false,
        }];
        let body = build_converse_body(&messages, &[], Some(0.2), false);
        let content = &body["messages"][0]["content"];
        assert_eq!(content.as_array().map(|a| a.len()), Some(0));
    }

    #[test]
    fn parses_usage_from_a_recorded_response() {
        let response: Value = serde_json::from_str(
            r#"{"output":{"message":{"role":"assistant","content":[{"text":"Hi"}]}},"stopReason":"end_turn",
                "usage":{"inputTokens":30,"outputTokens":120,"totalTokens":4246,
                         "cacheReadInputTokens":4000,"cacheWriteInputTokens":96},
                "metrics":{"latencyMs":812}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_usage(&response["usage"]),
            TokenUsage {
                input_tokens: 30 + 4000 + 96,
                output_tokens: 120,
                cache_read_tokens: 4000,
                cache_write_tokens: 96,
            }
        );
        assert_eq!(parse_usage(&Value::Null), TokenUsage::default());
    }

    #[test]
    fn usage_from_the_metadata_event_comes_before_done() {
        let events = [
            ("messageStart", r#"{"role":"assistant"}"#),
            (
                "contentBlockDelta",
                r#"{"contentBlockIndex":0,"delta":{"text":"Hello"}}"#,
            ),
            ("contentBlockStop", r#"{"contentBlockIndex":0}"#),
            ("messageStop", r#"{"stopReason":"end_turn"}"#),
            (
                "metadata",
                r#"{"usage":{"inputTokens":25,"outputTokens":7,"totalTokens":32},"metrics":{"latencyMs":400}}"#,
            ),
        ];
        let mut index = 0;
        let mut stop_seen = false;
        let chunks: Vec<StreamChunk> = events
            .iter()
            .flat_map(|(event_type, payload)| {
                stream_event_chunks(
                    Some(event_type),
                    &serde_json::from_str(payload).unwrap(),
                    &mut index,
                    &mut stop_seen,
                )
            })
            .collect();
        assert_eq!(chunks.len(), 3);
        assert!(matches!(&chunks[0], StreamChunk::Text(text) if text == "Hello"));
        assert!(matches!(
            &chunks[1],
            StreamChunk::Usage(TokenUsage {
                input_tokens: 25,
                output_tokens: 7,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            })
        ));
        assert!(matches!(chunks[2], StreamChunk::Done));
        assert!(!stop_seen, "Done was sent, nothing is left for the tail");
    }

    #[test]
    fn a_stop_without_metadata_is_left_for_the_end_of_the_stream() {
        let mut index = 0;
        let mut stop_seen = false;
        let chunks = stream_event_chunks(
            Some("messageStop"),
            &json!({"stopReason": "end_turn"}),
            &mut index,
            &mut stop_seen,
        );
        assert!(chunks.is_empty());
        assert!(stop_seen);
    }

    #[test]
    fn cache_points_only_for_models_known_to_accept_them() {
        assert!(supports_cache_points("anthropic.claude-sonnet-4-6"));
        assert!(supports_cache_points(
            "eu.anthropic.claude-haiku-4-5-20251001-v1:0"
        ));
        assert!(supports_cache_points("global.anthropic.claude-fable-5-2"));
        assert!(!supports_cache_points(
            "anthropic.claude-3-5-sonnet-20241022-v2:0"
        ));
        assert!(!supports_cache_points("amazon.nova-pro-v1:0"));
        assert!(!supports_cache_points("openai.gpt-5.5"));
        assert!(!supports_cache_points(""));

        let messages = vec![
            ChatMessage::system("base prompt"),
            ChatMessage::system("profile"),
            ChatMessage::volatile_system("it is 10:42"),
            ChatMessage::user("hello"),
        ];
        let tools = vec![ToolSpec {
            name: "lookup".into(),
            description: "Look something up".into(),
            parameters: json!({"type": "object"}),
        }];

        let marked = build_converse_body(&messages, &tools, None, true);
        let system = marked["system"].as_array().unwrap();
        assert_eq!(system.len(), 5);
        assert_eq!(system[0]["text"], "base prompt");
        assert_eq!(system[1]["cachePoint"]["type"], "default");
        assert_eq!(system[2]["text"], "profile");
        assert_eq!(system[3]["cachePoint"]["type"], "default");
        assert_eq!(system[4]["text"], "it is 10:42");
        let tool_entries = marked["toolConfig"]["tools"].as_array().unwrap();
        assert_eq!(tool_entries.len(), 2);
        assert_eq!(tool_entries[1]["cachePoint"]["type"], "default");

        let plain = build_converse_body(&messages, &tools, None, false);
        assert!(!plain.to_string().contains("cachePoint"));
        assert_eq!(plain["system"].as_array().unwrap().len(), 3);
        assert_eq!(plain["system"][2]["text"], "it is 10:42");
    }

    #[test]
    fn a_requested_effort_travels_in_the_additional_model_fields() {
        let messages = vec![ChatMessage::user("hello")];
        let low = CallOptions {
            reasoning_effort: Some(ReasoningEffort::Low),
        };

        let mut told = build_converse_body(&messages, &[], Some(0.0), false);
        apply_reasoning_effort(&mut told, "eu.anthropic.claude-sonnet-4-6", &low);
        assert_eq!(
            told["additionalModelRequestFields"],
            json!({ "thinking": { "type": "adaptive" }, "output_config": { "effort": "low" } })
        );
        assert!(told["inferenceConfig"].get("temperature").is_none());
        assert_eq!(told["inferenceConfig"]["maxTokens"], 16384);

        let before = build_converse_body(&messages, &[], Some(0.0), false);
        for (model, options) in [
            ("global.anthropic.claude-haiku-5-5", CallOptions::default()),
            ("us.anthropic.claude-haiku-4-5-20251001-v1:0", low),
            ("amazon.nova-pro-v1:0", low),
        ] {
            let mut same = before.clone();
            apply_reasoning_effort(&mut same, model, &options);
            assert_eq!(same, before, "{model}");
        }
    }

    #[test]
    fn optional_temperature_is_omitted_from_inference_config() {
        let messages = vec![ChatMessage::user("hello")];

        let managed = build_converse_body(&messages, &[], None, false);
        assert!(managed["inferenceConfig"].get("temperature").is_none());

        let configurable = build_converse_body(&messages, &[], Some(0.7), false);
        let temperature = configurable["inferenceConfig"]["temperature"]
            .as_f64()
            .expect("temperature should be numeric");
        assert!((temperature - 0.7).abs() < 1e-6);
    }

    #[test]
    fn every_malformed_history_becomes_a_request_bedrock_accepts() {
        for (name, messages) in crate::llm::pairing::shapes::all() {
            // (Bedrock is not sent system messages among the others.)
            assert!(
                name.starts_with("a system message")
                    || wire_check::unrepaired_request_fault(&messages).is_some(),
                "{name}: the checker would not have refused it"
            );
            assert_eq!(wire_check::request_fault(&messages), None, "{name}");
        }
    }

    #[test]
    fn two_calls_stored_apart_are_what_bedrock_refused_and_are_sent_valid_now() {
        let call = |id: &str| ToolCall {
            id: id.into(),
            name: "look".into(),
            arguments: json!({}),
        };
        let mut messages = Vec::new();
        for turn in 0..5 {
            messages.push(ChatMessage::user(format!("Question {turn}")));
            messages.push(ChatMessage::assistant(format!("Answer {turn}")));
        }
        messages.extend([
            ChatMessage::user("Look both up"),
            ChatMessage::assistant_with_tool_calls("", vec![call("a")]),
            ChatMessage::assistant_with_tool_calls("", vec![call("b")]),
            ChatMessage::tool_result("a", "A"),
            ChatMessage::tool_result("b", "B"),
            ChatMessage::assistant("Both are fine."),
            ChatMessage::user("And now?"),
        ]);
        assert_eq!(
            wire_check::unrepaired_request_fault(&messages).as_deref(),
            Some(
                "The number of toolResult blocks at messages.13.content exceeds the number of toolUse blocks of previous turn."
            )
        );

        let body = build_converse_body(&messages, &[], None, false);
        let sent = body["messages"].as_array().unwrap();
        assert_eq!(wire_check::fault_in(sent), None);
        // Each result directly behind its call, and nothing lost.
        assert_eq!(sent[11]["content"][0]["toolUse"]["toolUseId"], "a");
        assert_eq!(sent[12]["content"][0]["toolResult"]["toolUseId"], "a");
        assert_eq!(
            sent[12]["content"][0]["toolResult"]["content"][0]["text"],
            "A"
        );
        assert_eq!(sent[13]["content"][0]["toolUse"]["toolUseId"], "b");
        assert_eq!(
            sent[14]["content"][0]["toolResult"]["content"][0]["text"],
            "B"
        );
    }

    #[test]
    fn two_messages_of_one_side_in_a_row_are_one_turn() {
        let body = build_converse_body(
            &[
                ChatMessage::user("Hello?"),
                ChatMessage::user("Are you there?"),
                ChatMessage::assistant("Yes."),
                ChatMessage::assistant("I am."),
            ],
            &[],
            None,
            false,
        );
        let sent = body["messages"].as_array().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0]["content"][1]["text"], "Are you there?");
        assert_eq!(sent[1]["content"][1]["text"], "I am.");
    }
}

/// Tell a model that can be told how hard to think. Converse passes what is
/// particular to a model family in `additionalModelRequestFields`. Thinking
/// and a chosen temperature do not go together, so the temperature is left
/// to the model.
fn apply_reasoning_effort(body: &mut Value, model_id: &str, options: &CallOptions) {
    let Some(effort) = options.reasoning_effort else {
        return;
    };
    if super::model_capabilities::reasoning_control("bedrock", model_id)
        != Some(ReasoningControl::AdaptiveThinking)
    {
        return;
    }
    body["additionalModelRequestFields"] = json!({
        "thinking": { "type": "adaptive" },
        "output_config": { "effort": effort.as_str() },
    });
    if let Some(config) = body["inferenceConfig"].as_object_mut() {
        config.remove("temperature");
    }
}

#[async_trait]
impl LlmProvider for BedrockProvider {
    fn id(&self) -> &str {
        "bedrock"
    }

    fn max_context_tokens(&self) -> usize {
        200_000
    }

    fn image_constraints(&self) -> Option<ImageConstraints> {
        Some(ImageConstraints {
            max_image_bytes: BEDROCK_MAX_IMAGE_BYTES,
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
        let temperature =
            super::model_capabilities::supports_configurable_temperature("bedrock", &self.model_id)
                .then_some(temperature);
        let mut body = build_converse_body(
            messages,
            tools,
            temperature,
            supports_cache_points(&self.model_id),
        );
        apply_reasoning_effort(&mut body, &self.model_id, options);
        debug!(provider = "bedrock", model = %self.model_id, "Sending converse request");

        let resp = self
            .client
            .post(self.converse_url())
            .bearer_auth(&self.api_key)
            .header("Content-Type", "application/json")
            .timeout(std::time::Duration::from_secs(120))
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Bedrock API error {}: {}", status, text));
        }

        // Parse Bedrock Converse response
        #[derive(Deserialize)]
        struct ToolUseBlock {
            #[serde(rename = "toolUseId")]
            tool_use_id: String,
            name: String,
            input: Value,
        }

        let resp_json: Value = resp.json().await?;
        let usage = parse_usage(&resp_json["usage"]);

        // Extract content blocks from output.message.content
        let content_blocks = resp_json["output"]["message"]["content"]
            .as_array()
            .cloned()
            .unwrap_or_default();

        let mut tool_calls = Vec::new();
        let mut text_parts = Vec::new();

        for block in &content_blocks {
            if let Some(text) = block["text"].as_str() {
                text_parts.push(text.to_string());
            }
            if let Some(tool_use) = block.get("toolUse") {
                if let Ok(tc) = serde_json::from_value::<ToolUseBlock>(tool_use.clone()) {
                    tool_calls.push(ToolCall {
                        id: tc.tool_use_id,
                        name: tc.name,
                        arguments: tc.input,
                    });
                }
            }
        }

        if !tool_calls.is_empty() {
            return Ok((LlmResponse::ToolCalls(tool_calls), usage));
        }

        let text = text_parts.join("");
        if text.is_empty() {
            let stop_reason = resp_json["stopReason"].as_str().unwrap_or("unknown");
            return Err(anyhow!(
                "Bedrock response contained no text or tool calls (stop reason: {stop_reason})"
            ));
        }

        Ok((LlmResponse::Text(text), usage))
    }

    async fn chat_stream(
        &self,
        messages: &[ChatMessage],
        tools: &[ToolSpec],
        temperature: f32,
    ) -> Result<ChunkStream> {
        let temperature =
            super::model_capabilities::supports_configurable_temperature("bedrock", &self.model_id)
                .then_some(temperature);
        let body = build_converse_body(
            messages,
            tools,
            temperature,
            supports_cache_points(&self.model_id),
        );
        debug!(provider = "bedrock", model = %self.model_id, "Sending converse-stream request");

        let resp = self
            .client
            .post(self.converse_stream_url())
            .bearer_auth(&self.api_key)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(anyhow!("Bedrock stream API error {}: {}", status, text));
        }

        // Bedrock converse-stream returns AWS Event Stream binary frames.
        // Each frame contains headers (:event-type, :message-type, :content-type)
        // and a JSON payload. We use aws-smithy-eventstream to parse the binary
        // framing and extract text deltas, tool call deltas, and message stops.
        //
        // The `metadata` event with the token usage arrives after
        // `messageStop`, so `Done` is held back until then.
        //
        // Tool calls arrive as:
        //   contentBlockStart  → { start: { toolUse: { toolUseId, name } } }
        //   contentBlockDelta  → { delta: { toolUse: { input: "<json-fragment>" } } }
        //   ...more deltas...
        //   contentBlockStop   → (marks end of this content block)
        //   messageStop        → (marks end of the entire message)
        //
        // We track a running tool-call index so the tool loop can reassemble
        // the complete arguments from the incremental deltas.
        let mut decoder = MessageFrameDecoder::new();
        let mut buf = BytesMut::new();
        let mut tool_call_index: usize = 0;
        // Shared with the tail below: a stop that was never followed by the
        // usage event still has to end the stream with `Done`.
        let stop_seen = std::sync::Arc::new(std::sync::Mutex::new(false));
        let stop_at_end = stop_seen.clone();

        let stream = resp.bytes_stream().flat_map(move |chunk| {
            let chunk = match chunk {
                Ok(c) => c,
                Err(e) => {
                    warn!("Bedrock stream chunk error: {e}");
                    return stream::iter(vec![Err(anyhow!("Bedrock stream transport error: {e}"))]);
                }
            };

            buf.extend_from_slice(&chunk);

            // Decode ALL complete frames from the buffer and collect them.
            // A single HTTP chunk may contain multiple event-stream frames,
            // and we must emit every actionable event — not just the first.
            let mut events: Vec<Result<StreamChunk>> = Vec::new();

            loop {
                match decoder.decode_frame(&mut buf) {
                    Ok(DecodedFrame::Complete(msg)) => {
                        // Extract :event-type header
                        let event_type = msg
                            .headers()
                            .iter()
                            .find(|h| h.name().as_str() == ":event-type")
                            .and_then(|h| match h.value() {
                                HeaderValue::String(s) => Some(s.as_str().to_string()),
                                _ => None,
                            });

                        // Check for exceptions
                        let msg_type = msg
                            .headers()
                            .iter()
                            .find(|h| h.name().as_str() == ":message-type")
                            .and_then(|h| match h.value() {
                                HeaderValue::String(s) => Some(s.as_str().to_string()),
                                _ => None,
                            });

                        if msg_type.as_deref() == Some("exception") {
                            let payload_str = String::from_utf8_lossy(msg.payload().as_ref());
                            warn!(
                                event_type = ?event_type,
                                "Bedrock stream exception: {payload_str}"
                            );
                            events.push(Err(anyhow!(
                                "Bedrock stream exception {:?}: {}",
                                event_type,
                                payload_str
                            )));
                            break;
                        }

                        // Parse JSON payload
                        let payload: Value = match serde_json::from_slice(msg.payload().as_ref()) {
                            Ok(v) => v,
                            Err(_) => {
                                trace!(event_type = ?event_type, "Skipping non-JSON event frame");
                                continue; // Try next frame
                            }
                        };

                        events.extend(
                            stream_event_chunks(
                                event_type.as_deref(),
                                &payload,
                                &mut tool_call_index,
                                &mut *stop_seen.lock().expect("bedrock stream state"),
                            )
                            .into_iter()
                            .map(Ok),
                        );
                    }
                    Ok(DecodedFrame::Incomplete) => {
                        // Need more data — wait for next chunk
                        break;
                    }
                    Err(e) => {
                        warn!("Bedrock event stream decode error: {e}");
                        events.push(Err(anyhow!("Bedrock event stream decode error: {e}")));
                        break;
                    }
                }
            }

            stream::iter(events)
        });
        let tail = stream::once(async move {
            let pending = std::mem::take(&mut *stop_at_end.lock().expect("bedrock stream state"));
            stream::iter(pending.then_some(Ok(StreamChunk::Done)))
        })
        .flatten();

        Ok(Box::pin(stream.chain(tail)))
    }
}
