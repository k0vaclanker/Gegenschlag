//! Versioned post-hoc interval calibration for multi-round forecast bands.
//!
//! Forecast expected intervals are constructed from branch metric intervals via
//! a probability-weighted quantile mixture. Those branch intervals are honest
//! but conservative under compounding outcome uncertainty, so the expected
//! interval coverage is often well above the requested nominal level. This
//! module applies directional conformal scales around the point estimate,
//! looked up hierarchically by observable forecast context: forecast step,
//! current evidence regime, subject role (own/enemy), target metric and the
//! uncalibrated interval width ratio (`(high-low)/max(point,1)`).
//!
//! The committed fixture is aggregate-only (no player identifiers, demo names
//! or raw rows) and can be overridden via [`RuleScenarioForecaster`] builder
//! or disabled with `ForecastOptions.use_forecast_interval_calibration=false`.

use super::estimates::NumericEstimate;
use super::interval_calibration::{
    IntervalRegime, IntervalScale, TARGET_EQUIP, TARGET_POST, TARGET_PRE, TARGET_SPENT,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version label for the committed forecast interval calibration fixture.
pub const FORECAST_INTERVAL_CALIBRATION_VERSION: &str = "forecast-interval-conformal-2025.12.2";

/// Embedded aggregate forecast interval calibration fixture.
pub const BUILTIN_FORECAST_INTERVAL_CALIBRATION_JSON: &str = include_str!(
    "../../../../fixtures/economy-foundation/forecast-interval-calibration-2025.12.json"
);

/// Supported hierarchy level names in the calibration fixture.
pub const FORECAST_CALIBRATION_LEVELS: &[&str] = &[
    "step_regime_role_bucket",
    "step_regime_bucket",
    "step_bucket",
    "step_regime",
    "step_target",
    "target",
];

fn default_width_thresholds() -> Vec<f64> {
    vec![1.2, 1.9, 2.7]
}

/// One hierarchical lookup level of directional interval scales.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastCalibrationLevel {
    /// Level name (one of [`FORECAST_CALIBRATION_LEVELS`]).
    pub name: String,
    /// Key -> directional scale map for this level.
    #[serde(default)]
    pub scales: BTreeMap<String, IntervalScale>,
}

impl ForecastCalibrationLevel {
    fn validate(&self) -> Result<(), String> {
        if !FORECAST_CALIBRATION_LEVELS.contains(&self.name.as_str()) {
            return Err(format!(
                "forecast interval calibration unknown level '{}'",
                self.name
            ));
        }
        for (key, scale) in &self.scales {
            if key.trim().is_empty() {
                return Err(format!(
                    "forecast interval calibration level {} has empty key",
                    self.name
                ));
            }
            scale.validate(&format!("levels.{}.{key}", self.name))?;
        }
        Ok(())
    }
}

fn bucket_index(width_thresholds: &[f64], width_ratio: f64) -> usize {
    width_thresholds
        .iter()
        .filter(|threshold| width_ratio > **threshold)
        .count()
}

fn level_key(
    level: &str,
    step: u32,
    regime: &str,
    role: &str,
    target: &str,
    bucket: usize,
) -> Option<String> {
    match level {
        "step_regime_role_bucket" => Some(format!("{step}|{regime}|{role}|{target}|{bucket}")),
        "step_regime_bucket" => Some(format!("{step}|{regime}|{target}|{bucket}")),
        "step_bucket" => Some(format!("{step}|{target}|{bucket}")),
        "step_regime" => Some(format!("{step}|{regime}|{target}")),
        "step_target" => Some(format!("{step}|{target}")),
        "target" => Some(target.to_string()),
        _ => None,
    }
}

