//! Headless local vision runner: frame selection, ROI planning, OCR/extraction,
//! filtering/dedup and validated `ObservationBatch`/`economy.observe` assembly.

use crate::backend::{
    extract_with_backend, load_layout_profile, CliExtractionBackend, ExternalOcrProbeBackend,
};
use crate::config::{ModelTier, VisionRuntimeConfig};
use crate::error::VisionRuntimeError;
use crate::manifest::{load_fixture_frames, load_session_frames, LoadedFrame};
use gegenschlag_core::capture::CaptureTrigger;
use gegenschlag_core::economy_estimation::adapt_vision_batch;
use gegenschlag_core::vision::layout::{PixelRect, RoiProfile};
use gegenschlag_core::vision::runtime::{
    observation_confidence, plan_frame_rois, FrameSelectionPolicy, FrameSelectionSkip,
    ObservationDedupFilter, ObservationFilterConfig, OcrBackend, OcrBackendInfo, OcrRequest,
    OcrRunMetrics, PolicyFrameSelector, VisionExtractionBackend, VisionExtractionRequest,
    VisionFrameCandidate, VisionFrameSelector, VisionRoiMode, VisionRoiPlan, VisionRoiTarget,
};
use gegenschlag_core::vision::{Frame, ObservationBatch, VisionValidationLimits};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Instant;

/// Report kind label.
pub const VISION_RUNTIME_REPORT_KIND: &str = "vision-runtime-report";
/// Plan report kind label.
pub const VISION_RUNTIME_PLAN_KIND: &str = "vision-runtime-plan";
/// Report schema version.
pub const VISION_RUNTIME_SCHEMA_VERSION: u32 = 1;
/// Default batch source label.
pub const DEFAULT_VISION_SOURCE: &str = "local-ocr";

/// Options for one local vision runtime pass.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct VisionRunOptions {
    /// Requested ROI mode (`auto` uses frame hint, else killfeed).
    pub kind: VisionRoiMode,
    /// Optional round override (otherwise correlated GSI round).
    pub round: Option<u32>,
    /// Optional moment override (otherwise correlated round phase, else `unknown`).
    pub moment: Option<String>,
    /// Optional observation confidence override.
    pub min_observation_confidence: Option<f32>,
    /// Optional dedup window override in ms (0 disables).
    pub dedup_window_ms: Option<u64>,
    /// Optional max selected frames override.
    pub max_frames: Option<usize>,
    /// Batch source string (1..=64 chars).
    pub source: String,
    /// Include probe/extraction timing/RSS metrics in frame reports.
    pub include_timings: bool,
    /// Optional subset of frame keys to analyze (deterministic order preserved).
    pub frame_keys: Option<Vec<String>>,
}

impl Default for VisionRunOptions {
    fn default() -> Self {
        Self {
            kind: VisionRoiMode::Auto,
            round: None,
            moment: None,
            min_observation_confidence: None,
            dedup_window_ms: None,
            max_frames: None,
            source: DEFAULT_VISION_SOURCE.to_string(),
            include_timings: false,
            frame_keys: None,
        }
    }
}

impl VisionRunOptions {
    /// Validate option bounds.
    pub fn validate(&self) -> Result<(), VisionRuntimeError> {
        if self.source.trim().is_empty() || self.source.chars().count() > 64 {
            return Err(VisionRuntimeError::InvalidRequest(
                "source must be 1..=64 characters".to_string(),
            ));
        }
        if let Some(conf) = self.min_observation_confidence {
            if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
                return Err(VisionRuntimeError::InvalidRequest(
                    "minObservationConfidence must be in 0..=1".to_string(),
                ));
            }
        }
        if let Some(max) = self.max_frames {
            if max == 0 {
                return Err(VisionRuntimeError::InvalidRequest(
                    "maxFrames must be > 0".to_string(),
                ));
            }
        }
        if let Some(moment) = &self.moment {
            if moment.trim().is_empty() || moment.chars().count() > 64 {
                return Err(VisionRuntimeError::InvalidRequest(
                    "moment must be 1..=64 characters".to_string(),
                ));
            }
        }
        if let Some(keys) = &self.frame_keys {
            if keys.iter().any(|k| k.trim().is_empty()) {
                return Err(VisionRuntimeError::InvalidRequest(
                    "frameKeys must not contain empty keys".to_string(),
                ));
            }
        }
        Ok(())
    }
}

/// Selection summary shared by plan/run reports.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionSelectionSummary {
    /// Input candidate count.
    pub frames_input: usize,
    /// Selected candidate count.
    pub selected: usize,
    /// Skipped candidates with stable reasons.
    pub skipped: Vec<FrameSelectionSkip>,
}

/// Per-frame timing metrics (omitted unless `include_timings`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionFrameTimings {
    /// Probe model load time ms (summed over targets).
    pub probe_load_ms: Option<f64>,
    /// Probe recognize time ms (summed over targets).
    pub probe_recognize_ms: Option<f64>,
    /// Probe total elapsed time ms (summed over targets).
    pub probe_total_ms: Option<f64>,
    /// Vision CLI extraction wall time ms (summed over targets).
    pub extraction_ms: Option<f64>,
    /// Max observed probe peak RSS KiB.
    pub peak_rss_kb: Option<u64>,
    /// Max observed probe OS threads.
    pub threads_observed: Option<u32>,
}

