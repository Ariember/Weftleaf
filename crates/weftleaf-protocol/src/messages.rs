use serde::{Deserialize, Serialize};
use weftleaf_core::{
    ConfigLoadOutcome, CoreError, CreateDocumentRequest, DaemonInstanceId, DaemonStatus,
    DiagnosticsReport, DirectoryListing, DocumentExternalState, HealthInfo, OpenedDocument,
    RecoveryDraftRequest, RecoveryDraftSummary, RequestId, SaveDocumentOutcome,
    SaveDocumentRequest, SourceId, SourceRevision, UserConfig, VaultId, VaultSummary,
};

use crate::PROTOCOL_MAJOR_VERSION;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientKind {
    Desktop,
    Cli,
    McpBridge,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeRequest {
    pub client_kind: ClientKind,
    pub client_version: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HandshakeResponse {
    pub daemon_instance_id: DaemonInstanceId,
    pub daemon_version: String,
    pub protocol_version: u32,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ServiceRequest {
    Health,
    GetStatus,
    GetDiagnostics,
    OpenVault {
        root_path: String,
    },
    ListDirectory {
        vault_id: VaultId,
        relative_dir: String,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        limit: usize,
    },
    OpenDocument {
        vault_id: VaultId,
        relative_path: String,
    },
    CreateDocument(CreateDocumentRequest),
    SaveDocument(SaveDocumentRequest),
    SaveRecoveryDraft(RecoveryDraftRequest),
    CheckDocumentState {
        vault_id: VaultId,
        source_id: SourceId,
        known_revision: SourceRevision,
    },
    ListRecoveries {
        vault_id: VaultId,
    },
    LoadUserConfig,
    SaveUserConfig(UserConfig),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", content = "data", rename_all = "snake_case")]
pub enum ServiceResponse {
    Health(HealthInfo),
    Status(Box<DaemonStatus>),
    Diagnostics(Box<DiagnosticsReport>),
    VaultOpened(VaultSummary),
    DirectoryListed(DirectoryListing),
    DocumentOpened(Box<OpenedDocument>),
    DocumentCreated(Box<OpenedDocument>),
    DocumentSaved(SaveDocumentOutcome),
    RecoveryDraftSaved(RecoveryDraftSummary),
    DocumentStateChecked(DocumentExternalState),
    RecoveriesListed(Vec<RecoveryDraftSummary>),
    UserConfigLoaded(ConfigLoadOutcome),
    UserConfigSaved,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "body", rename_all = "snake_case")]
pub enum MessagePayload {
    HandshakeRequest(HandshakeRequest),
    HandshakeResponse(HandshakeResponse),
    Request(ServiceRequest),
    Response(ServiceResponse),
    Error(CoreError),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Envelope {
    pub protocol_version: u32,
    pub request_id: RequestId,
    pub payload: MessagePayload,
}

impl Envelope {
    pub fn new(request_id: RequestId, payload: MessagePayload) -> Self {
        Self {
            protocol_version: PROTOCOL_MAJOR_VERSION,
            request_id,
            payload,
        }
    }
}
