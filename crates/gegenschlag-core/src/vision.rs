//! Passive local OCR/vision contracts, pure extraction helpers and stub.
//!
//! Runtime provider/capture/OCR/model dependencies are intentionally absent;
//! `DisabledVisionProvider` remains the engine stub. Pure, model-independent
//! segmentation/extraction/identity/evidence/timing/icon helpers live in
//! [`layout`], [`ocr`], [`killfeed`], [`scoreboard`], [`timing`] and [`icon`],
//! and `ObservationBatch::validate` bounds future observation ingress. The
//! offline validation CLI (`gegenschlag-vision`) consumes external OCR JSON.

pub mod icon;
pub mod killfeed;
pub mod layout;
pub mod ocr;
pub mod runtime;
pub mod scoreboard;
pub mod timing;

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
#[serde(rename_all = "camelCase", rename_all_fields = "camelCase")]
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
        /// Assist display names if read.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        assists: Vec<String>,
        /// Resolved killer profile key/SteamID when unambiguous.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        killer_identity_key: Option<String>,
        /// Resolved victim profile key/SteamID when unambiguous.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        victim_identity_key: Option<String>,
        /// Resolved assist profile keys.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        assist_identity_keys: Vec<String>,
        /// Penetration/wallbang marker if read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        penetration: Option<bool>,
        /// Blinded/flash marker if read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        blinded: Option<bool>,
        /// Weapon icon template confidence when matched.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        weapon_icon_confidence: Option<f32>,
        /// Raw OCR text for the row (audit evidence).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw_text: Option<String>,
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
        /// Observed assists.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        assists: Option<i32>,
        /// Observed headshot percentage (0..=100).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hs_percent: Option<f32>,
        /// Observed damage.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        damage: Option<i32>,
        /// Whether this roster row is currently alive.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alive: Option<bool>,
        /// Resolved identity profile key/SteamID when unambiguous.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_key: Option<String>,
        /// Resolved canonical display name when unambiguous.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        canonical_name: Option<String>,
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
    /// Optional layout/ROI calibration profile identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout_profile: Option<String>,
    /// Optional pinned OCR/model version string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_version: Option<String>,
    /// Non-fatal provider warnings (safe text, no paths/tokens).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Bounds for validating inbound observation batches at ingress.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct VisionValidationLimits {
    /// Maximum observations per batch.
    pub max_observations: usize,
    /// Maximum characters kept per string field.
    pub max_text_chars: usize,
}

impl Default for VisionValidationLimits {
    fn default() -> Self {
        Self {
            max_observations: 256,
            max_text_chars: 512,
        }
    }
}

impl ObservationBatch {
    /// Validate batch bounds (finite confidence/timestamps, bounded strings
    /// and observation counts). Pure; used before any future storage/merge.
    pub fn validate(&self, limits: &VisionValidationLimits) -> Result<(), VisionError> {
        let invalid = |msg: String| VisionError::InvalidBatch(msg);
        if !self.confidence.is_finite() || !(0.0..=1.0).contains(&self.confidence) {
            return Err(invalid(format!(
                "batch confidence out of range: {}",
                self.confidence
            )));
        }
        if self.source.trim().is_empty() || self.source.chars().count() > 64 {
            return Err(invalid(
                "batch source must be 1..=64 characters".to_string(),
            ));
        }
        if let Some(frame) = &self.frame {
            if frame.width == 0 || frame.height == 0 {
                return Err(invalid("frame dimensions must be non-zero".to_string()));
            }
        }
        if self.observations.len() > limits.max_observations {
            return Err(invalid(format!(
                "batch has {} observations (max {})",
                self.observations.len(),
                limits.max_observations
            )));
        }
        let check_text = |text: &str, field: &str| -> Result<(), VisionError> {
            if text.chars().count() > limits.max_text_chars {
                return Err(invalid(format!(
                    "{field} exceeds {} characters",
                    limits.max_text_chars
                )));
            }
            Ok(())
        };
        let check_opt = |text: &Option<String>, field: &str| -> Result<(), VisionError> {
            if let Some(t) = text {
                check_text(t, field)?;
            }
            Ok(())
        };
        let check_conf = |conf: f32, field: &str| -> Result<(), VisionError> {
            if !conf.is_finite() || !(0.0..=1.0).contains(&conf) {
                return Err(invalid(format!("{field} confidence out of range: {conf}")));
            }
            Ok(())
        };
        for (idx, obs) in self.observations.iter().enumerate() {
            match obs {
                VisionObservation::KillfeedKill {
                    killer,
                    victim,
                    weapon,
                    confidence,
                    assists,
                    raw_text,
                    ..
                } => {
                    check_conf(*confidence, &format!("observation[{idx}].killfeed"))?;
                    check_opt(killer, "killer")?;
                    check_opt(victim, "victim")?;
                    check_opt(weapon, "weapon")?;
                    check_opt(raw_text, "raw_text")?;
                    for assist in assists {
                        check_text(assist, "assist")?;
                    }
                }
                VisionObservation::ScoreboardRow {
                    steamid_or_name,
                    confidence,
                    ..
                } => {
                    check_conf(*confidence, &format!("observation[{idx}].scoreboard"))?;
                    check_text(steamid_or_name, "steamid_or_name")?;
                }
                VisionObservation::BombEvent { confidence, .. } => {
                    check_conf(*confidence, &format!("observation[{idx}].bomb"))?;
                }
                VisionObservation::PlayerNameSeen {
                    text, confidence, ..
                } => {
                    check_conf(*confidence, &format!("observation[{idx}].playerName"))?;
                    check_text(text, "text")?;
                }
            }
        }
        Ok(())
    }
}

