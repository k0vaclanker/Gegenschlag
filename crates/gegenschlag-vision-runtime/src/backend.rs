//! OCR/extraction backends: external `ocr-probe` + `gegenschlag-vision` CLI
//! subprocess adapters and a pure-core extraction backend for tests/library use.

use crate::config::{
    ModelTier, VisionRuntimeConfig, VISION_BACKEND_EXTERNAL, VISION_PROVIDER_LOCAL,
};
use crate::error::VisionRuntimeError;
use crate::identity::load_roster;
use gegenschlag_core::identity::IdentityResolver;
use gegenschlag_core::vision::killfeed::{extract_killfeed, KillfeedConfig};
use gegenschlag_core::vision::layout::RoiProfile;
use gegenschlag_core::vision::ocr::OcrToken;
use gegenschlag_core::vision::runtime::{
    FrameSelectionPolicy, OcrBackend, OcrBackendInfo, OcrRequest, OcrResponse, OcrRunMetrics,
    VisionExtractionBackend, VisionExtractionOutput, VisionExtractionRequest, VisionRoiTarget,
};
use gegenschlag_core::vision::scoreboard::{extract_scoreboard_with_resolver, ScoreboardConfig};
use gegenschlag_core::vision::{VisionCapabilities, VisionError, VisionObservation};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Resolved model artifact paths for a tier.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelPaths {
    /// Detector `.mnn` path.
    pub det: PathBuf,
    /// Recognizer `.mnn` path.
    pub rec: PathBuf,
    /// Charset `.txt` path.
    pub charset: PathBuf,
}

impl ModelPaths {
    /// Resolve conventional pinned file names under `models_dir`.
    pub fn for_tier(models_dir: &Path, tier: ModelTier) -> Self {
        let files = tier.files();
        Self {
            det: models_dir.join(files.det),
            rec: models_dir.join(files.rec),
            charset: models_dir.join(files.charset),
        }
    }

    /// Whether all three local artifacts exist as files.
    pub fn all_present(&self) -> bool {
        self.det.is_file() && self.rec.is_file() && self.charset.is_file()
    }
}

#[derive(Clone, Debug, Deserialize)]
struct PinEntry {
    path: String,
    size: u64,
    sha256: String,
}

#[derive(Clone, Debug, Deserialize)]
struct PinFile {
    models: BTreeMap<String, BTreeMap<String, PinEntry>>,
}

fn sha256_file(path: &Path) -> Result<(u64, String), VisionRuntimeError> {
    let mut file = fs::File::open(path).map_err(|_| {
        VisionRuntimeError::BackendUnavailable("model artifact could not be opened".to_string())
    })?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut size = 0u64;
    loop {
        let read = file.read(&mut buf).map_err(|_| {
            VisionRuntimeError::BackendUnavailable("model artifact read failed".to_string())
        })?;
        if read == 0 {
            break;
        }
        size += read as u64;
        hasher.update(&buf[..read]);
    }
    Ok((size, hex::encode(hasher.finalize())))
}

/// Verify model artifact sizes/SHA-256 against a pinned `MODEL_PINS.json` file.
pub fn verify_model_pins(
    pins_path: &Path,
    models_dir: &Path,
    tier: ModelTier,
) -> Result<(), VisionRuntimeError> {
    let text = fs::read_to_string(pins_path).map_err(|_| {
        VisionRuntimeError::BackendUnavailable(
            "configured model pins file is unavailable".to_string(),
        )
    })?;
    let pins: PinFile = serde_json::from_str(&text).map_err(|err| {
        VisionRuntimeError::InvalidOutput(format!("model pins JSON is invalid: {err}"))
    })?;
    let tier_pins = pins.models.get(tier.as_str()).ok_or_else(|| {
        VisionRuntimeError::ModelPinMismatch(format!(
            "model pins do not contain tier {}",
            tier.as_str()
        ))
    })?;
    for kind in ["det", "rec", "charset"] {
        let entry = tier_pins.get(kind).ok_or_else(|| {
            VisionRuntimeError::ModelPinMismatch(format!(
                "model pins are missing {kind} for tier {}",
                tier.as_str()
            ))
        })?;
        let filename = Path::new(&entry.path)
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| {
                VisionRuntimeError::ModelPinMismatch(format!(
                    "model pins have an invalid {kind} path"
                ))
            })?;
        let path = models_dir.join(filename);
        let (size, sha) = sha256_file(&path).map_err(|_| {
            VisionRuntimeError::BackendUnavailable(format!(
                "model artifact {filename} is unavailable"
            ))
        })?;
        if size != entry.size || !sha.eq_ignore_ascii_case(&entry.sha256) {
            return Err(VisionRuntimeError::ModelPinMismatch(format!(
                "model artifact {filename} does not match the pinned size/SHA-256"
            )));
        }
    }
    Ok(())
}

