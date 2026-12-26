//! Pure local vision runtime contracts: frame selection, ROI planning, OCR
//! backend traits, extraction backend traits and observation filtering/dedup.
//!
//! No IO, subprocesses, images, models or network are used here. Concrete
//! local runners live in `gegenschlag-vision-runtime`; the engine default
//! remains the disabled stub unless a local provider is explicitly configured.

use crate::capture::{CaptureTrigger, FrameRecord, GsiCorrelation};
use crate::vision::layout::{NormalizedRect, PixelRect, RoiProfile};
use crate::vision::ocr::OcrToken;
use crate::vision::{ObservationBatch, VisionCapabilities, VisionError, VisionObservation};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// ROI target extracted from one captured frame.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum VisionRoiTarget {
    /// Killfeed region (top-right HUD).
    Killfeed,
    /// Full scoreboard overlay region.
    Scoreboard,
}

impl VisionRoiTarget {
    /// Stable string label used in JSON and CLI arguments.
    pub fn as_str(&self) -> &'static str {
        match self {
            VisionRoiTarget::Killfeed => "killfeed",
            VisionRoiTarget::Scoreboard => "scoreboard",
        }
    }

    /// Parse a target label (`killfeed`/`scoreboard`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "killfeed" | "kill_feed" => Some(VisionRoiTarget::Killfeed),
            "scoreboard" | "score_board" => Some(VisionRoiTarget::Scoreboard),
            _ => None,
        }
    }

    /// All supported targets in deterministic order.
    pub fn all() -> [VisionRoiTarget; 2] {
        [VisionRoiTarget::Killfeed, VisionRoiTarget::Scoreboard]
    }
}

/// Requested ROI mode for a runtime pass (`auto` uses the frame hint, else
/// killfeed; no implicit multi-ROI inference is claimed).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum VisionRoiMode {
    /// Use `frame.kind_hint` when present, otherwise [`VisionRoiTarget::Killfeed`].
    #[default]
    Auto,
    /// Only the killfeed ROI.
    Killfeed,
    /// Only the scoreboard ROI.
    Scoreboard,
}

impl VisionRoiMode {
    /// Stable string label.
    pub fn as_str(&self) -> &'static str {
        match self {
            VisionRoiMode::Auto => "auto",
            VisionRoiMode::Killfeed => "killfeed",
            VisionRoiMode::Scoreboard => "scoreboard",
        }
    }

    /// Parse a mode label (`auto`/`killfeed`/`scoreboard`).
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "auto" => Some(VisionRoiMode::Auto),
            "killfeed" | "kill_feed" => Some(VisionRoiMode::Killfeed),
            "scoreboard" | "score_board" => Some(VisionRoiMode::Scoreboard),
            _ => None,
        }
    }

    /// Resolve target(s) for a frame with an optional manifest hint.
    pub fn targets(&self, hint: Option<VisionRoiTarget>) -> Vec<VisionRoiTarget> {
        match self {
            VisionRoiMode::Auto => vec![hint.unwrap_or(VisionRoiTarget::Killfeed)],
            VisionRoiMode::Killfeed => vec![VisionRoiTarget::Killfeed],
            VisionRoiMode::Scoreboard => vec![VisionRoiTarget::Scoreboard],
        }
    }
}

/// One concrete ROI plan for a frame target.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionRoiPlan {
    /// Target kind.
    pub target: VisionRoiTarget,
    /// Pixel rectangle in source frame coordinates.
    pub roi: PixelRect,
    /// Normalized profile rectangle used to derive `roi`.
    pub normalized: NormalizedRect,
}

