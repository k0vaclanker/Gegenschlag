//! Versioned calibrated future-round outcome probability model.
//!
//! Multi-round forecasts need probabilities for unobserved future round
//! outcomes (winner and bomb objective). Iteration 2 used transparent
//! constants (`0.5` win, `0.3` objective), which are not learned from data.
//! This module provides a small pure deterministic logistic model fitted
//! offline on the local demo corpus from causal public context (side, round/
//! half/OT, score differential, loss streak) plus target-team economy
//! (estimated pre-buy cash and equipment value, both absolute and relative to
//! the round bucket mean).
//!
//! Committed fixture: aggregate logistic weights/standardization constants
//! and bucket economy means only; no player identifiers, demo names or raw
//! rows. Runtime callers can override it via `<dataDir>/calibration.json`
//! (`futureOutcomeModel`) or disable it per request through
//! [`ForecastOptions::future_outcome_model`][super::forecast::ForecastOptions].
//! If no model is available, forecasters fall back to explicit transparent
//! defaults.

use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version label for the committed future-outcome fixture.
pub const FUTURE_OUTCOME_MODEL_VERSION: &str = "future-outcome-2025.12.2";

/// Committed aggregate fixture embedded into the binary.
pub const BUILTIN_FUTURE_OUTCOME_MODEL_JSON: &str =
    include_str!("../../../../fixtures/economy-foundation/future-outcome-2025.12.json");

/// Supported win-model feature names (must match the fitting script).
pub const WIN_MODEL_FEATURES: &[&str] = &[
    "side_t",
    "half_start",
    "overtime",
    "score_diff",
    "loss_streak",
    "pre_buy_norm",
    "equip_norm",
    "pre_buy_rel_bucket",
    "equip_rel_bucket",
    "opp_pre_buy_norm",
    "opp_equip_norm",
    "opp_pre_buy_rel_bucket",
    "opp_equip_rel_bucket",
    "economy_diff_norm",
    "equip_diff_norm",
    "round_norm",
];

/// Supported objective-model feature names (must match the fitting script).
pub const OBJECTIVE_MODEL_FEATURES: &[&str] = &["round_norm", "overtime", "half_start"];

/// Supported planted-given-non-objective feature names (must match the fitting
/// script; models may use an empty feature list for an intercept-only prior).
pub const PLANTED_MODEL_FEATURES: &[&str] = &["round_norm", "overtime", "half_start"];

fn default_min_probability() -> f64 {
    0.05
}
fn default_max_probability() -> f64 {
    0.95
}

/// One aggregate bucket-economy reference (team totals across five players).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OutcomeEconomyBucket {
    /// Mean team pre-buy cash in the bucket.
    pub pre_mean: f64,
    /// Mean team equipment value in the bucket.
    pub equip_mean: f64,
    /// Number of team-round samples backing the bucket mean.
    #[serde(default)]
    pub samples: u64,
}

impl OutcomeEconomyBucket {
    fn validate(&self, context: &str) -> Result<(), String> {
        if !self.pre_mean.is_finite() || !self.equip_mean.is_finite() {
            return Err(format!(
                "future outcome {context} preMean/equipMean must be finite"
            ));
        }
        Ok(())
    }
}

/// Deterministic logistic regression on standardized features.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LogisticModel {
    /// Feature names in order.
    pub features: Vec<String>,
    /// Training feature means (standardization offset).
    #[serde(default)]
    pub means: Vec<f64>,
    /// Training feature standard deviations (standardization scale, > 0).
    #[serde(default = "default_scales")]
    pub scales: Vec<f64>,
    /// Weights on standardized features.
    pub weights: Vec<f64>,
    /// Intercept (log-odds offset).
    pub intercept: f64,
}

fn default_scales() -> Vec<f64> {
    Vec::new()
}

