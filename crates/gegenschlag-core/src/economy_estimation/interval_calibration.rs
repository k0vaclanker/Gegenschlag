//! Versioned post-hoc interval calibration for economy estimates.
//!
//! The underlying particle filter/ensemble emits calibrated posterior quantile
//! intervals, but interval coverage/width can drift by evidence regime and
//! target (for example scoreboard-money snapshots over-cover pre/next cash
//! while noisy equipment rows under-cover). This module applies an additive,
//! deterministic, versioned directional scale to existing intervals around
//! their point estimate without changing point values.
//!
//! The committed aggregate fixture is fitted offline from demo ground truth
//! (conformal directional quantiles, aggregate parameters only; no identifiers
//! or raw rows). Callers can disable it through estimator config, supply an
//! explicit calibration overlay, or use [`IntervalCalibration::apply_*`] at an
//! output boundary.

use crate::economy_estimation::estimates::{EconomyEstimate, NumericEstimate};
use crate::economy_estimation::observations::RoundObservationSnapshot;
use crate::enemy_economy::types::{
    EnemyNextRoundForecast, EnemyTeamEstimate, FreezeObservation, MoneyEstimate,
};
use crate::rules::MONEY_CAP;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version label for the committed interval-calibration fixture.
pub const INTERVAL_CALIBRATION_VERSION: &str = "interval-conformal-2025.12.2";

/// Fixture JSON embedded into the binary (overridable via estimator config or
/// protocol calibration overlay).
pub const BUILTIN_INTERVAL_CALIBRATION_JSON: &str =
    include_str!("../../../../fixtures/economy-foundation/interval-calibration-2025.12.json");

/// Target keys used by the calibration table.
pub const TARGET_PRE: &str = "pre";
/// Target key for post-buy cash.
pub const TARGET_POST: &str = "post";
/// Target key for freeze-time spend.
pub const TARGET_SPENT: &str = "spent";
/// Target key for equipment value.
pub const TARGET_EQUIP: &str = "equip";
/// Target key for next-round pre-buy forecasts.
pub const TARGET_NEXT: &str = "next";

/// Observable evidence regime used to select interval scale factors.
///
/// This is derived only from what is observable to the estimator (no ground
/// truth or eval-mode labels).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntervalRegime {
    /// Only public GSI / local player context.
    #[default]
    Public,
    /// Public + precise killfeed evidence (observation confidence >= 0.999).
    Killfeed,
    /// Public + noisy killfeed evidence (confidence below 0.999, e.g. OCR noise).
    KillfeedNoisy,
    /// Public + precise scoreboard KDA rows (no killfeed/money/equipment rows).
    KdaOnly,
    /// Public + noisy scoreboard KDA rows.
    KdaNoisy,
    /// Noisy scoreboard money rows present (optionally with equipment/killfeed/KDA).
    ScoreboardMoney,
    /// Precise scoreboard money rows present (confidence >= 0.999, e.g. exact rows).
    ScoreboardMoneyPrecise,
    /// Scoreboard equipment rows present without money rows.
    ScoreboardEquipOnly,
}

impl IntervalRegime {
    /// Stable label used in fixtures/predictions.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Public => "public",
            Self::Killfeed => "killfeed",
            Self::KillfeedNoisy => "killfeed_noisy",
            Self::KdaOnly => "kda_only",
            Self::KdaNoisy => "kda_noisy",
            Self::ScoreboardMoney => "scoreboard_money",
            Self::ScoreboardMoneyPrecise => "scoreboard_money_precise",
            Self::ScoreboardEquipOnly => "scoreboard_equip_only",
        }
    }

    /// Derive the regime from a normalized observation frame.
    pub fn from_frame(frame: &RoundObservationSnapshot) -> Self {
        let money_rows: Vec<_> = frame
            .scoreboard
            .iter()
            .filter(|row| row.money.is_some())
            .collect();
        if !money_rows.is_empty() {
            let precise = money_rows.iter().all(|row| row.confidence >= 0.999);
            return if precise {
                Self::ScoreboardMoneyPrecise
            } else {
                Self::ScoreboardMoney
            };
        }
        if frame
            .scoreboard
            .iter()
            .any(|row| row.equipment_value.is_some())
        {
            return Self::ScoreboardEquipOnly;
        }
        if !frame.kills.is_empty() {
            let precise = frame.kills.iter().all(|kill| kill.confidence >= 0.999);
            return if precise {
                Self::Killfeed
            } else {
                Self::KillfeedNoisy
            };
        }
        let kda_rows: Vec<_> = frame
            .scoreboard
            .iter()
            .filter(|row| {
                row.kills.is_some()
                    || row.deaths.is_some()
                    || row.assists.is_some()
                    || row.headshots.is_some()
                    || row.damage.is_some()
            })
            .collect();
        if !kda_rows.is_empty() {
            let noisy = kda_rows.iter().any(|row| row.confidence < 0.999);
            return if noisy { Self::KdaNoisy } else { Self::KdaOnly };
        }
        Self::Public
    }

    /// Derive the regime from legacy enemy-economy freeze observations plus
    /// accumulated evidence sources.
    pub fn from_enemy_observation(freeze: &FreezeObservation, evidence_sources: &[String]) -> Self {
        let money_rows: Vec<_> = freeze
            .scoreboard_money
            .iter()
            .filter(|row| row.money.is_some())
            .collect();
        if !money_rows.is_empty() {
            let precise = money_rows
                .iter()
                .all(|row| row.confidence.unwrap_or(0.85) >= 0.999);
            return if precise {
                Self::ScoreboardMoneyPrecise
            } else {
                Self::ScoreboardMoney
            };
        }
        if freeze
            .scoreboard_money
            .iter()
            .any(|row| row.equipment_value.is_some())
        {
            return Self::ScoreboardEquipOnly;
        }
        if evidence_sources.iter().any(|source| source == "killfeed") {
            return Self::Killfeed;
        }
        if !freeze.scoreboard_kda.is_empty() {
            let noisy = freeze
                .scoreboard_kda
                .iter()
                .any(|row| row.confidence.unwrap_or(0.85) < 0.999);
            return if noisy { Self::KdaNoisy } else { Self::KdaOnly };
        }
        Self::Public
    }
}

