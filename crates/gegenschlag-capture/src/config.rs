//! Persisted capture configuration (`<dataDir>/capture.json`) and managed OBS
//! launch-plan/config provisioning helpers.
//!
//! OBS is always invoked as an external process (GPL-2.0 program, no linking).
//! This module never downloads OBS and never embeds/copies OBS binaries.

use crate::error::{CaptureError, CaptureResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fmt;
use std::path::{Path, PathBuf};

/// Capture config format tag.
pub const CAPTURE_CONFIG_FORMAT: u32 = 0;
/// Default local OBS WebSocket port (distinct from OBS's default 4455).
pub const DEFAULT_WEBSOCKET_PORT: u16 = 4460;
/// Expected OBS Studio target release.
pub const EXPECTED_OBS_VERSION: &str = "33.0.3";
/// Expected bundled obs-websocket version in OBS 33.0.3.
pub const EXPECTED_OBS_WEBSOCKET_VERSION: &str = "5.7.6";
/// Default timed capture interval (1 fps).
pub const DEFAULT_INTERVAL_MS: u64 = 1000;
/// Minimum allowed timed capture interval.
pub const MIN_INTERVAL_MS: u64 = 250;
/// Maximum allowed timed capture interval.
pub const MAX_INTERVAL_MS: u64 = 60_000;
/// Default image format (lightweight JPEG for state snapshots).
pub const DEFAULT_IMAGE_FORMAT: &str = "jpg";
/// Allowed image formats (OBS `GetSourceScreenshot` imageFormat values).
pub const ALLOWED_IMAGE_FORMATS: &[&str] = &["png", "jpg", "jpeg", "bmp"];
/// Default scaled screenshot width (0/None = full source resolution).
pub const DEFAULT_IMAGE_WIDTH: u32 = 1280;
/// Default image compression quality.
pub const DEFAULT_IMAGE_COMPRESSION_QUALITY: i32 = 80;
/// Default max retained frames per session.
pub const DEFAULT_MAX_FRAMES: usize = 300;
/// Default |frame time - GSI receive time| tolerance.
pub const DEFAULT_SKEW_TOLERANCE_MS: u64 = 250;
/// Default OBS WebSocket request timeout.
pub const DEFAULT_REQUEST_TIMEOUT_MS: u64 = 5_000;
/// Default OBS startup/connect timeout.
pub const DEFAULT_START_TIMEOUT_MS: u64 = 45_000;
/// Default private OBS profile name.
pub const DEFAULT_PROFILE_NAME: &str = "GegenschlagCapture";
/// Default private OBS scene collection name.
pub const DEFAULT_COLLECTION_NAME: &str = "GegenschlagCapture";
/// Default OBS scene name.
pub const DEFAULT_SCENE_NAME: &str = "GegenschlagCapture";
/// Default OBS source name.
pub const DEFAULT_SOURCE_NAME: &str = "GegenschlagDisplay";

/// Source kinds accepted as display-capture sources. Game/window capture
/// (and any hook/injection-based source) are intentionally rejected.
pub const DISPLAY_CAPTURE_KINDS: &[&str] = &[
    "monitor_capture",
    "xshm_input_v2",
    "xshm_input",
    "display_capture",
    "screen_capture",
    "pipewire-screen-capture-source",
];

/// Whether an OBS source kind is an allowed display-capture kind.
pub fn is_display_capture_kind(kind: &str) -> bool {
    DISPLAY_CAPTURE_KINDS.contains(&kind)
}

/// Host platform for launch-plan construction.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ObsTarget {
    /// Windows OBS (`bin/64bit/obs64.exe`, `--portable` isolated config).
    Windows,
    /// Linux OBS (XDG_CONFIG_HOME isolated config).
    Linux,
    /// macOS (managed launch not supported in this slice).
    MacOs,
}

impl ObsTarget {
    /// Target for the current compile target.
    pub fn host() -> Self {
        #[cfg(target_os = "windows")]
        {
            ObsTarget::Windows
        }
        #[cfg(target_os = "macos")]
        {
            ObsTarget::MacOs
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            ObsTarget::Linux
        }
        #[cfg(not(any(unix, windows)))]
        {
            ObsTarget::Linux
        }
    }

    /// Platform default display-capture source kind.
    pub fn default_display_capture_kind(self) -> &'static str {
        match self {
            ObsTarget::Windows => "monitor_capture",
            // OBS 32+/33 registers xshm_input_v2 as the current X11 display
            // capture kind; legacy xshm_input is obsolete and rejected by
            // obs-websocket CreateInput on current OBS packages.
            ObsTarget::Linux => "xshm_input_v2",
            ObsTarget::MacOs => "display_capture",
        }
    }
}

