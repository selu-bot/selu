//! An in-process stand-in for a skill's container, for tests: a real gRPC
//! server speaking the capability protocol, with scripted tool results. The
//! engine talks to it through the same client as to a container, so tests
//! need no Docker.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::Mutex;
use tonic::{Request, Response, Status, Streaming};

use super::grpc::selu_capability::capability_server::{Capability, CapabilityServer};
use super::grpc::selu_capability::{
    ArtifactChunk, DownloadOutputArtifactRequest, HealthRequest, HealthResponse, InvokeChunk,
    InvokeRequest, InvokeResponse, UploadInputArtifactChunk, UploadInputArtifactResponse,
};

/// One call the fake received.
#[derive(Debug, Clone)]
pub struct FakeCall {
    pub tool: String,
    pub args: Value,
    /// The credentials the engine injected.
    pub config: Value,
    /// What the engine told the container about the call.
    pub context: Value,
}

type ChunkSender = tokio::sync::mpsc::Sender<Result<InvokeChunk, Status>>;

#[derive(Default)]
struct Script {
    /// Answers used once, in order, before the standing answer.
    once: HashMap<String, VecDeque<Result<Value, String>>>,
    standing: HashMap<String, Value>,
    calls: Vec<FakeCall>,
    /// Streams that are open right now, by tool.
    streams: HashMap<String, Vec<ChunkSender>>,
    /// Chunks the next stream of a tool gets the moment it opens — what a
    /// skill would replay from the position it is given.
    on_open: HashMap<String, VecDeque<Vec<Value>>>,
    /// How many of the next attempts to open a stream are refused.
    refuse_streams: HashMap<String, usize>,
    /// The next call of a tool waits until it is let go.
    hold_next: std::collections::HashSet<String>,
    /// Files the skill hands over when asked for them by their id.
    files: HashMap<String, Vec<u8>>,
}

#[derive(Clone, Default)]
pub struct FakeCapability {
    script: Arc<Mutex<Script>>,
    let_go: Arc<tokio::sync::Notify>,
}

impl FakeCapability {
    /// Start the server on a free local port. Returns it with its address.
    pub async fn start() -> (Self, String) {
        let fake = Self::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake capability");
        let address = format!("http://{}", listener.local_addr().expect("local address"));
        let service = CapabilityServer::new(fake.clone());
        tokio::spawn(async move {
            let incoming = tonic::transport::server::TcpIncoming::from(listener);
            let _ = tonic::transport::Server::builder()
                .add_service(service)
                .serve_with_incoming(incoming)
                .await;
        });
        (fake, address)
    }

    /// A file the skill hands over under `id` from now on.
    /// A file the fake holds: one it was told to hold, or one handed to it.
    pub async fn file(&self, id: &str) -> Option<Vec<u8>> {
        self.script.lock().await.files.get(id).cloned()
    }

    pub async fn hold_file(&self, id: &str, data: Vec<u8>) {
        self.script.lock().await.files.insert(id.to_string(), data);
    }

    /// What a tool answers from now on.
    pub async fn respond(&self, tool: &str, result: Value) {
        self.script
            .lock()
            .await
            .standing
            .insert(tool.to_string(), result);
    }

    /// Make the next call of a tool take until `let_go` is called.
    pub async fn hold_next(&self, tool: &str) {
        self.script.lock().await.hold_next.insert(tool.to_string());
    }

    /// Let the call that was held answer.
    pub fn let_go(&self) {
        self.let_go.notify_waiters();
    }

    /// What a tool answers the next time only.
    pub async fn respond_once(&self, tool: &str, result: Value) {
        self.script
            .lock()
            .await
            .once
            .entry(tool.to_string())
            .or_default()
            .push_back(Ok(result));
    }

    /// Make a tool fail the next `times` times.
    pub async fn fail_next(&self, tool: &str, times: usize) {
        let mut script = self.script.lock().await;
        let queue = script.once.entry(tool.to_string()).or_default();
        for _ in 0..times {
            queue.push_back(Err("the fake was told to fail".to_string()));
        }
    }

    /// Make a tool fail the next time, in these words.
    pub async fn fail_next_saying(&self, tool: &str, said: &str) {
        let mut script = self.script.lock().await;
        script
            .once
            .entry(tool.to_string())
            .or_default()
            .push_back(Err(said.to_string()));
    }

    // ── Streams: a tool that stays open ──────────────────────────────────

    /// Send one chunk on every open stream of a tool. Returns how many
    /// streams it went to.
    pub async fn send(&self, tool: &str, chunk: Value) -> usize {
        let senders: Vec<ChunkSender> = {
            let mut script = self.script.lock().await;
            let open = script.streams.entry(tool.to_string()).or_default();
            open.retain(|sender| !sender.is_closed());
            open.clone()
        };
        let mut delivered = 0;
        for sender in senders {
            let message = InvokeChunk {
                data: chunk.to_string().into_bytes().into(),
                error: String::new(),
                done: false,
            };
            if sender.send(Ok(message)).await.is_ok() {
                delivered += 1;
            }
        }
        delivered
    }

    /// Break every open stream of a tool, as a container that dies does.
    pub async fn kill_streams(&self, tool: &str) {
        let senders = self
            .script
            .lock()
            .await
            .streams
            .remove(tool)
            .unwrap_or_default();
        for sender in senders {
            let _ = sender
                .send(Err(Status::unavailable("the fake's stream was killed")))
                .await;
        }
    }

    /// How many streams of a tool are open: opened by the engine and not
    /// yet let go by it.
    pub async fn open_streams(&self, tool: &str) -> usize {
        let mut script = self.script.lock().await;
        let open = script.streams.entry(tool.to_string()).or_default();
        open.retain(|sender| !sender.is_closed());
        open.len()
    }