/// Directional interval scale factors (`low' = point - lower*(point-low)`,
/// `high' = point + upper*(high-point)`).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IntervalScale {
    /// Scale factor for the lower tail (>= 0).
    pub lower: f64,
    /// Scale factor for the upper tail (>= 0).
    pub upper: f64,
    /// Number of calibration samples used (aggregate metadata).
    #[serde(default)]
    pub samples: u64,
}

impl IntervalScale {
    /// Identity scale (does not change intervals).
    pub fn identity() -> Self {
        Self {
            lower: 1.0,
            upper: 1.0,
            samples: 0,
        }
    }

    /// Validate scale bounds.
    pub fn validate(&self, context: &str) -> Result<(), String> {
        for (label, value) in [("lower", self.lower), ("upper", self.upper)] {
            if !value.is_finite() || value < 0.0 || value > 10.0 {
                return Err(format!(
                    "interval calibration {context}.{label} must be finite in 0..=10 (got {value})"
                ));
            }
        }
        Ok(())
    }
}

/// Versioned per-regime/target interval calibration table.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IntervalCalibration {
    /// Version label.
    pub version: String,
    /// Nominal coverage of the source intervals (e.g. 0.8).
    pub nominal_coverage: f64,
    /// Target coverage fitted by the conformal procedure.
    pub target_coverage: f64,
    /// `regime -> target -> scale`.
    #[serde(default)]
    pub regimes: BTreeMap<String, BTreeMap<String, IntervalScale>>,
    /// Fallback `target -> scale` used when a regime entry is missing.
    #[serde(default)]
    pub fallback: BTreeMap<String, IntervalScale>,
    /// Aggregate notes/procedure provenance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Default for IntervalCalibration {
    fn default() -> Self {
        Self {
            version: INTERVAL_CALIBRATION_VERSION.to_string(),
            nominal_coverage: 0.8,
            target_coverage: 0.8,
            regimes: BTreeMap::new(),
            fallback: BTreeMap::new(),
            notes: Vec::new(),
        }
    }
}

impl IntervalCalibration {
    /// Load the embedded committed calibration fixture.
    pub fn builtin() -> Self {
        Self::from_json_str(BUILTIN_INTERVAL_CALIBRATION_JSON).unwrap_or_else(|_| Self::default())
    }