/// One planned frame in a plan report.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionPlanFrame {
    /// Caller-local frame key.
    pub key: String,
    /// Optional frame id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// Optional session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional capture timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Optional observation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Optional manifest ROI hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_hint: Option<VisionRoiTarget>,
    /// Optional capture trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CaptureTrigger>,
    /// Optional capture source kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional display index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<u32>,
    /// Correlation metadata (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<gegenschlag_core::capture::GsiCorrelation>,
    /// Correlation metadata provenance label.
    pub correlation_source: String,
    /// Planned ROI(s).
    pub rois: Vec<VisionRoiPlan>,
    /// Explicit nonfatal warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Sanitized plan report (no image paths/model requirements).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionPlanReport {
    /// Plan kind label.
    pub kind: String,
    /// Schema version.
    pub schema_version: u32,
    /// Selected layout profile id.
    pub layout_profile: String,
    /// Requested ROI mode.
    pub roi_mode: VisionRoiMode,
    /// Frame selection summary.
    pub selection: VisionSelectionSummary,
    /// Selected frame plans.
    pub frames: Vec<VisionPlanFrame>,
}

/// One per-target extraction result summary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionTargetReport {
    /// Target kind.
    pub target: VisionRoiTarget,
    /// Pixel ROI used.
    pub roi: PixelRect,
    /// OCR token count returned by the backend.
    pub input_tokens: usize,
    /// Observations produced by extraction before filtering.
    pub observations_extracted: usize,
    /// Observations dropped by confidence gate.
    pub low_confidence_dropped: usize,
    /// Observations suppressed by dedup window.
    pub duplicates_suppressed: usize,
    /// Observations kept for this target.
    pub observations_kept: usize,
    /// Extraction warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Extraction assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Probe metrics for this target (only when timings requested).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probe_metrics: Option<OcrRunMetrics>,
}

/// Per-frame runtime result summary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionFrameReport {
    /// Caller-local frame key.
    pub key: String,
    /// Optional frame id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// Optional session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional capture timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Optional observation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    /// Frame width.
    pub width: u32,
    /// Frame height.
    pub height: u32,
    /// Optional manifest ROI hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_hint: Option<VisionRoiTarget>,
    /// Optional capture trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CaptureTrigger>,
    /// Optional capture source kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional display index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<u32>,
    /// Correlation metadata (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<gegenschlag_core::capture::GsiCorrelation>,
    /// Correlation metadata provenance label.
    pub correlation_source: String,
    /// Per-target extraction summaries.
    pub targets: Vec<VisionTargetReport>,
    /// Total extracted observations across targets.
    pub observations_extracted: usize,
    /// Total low-confidence observations dropped.
    pub low_confidence_dropped: usize,
    /// Total duplicate observations suppressed.
    pub duplicates_suppressed: usize,
    /// Total observations kept.
    pub observations_kept: usize,
    /// Resolved round used for the emitted batch (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    /// Resolved moment label used for the emitted batch (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moment: Option<String>,
    /// Emitted batch sequence number (if any observations kept).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_seq: Option<u64>,
    /// Combined warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Optional timing/RSS metrics (only when timings requested).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timings: Option<VisionFrameTimings>,
}

/// One validated batch record compatible with `economy.observe.visionBatches`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionBatchRecord {
    /// Round number for the batch.
    pub round: u32,
    /// Moment label.
    pub moment: String,
    /// Validated observation batch.
    pub batch: ObservationBatch,
}

/// Aggregate runtime summary.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionRunSummary {
    /// Input candidate count.
    pub frames_input: usize,
    /// Selected frame count.
    pub frames_selected: usize,
    /// Skipped frame count.
    pub frames_skipped: usize,
    /// Frames that produced observations.
    pub frames_with_observations: usize,
    /// Emitted batch count.
    pub batches: usize,
    /// Total observations extracted before filtering.
    pub observations_extracted: usize,
    /// Total low-confidence observations dropped.
    pub low_confidence_dropped: usize,
    /// Total duplicate observations suppressed.
    pub duplicates_suppressed: usize,
    /// Total observations kept.
    pub observations_kept: usize,
    /// Minimum kept confidence (0 when none).
    pub confidence_min: f32,
    /// Maximum kept confidence (0 when none).
    pub confidence_max: f32,
    /// Mean kept confidence (0 when none).
    pub confidence_mean: f32,
}

/// Full sanitized runtime report.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionRunReport {
    /// Report kind label.
    pub kind: String,
    /// Schema version.
    pub schema_version: u32,
    /// Provider label.
    pub provider: String,
    /// OCR/backend implementation descriptor.
    pub backend: String,
    /// Model tier label.
    pub model_tier: String,
    /// Model version label.
    pub model_version: String,
    /// Layout profile id.
    pub layout_profile: String,
    /// Batch source label.
    pub source: String,
    /// Frame selection summary.
    pub selection: VisionSelectionSummary,
    /// Per-frame reports.
    pub frames: Vec<VisionFrameReport>,
    /// Validated vision batches (economy.observe-compatible wrapper in `visionBatches`).
    pub vision_batches: Vec<VisionBatchRecord>,
    /// Aggregate summary.
    pub summary: VisionRunSummary,
    /// Nonfatal run-level warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl VisionRunReport {
    /// Build the `economy.observe` request payload (`{"visionBatches": [...]}`).
    pub fn economy_observe_payload(&self) -> Value {
        serde_json::json!({ "visionBatches": self.vision_batches })
    }
}

