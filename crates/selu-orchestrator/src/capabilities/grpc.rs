/// gRPC client proxy for capability containers.
///
/// The generated tonic client lives here, along with a thin wrapper
/// that provides the orchestrator-facing `invoke` / `stream_invoke` API.
/// Credentials are injected here before the call is forwarded to the container.

// ── Generated tonic code ──────────────────────────────────────────────────────
pub mod selu_capability {
    tonic::include_proto!("selu.capability.v1");
}

use anyhow::{Result, anyhow};
use futures::StreamExt;
use serde_json::Value;
use std::time::Duration;
use tonic::transport::Channel;
use tracing::{debug, warn};

use super::failure::{self, CallStage};

use selu_capability::capability_client::CapabilityClient;
use selu_capability::{
    ArtifactChunk, DownloadOutputArtifactRequest, InvokeChunk, InvokeRequest,
    UploadInputArtifactChunk, UploadInputArtifactResponse,
};

/// A connected gRPC client to one running capability container.
/// Cheap to clone — the underlying channel uses connection pooling internally.
#[derive(Clone)]
pub struct CapabilityGrpcClient {
    channel: Channel,
    capability_id: String,
    /// Where the container listens, to open a second connection to it.
    grpc_addr: String,
}

/// Timeout for a single gRPC tool invocation (2 minutes).
/// Playwright's navigation timeout is 30s, so this gives plenty of headroom
/// for slower tools while preventing indefinite hangs.
const INVOKE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_GRPC_MESSAGE_BYTES: usize = 16 * 1024 * 1024;

/// Keep-alive of a connection core listens on. The HTTP/2 ping is rare on
/// purpose: gRPC servers answer pings that come more often than every five
/// minutes on a quiet connection by closing it.
const LISTEN_TCP_KEEPALIVE: Duration = Duration::from_secs(60);
const LISTEN_HTTP2_KEEPALIVE: Duration = Duration::from_secs(6 * 60);
const LISTEN_KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(20);

/// Timeout for establishing the initial gRPC channel connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// What core tells the container about a call, as it goes on the wire:
/// nothing at all when there is nothing to tell.
fn encode_context(context: &Value) -> Result<Vec<u8>> {
    let empty = match context {
        Value::Null => true,
        Value::Object(object) => object.is_empty(),
        _ => false,
    };
    Ok(if empty {
        Vec::new()
    } else {
        serde_json::to_vec(context)?
    })
}

impl CapabilityGrpcClient {
    /// Connect to a container by its gRPC address (e.g. `http://127.0.0.1:55001`).
    pub async fn connect(grpc_addr: &str, capability_id: impl Into<String>) -> Result<Self> {
        let channel = Channel::from_shared(grpc_addr.to_string())
            .map_err(|e| anyhow!("Invalid gRPC address: {}", e))?
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(INVOKE_TIMEOUT)
            .connect()
            .await
            .map_err(|e| anyhow!("Failed to connect to capability gRPC: {}", e))?;

        Ok(Self {
            channel,
            capability_id: capability_id.into(),
            grpc_addr: grpc_addr.to_string(),
        })
    }

    /// A second connection to the same container for a call that stays open
    /// for as long as core listens: no time limit on the call, and keep-alive
    /// so a connection that died silently is noticed.
    pub async fn for_listening(&self) -> Result<Self> {
        let channel = Channel::from_shared(self.grpc_addr.clone())
            .map_err(|e| anyhow!("Invalid gRPC address: {}", e))?
            .connect_timeout(CONNECT_TIMEOUT)
            .tcp_keepalive(Some(LISTEN_TCP_KEEPALIVE))
            .http2_keep_alive_interval(LISTEN_HTTP2_KEEPALIVE)
            .keep_alive_timeout(LISTEN_KEEPALIVE_TIMEOUT)
            .keep_alive_while_idle(true)
            .connect()
            .await
            .map_err(|e| {
                // Nothing answers at its address.
                failure::container_lost(
                    CallStage::Start,
                    anyhow!("Failed to connect to capability gRPC: {}", e),
                )
            })?;
        Ok(Self {
            channel,
            capability_id: self.capability_id.clone(),
            grpc_addr: self.grpc_addr.clone(),
        })
    }

