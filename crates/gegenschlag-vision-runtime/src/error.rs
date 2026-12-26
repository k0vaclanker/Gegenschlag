//! Runtime error codes and messages (local-path-free display strings).

/// Error type for the local vision runtime pipeline.
#[derive(Clone, Debug, thiserror::Error)]
pub enum VisionRuntimeError {
    /// Invalid runtime configuration values.
    #[error("vision configuration is invalid: {0}")]
    Config(String),
    /// Provider was not enabled/configured.
    #[error(
        "vision local runtime is disabled; configure and enable the local provider explicitly"
    )]
    Disabled,
    /// Executable/model/layout/roster backend assets unavailable.
    #[error("vision backend is unavailable: {0}")]
    BackendUnavailable(String),
    /// Configured model files did not match pinned sizes/SHA-256 hashes.
    #[error("vision model pins did not verify: {0}")]
    ModelPinMismatch(String),
    /// External OCR probe execution or output failure.
    #[error("OCR probe failed: {0}")]
    ProbeFailed(String),
    /// Extraction backend execution or output failure.
    #[error("vision extraction failed: {0}")]
    ExtractionFailed(String),
    /// Request parameters invalid.
    #[error("invalid vision request: {0}")]
    InvalidRequest(String),
    /// Session/frame requested was missing.
    #[error("frame not found: {0}")]
    FrameNotFound(String),
    /// Session not found.
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// A frame with observations had no round from correlation or override.
    #[error("round unavailable: {0}")]
    RoundUnavailable(String),
    /// A frame with observations had no capture/observation timestamp.
    #[error("observation timestamp unavailable: {0}")]
    TimestampUnavailable(String),
    /// Local filesystem I/O error (message avoids local absolute paths).
    #[error("vision runtime I/O failed: {0}")]
    Io(String),
    /// Backend returned malformed/unexpected output.
    #[error("invalid vision backend output: {0}")]
    InvalidOutput(String),
    /// Observation batch validation/adaptation failed.
    #[error("invalid vision observation batch: {0}")]
    InvalidBatch(String),
}

impl VisionRuntimeError {
    /// Stable protocol error code for this failure.
    pub fn code(&self) -> &'static str {
        match self {
            VisionRuntimeError::Config(_) => "VISION_CONFIG_INVALID",
            VisionRuntimeError::Disabled => "VISION_NOT_CONFIGURED",
            VisionRuntimeError::BackendUnavailable(_) => "VISION_BACKEND_UNAVAILABLE",
            VisionRuntimeError::ModelPinMismatch(_) => "VISION_MODEL_PIN_MISMATCH",
            VisionRuntimeError::ProbeFailed(_) => "VISION_PROBE_FAILED",
            VisionRuntimeError::ExtractionFailed(_) => "VISION_EXTRACTION_FAILED",
            VisionRuntimeError::InvalidRequest(_) => "INVALID_REQUEST",
            VisionRuntimeError::FrameNotFound(_) => "FRAME_NOT_FOUND",
            VisionRuntimeError::SessionNotFound(_) => "SESSION_NOT_FOUND",
            VisionRuntimeError::RoundUnavailable(_) => "VISION_ROUND_UNAVAILABLE",
            VisionRuntimeError::TimestampUnavailable(_) => "VISION_TIMESTAMP_UNAVAILABLE",
            VisionRuntimeError::Io(_) => "VISION_IO_FAILED",
            VisionRuntimeError::InvalidOutput(_) => "VISION_OUTPUT_INVALID",
            VisionRuntimeError::InvalidBatch(_) => "VISION_BATCH_INVALID",
        }
    }
}

impl From<gegenschlag_core::vision::VisionError> for VisionRuntimeError {
    fn from(err: gegenschlag_core::vision::VisionError) -> Self {
        use gegenschlag_core::vision::VisionError;
        match err {
            VisionError::Disabled => VisionRuntimeError::Disabled,
            VisionError::InvalidConfig(msg) => VisionRuntimeError::Config(msg),
            VisionError::InvalidBatch(msg) => VisionRuntimeError::InvalidBatch(msg),
            VisionError::BackendUnavailable(msg) => VisionRuntimeError::BackendUnavailable(msg),
            VisionError::BackendFailed(msg) => VisionRuntimeError::ProbeFailed(msg),
            VisionError::NotImplemented(msg) => VisionRuntimeError::BackendUnavailable(msg),
        }
    }
}
