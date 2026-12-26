//! Versioned post-hoc interval calibration for post-match team smoothing.
//!
//! The smoothing posterior bands are model-based and under-cover when sparse
//! observations or causal priors leave unmodeled process/prior error. This
//! module applies directional conformal scales around the smoothing points,
//! looked up by observable smoothing context (per-round evidence class, whether
//! causal pre/post priors were supplied, and target metric). Point values are
//! never changed and exact zero-width reset values stay exact.

use super::interval_calibration::{IntervalScale, TARGET_POST, TARGET_PRE, TARGET_SPENT};
use super::smoothing::{SmoothedTeamRound, SmoothingBand, TeamSmoothingConfig};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version label for the committed smoothing interval calibration fixture.
pub const SMOOTHING_INTERVAL_CALIBRATION_VERSION: &str = "smoothing-interval-conformal-2025.12.2";

/// Embedded aggregate smoothing interval calibration fixture.
pub const BUILTIN_SMOOTHING_INTERVAL_CALIBRATION_JSON: &str = include_str!(
    "../../../../fixtures/economy-foundation/smoothing-interval-calibration-2025.12.json"
);

/// Observable smoothing evidence classes.
pub const SMOOTHING_EVIDENCE_PRIOR_ONLY: &str = "prior_only";
/// Round has a direct noisy post-buy snapshot.
pub const SMOOTHING_EVIDENCE_OBSERVED: &str = "observed";
/// Round has no snapshot but its half/OT segment contains other snapshots.
pub const SMOOTHING_EVIDENCE_INTERPOLATED: &str = "interpolated";

/// Supported hierarchy level names for smoothing interval calibration.
pub const SMOOTHING_CALIBRATION_LEVELS: &[&str] = &[
    "evidence_state_prior_target",
    "state_prior_target",
    "evidence_target",
    "target",
];

/// Target key for end-of-round cash band (not in the team conformal target
/// set but calibrated when explicitly present in an override fixture).
pub const TARGET_END_CASH: &str = "end_cash";
/// Player-aware smoothing calibration target keys.
pub const TARGET_PLAYER_PRE: &str = "player_pre";
/// Player post-buy cash target key.
pub const TARGET_PLAYER_POST: &str = "player_post";
/// Player freeze-time spend target key.
pub const TARGET_PLAYER_SPENT: &str = "player_spent";
/// Player end-of-round cash target key.
pub const TARGET_PLAYER_END_CASH: &str = "player_end_cash";
/// Player-aware team aggregate target keys (distinct from team-only smoother
/// calibration because team bands are aggregated from joint/factored player
/// posteriors rather than the team grid DP).
pub const TARGET_PLAYER_TEAM_PRE: &str = "player_team_pre";
/// Player-aware team post-buy target key.
pub const TARGET_PLAYER_TEAM_POST: &str = "player_team_post";
/// Player-aware team spend target key.
pub const TARGET_PLAYER_TEAM_SPENT: &str = "player_team_spent";
/// Player-aware team end-of-round cash target key.
pub const TARGET_PLAYER_TEAM_END_CASH: &str = "player_team_end_cash";

/// One hierarchical smoothing interval calibration level.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothingCalibrationLevel {
    /// Level name (`evidence_state_prior_target`, `state_prior_target`,
    /// `evidence_target`, or `target`).
    pub name: String,
    /// Key -> directional scale table.
    #[serde(default)]
    pub scales: BTreeMap<String, IntervalScale>,
}

impl SmoothingCalibrationLevel {
    fn validate(&self) -> Result<(), String> {
        if !SMOOTHING_CALIBRATION_LEVELS.contains(&self.name.as_str()) {
            return Err(format!(
                "smoothing interval calibration unknown level '{}'",
                self.name
            ));
        }
        for (key, scale) in &self.scales {
            if key.trim().is_empty() {
                return Err(format!(
                    "smoothing interval calibration level {} has empty key",
                    self.name
                ));
            }
            scale.validate(&format!("levels.{}.{key}", self.name))?;
        }
        Ok(())
    }
}

fn level_key(level: &str, evidence: &str, state_prior: bool, target: &str) -> Option<String> {
    let state = if state_prior { "state" } else { "ratio" };
    match level {
        "evidence_state_prior_target" => Some(format!("{evidence}|{state}|{target}")),
        "state_prior_target" => Some(format!("{state}|{target}")),
        "evidence_target" => Some(format!("{evidence}|{target}")),
        "target" => Some(target.to_string()),
        _ => None,
    }
}

/// Versioned hierarchical smoothing interval calibration table.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothingIntervalCalibration {
    /// Version label.
    pub version: String,
    /// Nominal coverage of raw smoothing bands.
    pub nominal_coverage: f64,
    /// Target coverage fitted by conformal scales.
    pub target_coverage: f64,
    /// Ordered hierarchy levels (most specific first).
    #[serde(default)]
    pub levels: Vec<SmoothingCalibrationLevel>,
    /// Aggregate notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Default for SmoothingIntervalCalibration {
    fn default() -> Self {
        Self {
            version: SMOOTHING_INTERVAL_CALIBRATION_VERSION.to_string(),
            nominal_coverage: 0.8,
            target_coverage: 0.8,
            levels: Vec::new(),
            notes: Vec::new(),
        }
    }
}

