//! Transparent value provenance types shared by core and protocol snapshots.

use serde::{Deserialize, Serialize};

/// Where an effective value came from.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Direct observation from Counter-Strike 2 GSI.
    Gsi,
    /// Explicit user manual input/override.
    Manual,
    /// Future passive vision/OCR observation (stub only in slice 1).
    Vision,
    /// Derived estimate/projection using heuristics or assumptions.
    Inferred,
    /// Deterministic game ruleset calculation.
    Rules,
    /// Explicitly unknown.
    #[default]
    Unknown,
}

/// Confidence level attached to a value.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    /// Direct/validated value.
    High,
    /// Derived value with reasonable basis.
    Medium,
    /// Heuristic/partial estimate.
    Low,
    /// Unknown/unavailable.
    #[default]
    Unknown,
}

/// A value wrapped with provenance and optional assumptions.
///
/// Serializes as `{"value": ..., "source": "...", "confidence": "...",
/// "assumptions": [...]?}`; unknown values carry `value: null`, source
/// `unknown`, confidence `unknown`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Tracked<T> {
    /// Effective value (`null` for unknown when `T = Option<U>`).
    pub value: T,
    /// Provenance source.
    pub source: Source,
    /// Confidence.
    pub confidence: Confidence,
    /// Transparent assumptions/notes (omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl<T> Tracked<Option<T>> {
    /// Explicitly unknown value.
    pub fn unknown() -> Self {
        Self {
            value: None,
            source: Source::Unknown,
            confidence: Confidence::Unknown,
            assumptions: Vec::new(),
        }
    }

    /// Known value from a specific source/confidence.
    pub fn of(value: T, source: Source, confidence: Confidence) -> Self {
        Self {
            value: Some(value),
            source,
            confidence,
            assumptions: Vec::new(),
        }
    }

    /// Construct from an optional value (known `None` keeps source/confidence).
    pub fn from_option(value: Option<T>, source: Source, confidence: Confidence) -> Self {
        Self {
            value,
            source,
            confidence,
            assumptions: Vec::new(),
        }
    }

    /// Direct GSI observation (high confidence).
    pub fn gsi(value: T) -> Self {
        Self::of(value, Source::Gsi, Confidence::High)
    }

    /// Manual override/input (high confidence as user assertion).
    pub fn manual(value: T) -> Self {
        Self::of(value, Source::Manual, Confidence::High)
    }

    /// Deterministic rules calculation (high confidence).
    pub fn rules(value: T) -> Self {
        Self::of(value, Source::Rules, Confidence::High)
    }

    /// Inferred/estimated value.
    pub fn inferred(value: T, confidence: Confidence) -> Self {
        Self::of(value, Source::Inferred, confidence)
    }

    /// Add assumptions (builder style).
    pub fn with_assumptions<I, S>(mut self, assumptions: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.assumptions
            .extend(assumptions.into_iter().map(Into::into));
        self
    }

    /// Add a single assumption.
    pub fn with_assumption(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    /// Whether a concrete value is present.
    pub fn is_known(&self) -> bool {
        self.value.is_some()
    }
}

impl<T: Serialize> Tracked<Option<T>> {
    /// Convert to a JSON value (used for deferred `expected` fields, etc.).
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }
}

/// Manual-vs-GSI conflict recorded when manual input differs from a direct GSI fact.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TrackedConflict {
    /// Snapshot path, e.g. `localPlayer.money`.
    pub path: String,
    /// Direct GSI value that won precedence.
    pub gsi: serde_json::Value,
    /// Manual value that was not applied.
    pub manual: serde_json::Value,
    /// Human-readable explanation.
    pub message: String,
}

impl TrackedConflict {
    /// Create a standard precedence conflict entry.
    pub fn new(path: impl Into<String>, gsi: impl Serialize, manual: impl Serialize) -> Self {
        Self {
            path: path.into(),
            gsi: serde_json::to_value(gsi).unwrap_or(serde_json::Value::Null),
            manual: serde_json::to_value(manual).unwrap_or(serde_json::Value::Null),
            message: "GSI direct fact takes precedence; manual value is ignored for this field"
                .to_string(),
        }
    }
}

/// Merge precedence: GSI direct facts > manual > fallback (unknown).
///
/// Records a conflict when both are known and differ. Manual never silently
/// overwrites a direct GSI fact.
pub fn merge_gsi_manual<T>(
    gsi: Tracked<Option<T>>,
    manual: Option<T>,
    path: &str,
    conflicts: &mut Vec<TrackedConflict>,
) -> Tracked<Option<T>>
where
    T: Clone + PartialEq + Serialize,
{
    if let Some(gsi_value) = gsi.value.as_ref() {
        if let Some(manual_value) = manual.as_ref() {
            if manual_value != gsi_value {
                conflicts.push(TrackedConflict::new(path, gsi_value, manual_value));
            }
        }
        gsi
    } else if let Some(manual_value) = manual {
        Tracked::manual(manual_value)
    } else {
        gsi
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tracked_unknown_serializes_explicit_null_and_unknown() {
        let value = Tracked::<Option<i32>>::unknown();
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(json["value"], serde_json::Value::Null);
        assert_eq!(json["source"], "unknown");
        assert_eq!(json["confidence"], "unknown");
        assert!(json.get("assumptions").is_none());
    }

    #[test]
    fn tracked_known_serializes_provenance_and_assumptions() {
        let value = Tracked::gsi(3500).with_assumption("from player.state.money");
        let json = serde_json::to_value(&value).unwrap();
        assert_eq!(json["value"], 3500);
        assert_eq!(json["source"], "gsi");
        assert_eq!(json["confidence"], "high");
        assert_eq!(json["assumptions"][0], "from player.state.money");
    }

    #[test]
    fn local_merge_prefers_gsi_and_records_conflict() {
        let mut conflicts = Vec::new();
        let merged = merge_gsi_manual(
            Tracked::gsi(3500),
            Some(4200),
            "localPlayer.money",
            &mut conflicts,
        );
        assert_eq!(merged.value, Some(3500));
        assert_eq!(merged.source, Source::Gsi);
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].path, "localPlayer.money");
        assert_eq!(conflicts[0].gsi, serde_json::json!(3500));
        assert_eq!(conflicts[0].manual, serde_json::json!(4200));

        let mut conflicts = Vec::new();
        let merged = merge_gsi_manual(
            Tracked::<Option<i32>>::unknown(),
            Some(4200),
            "localPlayer.money",
            &mut conflicts,
        );
        assert_eq!(merged.value, Some(4200));
        assert_eq!(merged.source, Source::Manual);
        assert!(conflicts.is_empty());
    }
}