/// Platform default display-capture source kind for the host.
pub fn default_display_capture_kind() -> &'static str {
    ObsTarget::host().default_display_capture_kind()
}

/// How the sidecar connects to OBS.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum LaunchMode {
    /// Launch and manage a local OBS process with isolated/private config.
    #[default]
    Managed,
    /// Connect to an already-running OBS WebSocket server (dev/mock or
    /// user-managed dedicated OBS instance).
    Existing,
}

/// Persisted capture configuration.
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureConfig {
    /// Config format tag.
    #[serde(default)]
    pub format: u32,
    /// Managed OBS process vs existing WebSocket server.
    #[serde(default)]
    pub launch_mode: LaunchMode,
    /// Explicit path to OBS executable (managed mode); discovery is used if null.
    #[serde(default)]
    pub obs_executable: Option<PathBuf>,
    /// Local OBS WebSocket port (loopback connection only).
    #[serde(default = "default_port")]
    pub obs_web_socket_port: u16,
    /// OBS WebSocket password (write-only over protocol; never logged/returned).
    #[serde(default)]
    pub web_socket_password: String,
    /// Private OBS profile name.
    #[serde(default = "default_profile")]
    pub profile_name: String,
    /// Private OBS scene collection name.
    #[serde(default = "default_collection")]
    pub collection_name: String,
    /// OBS scene used for capture.
    #[serde(default = "default_scene")]
    pub scene_name: String,
    /// OBS display-capture source name.
    #[serde(default = "default_source")]
    pub source_name: String,
    /// Display-capture source kind; null = platform default.
    #[serde(default)]
    pub source_kind: Option<String>,
    /// Display/monitor index targeted.
    #[serde(default)]
    pub display_index: u32,
    /// Timed capture interval in ms.
    #[serde(default = "default_interval")]
    pub interval_ms: u64,
    /// Capture extra frames on GSI round/phase/bomb transitions.
    #[serde(default = "default_true")]
    pub capture_on_transitions: bool,
    /// OBS screenshot image format.
    #[serde(default = "default_format")]
    pub image_format: String,
    /// Optional scaled image width (`null` = full source resolution).
    #[serde(default = "default_image_width")]
    pub image_width: Option<u32>,
    /// Optional image compression quality `-1..=100`.
    #[serde(default = "default_image_quality")]
    pub image_compression_quality: Option<i32>,
    /// Max retained frames per session (oldest evicted first).
    #[serde(default = "default_max_frames")]
    pub max_frames: usize,
    /// Configurable explicit skew tolerance in ms.
    #[serde(default = "default_skew_tolerance")]
    pub skew_tolerance_ms: u64,
    /// Require clean-game preflight (refuse if HLAE appears active).
    #[serde(default = "default_true")]
    pub require_clean_game: bool,
    /// OBS WebSocket request timeout in ms.
    #[serde(default = "default_request_timeout")]
    pub request_timeout_ms: u64,
    /// OBS launch/connect timeout in ms.
    #[serde(default = "default_start_timeout")]
    pub start_timeout_ms: u64,
}

fn default_port() -> u16 {
    DEFAULT_WEBSOCKET_PORT
}
fn default_profile() -> String {
    DEFAULT_PROFILE_NAME.to_string()
}
fn default_collection() -> String {
    DEFAULT_COLLECTION_NAME.to_string()
}
fn default_scene() -> String {
    DEFAULT_SCENE_NAME.to_string()
}
fn default_source() -> String {
    DEFAULT_SOURCE_NAME.to_string()
}
fn default_interval() -> u64 {
    DEFAULT_INTERVAL_MS
}
fn default_true() -> bool {
    true
}
fn default_format() -> String {
    DEFAULT_IMAGE_FORMAT.to_string()
}
fn default_image_width() -> Option<u32> {
    Some(DEFAULT_IMAGE_WIDTH)
}
fn default_image_quality() -> Option<i32> {
    Some(DEFAULT_IMAGE_COMPRESSION_QUALITY)
}
fn default_max_frames() -> usize {
    DEFAULT_MAX_FRAMES
}
fn default_skew_tolerance() -> u64 {
    DEFAULT_SKEW_TOLERANCE_MS
}
fn default_request_timeout() -> u64 {
    DEFAULT_REQUEST_TIMEOUT_MS
}
fn default_start_timeout() -> u64 {
    DEFAULT_START_TIMEOUT_MS
}