/// Plan the pixel ROI(s) for one frame using the selected mode/profile.
pub fn plan_frame_rois(
    profile: &RoiProfile,
    frame_width: u32,
    frame_height: u32,
    mode: VisionRoiMode,
    hint: Option<VisionRoiTarget>,
) -> Vec<VisionRoiPlan> {
    if frame_width == 0 || frame_height == 0 {
        return Vec::new();
    }
    mode.targets(hint)
        .into_iter()
        .map(|target| {
            let normalized = match target {
                VisionRoiTarget::Killfeed => profile.killfeed,
                VisionRoiTarget::Scoreboard => profile.scoreboard,
            };
            VisionRoiPlan {
                target,
                roi: normalized.to_pixels(frame_width, frame_height),
                normalized,
            }
        })
        .collect()
}

/// One captured/imported frame candidate for local vision analysis.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionFrameCandidate {
    /// Stable caller-local frame key (`s1_05`, `frame-00000005`).
    pub key: String,
    /// Optional OBS/capture frame id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// Optional GSI session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Frame capture timestamp (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Optional explicit observation timestamp override (defaults to capture time).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Optional ROI hint (used by `auto` mode).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind_hint: Option<VisionRoiTarget>,
    /// Optional capture trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CaptureTrigger>,
    /// Optional capture source kind label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional display/monitor index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<u32>,
    /// Explicit GSI correlation metadata from the capture manifest / fixture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<GsiCorrelation>,
}

impl VisionFrameCandidate {
    /// Build a candidate from a persisted OBS capture `FrameRecord`
    /// (correlation metadata is preserved, not recomputed).
    pub fn from_frame_record(record: &FrameRecord) -> Self {
        Self {
            key: format!("frame-{:08}", record.frame_id),
            frame_id: Some(record.frame_id),
            session_id: Some(record.session_id.clone()),
            captured_at_ms: Some(record.captured_at_ms),
            observed_at_ms: Some(record.captured_at_ms),
            width: record.width,
            height: record.height,
            kind_hint: None,
            trigger: Some(record.trigger),
            source_kind: Some(record.source_kind.clone()),
            display_index: Some(record.display_index),
            correlation: Some(record.correlation.clone()),
        }
    }
}

/// Pure frame selection policy applied before OCR.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct FrameSelectionPolicy {
    /// Allowed capture triggers (empty = all).
    pub triggers: Vec<CaptureTrigger>,
    /// Allowed frame kind hints (empty = all).
    pub kinds: Vec<VisionRoiTarget>,
    /// Maximum selected frames (`None` = unlimited).
    pub max_frames: Option<usize>,
    /// Minimum spacing between selected captures (0 = disabled).
    pub min_capture_spacing_ms: u64,
    /// Require correlation `withinTolerance == true`.
    pub require_within_tolerance: bool,
    /// Require a capture timestamp.
    pub require_capture_time: bool,
    /// Require correlation metadata.
    pub require_correlation: bool,
}

/// Why a candidate frame was not selected.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FrameSelectionSkip {
    /// Candidate key.
    pub key: String,
    /// Stable skip reason label.
    pub reason: String,
}

/// Result of applying a frame selection policy.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FrameSelectionResult {
    /// Selected candidates in deterministic analysis order.
    pub selected: Vec<VisionFrameCandidate>,
    /// Skipped candidates with reasons.
    pub skipped: Vec<FrameSelectionSkip>,
}

/// Pure frame selector trait.
pub trait VisionFrameSelector {
    /// Select frames deterministically from candidates.
    fn select(&self, frames: &[VisionFrameCandidate]) -> FrameSelectionResult;
}

/// Default policy-backed frame selector.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PolicyFrameSelector {
    /// Selection policy.
    pub policy: FrameSelectionPolicy,
}

impl PolicyFrameSelector {
    /// Build a selector from a policy.
    pub fn new(policy: FrameSelectionPolicy) -> Self {
        Self { policy }
    }
}

/// Deterministic ordering key: capture time (missing last), key, frame id.
fn candidate_order_key(frame: &VisionFrameCandidate) -> (u8, u64, &str, u64) {
    match frame.captured_at_ms {
        Some(ms) => (
            0,
            ms,
            frame.key.as_str(),
            frame.frame_id.unwrap_or(u64::MAX),
        ),
        None => (1, 0, frame.key.as_str(), frame.frame_id.unwrap_or(u64::MAX)),
    }
}

