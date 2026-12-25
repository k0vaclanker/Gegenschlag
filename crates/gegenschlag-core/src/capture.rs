//! Pure frame-capture descriptors and GSI<->frame correlation types.
//!
//! No IO, process control or network here: this module only defines the
//! serializable manifest shape and deterministic timestamp correlation against
//! already-received GSI payload samples. Actual OBS/display-capture integration
//! lives in `gegenschlag-capture` and the engine runtime.

use serde::{Deserialize, Serialize};

/// Manifest format tag (no backwards-compatibility promise).
pub const FRAME_MANIFEST_FORMAT: u32 = 0;

/// Default maximum |frame time - GSI receive time| considered "within tolerance".
pub const DEFAULT_SKEW_TOLERANCE_MS: u64 = 250;

/// Default correlation assumptions exposed with every correlation record.
pub const CORRELATION_ASSUMPTIONS: &[&str] = &[
    "frame capturedAtMs is the midpoint of the OBS GetSourceScreenshot request/response timestamps",
    "deltaMs = frame.capturedAtMs - gsi.receivedAtMs (signed; positive means frame after payload receipt)",
    "GSI receivedAtMs is the sidecar HTTP listener receipt time; CS2 GSI buffer/throttle can lag game state",
    "nearest payload is chosen by absolute timestamp delta; this is a temporal correlation, not frame-exact game state",
];

/// One accepted GSI payload timestamp sample used for frame correlation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GsiFrameSample {
    /// Session-local payload sequence number.
    pub seq: u64,
    /// Listener receipt timestamp (epoch ms).
    pub received_at_ms: u64,
    /// Map name observed at this payload, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<String>,
    /// Round number observed, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
    /// Round phase string (`freezetime`/`live`/`over`/`unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_phase: Option<String>,
    /// Map phase string (`warmup`/`live`/`intermission`/`gameover`/`unknown`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_phase: Option<String>,
}

/// Why a frame was captured.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum CaptureTrigger {
    /// Timed periodic low-rate capture.
    #[default]
    Timed,
    /// Explicit on-demand `capture.screenshot` request.
    Manual,
    /// GSI round/phase/bomb transition trigger.
    Transition,
}

impl CaptureTrigger {
    /// Stable string label used in manifests/protocol.
    pub fn as_str(&self) -> &'static str {
        match self {
            CaptureTrigger::Timed => "timed",
            CaptureTrigger::Manual => "manual",
            CaptureTrigger::Transition => "transition",
        }
    }
}

/// Temporal correlation quality label (explicitly avoids false exactness).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationQuality {
    /// Nearest GSI payload is within the configured absolute skew tolerance.
    WithinTolerance,
    /// A nearest GSI payload exists but lies outside the skew tolerance.
    OutsideTolerance,
    /// No GSI payload sample was available in the active session.
    NoPayload,
}

/// Correlation of one captured frame with the nearest received GSI payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GsiCorrelation {
    /// Session id the frame/correlation belongs to.
    pub session_id: Option<String>,
    /// Nearest payload sequence (session-local), if any.
    pub payload_seq: Option<u64>,
    /// Nearest payload listener receipt timestamp (epoch ms), if any.
    pub payload_received_at_ms: Option<u64>,
    /// Signed delta `capturedAtMs - payloadReceivedAtMs` in ms.
    pub delta_ms: Option<i64>,
    /// Absolute delta in ms.
    pub abs_delta_ms: Option<u64>,
    /// Configured skew tolerance in ms.
    pub skew_tolerance_ms: u64,
    /// Whether `absDeltaMs <= skewToleranceMs`.
    pub within_tolerance: bool,
    /// Explicit quality classification.
    pub match_quality: CorrelationQuality,
    /// Round number from the nearest payload.
    pub round: Option<u32>,
    /// Round phase from the nearest payload.
    pub round_phase: Option<String>,
    /// Map name from the nearest payload.
    pub map: Option<String>,
    /// Map phase from the nearest payload.
    pub map_phase: Option<String>,
    /// Assumptions/caveats for interpreting this correlation.
    pub assumptions: Vec<String>,
}