fn effective_selection_policy(
    base: &FrameSelectionPolicy,
    options: &VisionRunOptions,
) -> FrameSelectionPolicy {
    let mut policy = base.clone();
    if let Some(max) = options.max_frames {
        policy.max_frames = Some(max);
    }
    policy
}

fn frame_key_filter(
    loaded: &[LoadedFrame],
    options: &VisionRunOptions,
) -> Result<Option<BTreeSet<String>>, VisionRuntimeError> {
    let Some(keys) = &options.frame_keys else {
        return Ok(None);
    };
    let available: BTreeSet<String> = loaded.iter().map(|f| f.candidate.key.clone()).collect();
    let mut requested = BTreeSet::new();
    for key in keys {
        if !available.contains(key) {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "frame key not found: {key}"
            )));
        }
        requested.insert(key.clone());
    }
    Ok(Some(requested))
}

fn select_loaded_frames(
    loaded: &[LoadedFrame],
    policy: &FrameSelectionPolicy,
    options: &VisionRunOptions,
) -> Result<(Vec<LoadedFrame>, VisionSelectionSummary), VisionRuntimeError> {
    options.validate()?;
    let key_filter = frame_key_filter(loaded, options)?;
    let mut candidates = Vec::new();
    let mut skipped = Vec::new();
    for frame in loaded {
        if let Some(filter) = &key_filter {
            if !filter.contains(&frame.candidate.key) {
                skipped.push(FrameSelectionSkip {
                    key: frame.candidate.key.clone(),
                    reason: "key_filtered".to_string(),
                });
                continue;
            }
        }
        candidates.push(frame.candidate.clone());
    }
    let selection =
        PolicyFrameSelector::new(effective_selection_policy(policy, options)).select(&candidates);
    skipped.extend(selection.skipped.iter().cloned());
    let by_key: BTreeMap<String, &LoadedFrame> = loaded
        .iter()
        .map(|frame| (frame.candidate.key.clone(), frame))
        .collect();
    let selected: Vec<LoadedFrame> = selection
        .selected
        .iter()
        .filter_map(|candidate| by_key.get(&candidate.key).map(|frame| (*frame).clone()))
        .collect();
    let summary = VisionSelectionSummary {
        frames_input: loaded.len(),
        selected: selected.len(),
        skipped,
    };
    Ok((selected, summary))
}

fn frame_correlation_warnings(candidate: &VisionFrameCandidate) -> Vec<String> {
    match &candidate.correlation {
        None => vec!["correlation unavailable: no GSI/capture metadata".to_string()],
        Some(correlation) if !correlation.within_tolerance => {
            vec![
                "correlation outside tolerance (temporal correlation, not frame-exact game state)"
                    .to_string(),
            ]
        }
        _ => Vec::new(),
    }
}

/// Build a sanitized plan report without running OCR/models.
pub fn plan_loaded_frames(
    loaded: &[LoadedFrame],
    layout: &RoiProfile,
    policy: &FrameSelectionPolicy,
    options: &VisionRunOptions,
) -> Result<VisionPlanReport, VisionRuntimeError> {
    let (selected, selection) = select_loaded_frames(loaded, policy, options)?;
    let mut frames = Vec::with_capacity(selected.len());
    for frame in &selected {
        let candidate = &frame.candidate;
        let rois = plan_frame_rois(
            layout,
            candidate.width,
            candidate.height,
            options.kind,
            candidate.kind_hint,
        );
        let mut warnings = frame_correlation_warnings(candidate);
        if rois.is_empty() {
            warnings.push("no ROI planned for zero/invalid frame dimensions".to_string());
        }
        frames.push(VisionPlanFrame {
            key: candidate.key.clone(),
            frame_id: candidate.frame_id,
            session_id: candidate.session_id.clone(),
            captured_at_ms: candidate.captured_at_ms,
            observed_at_ms: candidate.observed_at_ms,
            width: candidate.width,
            height: candidate.height,
            kind_hint: candidate.kind_hint,
            trigger: candidate.trigger,
            source_kind: candidate.source_kind.clone(),
            display_index: candidate.display_index,
            correlation: candidate.correlation.clone(),
            correlation_source: frame.correlation_source.as_str().to_string(),
            rois,
            warnings,
        });
    }
    Ok(VisionPlanReport {
        kind: VISION_RUNTIME_PLAN_KIND.to_string(),
        schema_version: VISION_RUNTIME_SCHEMA_VERSION,
        layout_profile: layout.id.clone(),
        roi_mode: options.kind,
        selection,
        frames,
    })
}

fn merge_timing_metric(target: &mut Option<f64>, value: Option<f64>) {
    if let Some(value) = value {
        *target = Some(target.unwrap_or(0.0) + value);
    }
}

fn merged_metrics(timings: &mut VisionFrameTimings, metrics: &OcrRunMetrics) {
    merge_timing_metric(&mut timings.probe_load_ms, metrics.load_ms);
    merge_timing_metric(&mut timings.probe_recognize_ms, metrics.recognize_ms);
    merge_timing_metric(&mut timings.probe_total_ms, metrics.total_ms);
    if let Some(rss) = metrics.peak_rss_kb {
        timings.peak_rss_kb = Some(timings.peak_rss_kb.unwrap_or(0).max(rss));
    }
    if let Some(threads) = metrics.threads_observed {
        timings.threads_observed = Some(timings.threads_observed.unwrap_or(0).max(threads));
    }
}