/// Versioned hierarchical forecast interval calibration table.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastIntervalCalibration {
    /// Version label.
    pub version: String,
    /// Nominal coverage of the uncalibrated mixture intervals (e.g. 0.8).
    pub nominal_coverage: f64,
    /// Target coverage fitted by the conformal procedure.
    pub target_coverage: f64,
    /// Sorted absolute relative-width ratio thresholds defining buckets.
    #[serde(default = "default_width_thresholds")]
    pub width_ratio_thresholds: Vec<f64>,
    /// Ordered hierarchy levels (most specific first).
    #[serde(default)]
    pub levels: Vec<ForecastCalibrationLevel>,
    /// Aggregate notes/procedure provenance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl Default for ForecastIntervalCalibration {
    fn default() -> Self {
        Self {
            version: FORECAST_INTERVAL_CALIBRATION_VERSION.to_string(),
            nominal_coverage: 0.8,
            target_coverage: 0.8,
            width_ratio_thresholds: default_width_thresholds(),
            levels: Vec::new(),
            notes: Vec::new(),
        }
    }
}

/// Map a forecast metric key to its interval calibration target key.
pub fn forecast_target_key(metric_key: &str) -> Option<&'static str> {
    use super::estimates::{
        METRIC_NEXT_ROUND_EQUIP_VALUE, METRIC_NEXT_ROUND_POST_BUY_MONEY,
        METRIC_NEXT_ROUND_PRE_BUY_MONEY, METRIC_NEXT_ROUND_SPENT,
    };
    match metric_key {
        METRIC_NEXT_ROUND_PRE_BUY_MONEY => Some(TARGET_PRE),
        METRIC_NEXT_ROUND_POST_BUY_MONEY => Some(TARGET_POST),
        METRIC_NEXT_ROUND_SPENT => Some(TARGET_SPENT),
        METRIC_NEXT_ROUND_EQUIP_VALUE => Some(TARGET_EQUIP),
        _ => None,
    }
}

impl ForecastIntervalCalibration {
    /// Load the embedded committed calibration fixture.
    pub fn builtin() -> Self {
        Self::from_json_str(BUILTIN_FORECAST_INTERVAL_CALIBRATION_JSON)
            .unwrap_or_else(|_| Self::default())
    }