/// Generate a fresh local OBS WebSocket password (32 hex chars).
pub fn generate_web_socket_password() -> String {
    let mut bytes = [0u8; 16];
    if getrandom::fill(&mut bytes).is_err() {
        // Extremely unlikely fallback; still non-empty/unique enough for local use.
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        bytes[..8].copy_from_slice(&now.to_le_bytes());
    }
    hex::encode(bytes)
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            format: CAPTURE_CONFIG_FORMAT,
            launch_mode: LaunchMode::Managed,
            obs_executable: None,
            obs_web_socket_port: DEFAULT_WEBSOCKET_PORT,
            web_socket_password: generate_web_socket_password(),
            profile_name: DEFAULT_PROFILE_NAME.to_string(),
            collection_name: DEFAULT_COLLECTION_NAME.to_string(),
            scene_name: DEFAULT_SCENE_NAME.to_string(),
            source_name: DEFAULT_SOURCE_NAME.to_string(),
            source_kind: None,
            display_index: 0,
            interval_ms: DEFAULT_INTERVAL_MS,
            capture_on_transitions: true,
            image_format: DEFAULT_IMAGE_FORMAT.to_string(),
            image_width: Some(DEFAULT_IMAGE_WIDTH),
            image_compression_quality: Some(DEFAULT_IMAGE_COMPRESSION_QUALITY),
            max_frames: DEFAULT_MAX_FRAMES,
            skew_tolerance_ms: DEFAULT_SKEW_TOLERANCE_MS,
            require_clean_game: true,
            request_timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS,
            start_timeout_ms: DEFAULT_START_TIMEOUT_MS,
        }
    }
}

impl fmt::Debug for CaptureConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureConfig")
            .field("format", &self.format)
            .field("launch_mode", &self.launch_mode)
            .field("obs_executable", &self.obs_executable)
            .field("obs_web_socket_port", &self.obs_web_socket_port)
            .field("web_socket_password", &"<redacted>")
            .field("profile_name", &self.profile_name)
            .field("collection_name", &self.collection_name)
            .field("scene_name", &self.scene_name)
            .field("source_name", &self.source_name)
            .field("source_kind", &self.source_kind)
            .field("display_index", &self.display_index)
            .field("interval_ms", &self.interval_ms)
            .field("capture_on_transitions", &self.capture_on_transitions)
            .field("image_format", &self.image_format)
            .field("image_width", &self.image_width)
            .field("image_compression_quality", &self.image_compression_quality)
            .field("max_frames", &self.max_frames)
            .field("skew_tolerance_ms", &self.skew_tolerance_ms)
            .field("require_clean_game", &self.require_clean_game)
            .field("request_timeout_ms", &self.request_timeout_ms)
            .field("start_timeout_ms", &self.start_timeout_ms)
            .finish()
    }
}

fn valid_obs_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == ' ')
        && !name.contains("..")
}

impl CaptureConfig {
    /// Path to `<dataDir>/capture.json`.
    pub fn config_path(data_dir: &Path) -> PathBuf {
        data_dir.join("capture.json")
    }

    /// Load config or create defaults; returns optional nonfatal warning text.
    pub fn load_or_create(data_dir: &Path) -> (Self, Option<String>) {
        let path = Self::config_path(data_dir);
        let mut warning = None;
        let mut config = if path.is_file() {
            match std::fs::read(&path) {
                Ok(bytes) => match serde_json::from_slice::<CaptureConfig>(&bytes) {
                    Ok(mut cfg) => {
                        cfg.format = CAPTURE_CONFIG_FORMAT;
                        cfg
                    }
                    Err(err) => {
                        warning = Some(format!("capture.json ignored, using defaults: {err}"));
                        CaptureConfig::default()
                    }
                },
                Err(err) => {
                    warning = Some(format!("capture.json unreadable, using defaults: {err}"));
                    CaptureConfig::default()
                }
            }
        } else {
            CaptureConfig::default()
        };
        if config.web_socket_password.is_empty() {
            config.web_socket_password = generate_web_socket_password();
        }
        if config.image_format.is_empty() {
            config.image_format = DEFAULT_IMAGE_FORMAT.to_string();
        }
        config.image_format = config.image_format.trim().to_ascii_lowercase();
        if config.validate().is_err() {
            let reason = config
                .validate()
                .err()
                .map(|e| e.to_string())
                .unwrap_or_default();
            if warning.is_none() {
                warning = Some(format!("capture.json invalid ({reason}), using defaults"));
            }
            config = CaptureConfig::default();
        }
        if let Err(err) = config.save(data_dir) {
            if warning.is_none() {
                warning = Some(format!("failed to persist capture.json: {err}"));
            }
        }
        (config, warning)
    }