    /// Synchronous tool invocation.
    ///
    /// `tool_name`    — name as declared in the capability manifest  
    /// `args`         — JSON object matching the tool's input_schema  
    /// `credentials`  — key/value map of declared credentials, injected as config_json  
    /// `scope_id`     — what the container sees as its session: the conversation  
    ///                  id in a turn, a throwaway id for control-plane calls  
    /// `thread_id`    — the conversation; capabilities use this to isolate  
    ///                  per-conversation state (e.g. separate browser tabs)  
    ///
    /// Returns the JSON result string to be fed back to the LLM.
    pub async fn invoke(
        &self,
        tool_name: &str,
        args: Value,
        credentials: Value,
        context: &Value,
        scope_id: &str,
        thread_id: &str,
    ) -> Result<String> {
        let mut client = CapabilityClient::new(self.channel.clone())
            .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES);

        let request = InvokeRequest {
            tool_name: tool_name.to_string(),
            args_json: serde_json::to_vec(&args)?.into(),
            config_json: serde_json::to_vec(&credentials)?.into(),
            // The wire field keeps its name; it carries the conversation id.
            session_id: scope_id.to_string(),
            capability_id: self.capability_id.clone(),
            thread_id: thread_id.to_string(),
            context_json: encode_context(context)?,
        };

        debug!(
            capability = %self.capability_id,
            tool = %tool_name,
            "Invoking capability tool"
        );

        let response = client
            .invoke(request)
            .await
            .map_err(|e| {
                warn!(
                    capability = %self.capability_id,
                    tool = %tool_name,
                    "gRPC invoke failed: {}", e
                );
                let (stage, error) = (
                    CallStage::Transport(e.code()),
                    anyhow!("gRPC invoke failed: {}", e),
                );
                if failure::connection_failed(&e) {
                    failure::container_lost(stage, error)
                } else {
                    failure::at(stage, error)
                }
            })?
            .into_inner();

        if !response.error.is_empty() {
            warn!(
                capability = %self.capability_id,
                tool = %tool_name,
                "Capability returned error: {}", response.error
            );
            // The error field carries the tool's words and nothing else.
            let said = failure::Said {
                error: response.error.clone(),
                data: None,
            };
            return Err(failure::tool_said(
                anyhow!(
                    "Capability '{}' tool '{}' returned error: {}",
                    self.capability_id,
                    tool_name,
                    response.error
                ),
                said,
            ));
        }

        let result = String::from_utf8(response.result_json.to_vec()).map_err(|_| {
            failure::at(
                CallStage::NotText,
                anyhow!("Capability returned non-UTF8 result_json"),
            )
        })?;
        let result = Self::validate_result_json(&self.capability_id, tool_name, result)?;

        debug!(
            capability = %self.capability_id,
            tool = %tool_name,
            "Tool invocation complete"
        );

