//! Error types and stable protocol error codes for the capture subsystem.

use crate::guard::GuardReport;
use serde_json::{json, Value};

/// Capture subsystem errors mapped to stable protocol error codes.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    /// Capture configuration is invalid.
    #[error("invalid capture config: {0}")]
    InvalidConfig(String),
    /// Best-effort clean-game preflight detected HLAE.
    #[error("HLAE appears to be running/injecting; refusing clean OBS display capture")]
    HlaeDetected(Box<GuardReport>),
    /// Managed OBS executable could not be resolved.
    #[error("OBS executable not found: {0}")]
    ObsExecutableNotFound(String),
    /// Managed OBS config files could not be prepared.
    #[error("failed to prepare isolated OBS config: {0}")]
    ObsConfigIo(String),
    /// OBS process could not be launched.
    #[error("failed to launch OBS: {0}")]
    ObsLaunchFailed(String),
    /// OBS WebSocket connection failed.
    #[error("failed to connect to OBS WebSocket: {0}")]
    ObsConnectFailed(String),
    /// OBS WebSocket authentication failed.
    #[error("OBS WebSocket authentication failed: {0}")]
    ObsAuthFailed(String),
    /// OBS WebSocket protocol error.
    #[error("OBS WebSocket protocol error: {0}")]
    ObsProtocol(String),
    /// OBS rejected a request.
    #[error("OBS request {request} failed (code {code}): {comment}")]
    ObsRequestFailed {
        /// Request type.
        request: String,
        /// obs-websocket request status code.
        code: i64,
        /// Optional comment.
        comment: String,
    },
    /// Existing/created OBS source is not an allowed display-capture source.
    #[error("refusing non-display capture source '{name}' (kind '{kind}')")]
    UnsafeSource {
        /// Source name.
        name: String,
        /// Source kind.
        kind: String,
    },
    /// Requested display/monitor index was not found.
    #[error("display not found: {0}")]
    DisplayNotFound(String),
    /// Requested image format is not supported by OBS.
    #[error("unsupported image format: {0}")]
    UnsupportedFormat(String),
    /// Configured/requested display-capture source kind is not available in OBS.
    #[error("OBS does not support display source kind '{kind}' (available display kinds: {available:?})")]
    SourceKindUnsupported {
        /// Requested kind.
        kind: String,
        /// Available display-capture kinds reported by OBS.
        available: Vec<String>,
    },
    /// Platform/launch mode is not supported.
    #[error("unsupported platform/mode: {0}")]
    UnsupportedPlatform(String),
    /// Capture is not running/connected.
    #[error("capture is not running")]
    NotRunning,
    /// No active GSI session exists for frame storage.
    #[error("no active GSI session")]
    NoActiveSession,
    /// Screenshot request/decode failed.
    #[error("screenshot failed: {0}")]
    ScreenshotFailed(String),
    /// Captured image bytes could not be interpreted.
    #[error("invalid captured image: {0}")]
    ImageInvalid(String),
    /// Frame manifest/store failure.
    #[error("capture store error: {0}")]
    Store(String),
    /// Requested frame was not found.
    #[error("frame not found: {0}")]
    FrameNotFound(String),
    /// Frame file was missing/unreadable.
    #[error("frame file error: {0}")]
    FrameFile(String),
    /// Underlying I/O error.
    #[error("capture I/O error: {0}")]
    Io(#[from] std::io::Error),
}

