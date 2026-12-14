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
}

#[derive(Default)]
struct Script {
    /// Answers used once, in order, before the standing answer.
    once: HashMap<String, VecDeque<Result<Value, String>>>,
    standing: HashMap<String, Value>,
    calls: Vec<FakeCall>,
}

#[derive(Clone, Default)]
pub struct FakeCapability {
    script: Arc<Mutex<Script>>,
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

    /// What a tool answers from now on.
    pub async fn respond(&self, tool: &str, result: Value) {
        self.script
            .lock()
            .await
            .standing
            .insert(tool.to_string(), result);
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

type NoStream<T> = futures::stream::Empty<Result<T, Status>>;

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
        });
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

    type StreamInvokeStream = NoStream<InvokeChunk>;

    async fn stream_invoke(
        &self,
        _request: Request<InvokeRequest>,
    ) -> Result<Response<Self::StreamInvokeStream>, Status> {
        Err(Status::unimplemented("the fake does not stream"))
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
        _request: Request<Streaming<UploadInputArtifactChunk>>,
    ) -> Result<Response<UploadInputArtifactResponse>, Status> {
        Err(Status::unimplemented("the fake takes no files"))
    }

    type DownloadOutputArtifactStream = NoStream<ArtifactChunk>;

    async fn download_output_artifact(
        &self,
        _request: Request<DownloadOutputArtifactRequest>,
    ) -> Result<Response<Self::DownloadOutputArtifactStream>, Status> {
        Err(Status::unimplemented("the fake has no files"))
    }
}