impl VisionFrameSelector for PolicyFrameSelector {
    fn select(&self, frames: &[VisionFrameCandidate]) -> FrameSelectionResult {
        let policy = &self.policy;
        let mut ordered: Vec<&VisionFrameCandidate> = frames.iter().collect();
        ordered.sort_by(|a, b| candidate_order_key(a).cmp(&candidate_order_key(b)));

        let mut selected = Vec::new();
        let mut skipped = Vec::new();
        let mut seen_keys = std::collections::BTreeSet::new();
        let mut last_selected_at: Option<u64> = None;

        for frame in ordered {
            let skip = |reason: &str| FrameSelectionSkip {
                key: frame.key.clone(),
                reason: reason.to_string(),
            };
            if !seen_keys.insert(frame.key.clone()) {
                skipped.push(skip("duplicate_key"));
                continue;
            }
            if frame.width == 0 || frame.height == 0 {
                skipped.push(skip("invalid_dimensions"));
                continue;
            }
            if !policy.triggers.is_empty() {
                let matches = frame
                    .trigger
                    .map(|trigger| policy.triggers.contains(&trigger))
                    .unwrap_or(false);
                if !matches {
                    skipped.push(skip("trigger_filtered"));
                    continue;
                }
            }
            if !policy.kinds.is_empty() {
                let matches = frame
                    .kind_hint
                    .map(|kind| policy.kinds.contains(&kind))
                    .unwrap_or(false);
                if !matches {
                    skipped.push(skip("kind_filtered"));
                    continue;
                }
            }
            if policy.require_capture_time && frame.captured_at_ms.is_none() {
                skipped.push(skip("missing_capture_time"));
                continue;
            }
            if policy.require_correlation && frame.correlation.is_none() {
                skipped.push(skip("missing_correlation"));
                continue;
            }
            if policy.require_within_tolerance
                && !frame
                    .correlation
                    .as_ref()
                    .map(|c| c.within_tolerance)
                    .unwrap_or(false)
            {
                skipped.push(skip("outside_tolerance"));
                continue;
            }
            if policy.min_capture_spacing_ms > 0 {
                if let (Some(previous), Some(current)) = (last_selected_at, frame.captured_at_ms) {
                    if current.saturating_sub(previous) < policy.min_capture_spacing_ms {
                        skipped.push(skip("capture_spacing"));
                        continue;
                    }
                }
            }
            if let Some(max) = policy.max_frames {
                if selected.len() >= max {
                    skipped.push(skip("max_frames"));
                    continue;
                }
            }
            if let Some(captured) = frame.captured_at_ms {
                last_selected_at = Some(captured);
            }
            selected.push(frame.clone());
        }
        FrameSelectionResult { selected, skipped }
    }
}

/// One ROI OCR request for an external/model-free backend.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OcrRequest {
    /// Caller-local frame key.
    pub frame_key: String,
    /// Opaque image reference (local path for external backends; never
    /// serialized into protocol reports).
    pub image_ref: String,
    /// Source frame width.
    pub frame_width: u32,
    /// Source frame height.
    pub frame_height: u32,
    /// Pixel ROI to OCR (already computed from normalized profile).
    pub roi: PixelRect,
    /// ROI target kind.
    pub target: VisionRoiTarget,
    /// Minimum OCR recognition confidence passed to the backend.
    pub min_confidence: f32,
    /// OCR worker thread budget.
    pub threads: u32,
    /// Optional target size for scale-variance validation (`--resize`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resize: Option<(u32, u32)>,
}

