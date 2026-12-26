//! Local vision runtime configuration (`<dataDir>/vision.json`).
//!
//! Model/probe/CLI paths are local configuration only. Sanitized
//! summaries/status responses never expose absolute local paths.

use crate::error::VisionRuntimeError;
use gegenschlag_core::vision::runtime::{FrameSelectionPolicy, ObservationFilterConfig};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

/// Config file name under `<dataDir>`.
pub const VISION_CONFIG_FILE: &str = "vision.json";
/// Config format tag (no backwards-compatibility promise).
pub const VISION_CONFIG_FORMAT: u32 = 0;
/// Provider label used when local runtime is enabled.
pub const VISION_PROVIDER_LOCAL: &str = "local-ocr";
/// Backend label for the external probe + vision CLI pipeline.
pub const VISION_BACKEND_EXTERNAL: &str = "external-probe";

/// OCR model tier.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    /// PP-OCRv6 small (default; ~15.7 MB models).
    #[default]
    Small,
    /// PP-OCRv6 medium (optional accuracy-first; ~69.5 MB models).
    Medium,
}

impl ModelTier {
    /// Stable tier label.
    pub fn as_str(&self) -> &'static str {
        match self {
            ModelTier::Small => "small",
            ModelTier::Medium => "medium",
        }
    }

    /// Parse a tier label (`small`/`medium`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "small" => Some(ModelTier::Small),
            "medium" => Some(ModelTier::Medium),
            _ => None,
        }
    }

    /// Model version label exposed in status/batches (no paths).
    pub fn model_version(&self) -> String {
        match self {
            ModelTier::Small => "PP-OCRv6_small".to_string(),
            ModelTier::Medium => "PP-OCRv6_medium".to_string(),
        }
    }

    /// Model/charset file names inside `modelsDir`.
    pub fn files(&self) -> ModelFiles {
        match self {
            ModelTier::Small => ModelFiles {
                det: "PP-OCRv6_small_det.mnn".to_string(),
                rec: "PP-OCRv6_small_rec.mnn".to_string(),
                charset: "ppocr_keys_v6_small.txt".to_string(),
            },
            ModelTier::Medium => ModelFiles {
                det: "PP-OCRv6_medium_det.mnn".to_string(),
                rec: "PP-OCRv6_medium_rec.mnn".to_string(),
                charset: "ppocr_keys_v6_medium.txt".to_string(),
            },
        }
    }
}

/// Relative model/charset artifact names for a tier.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelFiles {
    /// Detector `.mnn` filename.
    pub det: String,
    /// Recognizer `.mnn` filename.
    pub rec: String,
    /// Charset `.txt` filename.
    pub charset: String,
}

/// Persisted local vision runtime configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VisionRuntimeConfig {
    /// Config format tag.
    pub format: u32,
    /// Explicit opt-in flag. Disabled by default; no background OCR ever runs.
    pub enabled: bool,
    /// Optional external `ocr-probe` executable path.
    pub probe_executable: Option<PathBuf>,
    /// Optional local `gegenschlag-vision` CLI executable path.
    pub vision_cli_executable: Option<PathBuf>,
    /// Optional directory containing pinned model/charset files.
    pub models_dir: Option<PathBuf>,
    /// Model tier.
    pub model_tier: ModelTier,
    /// Optional `scripts/ocr/MODEL_PINS.json` file used to verify model sizes/SHA-256.
    pub model_pins_path: Option<PathBuf>,
    /// Optional custom `RoiProfile` JSON path (defaults to built-in 16:9).
    pub layout_profile_path: Option<PathBuf>,
    /// Optional roster JSON path for conservative identity resolution.
    pub roster_path: Option<PathBuf>,
    /// Fixed OCR worker thread budget (1..=16).
    pub threads: u32,
    /// Probe `--min-conf` value (0..=1).
    pub min_probe_confidence: f32,
    /// Observation confidence filter and cross-frame dedup settings.
    pub filters: ObservationFilterConfig,
    /// Pure frame selection policy.
    pub frame_selection: FrameSelectionPolicy,
}

impl Default for VisionRuntimeConfig {
    fn default() -> Self {
        Self {
            format: VISION_CONFIG_FORMAT,
            enabled: false,
            probe_executable: None,
            vision_cli_executable: None,
            models_dir: None,
            model_tier: ModelTier::Small,
            model_pins_path: None,
            layout_profile_path: None,
            roster_path: None,
            threads: 2,
            min_probe_confidence: 0.15,
            filters: ObservationFilterConfig::default(),
            frame_selection: FrameSelectionPolicy::default(),
        }
    }
}