impl CaptureError {
    /// Stable protocol error code.
    pub fn code(&self) -> &'static str {
        match self {
            CaptureError::InvalidConfig(_) => "CAPTURE_CONFIG_INVALID",
            CaptureError::HlaeDetected(_) => "CAPTURE_HLAE_DETECTED",
            CaptureError::ObsExecutableNotFound(_) => "CAPTURE_OBS_NOT_FOUND",
            CaptureError::ObsConfigIo(_) => "CAPTURE_OBS_CONFIG_FAILED",
            CaptureError::ObsLaunchFailed(_) => "CAPTURE_OBS_LAUNCH_FAILED",
            CaptureError::ObsConnectFailed(_) => "CAPTURE_OBS_CONNECT_FAILED",
            CaptureError::ObsAuthFailed(_) => "CAPTURE_OBS_AUTH_FAILED",
            CaptureError::ObsProtocol(_) => "CAPTURE_OBS_PROTOCOL_ERROR",
            CaptureError::ObsRequestFailed { .. } => "CAPTURE_OBS_REQUEST_FAILED",
            CaptureError::UnsafeSource { .. } => "CAPTURE_UNSAFE_SOURCE",
            CaptureError::DisplayNotFound(_) => "CAPTURE_DISPLAY_NOT_FOUND",
            CaptureError::UnsupportedFormat(_) => "CAPTURE_FORMAT_UNSUPPORTED",
            CaptureError::SourceKindUnsupported { .. } => "CAPTURE_SOURCE_KIND_UNSUPPORTED",
            CaptureError::UnsupportedPlatform(_) => "CAPTURE_PLATFORM_UNSUPPORTED",
            CaptureError::NotRunning => "CAPTURE_NOT_RUNNING",
            CaptureError::NoActiveSession => "NO_ACTIVE_SESSION",
            CaptureError::ScreenshotFailed(_) => "CAPTURE_SCREENSHOT_FAILED",
            CaptureError::ImageInvalid(_) => "CAPTURE_IMAGE_INVALID",
            CaptureError::Store(_) => "CAPTURE_STORE_FAILED",
            CaptureError::FrameNotFound(_) => "FRAME_NOT_FOUND",
            CaptureError::FrameFile(_) => "FRAME_FILE_MISSING",
            CaptureError::Io(_) => "CAPTURE_IO_FAILED",
        }
    }

    /// Optional protocol error details (never contains secrets/passwords).
    pub fn details(&self) -> Option<Value> {
        match self {
            CaptureError::HlaeDetected(report) => Some(json!({
                "guard": report,
            })),
            CaptureError::UnsafeSource { name, kind } => Some(json!({
                "sourceName": name,
                "sourceKind": kind,
                "allowedDisplayCaptureKinds": crate::config::DISPLAY_CAPTURE_KINDS,
            })),
            CaptureError::UnsupportedFormat(format) => Some(json!({"format": format})),
            CaptureError::SourceKindUnsupported { kind, available } => Some(json!({
                "kind": kind,
                "availableDisplayKinds": available,
                "allowedDisplayCaptureKinds": crate::config::DISPLAY_CAPTURE_KINDS,
            })),
            CaptureError::ObsRequestFailed {
                request,
                code,
                comment,
            } => Some(json!({"request": request, "code": code, "comment": comment})),
            CaptureError::FrameNotFound(id) => Some(json!({"frameId": id})),
            _ => None,
        }
    }
}

/// Result alias.
pub type CaptureResult<T> = Result<T, CaptureError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_error_codes_are_stable() {
        assert_eq!(
            CaptureError::InvalidConfig("x".into()).code(),
            "CAPTURE_CONFIG_INVALID"
        );
        assert_eq!(
            CaptureError::UnsafeSource {
                name: "s".into(),
                kind: "game_capture".into()
            }
            .code(),
            "CAPTURE_UNSAFE_SOURCE"
        );
        assert_eq!(CaptureError::NoActiveSession.code(), "NO_ACTIVE_SESSION");
        assert_eq!(
            CaptureError::FrameNotFound("1".into()).code(),
            "FRAME_NOT_FOUND"
        );
        let report = crate::guard::evaluate_guard(
            true,
            &[crate::guard::ProcessInfo {
                pid: 1,
                name: "HLAE.exe".into(),
                cmdline: None,
                modules: vec![],
            }],
            "test",
            vec![],
        );
        let err = CaptureError::HlaeDetected(Box::new(report));
        assert_eq!(err.code(), "CAPTURE_HLAE_DETECTED");
        let details = err.details().unwrap();
        assert_eq!(details["guard"]["hlaeDetected"], true);
    }
}