/// Backend/model identity reported by OCR/extraction backends.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct OcrBackendInfo {
    /// Provider label (`local-ocr`/`fake`).
    pub provider: String,
    /// Backend implementation label (`external-probe`/`core`/`fake`).
    pub backend: String,
    /// Model tier (`small`/`medium`/`fake`).
    pub tier: String,
    /// Model/version label (no local paths).
    pub model_version: String,
    /// Optional MNN runtime version reported by the probe.
    #[serde(default)]
    pub mnn_version: Option<String>,
    /// Optional ocr-rs version reported by the probe.
    #[serde(default)]
    pub ocr_rs_version: Option<String>,
    /// Provider capabilities (additive metadata).
    #[serde(default)]
    pub capabilities: VisionCapabilities,
}

/// Optional latency/RSS metrics from one OCR invocation (probe-reported).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OcrRunMetrics {
    /// Model load time in ms (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_ms: Option<f64>,
    /// Cold recognize time in ms (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recognize_ms: Option<f64>,
    /// Total process elapsed time in ms (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<f64>,
    /// Peak resident set size in KiB (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_rss_kb: Option<u64>,
    /// Observed OS threads (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads_observed: Option<u32>,
    /// User CPU seconds (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_user_s: Option<f64>,
    /// System CPU seconds (if reported).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_sys_s: Option<f64>,
}

/// Output of one OCR backend invocation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OcrResponse {
    /// Recognized OCR tokens in source frame coordinates.
    pub tokens: Vec<OcrToken>,
    /// Backend/model info (may refine runtime versions over `info()`).
    pub info: OcrBackendInfo,
    /// Optional latency/RSS metrics.
    #[serde(default)]
    pub metrics: OcrRunMetrics,
    /// Nonfatal backend warnings (no paths/secrets).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Pure OCR backend trait implemented by external probe adapters and tests.
pub trait OcrBackend {
    /// Static backend/model descriptor.
    fn info(&self) -> OcrBackendInfo;

    /// Run OCR on one frame ROI.
    fn recognize(&mut self, request: &OcrRequest) -> Result<OcrResponse, VisionError>;
}

/// Extraction request from OCR tokens into observations.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionExtractionRequest {
    /// Caller-local frame key.
    pub frame_key: String,
    /// Target ROI kind.
    pub target: VisionRoiTarget,
    /// Source frame width.
    pub frame_width: u32,
    /// Source frame height.
    pub frame_height: u32,
    /// OCR tokens in source frame coordinates.
    pub tokens: Vec<OcrToken>,
    /// Active normalized ROI profile.
    pub layout: RoiProfile,
    /// Optional killfeed token confidence override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_token_confidence: Option<f32>,
    /// Optional killfeed row confidence override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_row_confidence: Option<f32>,
    /// Observation timestamp used by CLI bridge calls (epoch ms).
    pub observed_at_ms: u64,
    /// Optional frame metadata for CLI bridge calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// Optional capture timestamp for CLI bridge calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Model/version label reported in bridge metadata.
    pub model_version: String,
}

/// Output of one extraction backend invocation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct VisionExtractionOutput {
    /// Extracted vision observations.
    pub observations: Vec<VisionObservation>,
    /// Nonfatal extraction warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    /// Explicit extraction assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Pure extraction backend trait (core extraction or external `gegenschlag-vision` CLI).
pub trait VisionExtractionBackend {
    /// Static backend label (`core`/`external-cli`/`fake`).
    fn backend_name(&self) -> &str;

    /// Extract structured observations from OCR tokens.
    fn extract(
        &mut self,
        request: &VisionExtractionRequest,
    ) -> Result<VisionExtractionOutput, VisionError>;
}

/// Confidence/dedup filter configuration applied across frames.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct ObservationFilterConfig {
    /// Minimum observation confidence kept (`0..=1`).
    pub min_confidence: f32,
    /// Dedup time window in ms (0 disables dedup).
    pub dedup_window_ms: u64,
}

impl Default for ObservationFilterConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.5,
            dedup_window_ms: 5_000,
        }
    }
}