fn merge_opt_f64(target: &mut Option<f64>, value: f64) {
    *target = Some(target.unwrap_or(0.0) + value);
}

fn map_ocr_error(context: &str, err: gegenschlag_core::vision::VisionError) -> VisionRuntimeError {
    match err {
        gegenschlag_core::vision::VisionError::BackendUnavailable(msg) => {
            VisionRuntimeError::BackendUnavailable(format!("{context}: {msg}"))
        }
        other => VisionRuntimeError::ProbeFailed(format!("{context}: {other}")),
    }
}

fn map_extraction_error(context: &str, err: VisionRuntimeError) -> VisionRuntimeError {
    match err {
        VisionRuntimeError::ExtractionFailed(msg) => {
            VisionRuntimeError::ExtractionFailed(format!("{context}: {msg}"))
        }
        VisionRuntimeError::BackendUnavailable(msg) => {
            VisionRuntimeError::BackendUnavailable(format!("{context}: {msg}"))
        }
        other => other,
    }
}

/// Run OCR + extraction on loaded frames using explicit backends (pure/testable
/// with fake backends; the external pipeline composes probe + CLI backends).
pub fn run_loaded_frames(
    loaded: &[LoadedFrame],
    config: &VisionRuntimeConfig,
    options: &VisionRunOptions,
    ocr: &mut dyn OcrBackend,
    extractor: &mut dyn VisionExtractionBackend,
) -> Result<VisionRunReport, VisionRuntimeError> {
    config.validate()?;
    options.validate()?;
    let layout = load_layout_profile(config)?;
    let (selected, selection) = select_loaded_frames(loaded, &config.frame_selection, options)?;

    let filter_config = ObservationFilterConfig {
        min_confidence: options
            .min_observation_confidence
            .unwrap_or(config.filters.min_confidence),
        dedup_window_ms: options
            .dedup_window_ms
            .unwrap_or(config.filters.dedup_window_ms),
    };
    filter_config.validate()?;
    let mut filter = ObservationDedupFilter::new(filter_config)?;

    let mut frames = Vec::with_capacity(selected.len());
    let mut vision_batches = Vec::new();
    let mut next_seq = 1u64;
    let mut all_kept_confidences: Vec<f32> = Vec::new();
    let mut summary = VisionRunSummary {
        frames_input: selection.frames_input,
        frames_selected: selection.selected,
        frames_skipped: selection.skipped.len(),
        ..Default::default()
    };
    let mut first_info: Option<OcrBackendInfo> = Some(ocr.info());
    let mut backend_warnings: Vec<String> = Vec::new();

    for frame in &selected {
        let candidate = &frame.candidate;
        let observed_opt = candidate.observed_at_ms.or(candidate.captured_at_ms);
        let observed_for_dedup = observed_opt.unwrap_or(0);
        let plans = plan_frame_rois(
            &layout,
            candidate.width,
            candidate.height,
            options.kind,
            candidate.kind_hint,
        );
        if plans.is_empty() {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "frame {} has zero/invalid dimensions",
                candidate.key
            )));
        }
        let mut target_reports = Vec::new();
        let mut kept_observations = Vec::new();
        let mut frame_warnings = frame_correlation_warnings(candidate);
        let mut frame_timings = VisionFrameTimings::default();
        let mut extracted_total = 0usize;
        let mut low_dropped_total = 0usize;
        let mut dup_suppressed_total = 0usize;

        for plan in &plans {
            let ocr_request = OcrRequest {
                frame_key: candidate.key.clone(),
                image_ref: frame.image_path.to_string_lossy().to_string(),
                frame_width: candidate.width,
                frame_height: candidate.height,
                roi: plan.roi,
                target: plan.target,
                min_confidence: config.min_probe_confidence,
                threads: config.threads,
                resize: None,
            };
            let probe_start = Instant::now();
            let ocr_response = ocr.recognize(&ocr_request).map_err(|err| {
                map_ocr_error(
                    &format!("frame {} {}", candidate.key, plan.target.as_str()),
                    err,
                )
            })?;
            let probe_wall_ms = probe_start.elapsed().as_secs_f64() * 1000.0;
            if options.include_timings {
                let mut metrics = ocr_response.metrics.clone();
                if metrics.total_ms.is_none() {
                    metrics.total_ms = Some(probe_wall_ms);
                }
                merged_metrics(&mut frame_timings, &metrics);
            }
            if first_info.is_none() {
                first_info = Some(ocr_response.info.clone());
            }
            for warning in &ocr_response.warnings {
                if !backend_warnings.contains(warning) {
                    backend_warnings.push(warning.clone());
                }
            }
            let extraction_request = VisionExtractionRequest {
                frame_key: candidate.key.clone(),
                target: plan.target,
                frame_width: candidate.width,
                frame_height: candidate.height,
                tokens: ocr_response.tokens.clone(),
                layout: layout.clone(),
                min_token_confidence: None,
                min_row_confidence: None,
                observed_at_ms: observed_for_dedup,
                frame_id: candidate.frame_id,
                captured_at_ms: candidate.captured_at_ms,
                model_version: ocr_response.info.model_version.clone(),
            };
            let extraction_start = Instant::now();
            let extraction =
                extract_with_backend(extractor, &extraction_request).map_err(|err| {
                    map_extraction_error(
                        &format!("frame {} {}", candidate.key, plan.target.as_str()),
                        err,
                    )
                })?;
            if options.include_timings {
                merge_opt_f64(
                    &mut frame_timings.extraction_ms,
                    extraction_start.elapsed().as_secs_f64() * 1000.0,
                );
            }
            let filter_outcome = filter.process(
                &extraction.observations,
                candidate.session_id.as_deref(),
                observed_for_dedup,
            );
            let target_extracted = extraction.observations.len();
            let target_kept = filter_outcome.kept.len();
            extracted_total += target_extracted;
            low_dropped_total += filter_outcome.low_confidence_dropped;
            dup_suppressed_total += filter_outcome.duplicates_suppressed;
            for warning in &extraction.warnings {
                if !frame_warnings.contains(warning) {
                    frame_warnings.push(warning.clone());
                }
            }
            target_reports.push(VisionTargetReport {
                target: plan.target,
                roi: plan.roi,
                input_tokens: ocr_response.tokens.len(),
                observations_extracted: target_extracted,
                low_confidence_dropped: filter_outcome.low_confidence_dropped,
                duplicates_suppressed: filter_outcome.duplicates_suppressed,
                observations_kept: target_kept,
                warnings: extraction.warnings,
                assumptions: extraction.assumptions,
                probe_metrics: if options.include_timings {
                    Some(ocr_response.metrics)
                } else {
                    None
                },
            });
            kept_observations.extend(filter_outcome.kept);
        }

        let mut batch_seq = None;
        let mut round_used = None;
        let mut moment_used = None;
        if !kept_observations.is_empty() {
            let observed_at_ms = observed_opt.ok_or_else(|| {
                VisionRuntimeError::TimestampUnavailable(format!(
                    "frame {} has observations but no captured/observed timestamp",
                    candidate.key
                ))
            })?;
            let round = options
                .round
                .or_else(|| candidate.correlation.as_ref().and_then(|c| c.round))
                .ok_or_else(|| {
                    VisionRuntimeError::RoundUnavailable(format!(
                        "frame {} has no correlated GSI round; pass round explicitly",
                        candidate.key
                    ))
                })?;
            let moment = options
                .moment
                .clone()
                .or_else(|| {
                    candidate
                        .correlation
                        .as_ref()
                        .and_then(|c| c.round_phase.clone())
                })
                .unwrap_or_else(|| "unknown".to_string());
            let confidence_mean = kept_observations
                .iter()
                .map(observation_confidence)
                .sum::<f32>()
                / kept_observations.len() as f32;
            let frame_meta = match (candidate.frame_id, candidate.captured_at_ms) {
                (Some(id), Some(captured_at_ms)) => Some(Frame {
                    id,
                    captured_at_ms,
                    width: candidate.width,
                    height: candidate.height,
                }),
                _ => None,
            };
            let batch = ObservationBatch {
                seq: next_seq,
                observed_at_ms,
                source: options.source.clone(),
                confidence: confidence_mean.clamp(0.0, 1.0),
                frame: frame_meta,
                observations: kept_observations.clone(),
            };
            batch
                .validate(&VisionValidationLimits::default())
                .map_err(|err| {
                    VisionRuntimeError::InvalidBatch(format!("frame {}: {err}", candidate.key))
                })?;
            adapt_vision_batch(&batch, round, &moment).map_err(|err| {
                VisionRuntimeError::InvalidBatch(format!(
                    "frame {} is not economy-compatible: {err}",
                    candidate.key
                ))
            })?;
            next_seq += 1;
            batch_seq = Some(batch.seq);
            round_used = Some(round);
            moment_used = Some(moment.clone());
            all_kept_confidences.extend(kept_observations.iter().map(observation_confidence));
            vision_batches.push(VisionBatchRecord {
                round,
                moment,
                batch,
            });
        }

        summary.frames_with_observations += usize::from(!kept_observations.is_empty());
        summary.observations_extracted += extracted_total;
        summary.low_confidence_dropped += low_dropped_total;
        summary.duplicates_suppressed += dup_suppressed_total;
        summary.observations_kept += kept_observations.len();
        frames.push(VisionFrameReport {
            key: candidate.key.clone(),
            frame_id: candidate.frame_id,
            session_id: candidate.session_id.clone(),
            captured_at_ms: candidate.captured_at_ms,
            observed_at_ms: candidate.observed_at_ms.or(candidate.captured_at_ms),
            width: candidate.width,
            height: candidate.height,
            kind_hint: candidate.kind_hint,
            trigger: candidate.trigger,
            source_kind: candidate.source_kind.clone(),
            display_index: candidate.display_index,
            correlation: candidate.correlation.clone(),
            correlation_source: frame.correlation_source.as_str().to_string(),
            targets: target_reports,
            observations_extracted: extracted_total,
            low_confidence_dropped: low_dropped_total,
            duplicates_suppressed: dup_suppressed_total,
            observations_kept: kept_observations.len(),
            round: round_used,
            moment: moment_used,
            batch_seq,
            warnings: frame_warnings,
            timings: if options.include_timings {
                Some(frame_timings)
            } else {
                None
            },
        });
    }

    summary.batches = vision_batches.len();
    if !all_kept_confidences.is_empty() {
        let min = all_kept_confidences
            .iter()
            .copied()
            .fold(f32::INFINITY, f32::min);
        let max = all_kept_confidences
            .iter()
            .copied()
            .fold(f32::NEG_INFINITY, f32::max);
        let mean = all_kept_confidences.iter().sum::<f32>() / all_kept_confidences.len() as f32;
        summary.confidence_min = min;
        summary.confidence_max = max;
        summary.confidence_mean = mean;
    }

    let info = first_info.unwrap_or_default();
    let provider = if info.provider.trim().is_empty() {
        "local-ocr".to_string()
    } else {
        info.provider.clone()
    };
    let backend = if info.backend.trim().is_empty() {
        extractor.backend_name().to_string()
    } else {
        format!("{}+{}", info.backend, extractor.backend_name())
    };
    let model_tier = if info.tier.trim().is_empty() {
        config.model_tier.as_str().to_string()
    } else {
        info.tier.clone()
    };
    let model_version = if info.model_version.trim().is_empty() {
        config.model_tier.model_version()
    } else {
        info.model_version.clone()
    };
    Ok(VisionRunReport {
        kind: VISION_RUNTIME_REPORT_KIND.to_string(),
        schema_version: VISION_RUNTIME_SCHEMA_VERSION,
        provider,
        backend,
        model_tier,
        model_version,
        layout_profile: layout.id.clone(),
        source: options.source.clone(),
        selection,
        frames,
        vision_batches,
        summary,
        warnings: backend_warnings,
    })
}