/// Optional patch supplied to `vision.configure` (omitted fields keep values;
/// empty path strings clear optional paths).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VisionConfigurePatch {
    /// Enable/disable the explicit local provider.
    pub enabled: Option<bool>,
    /// External probe executable path (empty clears).
    pub probe_executable: Option<String>,
    /// `gegenschlag-vision` CLI executable path (empty clears).
    pub vision_cli_executable: Option<String>,
    /// Model/charset directory path (empty clears).
    pub models_dir: Option<String>,
    /// Model tier.
    pub model_tier: Option<ModelTier>,
    /// Optional model pins JSON path (empty clears).
    pub model_pins_path: Option<String>,
    /// Optional custom layout profile JSON path (empty clears).
    pub layout_profile_path: Option<String>,
    /// Optional roster JSON path (empty clears).
    pub roster_path: Option<String>,
    /// OCR thread budget.
    pub threads: Option<u32>,
    /// Probe minimum confidence.
    pub min_probe_confidence: Option<f32>,
    /// Observation minimum confidence.
    pub min_observation_confidence: Option<f32>,
    /// Cross-frame dedup window in ms.
    pub dedup_window_ms: Option<u64>,
    /// Replacement frame selection policy.
    pub frame_selection: Option<FrameSelectionPolicy>,
}

fn apply_path(
    target: &mut Option<PathBuf>,
    value: Option<String>,
) -> Result<(), VisionRuntimeError> {
    if let Some(raw) = value {
        if raw.trim().is_empty() {
            *target = None;
        } else if raw.chars().count() > 4096 || raw.contains('\0') {
            return Err(VisionRuntimeError::Config(
                "configured path is invalid or too long".to_string(),
            ));
        } else {
            *target = Some(PathBuf::from(raw));
        }
    }
    Ok(())
}

impl VisionRuntimeConfig {
    /// Apply a configure patch onto a copy and validate.
    pub fn apply_patch(&self, patch: VisionConfigurePatch) -> Result<Self, VisionRuntimeError> {
        let mut next = self.clone();
        if let Some(enabled) = patch.enabled {
            next.enabled = enabled;
        }
        apply_path(&mut next.probe_executable, patch.probe_executable)?;
        apply_path(&mut next.vision_cli_executable, patch.vision_cli_executable)?;
        apply_path(&mut next.models_dir, patch.models_dir)?;
        apply_path(&mut next.model_pins_path, patch.model_pins_path)?;
        apply_path(&mut next.layout_profile_path, patch.layout_profile_path)?;
        apply_path(&mut next.roster_path, patch.roster_path)?;
        if let Some(tier) = patch.model_tier {
            next.model_tier = tier;
        }
        if let Some(threads) = patch.threads {
            next.threads = threads;
        }
        if let Some(min_conf) = patch.min_probe_confidence {
            next.min_probe_confidence = min_conf;
        }
        if let Some(min_conf) = patch.min_observation_confidence {
            next.filters.min_confidence = min_conf;
        }
        if let Some(window) = patch.dedup_window_ms {
            next.filters.dedup_window_ms = window;
        }
        if let Some(selection) = patch.frame_selection {
            next.frame_selection = selection;
        }
        next.validate()?;
        Ok(next)
    }

    /// Validate configuration bounds.
    pub fn validate(&self) -> Result<(), VisionRuntimeError> {
        let invalid = |msg: &str| VisionRuntimeError::Config(msg.to_string());
        if self.format != VISION_CONFIG_FORMAT {
            return Err(invalid("unsupported vision config format"));
        }
        if !(1..=16).contains(&self.threads) {
            return Err(invalid("threads must be in 1..=16"));
        }
        if !self.min_probe_confidence.is_finite()
            || !(0.0..=1.0).contains(&self.min_probe_confidence)
        {
            return Err(invalid("minProbeConfidence must be in 0..=1"));
        }
        self.filters.validate()?;
        if let Some(max) = self.frame_selection.max_frames {
            if max == 0 {
                return Err(invalid("frameSelection.maxFrames must be > 0 when present"));
            }
        }
        if self.frame_selection.min_capture_spacing_ms > 600_000 {
            return Err(invalid("frameSelection.minCaptureSpacingMs is too large"));
        }
        for (name, path) in [
            ("probeExecutable", &self.probe_executable),
            ("visionCliExecutable", &self.vision_cli_executable),
            ("modelsDir", &self.models_dir),
            ("modelPinsPath", &self.model_pins_path),
            ("layoutProfilePath", &self.layout_profile_path),
            ("rosterPath", &self.roster_path),
        ] {
            if let Some(path) = path {
                if path.as_os_str().is_empty() {
                    return Err(invalid(&format!("{name} must not be empty")));
                }
            }
        }
        if self.enabled
            && (self.probe_executable.is_none()
                || self.vision_cli_executable.is_none()
                || self.models_dir.is_none())
        {
            return Err(invalid(
                "enabled=true requires probeExecutable, visionCliExecutable and modelsDir",
            ));
        }
        Ok(())
    }