        Ok(result)
    }

    pub(crate) fn validate_result_json(
        capability_id: &str,
        tool_name: &str,
        result: String,
    ) -> Result<String> {
        // A result that is an object with an `error` that says something is
        // a failed call. The error this returns reads the same whatever the
        // tool wrote (it is logged and recorded); what the tool wrote, and
        // everything else in the result, travels beside it (`failure::Said`)
        // for the model that made the call.
        let said = serde_json::from_str::<Value>(&result)
            .ok()
            .and_then(|value| match value {
                Value::Object(object) => Some(object),
                _ => None,
            })
            .and_then(|mut object| {
                let error = match object.remove("error")? {
                    Value::Null | Value::Bool(false) => return None,
                    Value::String(message) if message.trim().is_empty() => return None,
                    Value::String(message) => message,
                    other => other.to_string(),
                };
                let data = (!object.is_empty()).then(|| Value::Object(object).to_string());
                Some(failure::Said { error, data })
            });

        if let Some(said) = said {
            warn!(
                capability = %capability_id,
                tool = %tool_name,
                "Capability returned an error in result_json"
            );
            return Err(failure::tool_said(
                anyhow!("Capability '{capability_id}' tool '{tool_name}' reported an error"),
                said,
            ));
        }

        Ok(result)
    }

    /// Streaming invocation: the call stays open and the capability sends
    /// chunks whenever it has something. Used for listeners, on a client
    /// from [`for_listening`](Self::for_listening).
    ///
    /// Returns an async stream of string chunks, one per message.
    pub async fn stream_invoke(
        &self,
        tool_name: &str,
        args: Value,
        credentials: Value,
        context: &Value,
        scope_id: &str,
        thread_id: &str,
    ) -> Result<futures::stream::BoxStream<'static, Result<String>>> {
        let mut client = CapabilityClient::new(self.channel.clone())
            .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES);

        let request = InvokeRequest {
            tool_name: tool_name.to_string(),
            args_json: serde_json::to_vec(&args)?.into(),
            config_json: serde_json::to_vec(&credentials)?.into(),
            // The wire field keeps its name; it carries the conversation id.
            session_id: scope_id.to_string(),
            capability_id: self.capability_id.clone(),
            thread_id: thread_id.to_string(),
            context_json: encode_context(context)?,
        };

        debug!(
            capability = %self.capability_id,
            tool = %tool_name,
            "Starting streaming capability invocation"
        );

        let stream = client
            .stream_invoke(request)
            .await
            .map_err(|e| {
                let (stage, error) = (
                    CallStage::Transport(e.code()),
                    anyhow!("gRPC stream_invoke failed: {}", e),
                );
                if failure::connection_broke(&e) {
                    failure::container_lost(stage, error)
                } else {
                    failure::at(stage, error)
                }
            })?
            .into_inner();

        let mapped =
            stream.map(
                |result: std::result::Result<InvokeChunk, tonic::Status>| match result {
                    Err(e) => Err(anyhow!("gRPC stream error: {}", e)),
                    Ok(chunk) if !chunk.error.is_empty() => {
                        Err(anyhow!("Capability stream error: {}", chunk.error))
                    }
                    Ok(chunk) => String::from_utf8(chunk.data.to_vec())
                        .map_err(|_| anyhow!("Non-UTF8 data in stream chunk")),
                },
            );

        Ok(mapped.boxed())
    }

    pub async fn upload_input_artifact(
        &self,
        filename: &str,
        mime_type: &str,
        data: &[u8],
    ) -> Result<String> {
        let mut client = CapabilityClient::new(self.channel.clone())
            .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES);

        let chunk_size = 256 * 1024;
        let mut chunks: Vec<UploadInputArtifactChunk> = Vec::new();
        let mut offset = 0usize;
        while offset < data.len() {
            let end = (offset + chunk_size).min(data.len());
            chunks.push(UploadInputArtifactChunk {
                filename: if offset == 0 {
                    filename.to_string()
                } else {
                    String::new()
                },
                mime_type: if offset == 0 {
                    mime_type.to_string()
                } else {
                    String::new()
                },
                data: data[offset..end].to_vec(),
            });
            offset = end;
        }
        if chunks.is_empty() {
            chunks.push(UploadInputArtifactChunk {
                filename: filename.to_string(),
                mime_type: mime_type.to_string(),
                data: Vec::new(),
            });
        }

        let response: UploadInputArtifactResponse = client
            .upload_input_artifact(tokio_stream::iter(chunks))
            .await
            .map_err(|e| anyhow!("gRPC upload_input_artifact failed: {}", e))?
            .into_inner();

        if !response.error.is_empty() {
            return Err(anyhow!(
                "Capability artifact upload failed: {}",
                response.error
            ));
        }
        if response.capability_artifact_id.is_empty() {
            return Err(anyhow!("Capability returned empty capability_artifact_id"));
        }
        Ok(response.capability_artifact_id)
    }

    pub async fn download_output_artifact(&self, capability_artifact_id: &str) -> Result<Vec<u8>> {
        let mut client = CapabilityClient::new(self.channel.clone())
            .max_decoding_message_size(MAX_GRPC_MESSAGE_BYTES)
            .max_encoding_message_size(MAX_GRPC_MESSAGE_BYTES);

        let mut stream = client
            .download_output_artifact(DownloadOutputArtifactRequest {
                capability_artifact_id: capability_artifact_id.to_string(),
            })
            .await
            .map_err(|e| anyhow!("gRPC download_output_artifact failed: {}", e))?
            .into_inner();

        let mut out = Vec::new();
        while let Some(item) = stream.next().await {
            let chunk: ArtifactChunk =
                item.map_err(|e| anyhow!("gRPC artifact stream error: {}", e))?;
            if !chunk.error.is_empty() {
                return Err(anyhow!(
                    "Capability artifact stream failed: {}",
                    chunk.error
                ));
            }
            // A file larger than a skill may hand over is given up while
            // it arrives, not after it has been held whole.
            if out.len() + chunk.data.len() > crate::agents::artifacts::MAX_ARTIFACT_BYTES {
                return Err(anyhow!(
                    "The file is larger than a skill may hand over ({} MB at most)",
                    crate::agents::artifacts::MAX_ARTIFACT_BYTES / (1024 * 1024)
                ));
            }
            out.extend_from_slice(&chunk.data);
            if chunk.done {
                break;
            }
        }
        if out.is_empty() {
            return Err(anyhow!(
                "Capability artifact '{}' returned no data",
                capability_artifact_id
            ));
        }
        Ok(out)
    }
}