impl ObservationFilterConfig {
    /// Validate bounds.
    pub fn validate(&self) -> Result<(), VisionError> {
        if !self.min_confidence.is_finite() || !(0.0..=1.0).contains(&self.min_confidence) {
            return Err(VisionError::InvalidConfig(format!(
                "min_confidence out of range: {}",
                self.min_confidence
            )));
        }
        Ok(())
    }
}

/// Observation confidence field.
pub fn observation_confidence(observation: &VisionObservation) -> f32 {
    match observation {
        VisionObservation::KillfeedKill { confidence, .. }
        | VisionObservation::ScoreboardRow { confidence, .. }
        | VisionObservation::BombEvent { confidence, .. }
        | VisionObservation::PlayerNameSeen { confidence, .. } => *confidence,
    }
}

fn norm_text_key(raw: &str) -> String {
    raw.trim().to_lowercase()
}

/// Deterministic content key used for cross-frame observation dedup.
pub fn observation_dedup_key(observation: &VisionObservation) -> String {
    match observation {
        VisionObservation::KillfeedKill {
            killer,
            victim,
            weapon,
            headshot,
            assists,
            killer_identity_key,
            victim_identity_key,
            assist_identity_keys,
            penetration,
            blinded,
            ..
        } => {
            let killer_key = killer_identity_key.clone().unwrap_or_else(|| {
                format!("name:{}", norm_text_key(killer.as_deref().unwrap_or("")))
            });
            let victim_key = victim_identity_key.clone().unwrap_or_else(|| {
                format!("name:{}", norm_text_key(victim.as_deref().unwrap_or("")))
            });
            let mut assist_keys: Vec<String> = if !assist_identity_keys.is_empty() {
                assist_identity_keys.clone()
            } else {
                assists
                    .iter()
                    .map(|name| format!("name:{}", norm_text_key(name)))
                    .collect()
            };
            assist_keys.sort();
            format!(
                "kill|{killer_key}|{victim_key}|{}|{}|{}|{:?}|{:?}",
                assist_keys.join(","),
                norm_text_key(weapon.as_deref().unwrap_or("")),
                headshot.map(|v| v.to_string()).unwrap_or_default(),
                penetration,
                blinded
            )
        }
        VisionObservation::ScoreboardRow {
            steamid_or_name,
            side,
            money,
            kills,
            deaths,
            equipment_value,
            assists,
            hs_percent,
            damage,
            alive,
            identity_key,
            canonical_name,
            ..
        } => {
            let identity = identity_key
                .clone()
                .unwrap_or_else(|| format!("name:{}", norm_text_key(steamid_or_name)));
            format!(
                "row|{identity}|{}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}",
                norm_text_key(side.as_deref().unwrap_or("")),
                money,
                kills,
                deaths,
                assists,
                hs_percent.map(f32::to_bits),
                damage,
                equipment_value,
                alive,
                canonical_name
                    .as_deref()
                    .map(norm_text_key)
                    .unwrap_or_default()
            )
        }
        VisionObservation::BombEvent { kind, .. } => format!("bomb|{}", kind.as_str()),
        VisionObservation::PlayerNameSeen { text, .. } => {
            format!("name|{}", norm_text_key(text))
        }
    }
}

#[derive(Clone, Debug)]
struct SeenObservation {
    last_at_ms: u64,
}

/// Filter outcome for one frame/target batch.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationFilterOutcome {
    /// Observations kept after confidence filter and dedup.
    pub kept: Vec<VisionObservation>,
    /// Observations dropped for low/invalid confidence.
    pub low_confidence_dropped: usize,
    /// Observations suppressed as duplicates inside the window.
    pub duplicates_suppressed: usize,
}

/// Stateful confidence/dedup filter. Keys are scoped by session id and time
/// window; duplicates keep the first deterministic occurrence.
#[derive(Clone, Debug)]
pub struct ObservationDedupFilter {
    config: ObservationFilterConfig,
    seen: BTreeMap<(Option<String>, String), SeenObservation>,
}