impl LogisticModel {
    /// Validate feature lengths and finite parameters.
    pub fn validate(&self, context: &str) -> Result<(), String> {
        let n = self.features.len();
        if self.weights.len() != n {
            return Err(format!(
                "future outcome {context}: weights length {} != features length {n}",
                self.weights.len()
            ));
        }
        if !self.means.is_empty() && self.means.len() != n {
            return Err(format!(
                "future outcome {context}: means length {} != features length {n}",
                self.means.len()
            ));
        }
        if !self.scales.is_empty() && self.scales.len() != n {
            return Err(format!(
                "future outcome {context}: scales length {} != features length {n}",
                self.scales.len()
            ));
        }
        if !self.intercept.is_finite() {
            return Err(format!(
                "future outcome {context}: intercept must be finite"
            ));
        }
        for (index, weight) in self.weights.iter().enumerate() {
            if !weight.is_finite() {
                return Err(format!(
                    "future outcome {context}: weight {index} must be finite"
                ));
            }
        }
        for (index, value) in self.means.iter().enumerate() {
            if !value.is_finite() {
                return Err(format!(
                    "future outcome {context}: mean {index} must be finite"
                ));
            }
        }
        for (index, scale) in self.scales.iter().enumerate() {
            if !scale.is_finite() || *scale <= 0.0 {
                return Err(format!(
                    "future outcome {context}: scale {index} must be finite and > 0"
                ));
            }
        }
        if self.features.iter().any(|name| name.trim().is_empty()) {
            return Err(format!(
                "future outcome {context}: feature names must not be empty"
            ));
        }
        Ok(())
    }

    /// Predict probability for a raw feature vector matching `features`.
    pub fn predict_raw(&self, raw: &[f64]) -> f64 {
        let mut logit = self.intercept;
        for (index, weight) in self.weights.iter().enumerate() {
            let value = raw.get(index).copied().unwrap_or(0.0);
            let mean = self.means.get(index).copied().unwrap_or(0.0);
            let scale = self.scales.get(index).copied().unwrap_or(1.0);
            if !value.is_finite() || !mean.is_finite() || !scale.is_finite() || scale <= 0.0 {
                continue;
            }
            logit += weight * ((value - mean) / scale);
        }
        sigmoid(logit)
    }
}

/// Causal context used to estimate a future round's outcome probabilities.
#[derive(Clone, Debug, PartialEq)]
pub struct FutureOutcomeContext {
    /// Target team side.
    pub side: Side,
    /// Round being predicted (future/current round, 1-based).
    pub round: u32,
    /// Whether the round is a half/OT start.
    pub half_start: bool,
    /// Whether the round is in overtime.
    pub overtime: bool,
    /// Expected start money for the round when known (`800`/`12500`).
    pub start_money: Option<i32>,
    /// Target score minus opponent score before the round (clamped internally).
    pub score_diff: f64,
    /// Target team's current consecutive-loss streak before the round.
    pub loss_streak: f64,
    /// Target team pre-buy cash estimate (five-player total in dollars).
    pub pre_buy_money: Option<f64>,
    /// Target team equipment-value estimate (five-player total in dollars).
    pub equip_value: Option<f64>,
    /// Opponent team pre-buy cash estimate (five-player total in dollars).
    /// Missing values fall back to the round-bucket mean for relative features.
    pub opponent_pre_buy_money: Option<f64>,
    /// Opponent team equipment-value estimate (five-player total in dollars).
    pub opponent_equip_value: Option<f64>,
}

/// Calibrated future-round outcome probabilities (target-team perspective).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FutureOutcomeProbabilities {
    /// Probability the target team wins the round.
    pub target_win: f64,
    /// Probability the round ends by bomb objective (defuse/explosion) given
    /// the target team wins.
    pub objective_given_target_win: f64,
    /// Probability the round ends by bomb objective given the target team
    /// loses.
    pub objective_given_target_loss: f64,
    /// Probability the bomb was planted (and round ended without objective)
    /// given the target team wins.
    pub planted_given_target_win_no_objective: f64,
    /// Probability the bomb was planted (and round ended without objective)
    /// given the target team loses.
    pub planted_given_target_loss_no_objective: f64,
}