/// Load the configured layout profile or the built-in default.
pub fn load_layout_profile(config: &VisionRuntimeConfig) -> Result<RoiProfile, VisionRuntimeError> {
    match &config.layout_profile_path {
        None => Ok(RoiProfile::cs2_default()),
        Some(path) => {
            let text = fs::read_to_string(path).map_err(|_| {
                VisionRuntimeError::BackendUnavailable(
                    "configured layout profile file is unavailable".to_string(),
                )
            })?;
            let profile: RoiProfile = serde_json::from_str(&text).map_err(|err| {
                VisionRuntimeError::Config(format!("invalid layout profile JSON: {err}"))
            })?;
            profile.validate().map_err(|err| {
                VisionRuntimeError::Config(format!("invalid layout profile: {err}"))
            })?;
            Ok(profile)
        }
    }
}

/// Non-path backend availability checks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VisionStatusChecks {
    /// Probe executable exists.
    pub probe_available: bool,
    /// Vision CLI executable exists.
    pub vision_cli_available: bool,
    /// All model/charset files exist.
    pub models_available: bool,
    /// Model pins path was configured.
    pub model_pins_configured: bool,
    /// Configured model pins file exists.
    pub model_pins_file_available: bool,
    /// Layout profile (default or configured file) is usable.
    pub layout_profile_available: bool,
    /// Roster path was configured.
    pub roster_configured: bool,
    /// Configured roster file is usable (true when not configured).
    pub roster_available: bool,
}

/// Sanitized local vision provider status/check result (no paths/secrets).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionRuntimeStatus {
    /// Provider ready for explicit analyze calls.
    pub available: bool,
    /// Provider label (`stub` when disabled).
    pub provider: String,
    /// Capability labels (empty when unavailable).
    pub capabilities: Vec<String>,
    /// Provider enabled in config.
    pub enabled: bool,
    /// Backend label.
    pub backend: String,
    /// Model tier label.
    pub model_tier: String,
    /// Model version label.
    pub model_version: String,
    /// Loaded/selected layout profile id.
    pub layout_profile: String,
    /// OCR thread budget.
    pub threads: u32,
    /// Probe minimum confidence.
    pub min_probe_confidence: f32,
    /// Observation minimum confidence.
    pub min_observation_confidence: f32,
    /// Cross-frame dedup window.
    pub dedup_window_ms: u64,
    /// Individual availability checks.
    pub checks: VisionStatusChecks,
    /// Pin verification state (`not_configured`/`unverified`/`verified`/`failed`).
    pub pin_verification: String,
    /// Nonfatal sanitized warnings.
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug)]
struct ResolvedBackend {
    probe: PathBuf,
    vision_cli: PathBuf,
    models: ModelPaths,
    roster_path: Option<PathBuf>,
}

#[derive(Clone, Debug)]
struct BackendCheck {
    status: VisionRuntimeStatus,
    resolved: Option<ResolvedBackend>,
    pin_error: Option<VisionRuntimeError>,
}

fn status_stub_value() -> Value {
    json!({"available": false, "provider": "stub", "capabilities": []})
}