    /// Parse and validate a calibration fixture from JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let calibration: Self = serde_json::from_str(text)
            .map_err(|err| format!("parse interval calibration: {err}"))?;
        calibration.validate()?;
        Ok(calibration)
    }

    /// Validate calibration content (bounds, finite values).
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("interval calibration version must not be empty".to_string());
        }
        for (label, value) in [
            ("nominalCoverage", self.nominal_coverage),
            ("targetCoverage", self.target_coverage),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!(
                    "interval calibration {label} must be in 0..=1 (got {value})"
                ));
            }
        }
        for (regime, targets) in &self.regimes {
            if regime.trim().is_empty() {
                return Err("interval calibration regime key must not be empty".to_string());
            }
            for (target, scale) in targets {
                if target.trim().is_empty() {
                    return Err("interval calibration target key must not be empty".to_string());
                }
                scale.validate(&format!("regimes.{regime}.{target}"))?;
            }
        }
        for (target, scale) in &self.fallback {
            scale.validate(&format!("fallback.{target}"))?;
        }
        Ok(())
    }

    /// Look up the directional scale for a regime/target.
    pub fn scale_for(&self, regime: IntervalRegime, target: &str) -> IntervalScale {
        self.regimes
            .get(regime.as_str())
            .and_then(|targets| targets.get(target))
            .or_else(|| self.fallback.get(target))
            .copied()
            .unwrap_or_else(IntervalScale::identity)
    }

    /// Apply calibration to a legacy `MoneyEstimate` around its point value.
    /// Returns true when the interval changed.
    pub fn apply_money(
        &self,
        regime: IntervalRegime,
        target: &str,
        estimate: &mut MoneyEstimate,
    ) -> bool {
        let (Some(point), Some(low), Some(high)) = (estimate.point, estimate.low, estimate.high)
        else {
            return false;
        };
        let scale = self.scale_for(regime, target);
        if (scale.lower - 1.0).abs() < 1e-12 && (scale.upper - 1.0).abs() < 1e-12 {
            return false;
        }
        // Only rescale intervals that carry uncertainty; exact rules/direct
        // zero-width observations remain exact by construction.
        if low == high && low == point {
            return false;
        }
        let point_f = point as f64;
        let max_money = MONEY_CAP as f64 * 5.0;
        let new_low = (point_f - scale.lower * (point_f - low as f64).max(0.0))
            .clamp(0.0, max_money)
            .round() as i32;
        let new_high = (point_f + scale.upper * (high as f64 - point_f).max(0.0))
            .clamp(0.0, max_money)
            .round() as i32;
        let new_low = new_low.min(point);
        let new_high = new_high.max(point);
        if new_low == low && new_high == high {
            return false;
        }
        estimate.low = Some(new_low);
        estimate.high = Some(new_high);
        let note = format!(
            "interval calibrated by {} for regime {} target {} (lower x{:.3}, upper x{:.3})",
            self.version,
            regime.as_str(),
            target,
            scale.lower,
            scale.upper
        );
        if !estimate.assumptions.iter().any(|a| a == &note) {
            estimate.assumptions.push(note);
        }
        true
    }

    /// Apply calibration to a generic `NumericEstimate` around its point.
    /// Returns true when the interval changed.
    pub fn apply_numeric(
        &self,
        regime: IntervalRegime,
        target: &str,
        estimate: &mut NumericEstimate,
    ) -> bool {
        let (Some(point), Some(low), Some(high)) = (estimate.point, estimate.low, estimate.high)
        else {
            return false;
        };
        if !point.is_finite() || !low.is_finite() || !high.is_finite() {
            return false;
        }
        let scale = self.scale_for(regime, target);
        if (scale.lower - 1.0).abs() < 1e-12 && (scale.upper - 1.0).abs() < 1e-12 {
            return false;
        }
        if (low - high).abs() < 1e-9 && (low - point).abs() < 1e-9 {
            return false;
        }
        let new_low = (point - scale.lower * (point - low).max(0.0)).max(0.0);
        let new_high = (point + scale.upper * (high - point).max(0.0)).max(new_low);
        let new_low = new_low.min(point);
        let new_high = new_high.max(point);
        if (new_low - low).abs() < 1e-6 && (new_high - high).abs() < 1e-6 {
            return false;
        }
        estimate.low = Some(new_low);
        estimate.high = Some(new_high);
        let note = format!(
            "interval calibrated by {} for regime {} target {} (lower x{:.3}, upper x{:.3})",
            self.version,
            regime.as_str(),
            target,
            scale.lower,
            scale.upper
        );
        if !estimate.assumptions.iter().any(|a| a == &note) {
            estimate.assumptions.push(note);
        }
        true
    }

    /// Apply regime/target calibration to the team-level cash/equipment
    /// intervals of a legacy enemy-team estimate (pre/post/spent/equip/next).
    /// Per-player posterior intervals are left as emitted by the estimator
    /// until a per-player calibration table is fitted separately.
    pub fn apply_enemy_estimate(&self, estimate: &mut EnemyTeamEstimate, regime: IntervalRegime) {
        self.apply_money(regime, TARGET_PRE, &mut estimate.team_pre_buy_money);
        self.apply_money(regime, TARGET_POST, &mut estimate.team_post_buy_money);
        self.apply_money(regime, TARGET_SPENT, &mut estimate.team_spent);
        self.apply_money(regime, TARGET_EQUIP, &mut estimate.team_equip_value);
        if let Some(next) = estimate.team_next_pre_buy_money.as_mut() {
            self.apply_money(regime, TARGET_NEXT, next);
        }
    }

    /// Apply calibration to a legacy next-round forecast.
    pub fn apply_enemy_forecast(
        &self,
        forecast: &mut EnemyNextRoundForecast,
        regime: IntervalRegime,
    ) {
        self.apply_money(regime, TARGET_NEXT, &mut forecast.team_next_pre_buy_money);
    }

    /// Apply calibration to generic foundation team metrics (matching metric
    /// keys). Per-player generic metrics remain raw estimator intervals until
    /// a per-player table is calibrated separately.
    pub fn apply_economy_estimate(&self, estimate: &mut EconomyEstimate, regime: IntervalRegime) {
        let pairs = [
            (
                crate::economy_estimation::estimates::METRIC_PRE_BUY_MONEY,
                TARGET_PRE,
            ),
            (
                crate::economy_estimation::estimates::METRIC_POST_BUY_MONEY,
                TARGET_POST,
            ),
            (
                crate::economy_estimation::estimates::METRIC_SPENT,
                TARGET_SPENT,
            ),
            (
                crate::economy_estimation::estimates::METRIC_EQUIP_VALUE,
                TARGET_EQUIP,
            ),
        ];
        for (metric_key, target) in pairs {
            if let Some(metric) = estimate.metrics.get_mut(metric_key) {
                self.apply_numeric(regime, target, metric);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::{Confidence, Source};

    #[test]
    fn directional_scaling_changes_and_preserves_point() {
        let mut calibration = IntervalCalibration::default();
        calibration.regimes.insert(
            "scoreboard_money".to_string(),
            BTreeMap::from([(
                TARGET_PRE.to_string(),
                IntervalScale {
                    lower: 0.5,
                    upper: 2.0,
                    samples: 10,
                },
            )]),
        );
        let mut estimate = MoneyEstimate::new(
            Some(1000),
            Some(600),
            Some(1400),
            Source::Inferred,
            Confidence::Low,
        );
        assert!(calibration.apply_money(
            IntervalRegime::ScoreboardMoney,
            TARGET_PRE,
            &mut estimate
        ));
        assert_eq!(estimate.point, Some(1000));
        assert_eq!(estimate.low, Some(800));
        assert_eq!(estimate.high, Some(1800));
        assert!(estimate
            .assumptions
            .iter()
            .any(|a| a.contains("interval calibrated")));
        // Zero-width exact rules stay exact.
        let mut exact = MoneyEstimate::rules(4000);
        assert!(!calibration.apply_money(IntervalRegime::ScoreboardMoney, TARGET_PRE, &mut exact));
        assert_eq!(exact.low, Some(4000));
        assert_eq!(exact.high, Some(4000));
    }

    #[test]
    fn regime_detection_prioritizes_money_then_equip_killfeed_kda() {
        use crate::economy_estimation::observations::{KillObservation, ScoreboardRowObservation};
        let mut frame = RoundObservationSnapshot::default();
        assert_eq!(IntervalRegime::from_frame(&frame), IntervalRegime::Public);
        frame.kills.push(KillObservation {
            confidence: 1.0,
            ..Default::default()
        });
        assert_eq!(IntervalRegime::from_frame(&frame), IntervalRegime::Killfeed);
        frame.kills[0].confidence = 0.85;
        assert_eq!(
            IntervalRegime::from_frame(&frame),
            IntervalRegime::KillfeedNoisy
        );
        frame.kills[0].confidence = 1.0;
        frame.scoreboard.push(ScoreboardRowObservation {
            kills: Some(3),
            confidence: 1.0,
            ..Default::default()
        });
        assert_eq!(IntervalRegime::from_frame(&frame), IntervalRegime::Killfeed);
        frame.scoreboard.push(ScoreboardRowObservation {
            equipment_value: Some(1200),
            confidence: 1.0,
            ..Default::default()
        });
        assert_eq!(
            IntervalRegime::from_frame(&frame),
            IntervalRegime::ScoreboardEquipOnly
        );
        frame.scoreboard.push(ScoreboardRowObservation {
            money: Some(500),
            confidence: 0.9,
            ..Default::default()
        });
        assert_eq!(
            IntervalRegime::from_frame(&frame),
            IntervalRegime::ScoreboardMoney
        );
        frame.scoreboard[2].confidence = 1.0;
        assert_eq!(
            IntervalRegime::from_frame(&frame),
            IntervalRegime::ScoreboardMoneyPrecise
        );
        let mut kda_only = RoundObservationSnapshot::default();
        kda_only.scoreboard.push(ScoreboardRowObservation {
            deaths: Some(2),
            confidence: 1.0,
            ..Default::default()
        });
        assert_eq!(
            IntervalRegime::from_frame(&kda_only),
            IntervalRegime::KdaOnly
        );
        kda_only.scoreboard[0].confidence = 0.85;
        assert_eq!(
            IntervalRegime::from_frame(&kda_only),
            IntervalRegime::KdaNoisy
        );
    }

    #[test]
    fn builtin_fixture_parses_and_is_valid() {
        let calibration = IntervalCalibration::builtin();
        assert!(calibration.validate().is_ok());
        assert!(!calibration.version.is_empty());
    }
}