/// Analyze frames from the external probe + `gegenschlag-vision` CLI pipeline
/// for a fixture manifest.
pub fn analyze_fixture_with_external(
    config: &VisionRuntimeConfig,
    manifest_path: &Path,
    options: &VisionRunOptions,
) -> Result<VisionRunReport, VisionRuntimeError> {
    if !config.enabled {
        return Err(VisionRuntimeError::Disabled);
    }
    let loaded = load_fixture_frames(manifest_path)?;
    let mut ocr = ExternalOcrProbeBackend::from_config(config)?;
    let mut extractor = CliExtractionBackend::from_config(config)?;
    run_loaded_frames(&loaded, config, options, &mut ocr, &mut extractor)
}

/// Analyze captured frames from a stored session capture manifest using the
/// external probe + CLI pipeline.
pub fn analyze_session_with_external(
    config: &VisionRuntimeConfig,
    data_dir: &Path,
    session_id: &str,
    frame_ids: Option<&[u64]>,
    options: &VisionRunOptions,
) -> Result<VisionRunReport, VisionRuntimeError> {
    if !config.enabled {
        return Err(VisionRuntimeError::Disabled);
    }
    let loaded = load_session_frames(data_dir, session_id, frame_ids)?;
    let mut ocr = ExternalOcrProbeBackend::from_config(config)?;
    let mut extractor = CliExtractionBackend::from_config(config)?;
    run_loaded_frames(&loaded, config, options, &mut ocr, &mut extractor)
}