fn check_backend(
    config: &VisionRuntimeConfig,
    verify_pins: bool,
) -> Result<BackendCheck, VisionRuntimeError> {
    config.validate()?;
    if !config.enabled {
        return Ok(BackendCheck {
            status: VisionRuntimeStatus {
                available: false,
                provider: "stub".to_string(),
                capabilities: Vec::new(),
                enabled: false,
                backend: VISION_BACKEND_EXTERNAL.to_string(),
                model_tier: config.model_tier.as_str().to_string(),
                model_version: config.model_tier.model_version(),
                layout_profile: RoiProfile::cs2_default().id,
                threads: config.threads,
                min_probe_confidence: config.min_probe_confidence,
                min_observation_confidence: config.filters.min_confidence,
                dedup_window_ms: config.filters.dedup_window_ms,
                checks: VisionStatusChecks {
                    probe_available: false,
                    vision_cli_available: false,
                    models_available: false,
                    model_pins_configured: config.model_pins_path.is_some(),
                    model_pins_file_available: false,
                    layout_profile_available: true,
                    roster_configured: config.roster_path.is_some(),
                    roster_available: true,
                },
                pin_verification: if config.model_pins_path.is_some() {
                    "unverified".to_string()
                } else {
                    "not_configured".to_string()
                },
                warnings: Vec::new(),
            },
            resolved: None,
            pin_error: None,
        });
    }

    let mut warnings = Vec::new();
    let probe_available = config
        .probe_executable
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false);
    if !probe_available {
        warnings.push("VISION_PROBE_UNAVAILABLE: OCR probe executable is unavailable".to_string());
    }
    let vision_cli_available = config
        .vision_cli_executable
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false);
    if !vision_cli_available {
        warnings.push("VISION_CLI_UNAVAILABLE: vision CLI executable is unavailable".to_string());
    }
    let models_dir = config.models_dir.as_deref();
    let model_paths = models_dir.map(|dir| ModelPaths::for_tier(dir, config.model_tier));
    let models_available = model_paths
        .as_ref()
        .map(|m| m.all_present())
        .unwrap_or(false);
    if !models_available {
        warnings.push(format!(
            "VISION_MODELS_UNAVAILABLE: model/charset files for tier {} are unavailable",
            config.model_tier.as_str()
        ));
    }
    let model_pins_configured = config.model_pins_path.is_some();
    let model_pins_file_available = config
        .model_pins_path
        .as_ref()
        .map(|p| p.is_file())
        .unwrap_or(false);
    if model_pins_configured && !model_pins_file_available {
        warnings.push(
            "VISION_MODEL_PINS_UNAVAILABLE: configured model pins file is unavailable".to_string(),
        );
    }
    let layout_result = load_layout_profile(config);
    let (layout_available, layout_profile) = match &layout_result {
        Ok(profile) => (true, profile.id.clone()),
        Err(_) => {
            warnings
                .push("VISION_LAYOUT_UNAVAILABLE: layout profile could not be loaded".to_string());
            (false, "invalid".to_string())
        }
    };
    let roster_configured = config.roster_path.is_some();
    let roster_result = match &config.roster_path {
        Some(path) => load_roster(path),
        None => Ok(IdentityResolver::new()),
    };
    let roster_available = roster_result.is_ok();
    if roster_configured && !roster_available {
        warnings.push("VISION_ROSTER_UNAVAILABLE: roster file could not be loaded".to_string());
    }

    let mut pin_verification = if model_pins_configured {
        "unverified".to_string()
    } else {
        "not_configured".to_string()
    };
    let mut pin_error = None;
    if verify_pins && model_pins_configured && model_pins_file_available && models_available {
        if let (Some(pins_path), Some(dir)) = (&config.model_pins_path, models_dir) {
            match verify_model_pins(pins_path, dir, config.model_tier) {
                Ok(()) => pin_verification = "verified".to_string(),
                Err(err) => {
                    pin_verification = "failed".to_string();
                    warnings.push(format!("VISION_MODEL_PIN_MISMATCH: {err}"));
                    pin_error = Some(err);
                }
            }
        }
    }

    let available = probe_available
        && vision_cli_available
        && models_available
        && (!model_pins_configured || (model_pins_file_available && pin_verification != "failed"))
        && layout_available
        && (!roster_configured || roster_available);
    let capabilities = if available {
        vec![
            "killfeed".to_string(),
            "scoreboard".to_string(),
            "roi-profile".to_string(),
            "gsi-correlation".to_string(),
            "observation-dedup".to_string(),
        ]
    } else {
        Vec::new()
    };
    let resolved = if available {
        Some(ResolvedBackend {
            probe: config.probe_executable.clone().unwrap(),
            vision_cli: config.vision_cli_executable.clone().unwrap(),
            models: model_paths.unwrap(),
            roster_path: config.roster_path.clone(),
        })
    } else {
        None
    };
    Ok(BackendCheck {
        status: VisionRuntimeStatus {
            available,
            provider: VISION_PROVIDER_LOCAL.to_string(),
            capabilities,
            enabled: true,
            backend: VISION_BACKEND_EXTERNAL.to_string(),
            model_tier: config.model_tier.as_str().to_string(),
            model_version: config.model_tier.model_version(),
            layout_profile,
            threads: config.threads,
            min_probe_confidence: config.min_probe_confidence,
            min_observation_confidence: config.filters.min_confidence,
            dedup_window_ms: config.filters.dedup_window_ms,
            checks: VisionStatusChecks {
                probe_available,
                vision_cli_available,
                models_available,
                model_pins_configured,
                model_pins_file_available,
                layout_profile_available: layout_available,
                roster_configured,
                roster_available,
            },
            pin_verification,
            warnings,
        },
        resolved,
        pin_error,
    })
}

/// Sanitized `vision.status` value: exact legacy stub shape when disabled,
/// rich path-free status when enabled.
pub fn status_value(config: &VisionRuntimeConfig) -> Result<Value, VisionRuntimeError> {
    let check = check_backend(config, false)?;
    if !config.enabled {
        return Ok(status_stub_value());
    }
    serde_json::to_value(&check.status)
        .map_err(|err| VisionRuntimeError::InvalidOutput(err.to_string()))
}

/// Verify backend availability for an explicit analysis/run (verifies pins when
/// configured) and return the sanitized status.
pub fn verify_backend(
    config: &VisionRuntimeConfig,
) -> Result<VisionRuntimeStatus, VisionRuntimeError> {
    let check = check_backend(config, true)?;
    if let Some(err) = check.pin_error {
        return Err(err);
    }
    if !check.status.available {
        let detail = if check.status.warnings.is_empty() {
            "required local vision assets are unavailable".to_string()
        } else {
            check.status.warnings.join("; ")
        };
        return Err(VisionRuntimeError::BackendUnavailable(detail));
    }
    Ok(check.status)
}