impl FutureOutcomeProbabilities {
    /// Probability of target win by bomb objective.
    pub fn win_objective(&self) -> f64 {
        self.target_win * self.objective_given_target_win
    }
    /// Probability of target win by elimination/time.
    pub fn win_elimination(&self) -> f64 {
        self.target_win * (1.0 - self.objective_given_target_win)
    }
    /// Probability of target loss by opponent bomb objective.
    pub fn loss_objective(&self) -> f64 {
        (1.0 - self.target_win) * self.objective_given_target_loss
    }
    /// Probability of target loss without a bomb objective.
    pub fn loss_elimination(&self) -> f64 {
        (1.0 - self.target_win) * (1.0 - self.objective_given_target_loss)
    }
    /// Probability target wins by elimination/time with the bomb planted.
    pub fn win_elimination_planted(&self) -> f64 {
        self.win_elimination() * self.planted_given_target_win_no_objective
    }
    /// Probability target wins by elimination/time without a planted bomb.
    pub fn win_elimination_no_plant(&self) -> f64 {
        self.win_elimination() * (1.0 - self.planted_given_target_win_no_objective)
    }
    /// Probability target loses by elimination/time with the bomb planted.
    pub fn loss_elimination_planted(&self) -> f64 {
        self.loss_elimination() * self.planted_given_target_loss_no_objective
    }
    /// Probability target loses by elimination/time without a planted bomb.
    pub fn loss_elimination_no_plant(&self) -> f64 {
        self.loss_elimination() * (1.0 - self.planted_given_target_loss_no_objective)
    }
}

/// Versioned calibrated future-round outcome probability model.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FutureOutcomeModel {
    /// Version label.
    pub version: String,
    /// Aggregate notes/provenance.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Target win probability logistic model.
    pub win_model: LogisticModel,
    /// Objective probability models keyed by winner side (`"CT"`/`"T"`).
    #[serde(default)]
    pub objective_models: BTreeMap<String, LogisticModel>,
    /// Bomb-planted probability given winner side and a non-objective round
    /// ending, keyed by winner side (`"CT"`/`"T"`).
    #[serde(default)]
    pub planted_models: BTreeMap<String, LogisticModel>,
    /// Bucket mean economy reference for relative features.
    #[serde(default)]
    pub bucket_economy: BTreeMap<String, OutcomeEconomyBucket>,
    /// Fallback bucket mean used when a bucket is absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_bucket_economy: Option<OutcomeEconomyBucket>,
    /// Probability clamp lower bound.
    #[serde(default = "default_min_probability")]
    pub min_probability: f64,
    /// Probability clamp upper bound.
    #[serde(default = "default_max_probability")]
    pub max_probability: f64,
}

impl Default for FutureOutcomeModel {
    fn default() -> Self {
        Self {
            version: FUTURE_OUTCOME_MODEL_VERSION.to_string(),
            notes: Vec::new(),
            win_model: LogisticModel {
                features: Vec::new(),
                means: Vec::new(),
                scales: Vec::new(),
                weights: Vec::new(),
                intercept: 0.0,
            },
            objective_models: BTreeMap::new(),
            planted_models: BTreeMap::new(),
            bucket_economy: BTreeMap::new(),
            fallback_bucket_economy: None,
            min_probability: default_min_probability(),
            max_probability: default_max_probability(),
        }
    }
}

impl FutureOutcomeModel {
    /// Load the embedded committed future-outcome fixture.
    pub fn builtin() -> Self {
        Self::from_json_str(BUILTIN_FUTURE_OUTCOME_MODEL_JSON).unwrap_or_else(|_| Self::default())
    }