    /// Load `<dataDir>/vision.json`; missing file returns disabled defaults.
    /// Corrupt/invalid config is ignored with a sanitized warning.
    pub fn load(data_dir: &Path) -> (Self, Option<String>) {
        let path = data_dir.join(VISION_CONFIG_FILE);
        if !path.is_file() {
            return (Self::default(), None);
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => {
                return (
                    Self::default(),
                    Some(
                        "vision.json could not be read; local vision remains disabled".to_string(),
                    ),
                )
            }
        };
        match serde_json::from_str::<VisionRuntimeConfig>(&text) {
            Ok(config) => match config.validate() {
                Ok(()) => (config, None),
                Err(err) => (
                    Self::default(),
                    Some(format!("vision.json is invalid and was ignored: {err}")),
                ),
            },
            Err(_) => (
                Self::default(),
                Some("vision.json is malformed and was ignored".to_string()),
            ),
        }
    }

    /// Atomically write `<dataDir>/vision.json`.
    pub fn save(&self, data_dir: &Path) -> Result<(), VisionRuntimeError> {
        self.validate()?;
        let path = data_dir.join(VISION_CONFIG_FILE);
        let bytes = serde_json::to_vec_pretty(self)
            .map_err(|err| VisionRuntimeError::Config(err.to_string()))?;
        gegenschlag_capture::store::atomic_write(&path, &bytes)
            .map_err(|err| VisionRuntimeError::Io(err.to_string()))
    }

    /// Path-free configuration summary safe for protocol/status output.
    pub fn sanitized_summary(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "backend": VISION_BACKEND_EXTERNAL,
            "modelTier": self.model_tier.as_str(),
            "modelVersion": self.model_tier.model_version(),
            "threads": self.threads,
            "minProbeConfidence": self.min_probe_confidence,
            "minObservationConfidence": self.filters.min_confidence,
            "dedupWindowMs": self.filters.dedup_window_ms,
            "frameSelection": self.frame_selection,
            "configured": {
                "probe": self.probe_executable.is_some(),
                "visionCli": self.vision_cli_executable.is_some(),
                "models": self.models_dir.is_some(),
                "modelPins": self.model_pins_path.is_some(),
                "layoutProfile": self.layout_profile_path.is_some(),
                "roster": self.roster_path.is_some(),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_disabled_and_status_patch_roundtrips() {
        let cfg = VisionRuntimeConfig::default();
        cfg.validate().unwrap();
        assert!(!cfg.enabled);
        assert_eq!(cfg.model_tier, ModelTier::Small);
        assert_eq!(cfg.filters.min_confidence, 0.5);
        assert!(cfg.probe_executable.is_none());

        let patched = cfg
            .apply_patch(VisionConfigurePatch {
                enabled: Some(true),
                probe_executable: Some("/opt/tools/ocr-probe".into()),
                vision_cli_executable: Some("/opt/tools/gegenschlag-vision".into()),
                models_dir: Some("/opt/models".into()),
                roster_path: Some("/opt/roster.json".into()),
                threads: Some(4),
                min_observation_confidence: Some(0.6),
                dedup_window_ms: Some(7500),
                ..Default::default()
            })
            .unwrap();
        patched.validate().unwrap();
        assert!(patched.enabled);
        assert_eq!(patched.threads, 4);
        assert_eq!(patched.filters.min_confidence, 0.6);
        assert_eq!(patched.filters.dedup_window_ms, 7500);
        let summary = patched.sanitized_summary().to_string();
        assert!(!summary.contains("/opt"));
        assert!(summary.contains("\"probe\":true"));
        assert!(summary.contains("\"roster\":true"));

        let invalid = cfg.apply_patch(VisionConfigurePatch {
            enabled: Some(true),
            ..Default::default()
        });
        assert!(matches!(invalid, Err(VisionRuntimeError::Config(_))));
        assert!(cfg
            .apply_patch(VisionConfigurePatch {
                threads: Some(0),
                ..Default::default()
            })
            .is_err());
        assert!(cfg
            .apply_patch(VisionConfigurePatch {
                min_observation_confidence: Some(1.5),
                ..Default::default()
            })
            .is_err());
    }

    #[test]
    fn load_save_roundtrip_and_corrupt_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let (loaded, warning) = VisionRuntimeConfig::load(tmp.path());
        assert!(!loaded.enabled);
        assert!(warning.is_none());

        let cfg = VisionRuntimeConfig {
            enabled: true,
            probe_executable: Some(tmp.path().join("probe")),
            vision_cli_executable: Some(tmp.path().join("vision")),
            models_dir: Some(tmp.path().join("models")),
            ..Default::default()
        };
        cfg.save(tmp.path()).unwrap();
        let (loaded, warning) = VisionRuntimeConfig::load(tmp.path());
        assert!(warning.is_none());
        assert_eq!(loaded, cfg);

        fs::write(tmp.path().join(VISION_CONFIG_FILE), "{not-json").unwrap();
        let (loaded, warning) = VisionRuntimeConfig::load(tmp.path());
        assert!(!loaded.enabled);
        assert!(warning.unwrap().contains("malformed"));
    }
}