/// Captured image rectangle within the source (full source bounds today).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FrameRoi {
    /// Left offset in source pixels.
    pub x: u32,
    /// Top offset in source pixels.
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// One persisted capture frame record (manifest entry).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FrameRecord {
    /// Monotonic per-session frame identifier (starts at 1).
    pub frame_id: u64,
    /// Session id the frame belongs to.
    pub session_id: String,
    /// Capture timestamp (epoch ms, midpoint of request/response).
    pub captured_at_ms: u64,
    /// Epoch ms before the OBS screenshot request was sent.
    pub requested_at_ms: u64,
    /// Epoch ms after the OBS screenshot response was received.
    pub response_at_ms: u64,
    /// OBS request/response latency in ms (`responseAtMs - requestedAtMs`).
    pub request_latency_ms: u64,
    /// Trigger that produced this frame.
    pub trigger: CaptureTrigger,
    /// OBS source name used for capture.
    pub source_name: String,
    /// OBS source kind (must be a display-capture kind).
    pub source_kind: String,
    /// Display/monitor index targeted.
    pub display_index: u32,
    /// Captured ROI (full source bounds; future cropping may narrow it).
    pub roi: FrameRoi,
    /// Captured image width in pixels.
    pub width: u32,
    /// Captured image height in pixels.
    pub height: u32,
    /// Image format (`png`/`jpg`/`jpeg`/`bmp`).
    pub format: String,
    /// Image compression quality hint `-1..=100`.
    pub quality: Option<i32>,
    /// Frame file path relative to the session directory.
    pub file_path: String,
    /// Frame file size in bytes.
    pub bytes: u64,
    /// GSI correlation metadata.
    pub correlation: GsiCorrelation,
}

/// Persisted per-session capture manifest (`capture/manifest.json`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FrameManifest {
    /// Format tag (`FRAME_MANIFEST_FORMAT`).
    pub format: u32,
    /// Session id.
    pub session_id: String,
    /// Retained frame records, oldest first.
    pub frames: Vec<FrameRecord>,
}

impl FrameManifest {
    /// Create an empty manifest for a session.
    pub fn new(session_id: impl Into<String>) -> Self {
        Self {
            format: FRAME_MANIFEST_FORMAT,
            session_id: session_id.into(),
            frames: Vec::new(),
        }
    }
}

fn abs_delta_ms(a: u64, b: u64) -> u64 {
    a.abs_diff(b)
}