    /// What the next stream of a tool sends the moment it is opened.
    pub async fn on_next_open(&self, tool: &str, chunks: Vec<Value>) {
        self.script
            .lock()
            .await
            .on_open
            .entry(tool.to_string())
            .or_default()
            .push_back(chunks);
    }

    /// Refuse the next `times` attempts to open a stream of a tool.
    pub async fn refuse_streams(&self, tool: &str, times: usize) {
        self.script
            .lock()
            .await
            .refuse_streams
            .insert(tool.to_string(), times);
    }

    pub async fn calls(&self) -> Vec<FakeCall> {
        self.script.lock().await.calls.clone()
    }

    pub async fn calls_of(&self, tool: &str) -> Vec<FakeCall> {
        self.calls()
            .await
            .into_iter()
            .filter(|call| call.tool == tool)
            .collect()
    }
}

#[tonic::async_trait]
impl Capability for FakeCapability {
    async fn invoke(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<InvokeResponse>, Status> {
        let request = request.into_inner();
        let mut script = self.script.lock().await;
        script.calls.push(FakeCall {
            tool: request.tool_name.clone(),
            args: serde_json::from_slice(&request.args_json).unwrap_or(Value::Null),
            config: serde_json::from_slice(&request.config_json).unwrap_or(Value::Null),
            context: serde_json::from_slice(&request.context_json).unwrap_or(Value::Null),
        });
        if script.hold_next.remove(&request.tool_name) {
            let let_go = self.let_go.clone();
            let waiting = let_go.notified();
            drop(script);
            waiting.await;
            script = self.script.lock().await;
        }
        let scripted = script
            .once
            .get_mut(&request.tool_name)
            .and_then(VecDeque::pop_front)
            .or_else(|| script.standing.get(&request.tool_name).cloned().map(Ok));
        let response = match scripted {
            Some(Ok(result)) => InvokeResponse {
                result_json: result.to_string().into_bytes().into(),
                error: String::new(),
            },
            Some(Err(error)) => InvokeResponse {
                result_json: Vec::new().into(),
                error,
            },
            None => InvokeResponse {
                result_json: Vec::new().into(),
                error: format!("the fake has no answer for '{}'", request.tool_name),
            },
        };
        Ok(Response::new(response))
    }

    type StreamInvokeStream = tokio_stream::wrappers::ReceiverStream<Result<InvokeChunk, Status>>;

    async fn stream_invoke(
        &self,
        request: Request<InvokeRequest>,
    ) -> Result<Response<Self::StreamInvokeStream>, Status> {
        let request = request.into_inner();
        let mut script = self.script.lock().await;
        script.calls.push(FakeCall {
            tool: request.tool_name.clone(),
            args: serde_json::from_slice(&request.args_json).unwrap_or(Value::Null),
            config: serde_json::from_slice(&request.config_json).unwrap_or(Value::Null),
            context: serde_json::from_slice(&request.context_json).unwrap_or(Value::Null),
        });
        if let Some(left) = script.refuse_streams.get_mut(&request.tool_name) {
            if *left > 0 {
                *left -= 1;
                return Err(Status::unavailable("the fake was told to refuse"));
            }
        }
        let (sender, receiver) = tokio::sync::mpsc::channel(64);
        // A listener says hello at once, then whatever it has to catch up on.
        let mut first = vec![serde_json::json!({ "items": [] })];
        first.extend(
            script
                .on_open
                .get_mut(&request.tool_name)
                .and_then(VecDeque::pop_front)
                .unwrap_or_default(),
        );
        for chunk in first {
            let _ = sender
                .send(Ok(InvokeChunk {
                    data: chunk.to_string().into_bytes().into(),
                    error: String::new(),
                    done: false,
                }))
                .await;
        }
        script
            .streams
            .entry(request.tool_name)
            .or_default()
            .push(sender);
        Ok(Response::new(tokio_stream::wrappers::ReceiverStream::new(
            receiver,
        )))
    }

    async fn healthcheck(
        &self,
        _request: Request<HealthRequest>,
    ) -> Result<Response<HealthResponse>, Status> {
        Ok(Response::new(HealthResponse {
            ready: true,
            message: String::new(),
        }))
    }

    async fn upload_input_artifact(
        &self,
        request: Request<Streaming<UploadInputArtifactChunk>>,
    ) -> Result<Response<UploadInputArtifactResponse>, Status> {
        use futures::StreamExt;
        let mut stream = request.into_inner();
        let mut data = Vec::new();
        while let Some(chunk) = stream.next().await {
            data.extend_from_slice(&chunk?.data);
        }
        let mut script = self.script.lock().await;
        let id = format!("in-{}", script.files.len() + 1);
        script.files.insert(id.clone(), data);
        Ok(Response::new(UploadInputArtifactResponse {
            capability_artifact_id: id,
            ..Default::default()
        }))
    }

    type DownloadOutputArtifactStream =
        futures::stream::Iter<std::vec::IntoIter<Result<ArtifactChunk, Status>>>;

    async fn download_output_artifact(
        &self,
        request: Request<DownloadOutputArtifactRequest>,
    ) -> Result<Response<Self::DownloadOutputArtifactStream>, Status> {
        let id = request.into_inner().capability_artifact_id;
        let Some(data) = self.script.lock().await.files.get(&id).cloned() else {
            return Err(Status::not_found("the fake has no such file"));
        };
        let chunks = vec![
            Ok(ArtifactChunk {
                data,
                ..Default::default()
            }),
            Ok(ArtifactChunk {
                done: true,
                ..Default::default()
            }),
        ];
        Ok(Response::new(futures::stream::iter(chunks)))
    }
}