impl ObservationDedupFilter {
    /// Create a filter with validated config.
    pub fn new(config: ObservationFilterConfig) -> Result<Self, VisionError> {
        config.validate()?;
        Ok(Self {
            config,
            seen: BTreeMap::new(),
        })
    }

    /// Process observations for a frame scope/time.
    pub fn process(
        &mut self,
        observations: &[VisionObservation],
        session_scope: Option<&str>,
        observed_at_ms: u64,
    ) -> ObservationFilterOutcome {
        let mut outcome = ObservationFilterOutcome::default();
        for observation in observations {
            let confidence = observation_confidence(observation);
            if !confidence.is_finite() || !(0.0..=1.0).contains(&confidence) {
                outcome.low_confidence_dropped += 1;
                continue;
            }
            if confidence < self.config.min_confidence {
                outcome.low_confidence_dropped += 1;
                continue;
            }
            if self.config.dedup_window_ms > 0 {
                let key = (
                    session_scope.map(ToString::to_string),
                    observation_dedup_key(observation),
                );
                if let Some(seen) = self.seen.get(&key) {
                    let distance = match seen.last_at_ms.cmp(&observed_at_ms) {
                        std::cmp::Ordering::Greater => seen.last_at_ms - observed_at_ms,
                        std::cmp::Ordering::Less => observed_at_ms - seen.last_at_ms,
                        std::cmp::Ordering::Equal => 0,
                    };
                    if distance <= self.config.dedup_window_ms {
                        outcome.duplicates_suppressed += 1;
                        continue;
                    }
                }
                self.seen.insert(
                    key,
                    SeenObservation {
                        last_at_ms: observed_at_ms,
                    },
                );
            }
            outcome.kept.push(observation.clone());
        }
        outcome
    }
}

impl crate::vision::BombEventKind {
    fn as_str(&self) -> &'static str {
        match self {
            crate::vision::BombEventKind::Planted => "planted",
            crate::vision::BombEventKind::Defused => "defused",
            crate::vision::BombEventKind::Exploded => "exploded",
            crate::vision::BombEventKind::Dropped => "dropped",
            crate::vision::BombEventKind::PickedUp => "picked_up",
        }
    }
}

