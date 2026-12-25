//! Passive local OCR/vision contracts and disabled stub.
//!
//! Slice 1 defines only types/traits/stubs: no capture pipeline, OCR engine,
//! model assets or runtime dependencies. Future implementations will emit
//! `ObservationBatch` observations with provenance `vision`.

use serde::{Deserialize, Serialize};

/// A captured frame descriptor (no pixel payload yet).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Frame {
    /// Monotonic frame identifier.
    pub id: u64,
    /// Capture timestamp (epoch ms).
    pub captured_at_ms: u64,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
}

/// Bomb event kind observed from screen pixels.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum BombEventKind {
    /// Bomb planted.
    Planted,
    /// Bomb defused.
    Defused,
    /// Bomb exploded.
    Exploded,
    /// Bomb dropped.
    Dropped,
    /// Bomb picked up.
    PickedUp,
}

/// A single vision/OCR observation with confidence.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub enum VisionObservation {
    /// Killfeed row observation.
    KillfeedKill {
        /// Killer display name if read.
        killer: Option<String>,
        /// Victim display name if read.
        victim: Option<String>,
        /// Weapon display/class if read.
        weapon: Option<String>,
        /// Headshot marker if read.
        headshot: Option<bool>,
        /// Observation confidence 0..=1.
        confidence: f32,
    },
    /// Scoreboard row observation (TAB/scoreboard).
    ScoreboardRow {
        /// SteamID or display name matched/read.
        steamid_or_name: String,
        /// Observed side.
        side: Option<String>,
        /// Observed money.
        money: Option<i32>,
        /// Observed kills.
        kills: Option<i32>,
        /// Observed deaths.
        deaths: Option<i32>,
        /// Observed equipment value.
        equipment_value: Option<i32>,
        /// Observation confidence 0..=1.
        confidence: f32,
    },
    /// Bomb HUD event observation.
    BombEvent {
        /// Event kind.
        kind: BombEventKind,
        /// Observation confidence 0..=1.
        confidence: f32,
    },
    /// Any visible player name text.
    PlayerNameSeen {
        /// Observed text.
        text: String,
        /// Observation confidence 0..=1.
        confidence: f32,
    },
}

/// Batch of observations from one poll/frame window.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationBatch {
    /// Monotonic batch sequence number.
    pub seq: u64,
    /// Observation timestamp (epoch ms).
    pub observed_at_ms: u64,
    /// Provider/source identifier (e.g. `stub`, future `local-ocr`).
    pub source: String,
    /// Overall batch confidence 0..=1.
    pub confidence: f32,
    /// Reserved optional frame descriptor for future vision providers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<Frame>,
    /// Observations in this batch.
    pub observations: Vec<VisionObservation>,
}

/// Provider capabilities.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct VisionCapabilities {
    /// Whether a real provider is available.
    pub available: bool,
    /// Provider name (`stub` in slice 1).
    pub provider: String,
    /// Supported capability names (empty for stub).
    pub capabilities: Vec<String>,
}

/// Vision provider errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisionError {
    /// Provider is intentionally disabled/stubbed.
    Disabled,
    /// Capture/OCR not implemented yet.
    NotImplemented(String),
}

impl std::fmt::Display for VisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VisionError::Disabled => write!(f, "vision provider is disabled"),
            VisionError::NotImplemented(what) => write!(f, "vision not implemented: {what}"),
        }
    }
}

impl std::error::Error for VisionError {}

/// Trait implemented by future local capture/OCR providers.
pub trait ObservationProvider {
    /// Poll for new observation batches since the last poll.
    fn poll(&mut self) -> Result<Vec<ObservationBatch>, VisionError>;

    /// Report provider capabilities.
    fn capabilities(&self) -> VisionCapabilities;
}

/// Stub provider used in slice 1: unavailable, no capabilities, no observations.
#[derive(Clone, Debug, Default)]
pub struct DisabledVisionProvider;

impl ObservationProvider for DisabledVisionProvider {
    fn poll(&mut self) -> Result<Vec<ObservationBatch>, VisionError> {
        Ok(Vec::new())
    }

    fn capabilities(&self) -> VisionCapabilities {
        VisionCapabilities {
            available: false,
            provider: "stub".to_string(),
            capabilities: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_provider_reports_unavailable_and_returns_no_batches() {
        let mut provider = DisabledVisionProvider;
        let caps = provider.capabilities();
        assert!(!caps.available);
        assert_eq!(caps.provider, "stub");
        assert!(caps.capabilities.is_empty());
        assert!(provider.poll().unwrap().is_empty());
    }

    #[test]
    fn observation_types_serialize() {
        let batch = ObservationBatch {
            seq: 1,
            observed_at_ms: 123,
            source: "stub".to_string(),
            confidence: 0.0,
            frame: Some(Frame {
                id: 42,
                captured_at_ms: 120,
                width: 1920,
                height: 1080,
            }),
            observations: vec![VisionObservation::BombEvent {
                kind: BombEventKind::Planted,
                confidence: 0.9,
            }],
        };
        let json = serde_json::to_value(&batch).unwrap();
        assert_eq!(json["observations"][0]["bombEvent"]["kind"], "planted");
        let frame = Frame {
            id: 1,
            captured_at_ms: 123,
            width: 1920,
            height: 1080,
        };
        assert_eq!(serde_json::to_value(&frame).unwrap()["capturedAtMs"], 123);
        assert_eq!(json["frame"]["id"], 42);
    }
}