impl SmoothingIntervalCalibration {
    /// Load the embedded committed fixture.
    pub fn builtin() -> Self {
        Self::from_json_str(BUILTIN_SMOOTHING_INTERVAL_CALIBRATION_JSON)
            .unwrap_or_else(|_| Self::default())
    }

    /// Parse and validate fixture JSON.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let calibration: Self = serde_json::from_str(text)
            .map_err(|err| format!("parse smoothing interval calibration: {err}"))?;
        calibration.validate()?;
        Ok(calibration)
    }

    /// Validate bounds/levels/scales.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("smoothing interval calibration version must not be empty".to_string());
        }
        for (label, value) in [
            ("nominalCoverage", self.nominal_coverage),
            ("targetCoverage", self.target_coverage),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!(
                    "smoothing interval calibration {label} must be in 0..=1 (got {value})"
                ));
            }
        }
        for level in &self.levels {
            level.validate()?;
        }
        Ok(())
    }

    /// Look up directional scale for observable smoothing context.
    pub fn scale_for(&self, evidence: &str, state_prior: bool, target: &str) -> IntervalScale {
        for level in &self.levels {
            if let Some(key) = level_key(&level.name, evidence, state_prior, target) {
                if let Some(scale) = level.scales.get(&key) {
                    return *scale;
                }
            }
        }
        IntervalScale::identity()
    }

    /// Apply calibration to a smoothing band around its point. Exact
    /// zero-width reset bands are preserved. Returns true when changed.
    pub fn apply_band(
        &self,
        evidence: &str,
        state_prior: bool,
        target: &str,
        band: &mut SmoothingBand,
    ) -> bool {
        if !band.point.is_finite() || !band.low.is_finite() || !band.high.is_finite() {
            return false;
        }
        if (band.high - band.low).abs() < 1e-9 && (band.low - band.point).abs() < 1e-9 {
            return false;
        }
        let scale = self.scale_for(evidence, state_prior, target);
        if (scale.lower - 1.0).abs() < 1e-12 && (scale.upper - 1.0).abs() < 1e-12 {
            return false;
        }
        let new_low = (band.point - scale.lower * (band.point - band.low).max(0.0)).max(0.0);
        let new_high = (band.point + scale.upper * (band.high - band.point).max(0.0)).max(new_low);
        let new_low = new_low.min(band.point);
        let new_high = new_high.max(band.point);
        if (new_low - band.low).abs() < 1e-6 && (new_high - band.high).abs() < 1e-6 {
            return false;
        }
        band.low = new_low;
        band.high = new_high;
        true
    }

    /// Apply calibration to a smoothed team round's pre/post/spent/end bands.
    pub fn apply_round(&self, round: &mut SmoothedTeamRound) -> bool {
        let evidence = round.evidence_class.clone();
        let state_prior = round.state_prior;
        let mut changed = false;
        changed |= self.apply_band(&evidence, state_prior, TARGET_PRE, &mut round.pre_buy_money);
        changed |= self.apply_band(
            &evidence,
            state_prior,
            TARGET_POST,
            &mut round.post_buy_money,
        );
        changed |= self.apply_band(&evidence, state_prior, TARGET_SPENT, &mut round.spent);
        changed |= self.apply_band(&evidence, state_prior, TARGET_END_CASH, &mut round.end_cash);
        if changed {
            round.interval_nominal_coverage = self.target_coverage;
            let note = format!(
                "smoothing interval calibrated by {} evidence {} state_prior {} (targets pre/post/spent/end_cash)",
                self.version, evidence, state_prior
            );
            if !round.assumptions.iter().any(|a| a == &note) {
                round.assumptions.push(note);
            }
        }
        changed
    }
}

/// Resolve the calibration to use for a smoother run.
pub fn resolve_smoothing_calibration(
    config: &TeamSmoothingConfig,
) -> Option<SmoothingIntervalCalibration> {
    if !config.use_interval_calibration {
        return None;
    }
    Some(
        config
            .interval_calibration
            .clone()
            .unwrap_or_else(SmoothingIntervalCalibration::builtin),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fixture_parses_and_preserves_exact_resets() {
        let calibration = SmoothingIntervalCalibration::builtin();
        assert!(calibration.validate().is_ok());
        let mut exact = SmoothingBand {
            point: 4000.0,
            low: 4000.0,
            high: 4000.0,
        };
        assert!(!calibration.apply_band(
            SMOOTHING_EVIDENCE_PRIOR_ONLY,
            false,
            TARGET_PRE,
            &mut exact
        ));
        assert_eq!(exact.low, 4000.0);
        let mut band = SmoothingBand {
            point: 10_000.0,
            low: 6_000.0,
            high: 14_000.0,
        };
        let _ = calibration.apply_band(SMOOTHING_EVIDENCE_PRIOR_ONLY, true, TARGET_PRE, &mut band);
        assert_eq!(band.point, 10_000.0);
        assert!(band.low <= band.point && band.point <= band.high);
    }
}