    /// Parse and validate a fixture from JSON text.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let model: Self = serde_json::from_str(text)
            .map_err(|err| format!("parse future outcome model: {err}"))?;
        model.validate()?;
        Ok(model)
    }

    /// Validate the model schema and bounds.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("future outcome model version must not be empty".to_string());
        }
        if !self.min_probability.is_finite()
            || !self.max_probability.is_finite()
            || self.min_probability <= 0.0
            || self.max_probability >= 1.0
            || self.min_probability >= self.max_probability
        {
            return Err(format!(
                "future outcome model probability clamp must satisfy 0 < min < max < 1 (got {}..{})",
                self.min_probability, self.max_probability
            ));
        }
        self.win_model.validate("winModel")?;
        for feature in &self.win_model.features {
            if !WIN_MODEL_FEATURES.contains(&feature.as_str()) {
                return Err(format!(
                    "future outcome winModel unsupported feature '{feature}'"
                ));
            }
        }
        if self.win_model.features.is_empty() {
            return Err("future outcome winModel must have at least one feature".to_string());
        }
        for side in ["CT", "T"] {
            let Some(model) = self.objective_models.get(side) else {
                return Err(format!(
                    "future outcome objectiveModels missing '{side}' model"
                ));
            };
            model.validate(&format!("objectiveModels.{side}"))?;
            for feature in &model.features {
                if !OBJECTIVE_MODEL_FEATURES.contains(&feature.as_str()) {
                    return Err(format!(
                        "future outcome objectiveModels.{side} unsupported feature '{feature}'"
                    ));
                }
            }
            let Some(planted) = self.planted_models.get(side) else {
                return Err(format!(
                    "future outcome plantedModels missing '{side}' model"
                ));
            };
            planted.validate(&format!("plantedModels.{side}"))?;
            for feature in &planted.features {
                if !PLANTED_MODEL_FEATURES.contains(&feature.as_str()) {
                    return Err(format!(
                        "future outcome plantedModels.{side} unsupported feature '{feature}'"
                    ));
                }
            }
        }
        for (bucket, means) in &self.bucket_economy {
            if bucket.trim().is_empty() {
                return Err("future outcome bucketEconomy key must not be empty".to_string());
            }
            means.validate(&format!("bucketEconomy.{bucket}"))?;
        }
        if let Some(fallback) = &self.fallback_bucket_economy {
            fallback.validate("fallbackBucketEconomy")?;
        }
        Ok(())
    }

    /// Resolve bucket label using the same rules as the behavior calibration.
    pub fn bucket_label(round: u32, start_money: Option<i32>) -> &'static str {
        if start_money == Some(800) || round == 1 || round == 13 {
            return "pistol";
        }
        if round >= 25 {
            return "ot";
        }
        let offset = (round.saturating_sub(1) % 12) + 1;
        if offset <= 3 {
            "early"
        } else if offset >= 11 {
            "late"
        } else {
            "mid"
        }
    }

    fn bucket_means(&self, round: u32, start_money: Option<i32>) -> OutcomeEconomyBucket {
        let label = Self::bucket_label(round, start_money);
        self.bucket_economy
            .get(label)
            .or(self.fallback_bucket_economy.as_ref())
            .copied()
            .unwrap_or(OutcomeEconomyBucket {
                pre_mean: 0.0,
                equip_mean: 0.0,
                samples: 0,
            })
    }

    /// Whether the win model consumes opponent-economy features.
    pub fn uses_opponent_features(&self) -> bool {
        self.win_model.features.iter().any(|feature| {
            feature.starts_with("opp_")
                || feature == "economy_diff_norm"
                || feature == "equip_diff_norm"
        })
    }

    /// Build the raw win-model feature vector for `context`.
    pub fn win_feature_values(&self, context: &FutureOutcomeContext) -> Vec<f64> {
        let bucket = self.bucket_means(context.round, context.start_money);
        let pre = context.pre_buy_money.unwrap_or(bucket.pre_mean);
        let equip = context.equip_value.unwrap_or(bucket.equip_mean);
        let opp_pre = context.opponent_pre_buy_money.unwrap_or(bucket.pre_mean);
        let opp_equip = context.opponent_equip_value.unwrap_or(bucket.equip_mean);
        let side_t = if context.side == Side::T { 1.0 } else { 0.0 };
        let score_diff = context.score_diff.clamp(-10.0, 10.0) / 8.0;
        let loss_streak = context.loss_streak.clamp(0.0, 4.0) / 4.0;
        self.win_model
            .features
            .iter()
            .map(|feature| match feature.as_str() {
                "side_t" => side_t,
                "half_start" if context.half_start => 1.0,
                "half_start" => 0.0,
                "overtime" if context.overtime => 1.0,
                "overtime" => 0.0,
                "score_diff" => score_diff,
                "loss_streak" => loss_streak,
                "pre_buy_norm" => pre / 80_000.0,
                "equip_norm" => equip / 40_000.0,
                "pre_buy_rel_bucket" => (pre - bucket.pre_mean) / 20_000.0,
                "equip_rel_bucket" => (equip - bucket.equip_mean) / 10_000.0,
                "opp_pre_buy_norm" => opp_pre / 80_000.0,
                "opp_equip_norm" => opp_equip / 40_000.0,
                "opp_pre_buy_rel_bucket" => (opp_pre - bucket.pre_mean) / 20_000.0,
                "opp_equip_rel_bucket" => (opp_equip - bucket.equip_mean) / 10_000.0,
                "economy_diff_norm" => (pre - opp_pre) / 40_000.0,
                "equip_diff_norm" => (equip - opp_equip) / 20_000.0,
                "round_norm" => context.round as f64 / 24.0,
                _ => 0.0,
            })
            .collect()
    }

    /// Build planted-model raw features for a winner side.
    pub fn planted_feature_values(
        &self,
        winner_side: Side,
        context: &FutureOutcomeContext,
    ) -> Vec<f64> {
        let key = match winner_side {
            Side::CT => "CT",
            Side::T => "T",
        };
        let Some(model) = self.planted_models.get(key) else {
            return Vec::new();
        };
        model
            .features
            .iter()
            .map(|feature| match feature.as_str() {
                "round_norm" => context.round as f64 / 24.0,
                "overtime" if context.overtime => 1.0,
                "overtime" => 0.0,
                "half_start" if context.half_start => 1.0,
                "half_start" => 0.0,
                _ => 0.0,
            })
            .collect()
    }

    /// Probability the bomb was planted given a non-objective round won by
    /// `winner_side`.
    pub fn planted_probability(&self, winner_side: Side, context: &FutureOutcomeContext) -> f64 {
        let key = match winner_side {
            Side::CT => "CT",
            Side::T => "T",
        };
        let Some(model) = self.planted_models.get(key) else {
            return 0.0;
        };
        let raw = self.planted_feature_values(winner_side, context);
        model.predict_raw(&raw).clamp(0.0001, 0.9999)
    }

    /// Build objective-model raw features for a winner side.
    pub fn objective_feature_values(
        &self,
        winner_side: Side,
        context: &FutureOutcomeContext,
    ) -> Vec<f64> {
        let model = self.objective_models.get(match winner_side {
            Side::CT => "CT",
            Side::T => "T",
        });
        let Some(model) = model else {
            return Vec::new();
        };
        model
            .features
            .iter()
            .map(|feature| match feature.as_str() {
                "round_norm" => context.round as f64 / 24.0,
                "overtime" if context.overtime => 1.0,
                "overtime" => 0.0,
                "half_start" if context.half_start => 1.0,
                "half_start" => 0.0,
                _ => 0.0,
            })
            .collect()
    }

    /// Predict calibrated probabilities for `context`.
    pub fn predict(&self, context: &FutureOutcomeContext) -> FutureOutcomeProbabilities {
        let win_raw = self.win_feature_values(context);
        let target_win = self
            .win_model
            .predict_raw(&win_raw)
            .clamp(self.min_probability, self.max_probability);
        let opponent_side = context.side.opposite();
        let objective_for = |winner: Side| -> f64 {
            let Some(model) = self.objective_models.get(match winner {
                Side::CT => "CT",
                Side::T => "T",
            }) else {
                return 0.3;
            };
            let raw = self.objective_feature_values(winner, context);
            model
                .predict_raw(&raw)
                .clamp(self.min_probability, self.max_probability)
        };
        FutureOutcomeProbabilities {
            target_win,
            objective_given_target_win: objective_for(context.side),
            objective_given_target_loss: objective_for(opponent_side),
            planted_given_target_win_no_objective: self.planted_probability(context.side, context),
            planted_given_target_loss_no_objective: self
                .planted_probability(opponent_side, context),
        }
    }
}