    /// Parse and validate a calibration fixture from JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let calibration: Self = serde_json::from_str(text)
            .map_err(|err| format!("parse forecast interval calibration: {err}"))?;
        calibration.validate()?;
        Ok(calibration)
    }

    /// Validate bounds, thresholds, levels and key/scale content.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("forecast interval calibration version must not be empty".to_string());
        }
        for (label, value) in [
            ("nominalCoverage", self.nominal_coverage),
            ("targetCoverage", self.target_coverage),
        ] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!(
                    "forecast interval calibration {label} must be in 0..=1 (got {value})"
                ));
            }
        }
        let mut thresholds = self.width_ratio_thresholds.clone();
        for value in &thresholds {
            if !value.is_finite() || *value <= 0.0 {
                return Err(format!(
                    "forecast interval calibration widthRatioThresholds must be finite and > 0 (got {value})"
                ));
            }
        }
        thresholds.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
        if thresholds
            .windows(2)
            .any(|pair| (pair[0] - pair[1]).abs() < 1e-12)
        {
            return Err(
                "forecast interval calibration widthRatioThresholds must be strictly increasing"
                    .to_string(),
            );
        }
        for level in &self.levels {
            level.validate()?;
        }
        Ok(())
    }

    /// Compute the width bucket index for a relative interval width ratio.
    pub fn width_bucket(&self, width_ratio: f64) -> usize {
        if !width_ratio.is_finite() {
            return 0;
        }
        bucket_index(&self.width_ratio_thresholds, width_ratio.max(0.0))
    }

    /// Look up directional scale for a forecast context.
    pub fn scale_for(
        &self,
        step: u32,
        regime: IntervalRegime,
        role: &str,
        target: &str,
        width_ratio: f64,
    ) -> IntervalScale {
        let bucket = self.width_bucket(width_ratio);
        let regime = regime.as_str();
        for level in &self.levels {
            if let Some(key) = level_key(&level.name, step, regime, role, target, bucket) {
                if let Some(scale) = level.scales.get(&key) {
                    return *scale;
                }
            }
        }
        IntervalScale::identity()
    }

    /// Apply calibration to a forecast `NumericEstimate` around its point.
    /// Returns true when the interval changed.
    pub fn apply_numeric(
        &self,
        step: u32,
        regime: IntervalRegime,
        role: &str,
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
        if (low - high).abs() < 1e-9 && (low - point).abs() < 1e-9 {
            return false;
        }
        let width_ratio = (high - low).abs() / point.abs().max(1.0);
        let scale = self.scale_for(step, regime, role, target, width_ratio);
        if (scale.lower - 1.0).abs() < 1e-12 && (scale.upper - 1.0).abs() < 1e-12 {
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
        estimate.nominal_coverage = Some(self.target_coverage);
        let note = format!(
            "forecast interval calibrated by {} step {} regime {} role {} target {} width_bucket {} (lower x{:.3}, upper x{:.3})",
            self.version,
            step,
            regime.as_str(),
            role,
            target,
            self.width_bucket(width_ratio),
            scale.lower,
            scale.upper
        );
        if !estimate.assumptions.iter().any(|a| a == &note) {
            estimate.assumptions.push(note);
        }
        true
    }

    /// Apply calibration to matching team-level metrics in a map.
    pub fn apply_metric_map(
        &self,
        step: u32,
        regime: IntervalRegime,
        role: &str,
        metrics: &mut BTreeMap<String, NumericEstimate>,
    ) {
        for (key, estimate) in metrics.iter_mut() {
            if let Some(target) = forecast_target_key(key) {
                self.apply_numeric(step, regime, role, target, estimate);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::economy_estimation::estimates::EstimateBasis;
    use crate::economy_estimation::estimates::METRIC_NEXT_ROUND_PRE_BUY_MONEY;
    use crate::provenance::{Confidence, Source};

    #[test]
    fn builtin_fixture_parses_and_applies_directional_scales() {
        let calibration = ForecastIntervalCalibration::builtin();
        assert!(calibration.validate().is_ok());
        let mut estimate = NumericEstimate::new(
            Some(10_000.0),
            Some(6_000.0),
            Some(14_000.0),
            Source::Inferred,
            Confidence::Low,
            EstimateBasis::CalibratedPrior,
        );
        assert!(calibration.apply_numeric(
            2,
            IntervalRegime::Public,
            "enemy",
            TARGET_PRE,
            &mut estimate
        ));
        assert_eq!(estimate.point, Some(10_000.0));
        assert!(estimate.low.unwrap() >= 0.0);
        assert!(estimate.high.unwrap() >= estimate.point.unwrap());
        assert_eq!(estimate.nominal_coverage, Some(calibration.target_coverage));
        let mut exact = NumericEstimate::rules(4_000.0);
        assert!(!calibration.apply_numeric(
            2,
            IntervalRegime::Public,
            "enemy",
            TARGET_PRE,
            &mut exact
        ));
        assert_eq!(exact.low, Some(4_000.0));
        let mut metrics = BTreeMap::new();
        metrics.insert(METRIC_NEXT_ROUND_PRE_BUY_MONEY.to_string(), estimate);
        calibration.apply_metric_map(2, IntervalRegime::Public, "enemy", &mut metrics);
        assert!(metrics[METRIC_NEXT_ROUND_PRE_BUY_MONEY]
            .assumptions
            .iter()
            .any(|a| a.contains("forecast interval calibrated")));
    }

    #[test]
    fn width_bucket_thresholds_and_fallback_are_deterministic() {
        let calibration = ForecastIntervalCalibration::builtin();
        assert_eq!(calibration.width_bucket(0.5), 0);
        assert_eq!(
            calibration.width_bucket(calibration.width_ratio_thresholds[0] + 0.1),
            1
        );
        let scale = calibration.scale_for(2, IntervalRegime::Public, "enemy", TARGET_PRE, 100.0);
        assert!(scale.lower.is_finite() && scale.upper.is_finite());
    }
}