/// Validate an observation batch before handing it to `economy.observe`.
pub fn validate_batch(batch: &ObservationBatch) -> Result<(), VisionError> {
    batch.validate(&crate::vision::VisionValidationLimits::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::{correlate_frame, GsiFrameSample};
    use crate::rules::Side;
    use crate::vision::layout::RoiProfile;
    use crate::vision::ocr::OcrBbox;

    fn candidate(
        key: &str,
        frame_id: u64,
        captured_at_ms: u64,
        trigger: CaptureTrigger,
    ) -> VisionFrameCandidate {
        let correlation = correlate_frame(
            "sess-1",
            captured_at_ms,
            &[GsiFrameSample {
                seq: 1,
                received_at_ms: 1000,
                map: Some("de_dust2".into()),
                round: Some(5),
                round_phase: Some("live".into()),
                map_phase: Some("live".into()),
            }],
            250,
        );
        VisionFrameCandidate {
            key: key.to_string(),
            frame_id: Some(frame_id),
            session_id: Some("sess-1".into()),
            captured_at_ms: Some(captured_at_ms),
            observed_at_ms: Some(captured_at_ms),
            width: 1366,
            height: 768,
            kind_hint: Some(VisionRoiTarget::Killfeed),
            trigger: Some(trigger),
            source_kind: Some("xshm_input_v2".into()),
            display_index: Some(0),
            correlation: Some(correlation),
        }
    }

    #[test]
    fn selection_is_deterministic_and_applies_policy_filters() {
        let frames = vec![
            candidate("b", 2, 2000, CaptureTrigger::Timed),
            candidate("a", 1, 1000, CaptureTrigger::Manual),
            candidate("c", 3, 2600, CaptureTrigger::Timed),
            candidate("dup", 3, 2600, CaptureTrigger::Timed),
        ];
        let selector = PolicyFrameSelector::new(FrameSelectionPolicy {
            triggers: vec![CaptureTrigger::Timed],
            max_frames: Some(1),
            ..Default::default()
        });
        let result = selector.select(&frames);
        assert_eq!(result.selected.len(), 1);
        assert_eq!(result.selected[0].key, "b");
        assert!(result
            .skipped
            .iter()
            .any(|s| s.key == "c" && s.reason == "max_frames"));
        assert!(result
            .skipped
            .iter()
            .any(|s| s.key == "a" && s.reason == "trigger_filtered"));

        let selector = PolicyFrameSelector::new(FrameSelectionPolicy {
            min_capture_spacing_ms: 1000,
            ..Default::default()
        });
        let result = selector.select(&frames[..3]);
        let keys: Vec<&str> = result.selected.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert!(result
            .skipped
            .iter()
            .any(|s| s.key == "c" && s.reason == "capture_spacing"));
    }

    #[test]
    fn selection_tolerance_and_kind_filters_are_explicit() {
        let mut frames = vec![candidate("ok", 1, 1100, CaptureTrigger::Manual)];
        let mut outside = candidate("outside", 2, 5000, CaptureTrigger::Manual);
        outside.kind_hint = Some(VisionRoiTarget::Scoreboard);
        frames.push(outside);
        let selector = PolicyFrameSelector::new(FrameSelectionPolicy {
            require_within_tolerance: true,
            kinds: vec![VisionRoiTarget::Killfeed],
            ..Default::default()
        });
        let result = selector.select(&frames);
        assert_eq!(result.selected.len(), 1);
        assert_eq!(result.selected[0].key, "ok");
        assert!(result
            .skipped
            .iter()
            .any(|s| s.key == "outside" && s.reason == "kind_filtered"));

        let selector = PolicyFrameSelector::new(FrameSelectionPolicy {
            require_within_tolerance: true,
            ..Default::default()
        });
        let result = selector.select(&frames);
        assert!(result
            .skipped
            .iter()
            .any(|s| s.key == "outside" && s.reason == "outside_tolerance"));
    }

    #[test]
    fn frame_record_conversion_preserves_correlation_metadata() {
        let record = FrameRecord {
            frame_id: 7,
            session_id: "sess-1".into(),
            captured_at_ms: 5000,
            requested_at_ms: 4990,
            response_at_ms: 5010,
            request_latency_ms: 20,
            trigger: CaptureTrigger::Timed,
            source_name: "GegenschlagDisplay".into(),
            source_kind: "xshm_input_v2".into(),
            display_index: 0,
            roi: crate::capture::FrameRoi {
                x: 0,
                y: 0,
                width: 1366,
                height: 768,
            },
            width: 1366,
            height: 768,
            format: "jpg".into(),
            quality: Some(80),
            file_path: "capture/frames/frame-00000007.jpg".into(),
            bytes: 10,
            correlation: correlate_frame("sess-1", 5000, &[], 250),
        };
        let candidate = VisionFrameCandidate::from_frame_record(&record);
        assert_eq!(candidate.key, "frame-00000007");
        assert_eq!(candidate.frame_id, Some(7));
        assert_eq!(candidate.correlation, Some(record.correlation));
        assert_eq!(candidate.trigger, Some(CaptureTrigger::Timed));
    }

    #[test]
    fn roi_planning_scales_with_resolution_and_hints() {
        let profile = RoiProfile::cs2_default();
        let kf = plan_frame_rois(
            &profile,
            1366,
            768,
            VisionRoiMode::Killfeed,
            Some(VisionRoiTarget::Scoreboard),
        );
        assert_eq!(kf.len(), 1);
        assert_eq!(kf[0].target, VisionRoiTarget::Killfeed);
        assert_eq!(kf[0].roi, PixelRect::new(930, 40, 436, 195));

        let auto = plan_frame_rois(
            &profile,
            1920,
            1080,
            VisionRoiMode::Auto,
            Some(VisionRoiTarget::Scoreboard),
        );
        assert_eq!(auto.len(), 1);
        assert_eq!(auto[0].target, VisionRoiTarget::Scoreboard);
        assert!((auto[0].roi.x as f32 - 309.2).abs() < 2.0);
        assert!((auto[0].roi.w as f32 - 1307.2).abs() < 2.0);

        let auto_default = plan_frame_rois(&profile, 1366, 768, VisionRoiMode::Auto, None);
        assert_eq!(auto_default[0].target, VisionRoiTarget::Killfeed);
        assert!(plan_frame_rois(&profile, 0, 768, VisionRoiMode::Auto, None).is_empty());
    }

    #[test]
    fn observation_filter_applies_confidence_and_dedup_window_scoped_by_session() {
        let config = ObservationFilterConfig {
            min_confidence: 0.5,
            dedup_window_ms: 1000,
        };
        let mut filter = ObservationDedupFilter::new(config).unwrap();
        let kill = VisionObservation::KillfeedKill {
            killer: Some("alice".into()),
            victim: Some("bob".into()),
            weapon: Some("ak47".into()),
            headshot: Some(true),
            confidence: 0.9,
            assists: vec![],
            killer_identity_key: Some("id-a".into()),
            victim_identity_key: Some("id-b".into()),
            assist_identity_keys: vec![],
            penetration: None,
            blinded: None,
            weapon_icon_confidence: None,
            raw_text: None,
        };
        let low = VisionObservation::BombEvent {
            kind: crate::vision::BombEventKind::Planted,
            confidence: 0.2,
        };
        let first = filter.process(&[kill.clone(), low], Some("s1"), 1000);
        assert_eq!(first.kept.len(), 1);
        assert_eq!(first.low_confidence_dropped, 1);
        assert_eq!(first.duplicates_suppressed, 0);

        let dup = filter.process(std::slice::from_ref(&kill), Some("s1"), 1500);
        assert!(dup.kept.is_empty());
        assert_eq!(dup.duplicates_suppressed, 1);

        // Different session scope is not deduped.
        let other = filter.process(std::slice::from_ref(&kill), Some("s2"), 1500);
        assert_eq!(other.kept.len(), 1);

        // After the window expires within the same session it is accepted again.
        let later = filter.process(std::slice::from_ref(&kill), Some("s1"), 2600);
        assert_eq!(later.kept.len(), 1);
    }

    #[test]
    fn observation_helpers_and_config_validation() {
        let obs = VisionObservation::ScoreboardRow {
            steamid_or_name: "id-a".into(),
            side: Some("CT".into()),
            money: Some(2500),
            kills: Some(3),
            deaths: Some(1),
            equipment_value: Some(4000),
            confidence: 0.8,
            assists: Some(1),
            hs_percent: Some(50.0),
            damage: Some(300),
            alive: Some(true),
            identity_key: Some("id-a".into()),
            canonical_name: Some("alice".into()),
        };
        assert_eq!(observation_confidence(&obs), 0.8);
        let key = observation_dedup_key(&obs);
        assert!(key.starts_with("row|id-a|ct|"));
        assert_eq!(
            observation_dedup_key(&VisionObservation::PlayerNameSeen {
                text: "Alice ".into(),
                confidence: 0.9,
            }),
            "name|alice"
        );
        let token = OcrToken::new("alice", 0.9, OcrBbox::new(1.0, 2.0, 3.0, 4.0));
        assert_eq!(token.normalized_text(), "alice");
        assert!(ObservationFilterConfig {
            min_confidence: 2.0,
            dedup_window_ms: 0
        }
        .validate()
        .is_err());
        let _ = Side::CT;
    }
}