    /// Validate config fields.
    pub fn validate(&self) -> CaptureResult<()> {
        if self.obs_web_socket_port == 0 {
            return Err(CaptureError::InvalidConfig(
                "obsWebSocketPort must be 1..65535".to_string(),
            ));
        }
        if self.web_socket_password.is_empty() || self.web_socket_password.len() > 256 {
            return Err(CaptureError::InvalidConfig(
                "webSocketPassword must be 1..=256 characters".to_string(),
            ));
        }
        for (field, value) in [
            ("profileName", &self.profile_name),
            ("collectionName", &self.collection_name),
            ("sceneName", &self.scene_name),
            ("sourceName", &self.source_name),
        ] {
            if !valid_obs_name(value) {
                return Err(CaptureError::InvalidConfig(format!(
                    "{field} must be 1..=64 chars of [A-Za-z0-9 _-] and must not contain '..'"
                )));
            }
        }
        if let Some(kind) = &self.source_kind {
            if !is_display_capture_kind(kind) {
                return Err(CaptureError::InvalidConfig(format!(
                    "sourceKind '{kind}' is not an allowed display capture kind; allowed: {}",
                    DISPLAY_CAPTURE_KINDS.join(", ")
                )));
            }
        }
        if self.display_index > 15 {
            return Err(CaptureError::InvalidConfig(
                "displayIndex must be 0..=15".to_string(),
            ));
        }
        if !(MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&self.interval_ms) {
            return Err(CaptureError::InvalidConfig(format!(
                "intervalMs must be {}..={}",
                MIN_INTERVAL_MS, MAX_INTERVAL_MS
            )));
        }
        let normalized = self.image_format.trim().to_ascii_lowercase();
        if !ALLOWED_IMAGE_FORMATS.contains(&normalized.as_str()) {
            return Err(CaptureError::InvalidConfig(format!(
                "imageFormat must be one of {}",
                ALLOWED_IMAGE_FORMATS.join(", ")
            )));
        }
        if let Some(width) = self.image_width {
            if !(8..=4096).contains(&width) {
                return Err(CaptureError::InvalidConfig(
                    "imageWidth must be 8..=4096 or null for full resolution".to_string(),
                ));
            }
        }
        if let Some(quality) = self.image_compression_quality {
            if !(-1..=100).contains(&quality) {
                return Err(CaptureError::InvalidConfig(
                    "imageCompressionQuality must be -1..=100".to_string(),
                ));
            }
        }
        if !(1..=10_000).contains(&self.max_frames) {
            return Err(CaptureError::InvalidConfig(
                "maxFrames must be 1..=10000".to_string(),
            ));
        }
        if self.skew_tolerance_ms > 60_000 {
            return Err(CaptureError::InvalidConfig(
                "skewToleranceMs must be 0..=60000".to_string(),
            ));
        }
        if !(500..=60_000).contains(&self.request_timeout_ms) {
            return Err(CaptureError::InvalidConfig(
                "requestTimeoutMs must be 500..=60000".to_string(),
            ));
        }
        if !(1_000..=120_000).contains(&self.start_timeout_ms) {
            return Err(CaptureError::InvalidConfig(
                "startTimeoutMs must be 1000..=120000".to_string(),
            ));
        }
        if self.launch_mode == LaunchMode::Managed
            && self.obs_executable.is_some()
            && self
                .obs_executable
                .as_ref()
                .map(|p| p.as_os_str().is_empty())
                .unwrap_or(false)
        {
            return Err(CaptureError::InvalidConfig(
                "obsExecutable must not be empty (use null to auto-discover)".to_string(),
            ));
        }
        Ok(())
    }

    /// Atomically persist config with owner-only permissions on Unix.
    pub fn save(&self, data_dir: &Path) -> CaptureResult<()> {
        let path = Self::config_path(data_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| {
            CaptureError::ObsConfigIo(format!("failed to serialize capture config: {e}"))
        })?;
        crate::store::atomic_write(&path, &bytes)
            .map_err(|e| CaptureError::ObsConfigIo(format!("write {}: {e}", path.display())))?;
        harden_private_permissions(&path);
        Ok(())
    }