/// Vision provider errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisionError {
    /// Provider is intentionally disabled/stubbed.
    Disabled,
    /// Capture/OCR not implemented yet.
    NotImplemented(String),
    /// Inbound observation batch failed validation.
    InvalidBatch(String),
    /// Runtime configuration invalid.
    InvalidConfig(String),
    /// Optional backend/executable/models unavailable.
    BackendUnavailable(String),
    /// Backend execution failed.
    BackendFailed(String),
}

impl std::fmt::Display for VisionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VisionError::Disabled => write!(f, "vision provider is disabled"),
            VisionError::NotImplemented(what) => write!(f, "vision not implemented: {what}"),
            VisionError::InvalidBatch(msg) => write!(f, "invalid vision batch: {msg}"),
            VisionError::InvalidConfig(msg) => write!(f, "invalid vision config: {msg}"),
            VisionError::BackendUnavailable(msg) => {
                write!(f, "vision backend unavailable: {msg}")
            }
            VisionError::BackendFailed(msg) => write!(f, "vision backend failed: {msg}"),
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
            layout_profile: None,
            model_version: None,
            warnings: Vec::new(),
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

    #[test]
    fn extended_observations_serialize_camel_case_and_validate() {
        let batch = ObservationBatch {
            seq: 2,
            observed_at_ms: 200,
            source: "local-ocr".to_string(),
            confidence: 0.9,
            frame: None,
            observations: vec![
                VisionObservation::KillfeedKill {
                    killer: Some("alice".to_string()),
                    victim: Some("bob".to_string()),
                    weapon: Some("ak47".to_string()),
                    headshot: Some(true),
                    confidence: 0.9,
                    assists: vec!["carol".to_string()],
                    killer_identity_key: Some("id-alice".to_string()),
                    victim_identity_key: Some("id-bob".to_string()),
                    assist_identity_keys: vec!["id-carol".to_string()],
                    penetration: Some(true),
                    blinded: None,
                    weapon_icon_confidence: Some(0.8),
                    raw_text: Some("alice + carol ak47 bob".to_string()),
                },
                VisionObservation::ScoreboardRow {
                    steamid_or_name: "id-alice".to_string(),
                    side: Some("CT".to_string()),
                    money: Some(3500),
                    kills: Some(5),
                    deaths: Some(2),
                    equipment_value: Some(4200),
                    confidence: 0.85,
                    assists: Some(1),
                    hs_percent: Some(50.0),
                    damage: Some(620),
                    alive: Some(true),
                    identity_key: Some("id-alice".to_string()),
                    canonical_name: Some("alice".to_string()),
                },
            ],
        };
        let json = serde_json::to_value(&batch).unwrap();
        let kill = &json["observations"][0]["killfeedKill"];
        assert_eq!(kill["killerIdentityKey"], "id-alice");
        assert_eq!(kill["assistIdentityKeys"][0], "id-carol");
        assert!((kill["weaponIconConfidence"].as_f64().unwrap() - 0.8).abs() < 1e-4);
        let row = &json["observations"][1]["scoreboardRow"];
        assert_eq!(row["steamidOrName"], "id-alice");
        assert_eq!(row["equipmentValue"], 4200);
        assert_eq!(row["hsPercent"].as_f64(), Some(50.0));
        batch.validate(&VisionValidationLimits::default()).unwrap();
        let roundtrip: ObservationBatch = serde_json::from_value(json).unwrap();
        assert_eq!(roundtrip, batch);

        let mut bad = batch.clone();
        bad.confidence = f32::NAN;
        assert!(matches!(
            bad.validate(&VisionValidationLimits::default()),
            Err(VisionError::InvalidBatch(_))
        ));
        let mut bad = batch.clone();
        bad.source = "x".repeat(65);
        assert!(bad.validate(&VisionValidationLimits::default()).is_err());
        let mut bad = batch;
        bad.observations.push(VisionObservation::PlayerNameSeen {
            text: "y".repeat(600),
            confidence: 0.5,
        });
        assert!(bad.validate(&VisionValidationLimits::default()).is_err());
        let fixture = include_str!("../../../fixtures/vision/observation_batches.jsonl");
        let mut count = 0;
        for line in fixture.lines().filter(|l| !l.trim().is_empty()) {
            let b: ObservationBatch = serde_json::from_str(line).unwrap();
            b.validate(&VisionValidationLimits::default()).unwrap();
            count += 1;
        }
        assert_eq!(count, 4);
    }
}