/// Deterministically correlate a frame timestamp with the nearest GSI payload
/// sample. Tie-break: smaller absolute delta, then a payload received at or
/// before the frame over one after it, then lower sequence number.
///
/// The result is always an explicit temporal correlation with signed delta and
/// tolerance status; it never claims exact frame/state equality.
pub fn correlate_frame(
    session_id: &str,
    captured_at_ms: u64,
    samples: &[GsiFrameSample],
    skew_tolerance_ms: u64,
) -> GsiCorrelation {
    let assumptions: Vec<String> = CORRELATION_ASSUMPTIONS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let Some(best) = samples.iter().min_by(|a, b| {
        let da = abs_delta_ms(a.received_at_ms, captured_at_ms);
        let db = abs_delta_ms(b.received_at_ms, captured_at_ms);
        da.cmp(&db)
            .then_with(|| {
                let a_before = a.received_at_ms <= captured_at_ms;
                let b_before = b.received_at_ms <= captured_at_ms;
                // Prefer the payload that was already received at frame time.
                b_before.cmp(&a_before)
            })
            .then_with(|| a.seq.cmp(&b.seq))
    }) else {
        return GsiCorrelation {
            session_id: Some(session_id.to_string()),
            payload_seq: None,
            payload_received_at_ms: None,
            delta_ms: None,
            abs_delta_ms: None,
            skew_tolerance_ms,
            within_tolerance: false,
            match_quality: CorrelationQuality::NoPayload,
            round: None,
            round_phase: None,
            map: None,
            map_phase: None,
            assumptions,
        };
    };

    let delta = captured_at_ms as i128 - best.received_at_ms as i128;
    let delta_clamped = delta.clamp(i64::MIN as i128, i64::MAX as i128) as i64;
    let abs_delta = abs_delta_ms(captured_at_ms, best.received_at_ms);
    let within_tolerance = abs_delta <= skew_tolerance_ms;
    let match_quality = if within_tolerance {
        CorrelationQuality::WithinTolerance
    } else {
        CorrelationQuality::OutsideTolerance
    };
    GsiCorrelation {
        session_id: Some(session_id.to_string()),
        payload_seq: Some(best.seq),
        payload_received_at_ms: Some(best.received_at_ms),
        delta_ms: Some(delta_clamped),
        abs_delta_ms: Some(abs_delta),
        skew_tolerance_ms,
        within_tolerance,
        match_quality,
        round: best.round,
        round_phase: best.round_phase.clone(),
        map: best.map.clone(),
        map_phase: best.map_phase.clone(),
        assumptions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(seq: u64, received_at_ms: u64) -> GsiFrameSample {
        GsiFrameSample {
            seq,
            received_at_ms,
            map: Some("de_dust2".to_string()),
            round: Some(5),
            round_phase: Some("live".to_string()),
            map_phase: Some("live".to_string()),
        }
    }

    #[test]
    fn correlates_nearest_payload_with_signed_delta_and_tolerance() {
        let samples = vec![sample(1, 1000), sample(2, 1100), sample(3, 1300)];
        let corr = correlate_frame("sess", 1115, &samples, 50);
        assert_eq!(corr.payload_seq, Some(2));
        assert_eq!(corr.payload_received_at_ms, Some(1100));
        assert_eq!(corr.delta_ms, Some(15));
        assert_eq!(corr.abs_delta_ms, Some(15));
        assert!(corr.within_tolerance);
        assert_eq!(corr.match_quality, CorrelationQuality::WithinTolerance);
        assert_eq!(corr.round, Some(5));
        assert!(!corr.assumptions.is_empty());

        let corr = correlate_frame("sess", 1050, &samples, 10);
        assert_eq!(corr.abs_delta_ms, Some(50));
        assert!(!corr.within_tolerance);
        assert_eq!(corr.match_quality, CorrelationQuality::OutsideTolerance);
        // Equal-distance tie prefers the payload already received at frame time.
        assert_eq!(corr.payload_seq, Some(1));
        assert_eq!(corr.delta_ms, Some(50));

        // Negative signed delta: nearest payload was received after the frame.
        let corr = correlate_frame("sess", 1060, &samples, 10);
        assert_eq!(corr.payload_seq, Some(2));
        assert_eq!(corr.delta_ms, Some(-40));
        assert_eq!(corr.abs_delta_ms, Some(40));
        assert!(!corr.within_tolerance);
    }

    #[test]
    fn correlation_tie_prefers_payload_received_before_frame() {
        let samples = vec![sample(1, 1000), sample(2, 1200)];
        // Equal distance (100ms) to both; earlier payload wins.
        let corr = correlate_frame("sess", 1100, &samples, 200);
        assert_eq!(corr.payload_seq, Some(1));
        assert_eq!(corr.delta_ms, Some(100));
    }

    #[test]
    fn correlation_without_samples_is_explicit_no_payload() {
        let corr = correlate_frame("sess", 1000, &[], 250);
        assert_eq!(corr.session_id.as_deref(), Some("sess"));
        assert_eq!(corr.match_quality, CorrelationQuality::NoPayload);
        assert_eq!(corr.payload_seq, None);
        assert_eq!(corr.delta_ms, None);
        assert!(!corr.within_tolerance);
        assert_eq!(corr.skew_tolerance_ms, 250);
    }

    #[test]
    fn frame_records_serialize_with_camel_case_contract_names() {
        let record = FrameRecord {
            frame_id: 7,
            session_id: "20261225T101500000Z-ab12cd".to_string(),
            captured_at_ms: 1100,
            requested_at_ms: 1090,
            response_at_ms: 1110,
            request_latency_ms: 20,
            trigger: CaptureTrigger::Manual,
            source_name: "GegenschlagDisplay".to_string(),
            source_kind: "monitor_capture".to_string(),
            display_index: 0,
            roi: FrameRoi {
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            width: 1920,
            height: 1080,
            format: "png".to_string(),
            quality: Some(80),
            file_path: "capture/frames/frame-00000007.png".to_string(),
            bytes: 1234,
            correlation: correlate_frame(
                "20261225T101500000Z-ab12cd",
                1100,
                &[sample(1, 1090)],
                50,
            ),
        };
        let json = serde_json::to_value(&record).unwrap();
        assert_eq!(json["frameId"], 7);
        assert_eq!(json["capturedAtMs"], 1100);
        assert_eq!(json["trigger"], "manual");
        assert_eq!(json["roi"]["width"], 1920);
        assert_eq!(json["filePath"], "capture/frames/frame-00000007.png");
        assert_eq!(json["correlation"]["payloadSeq"], 1);
        assert_eq!(json["correlation"]["deltaMs"], 10);
        assert_eq!(json["correlation"]["matchQuality"], "within_tolerance");
        let manifest = FrameManifest {
            format: FRAME_MANIFEST_FORMAT,
            session_id: record.session_id.clone(),
            frames: vec![record],
        };
        let round: FrameManifest =
            serde_json::from_value(serde_json::to_value(&manifest).unwrap()).unwrap();
        assert_eq!(round, manifest);
        assert_eq!(manifest.format, 0);
    }
}