    /// Non-secret summary for protocol/status (never includes the password).
    pub fn sanitized_summary(&self) -> Value {
        json!({
            "launchMode": self.launch_mode,
            "obsExecutable": self.obs_executable.as_ref().map(|p| p.to_string_lossy().to_string()),
            "obsWebSocketPort": self.obs_web_socket_port,
            "webSocketPasswordConfigured": !self.web_socket_password.is_empty(),
            "profileName": self.profile_name,
            "collectionName": self.collection_name,
            "sceneName": self.scene_name,
            "sourceName": self.source_name,
            "sourceKind": self.source_kind,
            "displayIndex": self.display_index,
            "intervalMs": self.interval_ms,
            "captureOnTransitions": self.capture_on_transitions,
            "imageFormat": self.image_format.to_ascii_lowercase(),
            "imageWidth": self.image_width,
            "imageCompressionQuality": self.image_compression_quality,
            "maxFrames": self.max_frames,
            "skewToleranceMs": self.skew_tolerance_ms,
            "requireCleanGame": self.require_clean_game,
            "requestTimeoutMs": self.request_timeout_ms,
            "startTimeoutMs": self.start_timeout_ms,
        })
    }

    /// Effective source kind for this config/platform.
    pub fn effective_source_kind(&self, target: ObsTarget) -> String {
        self.source_kind
            .clone()
            .unwrap_or_else(|| target.default_display_capture_kind().to_string())
    }
}

/// Restrict local secret-bearing config to the owning user (0600 on Unix).
pub fn harden_private_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// OBS module config JSON for obs-websocket (server enabled, port/password).
pub fn websocket_config_json(config: &CaptureConfig) -> Value {
    json!({
        "first_load": false,
        "server_enabled": true,
        "server_port": config.obs_web_socket_port,
        "alerts_enabled": false,
        "auth_required": true,
        "server_password": config.web_socket_password,
    })
}

/// Minimal isolated OBS `user.ini` selecting our private profile/collection.
pub fn render_user_ini(config: &CaptureConfig) -> String {
    format!(
        "[General]\nFirstRun=true\n\n[Basic]\nProfile={}\nSceneCollection={}\n\n[BasicWindow]\nSysTrayEnabled=true\nSysTrayWhenStarted=true\n",
        config.profile_name, config.collection_name
    )
}

/// Concrete launch plan for a managed OBS process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObsLaunchPlan {
    /// Target platform used to build the plan.
    pub target: ObsTarget,
    /// OBS executable path.
    pub executable: PathBuf,
    /// Arguments passed to OBS (never includes the WebSocket password).
    pub args: Vec<String>,
    /// Extra environment variables (e.g. isolated `XDG_CONFIG_HOME`).
    pub env: Vec<(String, String)>,
    /// Working directory (OBS exe dir; required for Windows portable path).
    pub working_dir: PathBuf,
    /// OBS app config root (parent of `obs-studio/`).
    pub config_root: PathBuf,
    /// OBS app config dir (`.../obs-studio`).
    pub app_config_dir: PathBuf,
    /// obs-websocket plugin config path.
    pub websocket_config_path: PathBuf,
    /// OBS user.ini path.
    pub user_ini_path: PathBuf,
    /// OBS WebSocket port.
    pub websocket_port: u16,
}