fn resolve_backend(
    config: &VisionRuntimeConfig,
) -> Result<(ResolvedBackend, VisionRuntimeStatus), VisionRuntimeError> {
    let check = check_backend(config, true)?;
    if let Some(err) = check.pin_error {
        return Err(err);
    }
    match (check.resolved, check.status.available) {
        (Some(resolved), true) => Ok((resolved, check.status)),
        _ => {
            let detail = if check.status.warnings.is_empty() {
                "required local vision assets are unavailable".to_string()
            } else {
                check.status.warnings.join("; ")
            };
            Err(VisionRuntimeError::BackendUnavailable(detail))
        }
    }
}

fn sanitize_text(text: &str, paths: &[PathBuf]) -> String {
    let mut out = text.to_string();
    for path in paths {
        let raw = path.to_string_lossy();
        if !raw.is_empty() {
            out = out.replace(raw.as_ref(), "<local-path>");
        }
    }
    let cleaned: String = out
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.chars().count() > 400 {
        format!("{}...", trimmed.chars().take(400).collect::<String>())
    } else {
        trimmed.to_string()
    }
}

/// External probe OCR backend invoking the pinned `ocr-probe` executable.
pub struct ExternalOcrProbeBackend {
    probe: PathBuf,
    models: ModelPaths,
    info: OcrBackendInfo,
    sanitize_paths: Vec<PathBuf>,
}

impl ExternalOcrProbeBackend {
    /// Build from validated config (verifies pins when configured).
    pub fn from_config(config: &VisionRuntimeConfig) -> Result<Self, VisionRuntimeError> {
        let (resolved, status) = resolve_backend(config)?;
        let info = OcrBackendInfo {
            provider: status.provider.clone(),
            backend: "external-probe".to_string(),
            tier: status.model_tier.clone(),
            model_version: status.model_version.clone(),
            mnn_version: None,
            ocr_rs_version: None,
            capabilities: VisionCapabilities {
                available: true,
                provider: VISION_PROVIDER_LOCAL.to_string(),
                capabilities: status.capabilities.clone(),
                layout_profile: Some(status.layout_profile.clone()),
                model_version: Some(status.model_version.clone()),
                warnings: status.warnings.clone(),
            },
        };
        let mut sanitize_paths = vec![
            resolved.probe.clone(),
            resolved.vision_cli.clone(),
            resolved.models.det.clone(),
            resolved.models.rec.clone(),
            resolved.models.charset.clone(),
        ];
        if let Some(dir) = &config.models_dir {
            sanitize_paths.push(dir.clone());
        }
        if let Some(pins) = &config.model_pins_path {
            sanitize_paths.push(pins.clone());
        }
        Ok(Self {
            probe: resolved.probe,
            models: resolved.models,
            info,
            sanitize_paths,
        })
    }

