//! Structured errors and the CLI exit-code table.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Stable, machine-readable failure codes. Codes are only ever added.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    InvalidManifest,
    InvalidInput,
    InputMissing,
    UnsupportedVersion,
    UnsupportedSetting,
    UnsupportedExtension,
    UnsafePath,
    LimitExceeded,
    NotFound,
    ExternalIdConflict,
    InvalidState,
    AuthorizationRequired,
    PermissionDenied,
    PeerRevoked,
    PairingFailed,
    WorkerUnavailable,
    OutcomeUnknown,
    ProtocolMismatch,
    ProfileMismatch,
    DependencyMissing,
    InsufficientDisk,
    ActivationFailed,
    RendererUnavailable,
    RenderFailed,
    RendererCrashed,
    OutputInvalid,
    TransferInterrupted,
    DigestMismatch,
    DestinationExists,
    DeliveryFailed,
    Cancelled,
    Timeout,
    CursorExpired,
    StreamError,
    ServiceUnavailable,
    UpdateRejected,
    Internal,
}

/// Where in the pipeline a failure happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Request,
    Preflight,
    Queue,
    Transfer,
    Prepare,
    Render,
    Validate,
    Return,
    Publish,
    Stream,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, thiserror::Error)]
#[error("{message}")]
pub struct Error {
    pub code: ErrorCode,
    pub stage: Stage,
    /// Actionable, free of absolute paths and account identifiers.
    pub message: String,
    pub retryable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Value>,
}

impl Error {
    pub fn new(code: ErrorCode, stage: Stage, message: impl Into<String>) -> Self {
        Self {
            retryable: code.retryable_by_default(),
            code,
            stage,
            message: message.into(),
            required: None,
            available: None,
            details: None,
        }
    }
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::InvalidInput, Stage::Request, message)
    }
    pub fn not_found(what: impl std::fmt::Display) -> Self {
        Self::new(ErrorCode::NotFound, Stage::Request, format!("{what} was not found."))
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(ErrorCode::Internal, Stage::Request, message)
    }
    pub fn at(mut self, stage: Stage) -> Self {
        self.stage = stage;
        self
    }
    pub fn retryable(mut self, yes: bool) -> Self {
        self.retryable = yes;
        self
    }
    pub fn versions(mut self, required: impl Into<String>, available: impl Into<String>) -> Self {
        self.required = Some(required.into());
        self.available = Some(available.into());
        self
    }
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = Some(details);
        self
    }
    pub fn exit_code(&self) -> ExitCode {
        self.code.exit_code()
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        // `io::ErrorKind` text carries no path, unlike some wrapped messages.
        let code = match e.kind() {
            std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded => {
                ErrorCode::InsufficientDisk
            }
            _ => ErrorCode::Internal,
        };
        Self::new(code, Stage::Request, format!("I/O error: {}", e.kind()))
    }
}

/// Process exit statuses of the `frameport` CLI. Values are stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum ExitCode {
    Success = 0,
    /// Unexpected internal failure.
    Internal = 1,
    /// Bad flags. Matches clap's own usage status.
    Usage = 2,
    InvalidInput = 3,
    AuthorizationRequired = 4,
    WorkerUnavailable = 5,
    Timeout = 6,
    Cancelled = 7,
    IncompatibleProfile = 8,
    RenderFailed = 9,
    /// A batch finished with more than one kind of outcome.
    Mixed = 10,
    /// Stream lost, or the cursor expired.
    Stream = 11,
    /// The background service could not be reached or started.
    ServiceUnavailable = 12,
    Conflict = 13,
    NotFound = 14,
    /// Transfer, digest or local publication failure.
    DeliveryFailed = 15,
}

impl ErrorCode {
    pub fn exit_code(self) -> ExitCode {
        use ErrorCode as C;
        match self {
            C::InvalidManifest
            | C::InvalidInput
            | C::InputMissing
            | C::UnsupportedVersion
            | C::UnsupportedSetting
            | C::UnsupportedExtension
            | C::UnsafePath
            | C::LimitExceeded
            | C::InvalidState => ExitCode::InvalidInput,
            C::AuthorizationRequired | C::PermissionDenied | C::PeerRevoked | C::PairingFailed => {
                ExitCode::AuthorizationRequired
            }
            C::WorkerUnavailable | C::OutcomeUnknown | C::RendererUnavailable => ExitCode::WorkerUnavailable,
            C::ProfileMismatch | C::DependencyMissing | C::ActivationFailed | C::ProtocolMismatch => {
                ExitCode::IncompatibleProfile
            }
            C::RenderFailed | C::RendererCrashed | C::OutputInvalid | C::InsufficientDisk => {
                ExitCode::RenderFailed
            }
            C::TransferInterrupted | C::DigestMismatch | C::DeliveryFailed => ExitCode::DeliveryFailed,
            C::ExternalIdConflict | C::DestinationExists => ExitCode::Conflict,
            C::Cancelled => ExitCode::Cancelled,
            C::Timeout => ExitCode::Timeout,
            C::CursorExpired | C::StreamError => ExitCode::Stream,
            C::ServiceUnavailable => ExitCode::ServiceUnavailable,
            C::NotFound => ExitCode::NotFound,
            C::UpdateRejected | C::Internal => ExitCode::Internal,
        }
    }

    pub fn retryable_by_default(self) -> bool {
        use ErrorCode as C;
        matches!(
            self,
            C::WorkerUnavailable
                | C::OutcomeUnknown
                | C::RendererUnavailable
                | C::RendererCrashed
                | C::TransferInterrupted
                | C::DigestMismatch
                | C::DeliveryFailed
                | C::StreamError
                | C::ServiceUnavailable
                | C::Timeout
        )
    }
}