/// Plan frames from a stored session capture manifest (no models/probe needed).
pub fn plan_session_frames(
    data_dir: &Path,
    session_id: &str,
    frame_ids: Option<&[u64]>,
    layout: &RoiProfile,
    policy: &FrameSelectionPolicy,
    options: &VisionRunOptions,
) -> Result<VisionPlanReport, VisionRuntimeError> {
    let loaded = load_session_frames(data_dir, session_id, frame_ids)?;
    plan_loaded_frames(&loaded, layout, policy, options)
}

/// Plan frames from a fixture manifest (no models/probe needed).
pub fn plan_fixture_frames(
    manifest_path: &Path,
    layout: &RoiProfile,
    policy: &FrameSelectionPolicy,
    options: &VisionRunOptions,
) -> Result<VisionPlanReport, VisionRuntimeError> {
    let loaded = load_fixture_frames(manifest_path)?;
    plan_loaded_frames(&loaded, layout, policy, options)
}

/// Helper used by tests to construct a descriptor independent of config.
pub fn model_version_for_tier(tier: ModelTier) -> String {
    tier.model_version()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::load_roster;
    use crate::manifest::CorrelationSource;
    use gegenschlag_core::identity::IdentityResolver;
    use gegenschlag_core::vision::ocr::OcrToken;
    use gegenschlag_core::vision::runtime::{
        OcrResponse, VisionExtractionBackend, VisionExtractionRequest,
    };
    use gegenschlag_core::vision::{VisionError, VisionObservation};
    use std::fs;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    struct FakeOcr {
        killfeed_tokens: Vec<OcrToken>,
        scoreboard_tokens: Vec<OcrToken>,
        fail: bool,
    }

    impl OcrBackend for FakeOcr {
        fn info(&self) -> OcrBackendInfo {
            OcrBackendInfo {
                provider: "fake-local".into(),
                backend: "fake".into(),
                tier: "fake".into(),
                model_version: "fake-v1".into(),
                mnn_version: None,
                ocr_rs_version: None,
                capabilities: Default::default(),
            }
        }

        fn recognize(&mut self, request: &OcrRequest) -> Result<OcrResponse, VisionError> {
            if self.fail {
                return Err(VisionError::BackendFailed("synthetic failure".into()));
            }
            let tokens = match request.target {
                VisionRoiTarget::Killfeed => self.killfeed_tokens.clone(),
                VisionRoiTarget::Scoreboard => self.scoreboard_tokens.clone(),
            };
            Ok(OcrResponse {
                tokens,
                info: self.info(),
                metrics: OcrRunMetrics::default(),
                warnings: vec![],
            })
        }
    }

    fn fixture_tokens(name: &str) -> Vec<OcrToken> {
        let text =
            fs::read_to_string(repo_root().join("fixtures/vision/tokens").join(name)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let mut out = Vec::new();
        for item in value["results"].as_array().unwrap() {
            let bbox = &item["bbox"];
            out.push(OcrToken::new(
                item["text"].as_str().unwrap(),
                item["confidence"].as_f64().unwrap() as f32,
                gegenschlag_core::vision::ocr::OcrBbox::new(
                    bbox["x"].as_f64().unwrap() as f32,
                    bbox["y"].as_f64().unwrap() as f32,
                    bbox["w"].as_f64().unwrap() as f32,
                    bbox["h"].as_f64().unwrap() as f32,
                ),
            ));
        }
        out
    }

    fn fake_loaded() -> Vec<LoadedFrame> {
        let manifest = repo_root().join("fixtures/vision/runtime/fixture_manifest.json");
        let loaded = load_fixture_frames(&manifest).unwrap();
        loaded
            .into_iter()
            .filter(|f| f.candidate.key == "s1_05" || f.candidate.key == "s1_19")
            .collect()
    }

    fn test_config(dedup_window_ms: u64, min_obs: f32) -> VisionRuntimeConfig {
        VisionRuntimeConfig {
            enabled: false,
            model_tier: ModelTier::Small,
            filters: ObservationFilterConfig {
                min_confidence: min_obs,
                dedup_window_ms,
            },
            frame_selection: FrameSelectionPolicy::default(),
            ..Default::default()
        }
    }

    #[test]
    fn core_extraction_backend_matches_committed_bridge_fixtures() {
        let roster_path = repo_root().join("fixtures/vision/tokens/roster.json");
        let resolver: IdentityResolver = load_roster(&roster_path).unwrap();
        let mut extractor = crate::backend::CoreExtractionBackend::new(Some(resolver));
        let layout = RoiProfile::cs2_default();
        let request = VisionExtractionRequest {
            frame_key: "killfeed".into(),
            target: VisionRoiTarget::Killfeed,
            frame_width: 1366,
            frame_height: 768,
            tokens: fixture_tokens("killfeed_tokens.json"),
            layout: layout.clone(),
            min_token_confidence: None,
            min_row_confidence: None,
            observed_at_ms: 1766658000000,
            frame_id: Some(42),
            captured_at_ms: Some(1766657999990),
            model_version: "synthetic-fixture".into(),
        };
        let output = extractor.extract(&request).unwrap();
        let bridge: Value = serde_json::from_str(
            &fs::read_to_string(repo_root().join("fixtures/vision/bridge/killfeed_bridge.json"))
                .unwrap(),
        )
        .unwrap();
        let expected: Vec<VisionObservation> =
            serde_json::from_value(bridge["batch"]["observations"].clone()).unwrap();
        assert_eq!(output.observations, expected);

        let scoreboard_roster = repo_root().join("fixtures/vision/tokens/scoreboard_roster.json");
        let resolver = load_roster(&scoreboard_roster).unwrap();
        let mut extractor = crate::backend::CoreExtractionBackend::new(Some(resolver));
        let request = VisionExtractionRequest {
            frame_key: "scoreboard".into(),
            target: VisionRoiTarget::Scoreboard,
            frame_width: 2560,
            frame_height: 1440,
            tokens: fixture_tokens("scoreboard_1440p_equip_tokens.json"),
            layout,
            min_token_confidence: None,
            min_row_confidence: None,
            observed_at_ms: 1766658001000,
            frame_id: Some(43),
            captured_at_ms: Some(1766658000990),
            model_version: "synthetic-fixture".into(),
        };
        let output = extractor.extract(&request).unwrap();
        let bridge: Value = serde_json::from_str(
            &fs::read_to_string(repo_root().join("fixtures/vision/bridge/scoreboard_bridge.json"))
                .unwrap(),
        )
        .unwrap();
        let expected: Vec<VisionObservation> =
            serde_json::from_value(bridge["batch"]["observations"].clone()).unwrap();
        assert_eq!(output.observations, expected);
    }

    #[test]
    fn run_loaded_frames_dedups_filters_and_preserves_correlation() {
        let loaded = fake_loaded();
        let mut ocr = FakeOcr {
            killfeed_tokens: fixture_tokens("killfeed_tokens.json"),
            scoreboard_tokens: vec![],
            fail: false,
        };
        let mut extractor = crate::backend::CoreExtractionBackend::new(Some(
            load_roster(&repo_root().join("fixtures/vision/tokens/roster.json")).unwrap(),
        ));
        let config = test_config(0, 0.5);
        let options = VisionRunOptions::default();
        let report =
            run_loaded_frames(&loaded, &config, &options, &mut ocr, &mut extractor).unwrap();
        assert_eq!(report.kind, VISION_RUNTIME_REPORT_KIND);
        assert_eq!(report.selection.selected, 2);
        assert_eq!(report.frames.len(), 2);
        assert_eq!(report.frames[0].key, "s1_05");
        assert_eq!(report.frames[1].key, "s1_19");
        assert_eq!(report.frames[0].correlation_source, "fixture_gsi_samples");
        let corr = report.frames[0].correlation.as_ref().unwrap();
        assert_eq!(corr.delta_ms, Some(6235));
        assert_eq!(
            corr.match_quality,
            gegenschlag_core::capture::CorrelationQuality::OutsideTolerance
        );
        assert_eq!(report.frames[0].round, Some(5));
        assert_eq!(report.frames[0].moment.as_deref(), Some("live"));
        assert_eq!(report.frames[0].observations_kept, 3);
        assert_eq!(report.frames[1].observations_kept, 3);
        assert_eq!(report.vision_batches.len(), 2);
        assert_eq!(report.vision_batches[0].round, 5);
        assert_eq!(report.vision_batches[0].moment, "live");
        assert_eq!(report.vision_batches[0].batch.observations.len(), 3);
        assert_eq!(report.vision_batches[0].batch.frame.as_ref().unwrap().id, 5);
        assert_eq!(report.vision_batches[1].batch.seq, 2);
        assert!(report.frames[0]
            .warnings
            .iter()
            .any(|w| w.contains("outside tolerance")));
        report.vision_batches.iter().for_each(|record| {
            record
                .batch
                .validate(&VisionValidationLimits::default())
                .unwrap();
            adapt_vision_batch(&record.batch, record.round, &record.moment).unwrap();
        });
        let payload = report.economy_observe_payload();
        assert_eq!(payload["visionBatches"].as_array().unwrap().len(), 2);
        assert!(!serde_json::to_string(&report)
            .unwrap()
            .contains("obs_capture_s1_05"));

        // With a dedup window spanning both frames, identical observations are suppressed.
        let dedup_config = test_config(60_000, 0.5);
        let report =
            run_loaded_frames(&loaded, &dedup_config, &options, &mut ocr, &mut extractor).unwrap();
        assert_eq!(report.frames[0].observations_kept, 3);
        assert_eq!(report.frames[1].observations_kept, 0);
        assert_eq!(report.frames[1].duplicates_suppressed, 3);
        assert_eq!(report.vision_batches.len(), 1);
        assert_eq!(report.summary.duplicates_suppressed, 3);

        // High confidence filter drops all observations -> no batches and no round required.
        let mut loaded_uncorrelated = fake_loaded();
        for frame in &mut loaded_uncorrelated {
            frame.candidate.correlation = None;
            frame.correlation_source = CorrelationSource::Unavailable;
        }
        let report = run_loaded_frames(
            &loaded_uncorrelated,
            &test_config(0, 0.99),
            &options,
            &mut ocr,
            &mut extractor,
        )
        .unwrap();
        assert!(report.vision_batches.is_empty());
        assert_eq!(report.summary.observations_kept, 0);
        assert!(report.frames[0]
            .warnings
            .iter()
            .any(|w| w.contains("correlation unavailable")));
    }

    #[test]
    fn run_loaded_frames_errors_on_missing_round_or_backend_failure() {
        let mut loaded = fake_loaded();
        for frame in &mut loaded {
            frame.candidate.correlation = None;
        }
        let mut ocr = FakeOcr {
            killfeed_tokens: fixture_tokens("killfeed_tokens.json"),
            scoreboard_tokens: vec![],
            fail: false,
        };
        let mut extractor = crate::backend::CoreExtractionBackend::new(Some(
            load_roster(&repo_root().join("fixtures/vision/tokens/roster.json")).unwrap(),
        ));
        let err = run_loaded_frames(
            &loaded,
            &test_config(0, 0.5),
            &VisionRunOptions::default(),
            &mut ocr,
            &mut extractor,
        )
        .unwrap_err();
        assert_eq!(err.code(), "VISION_ROUND_UNAVAILABLE");

        let options = VisionRunOptions {
            round: Some(5),
            ..Default::default()
        };
        let report = run_loaded_frames(
            &loaded,
            &test_config(0, 0.5),
            &options,
            &mut ocr,
            &mut extractor,
        )
        .unwrap();
        assert_eq!(report.vision_batches[0].batch.observations.len(), 3);

        let mut failing = FakeOcr {
            killfeed_tokens: vec![],
            scoreboard_tokens: vec![],
            fail: true,
        };
        let err = run_loaded_frames(
            &loaded,
            &test_config(0, 0.5),
            &options,
            &mut failing,
            &mut extractor,
        )
        .unwrap_err();
        assert_eq!(err.code(), "VISION_PROBE_FAILED");
    }

    #[test]
    fn frame_selection_and_plan_report_cover_filters_and_roi() {
        let loaded = fake_loaded();
        let policy = FrameSelectionPolicy {
            require_within_tolerance: true,
            ..Default::default()
        };
        let report = plan_loaded_frames(
            &loaded,
            &RoiProfile::cs2_default(),
            &policy,
            &VisionRunOptions::default(),
        )
        .unwrap();
        assert_eq!(report.selection.frames_input, 2);
        assert_eq!(report.selection.selected, 0);
        assert_eq!(report.frames.len(), 0);
        assert!(report
            .selection
            .skipped
            .iter()
            .all(|s| s.reason == "outside_tolerance"));

        let options = VisionRunOptions {
            kind: VisionRoiMode::Scoreboard,
            frame_keys: Some(vec!["s1_05".into()]),
            ..Default::default()
        };
        let report = plan_loaded_frames(
            &loaded,
            &RoiProfile::cs2_default(),
            &FrameSelectionPolicy::default(),
            &options,
        )
        .unwrap();
        assert_eq!(report.frames.len(), 1);
        assert_eq!(report.frames[0].key, "s1_05");
        assert_eq!(report.frames[0].rois.len(), 1);
        assert_eq!(report.frames[0].rois[0].target, VisionRoiTarget::Scoreboard);
        assert_eq!(
            report.frames[0].rois[0].roi,
            PixelRect::new(220, 185, 930, 390)
        );
        assert_eq!(report.selection.skipped.len(), 1);
        assert_eq!(report.selection.skipped[0].reason, "key_filtered");
    }
}