    fn parse_raw(&self, raw: &Value, request: &OcrRequest) -> Result<OcrResponse, VisionError> {
        let results = raw
            .get("results")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                VisionError::BackendFailed("OCR probe JSON is missing results".into())
            })?;
        let mut tokens = Vec::with_capacity(results.len());
        for (idx, item) in results.iter().enumerate() {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    VisionError::BackendFailed(format!("OCR probe result[{idx}] missing text"))
                })?
                .to_string();
            let confidence = item
                .get("confidence")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let bbox = item.get("bbox").and_then(Value::as_object).ok_or_else(|| {
                VisionError::BackendFailed(format!("OCR probe result[{idx}] missing bbox"))
            })?;
            let x = bbox.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = bbox.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let w = bbox
                .get("w")
                .or_else(|| bbox.get("width"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let h = bbox
                .get("h")
                .or_else(|| bbox.get("height"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            tokens.push(OcrToken::new(
                text,
                confidence,
                gegenschlag_core::vision::ocr::OcrBbox::new(x, y, w, h),
            ));
        }
        let proc = raw.get("proc_stats_after").and_then(Value::as_object);
        let metrics = OcrRunMetrics {
            load_ms: raw.get("load_ms").and_then(Value::as_f64),
            recognize_ms: raw.get("cold_run_ms").and_then(Value::as_f64),
            total_ms: raw.get("total_elapsed_ms").and_then(Value::as_f64),
            peak_rss_kb: proc
                .and_then(|p| p.get("peak_rss_kb"))
                .and_then(Value::as_u64),
            threads_observed: proc
                .and_then(|p| p.get("threads"))
                .and_then(Value::as_u64)
                .map(|v| v as u32),
            cpu_user_s: proc
                .and_then(|p| p.get("cpu_user_s"))
                .and_then(Value::as_f64),
            cpu_sys_s: proc
                .and_then(|p| p.get("cpu_sys_s"))
                .and_then(Value::as_f64),
        };
        let mut info = self.info.clone();
        info.mnn_version = raw
            .get("mnn_version")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        info.ocr_rs_version = raw
            .get("version")
            .and_then(Value::as_str)
            .map(ToString::to_string);
        let _ = request;
        Ok(OcrResponse {
            tokens,
            info,
            metrics,
            warnings: Vec::new(),
        })
    }
}

impl OcrBackend for ExternalOcrProbeBackend {
    fn info(&self) -> OcrBackendInfo {
        self.info.clone()
    }

    fn recognize(&mut self, request: &OcrRequest) -> Result<OcrResponse, VisionError> {
        let tmpdir = tempfile::Builder::new()
            .prefix("gegenschlag-ocr-")
            .tempdir()
            .map_err(|err| VisionError::BackendFailed(format!("temp dir failed: {err}")))?;
        let out_path = tmpdir.path().join("ocr.json");
        let mut cmd = Command::new(&self.probe);
        cmd.arg(&self.models.det)
            .arg(&self.models.rec)
            .arg(&self.models.charset)
            .arg(&request.image_ref)
            .arg("--mode")
            .arg("engine")
            .arg("--threads")
            .arg(request.threads.to_string())
            .arg("--min-conf")
            .arg(format!("{:.6}", request.min_confidence))
            .arg("--warmup")
            .arg("0")
            .arg("--runs")
            .arg("1")
            .arg("--roi")
            .arg(format!(
                "{},{},{},{}",
                request.roi.x, request.roi.y, request.roi.w, request.roi.h
            ))
            .arg("--json-out")
            .arg(&out_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some((w, h)) = request.resize {
            cmd.arg("--resize").arg(format!("{w},{h}"));
        }
        let output = cmd.output().map_err(|_| {
            let mut paths = self.sanitize_paths.clone();
            paths.push(tmpdir.path().to_path_buf());
            VisionError::BackendUnavailable(format!(
                "OCR probe executable could not be started ({})",
                sanitize_text("spawn failed", &paths)
            ))
        })?;
        if !output.status.success() {
            let mut paths = self.sanitize_paths.clone();
            paths.push(tmpdir.path().to_path_buf());
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = sanitize_text(stderr.trim(), &paths);
            return Err(VisionError::BackendFailed(format!(
                "OCR probe exited with status {}{}",
                output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            )));
        }
        let raw_text = fs::read(&out_path).map_err(|_| {
            VisionError::BackendFailed("OCR probe did not write JSON output".to_string())
        })?;
        let raw: Value = serde_json::from_slice(&raw_text).map_err(|err| {
            VisionError::BackendFailed(format!("OCR probe JSON is invalid: {err}"))
        })?;
        self.parse_raw(&raw, request)
    }
}

fn map_extraction_error(err: VisionError) -> VisionRuntimeError {
    match err {
        VisionError::BackendFailed(msg) => VisionRuntimeError::ExtractionFailed(msg),
        other => VisionRuntimeError::from(other),
    }
}

/// Extraction backend invoking the local `gegenschlag-vision bridge` CLI.
pub struct CliExtractionBackend {
    cli: PathBuf,
    roster_path: Option<PathBuf>,
    backend_name: String,
    sanitize_paths: Vec<PathBuf>,
}

impl CliExtractionBackend {
    /// Build from validated config (verifies pins when configured).
    pub fn from_config(config: &VisionRuntimeConfig) -> Result<Self, VisionRuntimeError> {
        let (resolved, _) = resolve_backend(config)?;
        let mut sanitize_paths = vec![
            resolved.vision_cli.clone(),
            resolved.models.det.clone(),
            resolved.models.rec.clone(),
            resolved.models.charset.clone(),
        ];
        if let Some(roster) = &resolved.roster_path {
            sanitize_paths.push(roster.clone());
        }
        Ok(Self {
            cli: resolved.vision_cli,
            roster_path: resolved.roster_path,
            backend_name: "external-cli".to_string(),
            sanitize_paths,
        })
    }

    /// Build from an explicit CLI executable/roster path (tests/tooling).
    pub fn new(cli: PathBuf, roster_path: Option<PathBuf>) -> Self {
        let mut sanitize_paths = vec![cli.clone()];
        if let Some(roster) = &roster_path {
            sanitize_paths.push(roster.clone());
        }
        Self {
            cli,
            roster_path,
            backend_name: "external-cli".to_string(),
            sanitize_paths,
        }
    }
}

impl VisionExtractionBackend for CliExtractionBackend {
    fn backend_name(&self) -> &str {
        &self.backend_name
    }

    fn extract(
        &mut self,
        request: &VisionExtractionRequest,
    ) -> Result<VisionExtractionOutput, VisionError> {
        let tmpdir = tempfile::Builder::new()
            .prefix("gegenschlag-vision-extract-")
            .tempdir()
            .map_err(|err| VisionError::BackendFailed(format!("temp dir failed: {err}")))?;
        let results: Vec<Value> = request
            .tokens
            .iter()
            .map(|token| {
                json!({
                    "text": token.text,
                    "confidence": token.confidence,
                    "bbox": {
                        "x": token.bbox.x,
                        "y": token.bbox.y,
                        "w": token.bbox.w,
                        "h": token.bbox.h
                    }
                })
            })
            .collect();
        let ocr_json = json!({
            "source": "local-ocr",
            "frameWidth": request.frame_width,
            "frameHeight": request.frame_height,
            "results": results
        });
        let ocr_path = tmpdir.path().join("ocr.json");
        fs::write(
            &ocr_path,
            serde_json::to_vec(&ocr_json)
                .map_err(|err| VisionError::BackendFailed(err.to_string()))?,
        )
        .map_err(|_| VisionError::BackendFailed("could not write OCR input".to_string()))?;
        let layout_path = tmpdir.path().join("layout.json");
        fs::write(
            &layout_path,
            serde_json::to_vec(&request.layout)
                .map_err(|err| VisionError::BackendFailed(err.to_string()))?,
        )
        .map_err(|_| VisionError::BackendFailed("could not write layout input".to_string()))?;
        let mut cmd = Command::new(&self.cli);
        cmd.args(["bridge", "--kind", request.target.as_str()])
            .arg("--ocr")
            .arg(&ocr_path)
            .arg("--width")
            .arg(request.frame_width.to_string())
            .arg("--height")
            .arg(request.frame_height.to_string())
            .arg("--layout")
            .arg(&layout_path)
            .arg("--seq")
            .arg("1")
            .arg("--observed-at-ms")
            .arg(request.observed_at_ms.to_string())
            .arg("--source")
            .arg("local-ocr")
            .arg("--model-version")
            .arg(&request.model_version)
            .arg("--compact")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(roster) = &self.roster_path {
            cmd.arg("--roster").arg(roster);
        }
        if let (Some(frame_id), Some(captured_at_ms)) = (request.frame_id, request.captured_at_ms) {
            cmd.arg("--frame-id")
                .arg(frame_id.to_string())
                .arg("--captured-at-ms")
                .arg(captured_at_ms.to_string());
        }
        let output = cmd.output().map_err(|_| {
            VisionError::BackendUnavailable("vision CLI executable could not be started".into())
        })?;
        if !output.status.success() {
            let mut paths = self.sanitize_paths.clone();
            paths.push(tmpdir.path().to_path_buf());
            let stderr = String::from_utf8_lossy(&output.stderr);
            let detail = sanitize_text(stderr.trim(), &paths);
            return Err(VisionError::BackendFailed(format!(
                "vision CLI exited with status {}{}",
                output
                    .status
                    .code()
                    .map(|code| code.to_string())
                    .unwrap_or_else(|| "signal".to_string()),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {detail}")
                }
            )));
        }
        let value: Value = serde_json::from_slice(&output.stdout).map_err(|err| {
            VisionError::BackendFailed(format!("vision CLI output is invalid JSON: {err}"))
        })?;
        if value.get("kind").and_then(Value::as_str) != Some("vision-observation-bridge") {
            return Err(VisionError::BackendFailed(
                "vision CLI output kind is not vision-observation-bridge".into(),
            ));
        }
        let batch_value = value
            .get("batch")
            .cloned()
            .ok_or_else(|| VisionError::BackendFailed("vision CLI output missing batch".into()))?;
        let batch: gegenschlag_core::vision::ObservationBatch = serde_json::from_value(batch_value)
            .map_err(|err| VisionError::BackendFailed(format!("invalid bridge batch: {err}")))?;
        batch
            .validate(&gegenschlag_core::vision::VisionValidationLimits::default())
            .map_err(|err| VisionError::BackendFailed(err.to_string()))?;
        let metadata = value.get("metadata").cloned().unwrap_or(Value::Null);
        let warnings = metadata
            .get("warnings")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let assumptions = metadata
            .get("assumptions")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        Ok(VisionExtractionOutput {
            observations: batch.observations,
            warnings,
            assumptions,
        })
    }
}

/// Pure-core extraction backend using the same core extraction functions as
/// `gegenschlag-vision` (no subprocess; used by tests and pure library users).
pub struct CoreExtractionBackend {
    resolver: Option<IdentityResolver>,
}

impl CoreExtractionBackend {
    /// Build with an optional conservative identity resolver.
    pub fn new(resolver: Option<IdentityResolver>) -> Self {
        Self { resolver }
    }
}

impl VisionExtractionBackend for CoreExtractionBackend {
    fn backend_name(&self) -> &str {
        "core"
    }

    fn extract(
        &mut self,
        request: &VisionExtractionRequest,
    ) -> Result<VisionExtractionOutput, VisionError> {
        if request.frame_width == 0 || request.frame_height == 0 {
            return Err(VisionError::InvalidConfig(
                "frame dimensions must be non-zero".to_string(),
            ));
        }
        let mut observations: Vec<VisionObservation> = Vec::new();
        let mut warnings = Vec::new();
        let mut assumptions = Vec::new();
        match request.target {
            VisionRoiTarget::Killfeed => {
                let mut config = KillfeedConfig::default();
                if let Some(value) = request.min_token_confidence {
                    config.min_token_confidence = value;
                }
                if let Some(value) = request.min_row_confidence {
                    config.min_row_confidence = value;
                }
                let roi = request.layout.killfeed.expanded(1.02);
                let pixel = roi.to_pixels(request.frame_width, request.frame_height);
                let tokens: Vec<OcrToken> = request
                    .tokens
                    .iter()
                    .filter(|t| pixel.contains(t.bbox.center_x(), t.bbox.center_y()))
                    .cloned()
                    .collect();
                let extraction = extract_killfeed(
                    &tokens,
                    request.frame_width,
                    request.frame_height,
                    &config,
                    &[],
                    self.resolver.as_ref(),
                    Some(&request.layout),
                );
                observations.extend(extraction.to_observations());
                warnings.extend(extraction.warnings.clone());
                for row in &extraction.rows {
                    for warning in &row.warnings {
                        warnings.push(format!("killfeed row {}: {warning}", row.row_index + 1));
                    }
                }
            }
            VisionRoiTarget::Scoreboard => {
                let mut config = ScoreboardConfig::default();
                if let Some(value) = request.min_token_confidence {
                    config.min_token_confidence = value;
                }
                let extraction = extract_scoreboard_with_resolver(
                    &request.tokens,
                    request.frame_width,
                    request.frame_height,
                    &request.layout,
                    &config,
                    self.resolver.as_ref(),
                );
                observations.extend(extraction.to_observations());
                warnings.extend(extraction.warnings.clone());
                assumptions.extend(extraction.assumptions.clone());
                for (team_idx, team) in extraction.teams.iter().enumerate() {
                    for warning in &team.warnings {
                        warnings.push(format!("scoreboard team {}: {warning}", team_idx + 1));
                    }
                    for (row_idx, row) in team.players.iter().enumerate() {
                        for warning in &row.warnings {
                            warnings.push(format!(
                                "scoreboard team {} row {}: {warning}",
                                team_idx + 1,
                                row_idx + 1
                            ));
                        }
                    }
                }
            }
        }
        Ok(VisionExtractionOutput {
            observations,
            warnings,
            assumptions,
        })
    }
}

/// Extract with a backend, mapping failures to `ExtractionFailed`.
pub fn extract_with_backend(
    backend: &mut dyn VisionExtractionBackend,
    request: &VisionExtractionRequest,
) -> Result<VisionExtractionOutput, VisionRuntimeError> {
    backend.extract(request).map_err(map_extraction_error)
}

/// Parse a layout profile JSON string (test/tooling helper).
pub fn parse_layout_profile_json(text: &str) -> Result<RoiProfile, VisionRuntimeError> {
    let profile: RoiProfile = serde_json::from_str(text)
        .map_err(|err| VisionRuntimeError::Config(format!("invalid layout profile JSON: {err}")))?;
    profile
        .validate()
        .map_err(|err| VisionRuntimeError::Config(format!("invalid layout profile: {err}")))?;
    Ok(profile)
}

/// Apply a frame selection policy (re-export convenience for callers/tests).
pub fn apply_selection_policy(
    policy: &FrameSelectionPolicy,
    frames: &[gegenschlag_core::vision::runtime::VisionFrameCandidate],
) -> gegenschlag_core::vision::runtime::FrameSelectionResult {
    use gegenschlag_core::vision::runtime::{PolicyFrameSelector, VisionFrameSelector};
    PolicyFrameSelector::new(policy.clone()).select(frames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gegenschlag_core::vision::runtime::OcrRequest;

    #[test]
    fn pin_verification_detects_mismatch_without_path_leak() {
        let tmp = tempfile::tempdir().unwrap();
        let models = tmp.path().join("models");
        fs::create_dir_all(&models).unwrap();
        fs::write(models.join("a.bin"), b"abc").unwrap();
        let sha = sha256_file(&models.join("a.bin")).unwrap().1;
        let pins_path = tmp.path().join("pins.json");
        let pins = json!({
            "models": {
                "small": {
                    "det": {"path":"models/a.bin","size":3,"sha256":sha},
                    "rec": {"path":"models/a.bin","size":3,"sha256":sha},
                    "charset": {"path":"models/a.bin","size":3,"sha256":sha}
                }
            }
        });
        fs::write(&pins_path, serde_json::to_vec(&pins).unwrap()).unwrap();
        // Filenames differ from tier file names, so verify uses pin basename `a.bin`.
        verify_model_pins(&pins_path, &models, ModelTier::Small).unwrap();
        fs::write(models.join("a.bin"), b"abcd").unwrap();
        let err = verify_model_pins(&pins_path, &models, ModelTier::Small).unwrap_err();
        assert_eq!(err.code(), "VISION_MODEL_PIN_MISMATCH");
        let text = err.to_string();
        assert!(!text.contains(&tmp.path().to_string_lossy().to_string()));
    }

    #[test]
    fn status_is_stub_when_disabled_and_path_free_when_enabled() {
        let cfg = VisionRuntimeConfig::default();
        let status = status_value(&cfg).unwrap();
        assert_eq!(
            status,
            json!({"available": false, "provider": "stub", "capabilities": []})
        );

        let tmp = tempfile::tempdir().unwrap();
        let probe = tmp.path().join("ocr-probe");
        let cli = tmp.path().join("gegenschlag-vision");
        fs::write(&probe, b"x").unwrap();
        fs::write(&cli, b"x").unwrap();
        fs::create_dir_all(tmp.path().join("models")).unwrap();
        let mut cfg = VisionRuntimeConfig {
            enabled: true,
            probe_executable: Some(probe),
            vision_cli_executable: Some(cli),
            models_dir: Some(tmp.path().join("models")),
            ..Default::default()
        };
        let status = status_value(&cfg).unwrap();
        assert_eq!(status["provider"], "local-ocr");
        assert_eq!(status["available"], false);
        assert!(status["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w.as_str().unwrap().contains("VISION_MODELS_UNAVAILABLE")));
        let text = status.to_string();
        assert!(!text.contains(&tmp.path().to_string_lossy().to_string()));

        cfg.enabled = false;
        assert_eq!(
            status_value(&cfg).unwrap(),
            json!({"available": false, "provider": "stub", "capabilities": []})
        );
    }

    #[test]
    fn external_backend_reports_unavailable_without_spawning() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = VisionRuntimeConfig {
            enabled: true,
            probe_executable: Some(tmp.path().join("missing-probe")),
            vision_cli_executable: Some(tmp.path().join("missing-cli")),
            models_dir: Some(tmp.path().join("missing-models")),
            ..Default::default()
        };
        let err = ExternalOcrProbeBackend::from_config(&cfg).err().unwrap();
        assert_eq!(err.code(), "VISION_BACKEND_UNAVAILABLE");
        let text = err.to_string();
        assert!(!text.contains(&tmp.path().to_string_lossy().to_string()));
    }

    #[test]
    fn probe_command_executes_fake_script_and_parses_tokens() {
        if cfg!(not(unix)) {
            return;
        }
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let models = tmp.path().join("models");
        fs::create_dir_all(&models).unwrap();
        for name in [
            "PP-OCRv6_small_det.mnn",
            "PP-OCRv6_small_rec.mnn",
            "ppocr_keys_v6_small.txt",
        ] {
            fs::write(models.join(name), b"stub").unwrap();
        }
        let script = tmp.path().join("fake-probe.sh");
        let raw = r#"{"results":[{"text":"hello","confidence":0.9,"bbox":{"x":10,"y":20,"w":30,"h":12}}],"version":"test","mnn_version":"test","load_ms":1.0,"cold_run_ms":2.0,"proc_stats_after":{"peak_rss_kb":1024,"threads":2}}"#;
        let script_text = format!(
            "#!/bin/sh\nout=\"\"\nwhile [ $# -gt 0 ]; do\n  if [ \"$1\" = \"--json-out\" ]; then shift; out=\"$1\"; fi\n  shift\ndone\ncat > \"$out\" <<'JSON'\n{}\nJSON\n",
            raw
        );
        fs::write(&script, script_text).unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();
        let cli = tmp.path().join("fake-cli");
        fs::write(&cli, b"#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&cli).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&cli, perms).unwrap();
        let cfg = VisionRuntimeConfig {
            enabled: true,
            probe_executable: Some(script),
            vision_cli_executable: Some(cli),
            models_dir: Some(models),
            ..Default::default()
        };
        let mut backend = ExternalOcrProbeBackend::from_config(&cfg).unwrap();
        let request = OcrRequest {
            frame_key: "f1".into(),
            image_ref: tmp.path().join("image.png").to_string_lossy().to_string(),
            frame_width: 1366,
            frame_height: 768,
            roi: gegenschlag_core::vision::layout::PixelRect::new(930, 40, 436, 195),
            target: VisionRoiTarget::Killfeed,
            min_confidence: 0.15,
            threads: 2,
            resize: None,
        };
        let response = backend.recognize(&request).unwrap();
        assert_eq!(response.tokens.len(), 1);
        assert_eq!(response.tokens[0].text, "hello");
        assert_eq!(response.info.mnn_version.as_deref(), Some("test"));
        assert_eq!(response.metrics.peak_rss_kb, Some(1024));
    }
}
