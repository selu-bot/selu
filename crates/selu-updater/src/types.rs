use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize)]
pub struct CheckRequest {
    pub request_id: String,
    pub channel: String,
    pub target_tag: String,
    pub target_digest: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ApplyRequest {
    pub request_id: String,
    pub channel: String,
    pub target_tag: String,
    pub target_digest: String,
    #[serde(default)]
    pub target_version: String,
    #[serde(default)]
    pub target_build: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RollbackRequest {
    pub request_id: String,
    pub channel: String,
    pub rollback_tag: String,
    pub rollback_digest: String,
    #[serde(default)]
    pub rollback_version: String,
    #[serde(default)]
    pub rollback_build: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AckResponse {
    pub accepted: bool,
    pub job_id: Option<String>,
    pub status: Option<String>,
    pub progress_key: Option<String>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ProtectedImageRef {
    pub image_ref: String,
    pub owner: String,
    pub state: String,
    pub retain_until: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StorageMetadata {
    pub ready: bool,
    pub generated_at: Option<String>,
    pub cleanup_block_reason: Option<String>,
    pub managed_repositories: Vec<String>,
    pub protected_image_refs: Vec<ProtectedImageRef>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusResponse {
    pub status: String,
    pub progress_key: Option<String>,
    pub message: Option<String>,
    pub job_id: Option<String>,
    pub installed_tag: Option<String>,
    pub installed_digest: Option<String>,
    pub installed_version: Option<String>,
    pub installed_build: Option<String>,
    pub previous_tag: Option<String>,
    pub previous_digest: Option<String>,
    pub previous_version: Option<String>,
    pub previous_build: Option<String>,
    pub storage_metadata_ready: bool,
    pub storage_metadata_generated_at: Option<String>,
    pub storage_cleanup_block_reason: Option<String>,
    pub managed_repositories: Vec<String>,
    pub protected_image_refs: Vec<ProtectedImageRef>,
}