/// Build a launch plan for a given target/platform and explicit executable.
///
/// Pure/testable: no filesystem mutation. `prepare_managed_config` writes the
/// isolated config files described by this plan.
pub fn build_launch_plan_for(
    target: ObsTarget,
    config: &CaptureConfig,
    data_dir: &Path,
    executable: &Path,
) -> CaptureResult<ObsLaunchPlan> {
    config.validate()?;
    let port = config.obs_web_socket_port.to_string();
    let exe_dir = executable
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| data_dir.to_path_buf());
    let (args, env, working_dir, config_root) = match target {
        ObsTarget::Windows => {
            // Portable mode is compiled in on Windows; BASE_PATH="..\..", config path
            // resolves to <obsRoot>/config/obs-studio when cwd is <obsRoot>/bin/64bit.
            let obs_root = exe_dir
                .parent()
                .and_then(|bin| bin.parent())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| exe_dir.clone());
            let config_root = obs_root.join("config");
            let args = vec![
                "--portable".to_string(),
                "--multi".to_string(),
                "--minimize-to-tray".to_string(),
                "--disable-missing-files-check".to_string(),
                "--disable-updater".to_string(),
                "--websocket_port".to_string(),
                port,
                "--websocket_ipv4_only".to_string(),
            ];
            (args, Vec::new(), exe_dir.clone(), config_root)
        }
        ObsTarget::Linux => {
            let config_root = data_dir.join("obs").join("config");
            let env = vec![(
                "XDG_CONFIG_HOME".to_string(),
                config_root.to_string_lossy().to_string(),
            )];
            let args = vec![
                "--multi".to_string(),
                "--minimize-to-tray".to_string(),
                "--disable-missing-files-check".to_string(),
                "--disable-updater".to_string(),
                "--websocket_port".to_string(),
                port,
                "--websocket_ipv4_only".to_string(),
            ];
            (args, env, exe_dir.clone(), config_root)
        }
        ObsTarget::MacOs => {
            return Err(CaptureError::UnsupportedPlatform(
                "managed OBS launch with isolated config is not supported on macOS in this slice; use launchMode 'existing' with a dedicated display-capture OBS instance".to_string(),
            ));
        }
    };
    let app_config_dir = config_root.join("obs-studio");
    let websocket_config_path = app_config_dir
        .join("plugin_config")
        .join("obs-websocket")
        .join("config.json");
    let user_ini_path = app_config_dir.join("user.ini");
    Ok(ObsLaunchPlan {
        target,
        executable: executable.to_path_buf(),
        args,
        env,
        working_dir,
        config_root,
        app_config_dir,
        websocket_config_path,
        user_ini_path,
        websocket_port: config.obs_web_socket_port,
    })
}

/// Build a managed launch plan for the host platform, resolving the executable.
pub fn build_host_launch_plan(
    config: &CaptureConfig,
    data_dir: &Path,
) -> CaptureResult<ObsLaunchPlan> {
    let target = ObsTarget::host();
    let executable = resolve_obs_executable(config, data_dir, target).ok_or_else(|| {
        CaptureError::ObsExecutableNotFound(format!(
            "configure obsExecutable or set GEGENSCHLAG_OBS_EXE; expected OBS Studio {}",
            EXPECTED_OBS_VERSION
        ))
    })?;
    build_launch_plan_for(target, config, data_dir, &executable)
}

/// Best-effort OBS executable discovery (no downloads).
pub fn resolve_obs_executable(
    config: &CaptureConfig,
    data_dir: &Path,
    target: ObsTarget,
) -> Option<PathBuf> {
    if let Some(exe) = &config.obs_executable {
        if !exe.as_os_str().is_empty() && exe.is_file() {
            return Some(exe.clone());
        }
    }
    if let Ok(env_exe) = std::env::var("GEGENSCHLAG_OBS_EXE") {
        let path = PathBuf::from(env_exe.trim());
        if !env_exe.trim().is_empty() && path.is_file() {
            return Some(path);
        }
    }
    match target {
        ObsTarget::Windows => {
            let mut candidates = Vec::new();
            if let Ok(pf) = std::env::var("ProgramFiles") {
                candidates.push(
                    PathBuf::from(pf)
                        .join("obs-studio")
                        .join("bin")
                        .join("64bit")
                        .join("obs64.exe"),
                );
            }
            if let Ok(pf86) = std::env::var("ProgramFiles(x86)") {
                candidates.push(
                    PathBuf::from(pf86)
                        .join("obs-studio")
                        .join("bin")
                        .join("64bit")
                        .join("obs64.exe"),
                );
            }
            candidates.push(
                data_dir
                    .join("obs")
                    .join("bin")
                    .join("64bit")
                    .join("obs64.exe"),
            );
            candidates.into_iter().find(|p| p.is_file())
        }
        ObsTarget::Linux | ObsTarget::MacOs => {
            let mut candidates = vec![
                data_dir.join("obs").join("bin").join("obs"),
                PathBuf::from("/usr/local/bin/obs"),
                PathBuf::from("/usr/bin/obs"),
            ];
            if let Ok(path_env) = std::env::var("PATH") {
                for dir in std::env::split_paths(&path_env) {
                    candidates.push(dir.join("obs"));
                }
            }
            candidates.into_iter().find(|p| p.is_file())
        }
    }
}

/// Write isolated managed OBS config files (user.ini + obs-websocket config).
/// Returns the launch plan including resolved paths.
pub fn prepare_managed_config(
    config: &CaptureConfig,
    data_dir: &Path,
) -> CaptureResult<ObsLaunchPlan> {
    let plan = build_host_launch_plan(config, data_dir)?;
    prepare_managed_config_for_plan(config, &plan)?;
    Ok(plan)
}