fn sigmoid(value: f64) -> f64 {
    if value >= 35.0 {
        1.0 - 1e-15
    } else if value <= -35.0 {
        1e-15
    } else {
        1.0 / (1.0 + (-value).exp())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fixture_parses_and_predicts_in_bounds() {
        let model = FutureOutcomeModel::builtin();
        assert!(model.validate().is_ok());
        assert_eq!(model.version, FUTURE_OUTCOME_MODEL_VERSION);
        let context = FutureOutcomeContext {
            side: Side::T,
            round: 5,
            half_start: false,
            overtime: false,
            start_money: None,
            score_diff: -1.0,
            loss_streak: 1.0,
            pre_buy_money: Some(18_000.0),
            equip_value: Some(14_000.0),
            opponent_pre_buy_money: Some(12_000.0),
            opponent_equip_value: Some(9_000.0),
        };
        let probabilities = model.predict(&context);
        assert!(
            probabilities.target_win >= model.min_probability
                && probabilities.target_win <= model.max_probability
        );
        let total = probabilities.win_objective()
            + probabilities.win_elimination()
            + probabilities.loss_objective()
            + probabilities.loss_elimination();
        assert!((total - 1.0).abs() < 1e-9);
    }

    #[test]
    fn higher_economy_improves_target_win_probability() {
        let model = FutureOutcomeModel::builtin();
        let base = FutureOutcomeContext {
            side: Side::CT,
            round: 8,
            half_start: false,
            overtime: false,
            start_money: None,
            score_diff: 1.0,
            loss_streak: 0.0,
            pre_buy_money: Some(18_000.0),
            equip_value: Some(12_000.0),
            opponent_pre_buy_money: Some(16_000.0),
            opponent_equip_value: Some(10_000.0),
        };
        let rich = FutureOutcomeContext {
            pre_buy_money: Some(42_000.0),
            equip_value: Some(28_000.0),
            ..base.clone()
        };
        let p_base = model.predict(&base).target_win;
        let p_rich = model.predict(&rich).target_win;
        assert!(p_rich > p_base);
    }

    #[test]
    fn missing_model_invalid_schema_is_rejected() {
        let mut model = FutureOutcomeModel::builtin();
        model.win_model.weights.pop();
        assert!(model.validate().is_err());
    }

    #[test]
    fn both_team_economy_and_planted_split_are_sane() {
        let model = FutureOutcomeModel::builtin();
        let context = FutureOutcomeContext {
            side: Side::T,
            round: 8,
            half_start: false,
            overtime: false,
            start_money: None,
            score_diff: 0.0,
            loss_streak: 0.0,
            pre_buy_money: Some(18_000.0),
            equip_value: Some(12_000.0),
            opponent_pre_buy_money: Some(18_000.0),
            opponent_equip_value: Some(12_000.0),
        };
        let base = model.predict(&context);
        let strong_opponent = FutureOutcomeContext {
            opponent_pre_buy_money: Some(48_000.0),
            opponent_equip_value: Some(32_000.0),
            ..context.clone()
        };
        let weaker_target = model.predict(&strong_opponent);
        assert!(
            weaker_target.target_win < base.target_win,
            "stronger opponent economy should reduce target win probability"
        );
        let planted_t = model.planted_probability(Side::T, &context);
        let planted_ct = model.planted_probability(Side::CT, &context);
        assert!(planted_t > 0.6, "T non-objective winners usually planted");
        assert!(planted_ct < 0.05, "CT non-objective winners rarely planted");
        let total = base.win_objective()
            + base.win_elimination_planted()
            + base.win_elimination_no_plant()
            + base.loss_objective()
            + base.loss_elimination_planted()
            + base.loss_elimination_no_plant();
        assert!((total - 1.0).abs() < 1e-9);
        assert!(
            (base.win_elimination()
                - (base.win_elimination_planted() + base.win_elimination_no_plant()))
            .abs()
                < 1e-9
        );
    }
}