/// Write isolated config files for an explicit plan (used by tests/cross-target).
pub fn prepare_managed_config_for_plan(
    config: &CaptureConfig,
    plan: &ObsLaunchPlan,
) -> CaptureResult<()> {
    std::fs::create_dir_all(plan.app_config_dir.join("basic").join("profiles"))
        .map_err(|e| CaptureError::ObsConfigIo(format!("create profile dir: {e}")))?;
    std::fs::create_dir_all(plan.app_config_dir.join("basic").join("scenes"))
        .map_err(|e| CaptureError::ObsConfigIo(format!("create scenes dir: {e}")))?;
    if let Some(parent) = plan.websocket_config_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| CaptureError::ObsConfigIo(format!("create websocket config dir: {e}")))?;
    }
    if !plan.user_ini_path.is_file() {
        crate::store::atomic_write(&plan.user_ini_path, render_user_ini(config).as_bytes())
            .map_err(|e| CaptureError::ObsConfigIo(format!("write user.ini: {e}")))?;
    }
    let ws_bytes = serde_json::to_vec_pretty(&websocket_config_json(config))
        .map_err(|e| CaptureError::ObsConfigIo(format!("serialize websocket config: {e}")))?;
    crate::store::atomic_write(&plan.websocket_config_path, &ws_bytes)
        .map_err(|e| CaptureError::ObsConfigIo(format!("write websocket config: {e}")))?;
    harden_private_permissions(&plan.websocket_config_path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_validate_and_redact_password() {
        let config = CaptureConfig::default();
        config.validate().unwrap();
        assert_eq!(config.launch_mode, LaunchMode::Managed);
        assert_eq!(config.obs_web_socket_port, 4460);
        assert_eq!(config.interval_ms, 1000);
        assert_eq!(config.image_format, "jpg");
        assert_eq!(config.max_frames, 300);
        assert_eq!(config.skew_tolerance_ms, 250);
        assert!(config.require_clean_game);
        assert!(config.capture_on_transitions);
        assert_eq!(config.web_socket_password.len(), 32);
        let debug = format!("{config:?}");
        assert!(!debug.contains(&config.web_socket_password));
        assert!(debug.contains("<redacted>"));
        let summary = config.sanitized_summary().to_string();
        assert!(!summary.contains(&config.web_socket_password));
        assert_eq!(summary.matches("webSocketPasswordConfigured").count(), 1);
        assert_eq!(
            config.effective_source_kind(ObsTarget::Windows),
            "monitor_capture"
        );
        assert_eq!(
            config.effective_source_kind(ObsTarget::Linux),
            "xshm_input_v2"
        );
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn validation_rejects_unsafe_or_out_of_range_values() {
        let mut config = CaptureConfig::default();
        config.source_kind = Some("game_capture".to_string());
        assert!(matches!(
            config.validate(),
            Err(CaptureError::InvalidConfig(_))
        ));
        config.source_kind = Some("window_capture".to_string());
        assert!(config.validate().is_err());
        config.source_kind = None;

        config.interval_ms = 100;
        assert!(config.validate().is_err());
        config.interval_ms = 1000;

        config.image_format = "gif".to_string();
        assert!(config.validate().is_err());
        config.image_format = "png".to_string();
        config.validate().unwrap();

        config.profile_name = "../escape".to_string();
        assert!(config.validate().is_err());
        config.profile_name = DEFAULT_PROFILE_NAME.to_string();

        config.obs_web_socket_port = 0;
        assert!(config.validate().is_err());
    }

    #[test]
    fn config_round_trips_and_creates_password_and_private_permissions() {
        let tmp = tempfile::tempdir().unwrap();
        let (config, warning) = CaptureConfig::load_or_create(tmp.path());
        assert!(warning.is_none(), "unexpected warning: {warning:?}");
        assert_eq!(config.web_socket_password.len(), 32);
        let path = CaptureConfig::config_path(tmp.path());
        assert!(path.is_file());
        let loaded = CaptureConfig::load_or_create(tmp.path()).0;
        assert_eq!(loaded, config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn corrupt_config_falls_back_with_warning() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(CaptureConfig::config_path(tmp.path()), "{not-json").unwrap();
        let (config, warning) = CaptureConfig::load_or_create(tmp.path());
        assert!(warning.unwrap().contains("capture.json ignored"));
        assert_eq!(config.interval_ms, DEFAULT_INTERVAL_MS);
        let parsed: CaptureConfig =
            serde_json::from_slice(&std::fs::read(CaptureConfig::config_path(tmp.path())).unwrap())
                .unwrap();
        assert_eq!(parsed, config);
    }

    #[test]
    fn launch_plans_isolate_config_and_never_put_password_in_args_or_env() {
        let tmp = tempfile::tempdir().unwrap();
        let config = CaptureConfig {
            web_socket_password: "secret-password-value".to_string(),
            ..CaptureConfig::default()
        };
        assert_eq!(config.web_socket_password.len(), 21);

        let linux_exe = Path::new("/opt/obs/bin/obs");
        let plan = build_launch_plan_for(ObsTarget::Linux, &config, tmp.path(), linux_exe).unwrap();
        assert_eq!(plan.executable, linux_exe);
        assert_eq!(plan.working_dir, Path::new("/opt/obs/bin"));
        assert_eq!(plan.config_root, tmp.path().join("obs/config"));
        assert_eq!(
            plan.app_config_dir,
            tmp.path().join("obs/config/obs-studio")
        );
        assert_eq!(
            plan.websocket_config_path,
            tmp.path()
                .join("obs/config/obs-studio/plugin_config/obs-websocket/config.json")
        );
        assert!(plan.env.contains(&(
            "XDG_CONFIG_HOME".to_string(),
            plan.config_root.to_string_lossy().to_string()
        )));
        assert!(plan.args.contains(&"--minimize-to-tray".to_string()));
        assert!(plan.args.contains(&"--websocket_ipv4_only".to_string()));
        assert!(!plan.args.contains(&"--safe-mode".to_string()));
        assert!(plan
            .args
            .iter()
            .all(|a| !a.contains(&config.web_socket_password)));
        assert!(plan
            .env
            .iter()
            .all(|(_, v)| !v.contains(&config.web_socket_password)));

        let win_exe = Path::new("C:/Program Files/obs-studio/bin/64bit/obs64.exe");
        let win_plan =
            build_launch_plan_for(ObsTarget::Windows, &config, tmp.path(), win_exe).unwrap();
        assert_eq!(
            win_plan.working_dir,
            Path::new("C:/Program Files/obs-studio/bin/64bit")
        );
        assert_eq!(
            win_plan.config_root,
            Path::new("C:/Program Files/obs-studio/config")
        );
        assert!(win_plan.args.contains(&"--portable".to_string()));
        assert!(win_plan.args.contains(&"--minimize-to-tray".to_string()));
        assert!(win_plan
            .args
            .iter()
            .all(|a| !a.contains(&config.web_socket_password)));
        assert!(win_plan.env.is_empty());

        assert!(matches!(
            build_launch_plan_for(
                ObsTarget::MacOs,
                &config,
                tmp.path(),
                Path::new("/Applications/OBS.app/Contents/MacOS/OBS")
            ),
            Err(CaptureError::UnsupportedPlatform(_))
        ));
    }

    #[test]
    fn managed_config_files_are_written_for_linux_plan() {
        let tmp = tempfile::tempdir().unwrap();
        let config = CaptureConfig::default();
        let exe = tmp.path().join("fake-obs");
        std::fs::write(&exe, b"fake").unwrap();
        let plan = build_launch_plan_for(ObsTarget::Linux, &config, tmp.path(), &exe).unwrap();
        prepare_managed_config_for_plan(&config, &plan).unwrap();
        let user_ini = std::fs::read_to_string(&plan.user_ini_path).unwrap();
        assert!(user_ini.contains("Profile=GegenschlagCapture"));
        assert!(user_ini.contains("SceneCollection=GegenschlagCapture"));
        assert!(user_ini.contains("FirstRun=true"));
        assert!(plan.user_ini_path.is_file());
        let ws_text = std::fs::read_to_string(&plan.websocket_config_path).unwrap();
        let ws: Value = serde_json::from_str(&ws_text).unwrap();
        assert_eq!(ws["server_enabled"], true);
        assert_eq!(ws["auth_required"], true);
        assert_eq!(ws["alerts_enabled"], false);
        assert_eq!(ws["first_load"], false);
        assert_eq!(ws["server_port"], 4460);
        assert_eq!(ws["server_password"], config.web_socket_password);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&plan.websocket_config_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    #[test]
    fn websocket_config_contains_password_only_in_local_file() {
        let config = CaptureConfig {
            web_socket_password: "local-only-secret".to_string(),
            ..CaptureConfig::default()
        };
        let ws = websocket_config_json(&config).to_string();
        assert!(ws.contains("local-only-secret"));
        let summary = config.sanitized_summary().to_string();
        assert!(!summary.contains("local-only-secret"));
    }
}
