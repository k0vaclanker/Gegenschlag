//! Versioned behavioral calibration and sampling helpers for enemy economy
//! estimation. All parameters are aggregate statistics/weights; no player
//! identifiers or demo data are stored here.

use crate::loadout::BuyTag;
use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Default behavior calibration embedded from
/// `fixtures/enemy-economy/behavior-2025.12.json` (aggregate corpus fit).
pub const BUILTIN_BEHAVIOR_JSON: &str =
    include_str!("../../../../fixtures/enemy-economy/behavior-2025.12.json");

/// Number of players on a CS2 team used by the estimator.
pub const TEAM_SIZE: usize = 5;

/// Deterministic SplitMix64 PRNG (no external dependency).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rng {
    state: u64,
}

impl Rng {
    /// Create a new RNG from a seed.
    pub fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15),
        }
    }

    /// Next 64-bit value.
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0, 1)`.
    pub fn next_f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 * (1.0 / ((1u64 << 53) as f64))
    }

    /// Uniform integer in `0..n` (returns 0 when n == 0).
    pub fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        (self.next_u64() % n as u64) as usize
    }

    /// Standard normal sample via Box-Muller.
    pub fn normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-12);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }

    /// Sample an index from non-negative weights.
    pub fn weighted_index(&mut self, weights: &[f64]) -> usize {
        let total: f64 = weights.iter().filter(|w| w.is_finite() && **w > 0.0).sum();
        if total <= 0.0 {
            return self.below(weights.len());
        }
        let mut draw = self.next_f64() * total;
        for (idx, weight) in weights.iter().enumerate() {
            if !weight.is_finite() || *weight <= 0.0 {
                continue;
            }
            draw -= *weight;
            if draw <= 0.0 {
                return idx;
            }
        }
        weights.len().saturating_sub(1)
    }

    /// Sample a value from an inverse-CDF table ordered at `probs[i]`.
    ///
    /// `probs` and `quantiles` are parallel sorted arrays; values between
    /// stored quantiles are linearly interpolated. Returns `0.0` when empty.
    pub fn sample_inverse_cdf(&mut self, probs: &[f64], quantiles: &[f64]) -> f64 {
        if quantiles.is_empty() {
            return 0.0;
        }
        if quantiles.len() == 1 {
            return quantiles[0];
        }
        let u = self.next_f64();
        let n = quantiles.len();
        let mut probs_owned;
        let probs = if probs.len() == n {
            probs
        } else {
            probs_owned = Vec::with_capacity(n);
            let len = n as f64;
            for i in 0..n {
                probs_owned.push((i as f64 + 0.5) / len);
            }
            &probs_owned
        };
        if u <= probs[0] {
            return quantiles[0];
        }
        if u >= probs[n - 1] {
            return quantiles[n - 1];
        }
        for i in 0..n - 1 {
            if u <= probs[i + 1] {
                let span = (probs[i + 1] - probs[i]).max(1e-12);
                let t = ((u - probs[i]) / span).clamp(0.0, 1.0);
                return quantiles[i] + t * (quantiles[i + 1] - quantiles[i]);
            }
        }
        quantiles[n - 1]
    }
}

/// Mix two seeds deterministically.
pub fn mix_seed(a: u64, b: u64) -> u64 {
    let mut x = a.wrapping_add(0x9E37_79B9_7F4A_7C15) ^ b.rotate_left(17);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

/// Hash a string into a seed (FNV-1a 64-bit).
pub fn hash_seed(text: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Normalized probability vector for the four structural team buy tags.
pub type TagProbabilities = [f64; 4];

/// Class order for probability vectors: full, half, force, eco.
pub const TAG_CLASSES: [BuyTag; 4] = [BuyTag::Full, BuyTag::Half, BuyTag::Force, BuyTag::Eco];

/// Index of a buy tag in the probability vector.
pub fn tag_index(tag: BuyTag) -> Option<usize> {
    match tag {
        BuyTag::Full => Some(0),
        BuyTag::Half => Some(1),
        BuyTag::Force => Some(2),
        BuyTag::Eco => Some(3),
        BuyTag::Unknown => None,
    }
}

/// Buy tag from probability index.
pub fn tag_from_index(index: usize) -> BuyTag {
    TAG_CLASSES.get(index).copied().unwrap_or(BuyTag::Eco)
}

/// A small deterministic CART-style decision tree with leaf class
/// probabilities over `[full, half, force, eco]`.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DecisionTree {
    /// Feature index to split on (internal node).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feature: Option<usize>,
    /// Split threshold: left when `feature <= threshold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threshold: Option<f64>,
    /// Left child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left: Option<Box<DecisionTree>>,
    /// Right child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right: Option<Box<DecisionTree>>,
    /// Leaf class probabilities over `[full, half, force, eco]`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub probabilities: Vec<f64>,
}

impl DecisionTree {
    /// A leaf with the given probabilities.
    pub fn leaf(probabilities: TagProbabilities) -> Self {
        Self {
            feature: None,
            threshold: None,
            left: None,
            right: None,
            probabilities: probabilities.to_vec(),
        }
    }

    /// Evaluate the leaf probability distribution for a feature vector.
    pub fn predict(&self, features: &[f64]) -> TagProbabilities {
        let mut node = self;
        let mut depth = 0usize;
        while let (Some(feature), Some(threshold), Some(left), Some(right)) = (
            node.feature,
            node.threshold,
            node.left.as_ref(),
            node.right.as_ref(),
        ) {
            depth += 1;
            if depth > 64 {
                break;
            }
            let value = features.get(feature).copied().unwrap_or(0.0);
            node = if value <= threshold { left } else { right };
        }
        let mut out = [0.25; 4];
        if node.probabilities.len() == 4 {
            let mut sum = 0.0;
            for (index, value) in node.probabilities.iter().enumerate() {
                if value.is_finite() && *value >= 0.0 {
                    out[index] = *value;
                    sum += *value;
                } else {
                    out[index] = 0.0;
                }
            }
            if sum > 0.0 {
                for value in &mut out {
                    *value /= sum;
                }
            } else {
                out = [0.25; 4];
            }
        }
        out
    }
}

/// Linear conditional mean model with calibrated residual quantiles.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LinearModel {
    /// Human-readable feature names (documentation/validation; the Rust
    /// feature builder is fixed and matches these orderings).
    #[serde(default)]
    pub feature_names: Vec<String>,
    /// Linear coefficients (includes bias first).
    pub weights: Vec<f64>,
    /// Residual probabilities for the inverse-CDF table.
    #[serde(default)]
    pub residual_probabilities: Vec<f64>,
    /// Residual quantiles (sorted) for the inverse-CDF table.
    #[serde(default)]
    pub residual_quantiles: Vec<f64>,
    /// Optional residual quantile tables per group (`dead`/`alive`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub residual_quantiles_by_group: BTreeMap<String, ResidualTable>,
    /// Lower clamp.
    #[serde(default)]
    pub min_value: f64,
    /// Upper clamp (ignored when `<= min_value`, e.g. spend clamped to pre-buy).
    #[serde(default)]
    pub max_value: f64,
}

/// Residual quantile table.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ResidualTable {
    /// Probabilities corresponding to `quantiles`.
    #[serde(default)]
    pub probabilities: Vec<f64>,
    /// Sorted residual quantiles.
    #[serde(default)]
    pub quantiles: Vec<f64>,
}

impl LinearModel {
    /// Predict the conditional mean for a feature vector.
    pub fn predict(&self, features: &[f64]) -> f64 {
        let mut sum = 0.0;
        for (weight, feature) in self.weights.iter().zip(features.iter()) {
            if weight.is_finite() && feature.is_finite() {
                sum += weight * feature;
            }
        }
        sum
    }

    /// Sample a residual from the calibrated distribution for a group.
    pub fn sample_residual(&self, rng: &mut Rng, group: Option<&str>) -> f64 {
        if let Some(group) = group {
            if let Some(table) = self.residual_quantiles_by_group.get(group) {
                if !table.quantiles.is_empty() {
                    return rng.sample_inverse_cdf(&table.probabilities, &table.quantiles);
                }
            }
        }
        rng.sample_inverse_cdf(&self.residual_probabilities, &self.residual_quantiles)
    }

    /// Residual quantile (interpolated inverse CDF) from the first available
    /// hierarchical key, falling back to the global residual table.
    pub fn residual_quantile_for_keys(&self, keys: &[String], u: f64) -> f64 {
        let mut table: Option<&ResidualTable> = None;
        for key in keys {
            if let Some(candidate) = self.residual_quantiles_by_group.get(key) {
                if !candidate.quantiles.is_empty() {
                    table = Some(candidate);
                    break;
                }
            }
        }
        let (probs, quantiles): (&[f64], &[f64]) = match table {
            Some(table) => (&table.probabilities, &table.quantiles),
            None => (&self.residual_probabilities, &self.residual_quantiles),
        };
        if quantiles.is_empty() {
            return 0.0;
        }
        if quantiles.len() == 1 {
            return quantiles[0];
        }
        if probs.len() != quantiles.len() {
            let len = quantiles.len();
            let idx = ((len - 1) as f64 * u.clamp(0.0, 1.0)).round() as usize;
            return quantiles[idx.min(len - 1)];
        }
        if u <= probs[0] {
            return quantiles[0];
        }
        if u >= probs[quantiles.len() - 1] {
            return quantiles[quantiles.len() - 1];
        }
        for i in 0..quantiles.len() - 1 {
            if u <= probs[i + 1] {
                let span = (probs[i + 1] - probs[i]).max(1e-12);
                let t = ((u - probs[i]) / span).clamp(0.0, 1.0);
                return quantiles[i] + t * (quantiles[i + 1] - quantiles[i]);
            }
        }
        quantiles[quantiles.len() - 1]
    }

    /// Median (p50) residual from the first available hierarchical key.
    pub fn residual_median_for_keys(&self, keys: &[String]) -> f64 {
        self.residual_quantile_for_keys(keys, 0.5)
    }

    /// Sample a residual from the first available key in a fallback list.
    pub fn sample_residual_keys(&self, rng: &mut Rng, keys: &[String]) -> f64 {
        for key in keys {
            if let Some(table) = self.residual_quantiles_by_group.get(key) {
                if !table.quantiles.is_empty() {
                    return rng.sample_inverse_cdf(&table.probabilities, &table.quantiles);
                }
            }
        }
        rng.sample_inverse_cdf(&self.residual_probabilities, &self.residual_quantiles)
    }
}

/// Weighted discrete value (e.g. kill award distribution).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WeightedValue {
    /// Value.
    pub value: f64,
    /// Non-negative weight.
    pub weight: f64,
}

/// Empirical outcome death-count pattern for public-only latent sampling.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeathPattern {
    /// Number of enemy players who died in the round.
    pub enemy_deaths: u8,
    /// Number of local-side players who died in the round.
    pub local_deaths: u8,
    /// Observation count/weight.
    pub weight: f64,
}

/// Outcome-conditioned death-count table entry.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DeathOutcomeEntry {
    /// Enemy side perspective.
    pub side: Side,
    /// Whether the enemy side won the round.
    pub won: bool,
    /// Bomb outcome category: `exploded`, `defused`, `planted`, `none`.
    pub bomb: String,
    /// Observed death count patterns with weights.
    pub patterns: Vec<DeathPattern>,
}

/// Team-level static prior statistics for a side/round bucket.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct StaticPriorBucket {
    /// Enemy side.
    pub side: Side,
    /// Round bucket (`pistol`, `early`, `mid`, `late`, `ot`).
    pub bucket: String,
    /// Mean team pre-buy money.
    pub pre_mean: f64,
    /// Pre-buy 10th percentile.
    pub pre_p10: f64,
    /// Pre-buy 90th percentile.
    pub pre_p90: f64,
    /// Mean team post-buy money.
    pub post_mean: f64,
    /// Post-buy 10th percentile.
    pub post_p10: f64,
    /// Post-buy 90th percentile.
    pub post_p90: f64,
    /// Mean team spent.
    pub spent_mean: f64,
    /// Spent 10th percentile.
    pub spent_p10: f64,
    /// Spent 90th percentile.
    pub spent_p90: f64,
    /// Mean team equip value.
    pub equip_mean: f64,
    /// Equip 10th percentile.
    pub equip_p10: f64,
    /// Equip 90th percentile.
    pub equip_p90: f64,
    /// Structural team buy-tag distribution.
    pub buy_tag: [f64; 4],
}

/// Calibrated, versioned behavior model for the enemy economy estimator.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyBehaviorCalibration {
    /// Calibration version identifier.
    pub version: String,
    /// Free-form notes/evidence.
    #[serde(default)]
    pub notes: Vec<String>,
    /// Team buy-intent policy tree sampled during particle dynamics.
    pub team_policy_tree: DecisionTree,
    /// Team structural tag classifier tree evaluated on post-buy features.
    pub team_tag_tree: DecisionTree,
    /// Per-player freeze-spend linear model.
    pub spend_model: LinearModel,
    /// Per-player post-buy equipment-value linear model.
    pub equip_model: LinearModel,
    /// Per-player tag thresholds `[full_min, half_min, force_min]` on equip.
    #[serde(default = "default_tag_thresholds")]
    pub player_tag_thresholds: [f64; 3],
    /// Kill-award empirical distribution (non-teamkill, attacker kills).
    #[serde(default)]
    pub kill_award_distribution: Vec<WeightedValue>,
    /// Mean award used when a kill has a missing/unknown weapon (OCR noise).
    #[serde(default = "default_unknown_weapon_award")]
    pub unknown_weapon_award_mean: f64,
    /// Mean award per kill when only scoreboard kill counts are available.
    #[serde(default = "default_kda_award")]
    pub kda_kill_award_mean: f64,
    /// Probability a player-round has a late (post-freeze) purchase.
    #[serde(default = "default_late_spend_probability")]
    pub late_spend_probability: f64,
    /// Inverse-CDF table (probabilities) for positive late spend magnitude.
    #[serde(default)]
    pub late_spend_probabilities: Vec<f64>,
    /// Quantiles for positive late spend magnitude.
    #[serde(default)]
    pub late_spend_quantiles: Vec<f64>,
    /// Outcome-conditioned latent death-count patterns (public/KDA-only modes).
    #[serde(default)]
    pub death_outcomes: Vec<DeathOutcomeEntry>,
    /// Static context prior buckets for the `StaticPrior` method.
    #[serde(default)]
    pub static_prior: Vec<StaticPriorBucket>,
    /// Legacy/default interval width inflation applied to posterior quantiles.
    #[serde(default = "default_interval_inflation")]
    pub interval_inflation: f64,
    /// Interval width inflation for cash targets (pre/post/spent/next).
    #[serde(default = "default_interval_inflation_money")]
    pub interval_inflation_money: f64,
    /// Interval width inflation for equipment-value targets.
    #[serde(default = "default_interval_inflation_equip")]
    pub interval_inflation_equip: f64,
    /// Default observation-error sigma for scoreboard money OCR rows.
    #[serde(default = "default_money_sigma")]
    pub scoreboard_money_sigma: f64,
    /// Default observation-error sigma for scoreboard equipment-value rows.
    #[serde(default = "default_equip_sigma")]
    pub scoreboard_equip_sigma: f64,
}

fn default_tag_thresholds() -> [f64; 3] {
    [3500.0, 2000.0, 1000.0]
}
fn default_unknown_weapon_award() -> f64 {
    350.0
}
fn default_kda_award() -> f64 {
    350.0
}
fn default_late_spend_probability() -> f64 {
    0.038
}
fn default_interval_inflation() -> f64 {
    1.0
}
fn default_interval_inflation_money() -> f64 {
    1.25
}
fn default_interval_inflation_equip() -> f64 {
    1.0
}
fn default_money_sigma() -> f64 {
    150.0
}
fn default_equip_sigma() -> f64 {
    200.0
}

impl EnemyBehaviorCalibration {
    /// Parse the embedded built-in calibration fixture.
    pub fn builtin() -> Self {
        match serde_json::from_str::<EnemyBehaviorCalibration>(BUILTIN_BEHAVIOR_JSON) {
            Ok(model) => model,
            Err(err) => {
                // Fallback keeps the estimator usable even if the fixture is
                // unavailable; transparent conservative defaults.
                eprintln!("warning: builtin enemy behavior parse failed ({err}); using fallback");
                Self::fallback()
            }
        }
    }

    /// Parse calibration JSON.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let model: EnemyBehaviorCalibration =
            serde_json::from_str(text).map_err(|err| format!("invalid behavior JSON: {err}"))?;
        model.validate()?;
        Ok(model)
    }

    /// Validate basic invariants.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("behavior calibration version must not be empty".to_string());
        }
        if self.spend_model.weights.is_empty() {
            return Err("spend model weights must not be empty".to_string());
        }
        if self.equip_model.weights.is_empty() {
            return Err("equip model weights must not be empty".to_string());
        }
        for (name, value) in [
            ("intervalInflation", self.interval_inflation),
            ("intervalInflationMoney", self.interval_inflation_money),
            ("intervalInflationEquip", self.interval_inflation_equip),
            ("scoreboardMoneySigma", self.scoreboard_money_sigma),
            ("scoreboardEquipSigma", self.scoreboard_equip_sigma),
            ("lateSpendProbability", self.late_spend_probability),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!("{name} must be finite and >= 0"));
            }
        }
        if self.unknown_weapon_award_mean < 0.0 || self.kda_kill_award_mean < 0.0 {
            return Err("award means must be >= 0".to_string());
        }
        Ok(())
    }

    /// Conservative fallback calibration used only if the embedded fixture is
    /// unparsable (tests fixture validity separately).
    pub fn fallback() -> Self {
        let policy = DecisionTree::leaf([0.55, 0.18, 0.12, 0.15]);
        let tag_tree = DecisionTree::leaf([0.55, 0.18, 0.12, 0.15]);
        let mut spend_model = LinearModel {
            feature_names: Vec::new(),
            weights: vec![500.0, 0.8, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            residual_probabilities: vec![0.1, 0.5, 0.9],
            residual_quantiles: vec![-1200.0, 0.0, 1200.0],
            residual_quantiles_by_group: BTreeMap::new(),
            min_value: 0.0,
            max_value: 0.0,
        };
        spend_model.weights.resize(20, 0.0);
        let mut equip_model = LinearModel {
            feature_names: Vec::new(),
            weights: vec![2500.0, 0.0, 0.0, 0.5, 0.6, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
            residual_probabilities: vec![0.1, 0.5, 0.9],
            residual_quantiles: vec![-1500.0, 0.0, 1500.0],
            residual_quantiles_by_group: BTreeMap::new(),
            min_value: 0.0,
            max_value: 8500.0,
        };
        equip_model.weights.resize(20, 0.0);
        Self {
            version: "behavior-fallback".to_string(),
            notes: vec!["conservative fallback calibration".to_string()],
            team_policy_tree: policy,
            team_tag_tree: tag_tree,
            spend_model,
            equip_model,
            player_tag_thresholds: [3500.0, 2000.0, 1000.0],
            kill_award_distribution: vec![WeightedValue {
                value: 300.0,
                weight: 1.0,
            }],
            unknown_weapon_award_mean: 350.0,
            kda_kill_award_mean: 350.0,
            late_spend_probability: 0.038,
            late_spend_probabilities: vec![0.1, 0.5, 0.9],
            late_spend_quantiles: vec![100.0, 450.0, 900.0],
            death_outcomes: Vec::new(),
            static_prior: Vec::new(),
            interval_inflation: 1.0,
            interval_inflation_money: 1.25,
            interval_inflation_equip: 1.0,
            scoreboard_money_sigma: 150.0,
            scoreboard_equip_sigma: 200.0,
        }
    }

    /// Sample a kill award value (used when weapon-specific award is unknown).
    pub fn sample_kill_award(&self, rng: &mut Rng) -> f64 {
        if self.kill_award_distribution.is_empty() {
            return self.unknown_weapon_award_mean;
        }
        let weights: Vec<f64> = self
            .kill_award_distribution
            .iter()
            .map(|v| v.weight)
            .collect();
        let idx = rng.weighted_index(&weights);
        self.kill_award_distribution
            .get(idx)
            .map(|v| v.value)
            .unwrap_or(self.unknown_weapon_award_mean)
    }

    /// Sample a positive late-spend magnitude.
    pub fn sample_late_spend(&self, rng: &mut Rng) -> f64 {
        if rng.next_f64() >= self.late_spend_probability.clamp(0.0, 1.0) {
            return 0.0;
        }
        rng.sample_inverse_cdf(&self.late_spend_probabilities, &self.late_spend_quantiles)
            .max(0.0)
    }

    /// Map an equipment value to the per-player observed loadout tag.
    pub fn player_tag_for_equip(&self, equip: f64) -> BuyTag {
        let [full, half, force] = self.player_tag_thresholds;
        if equip >= full {
            BuyTag::Full
        } else if equip >= half {
            BuyTag::Half
        } else if equip >= force {
            BuyTag::Force
        } else {
            BuyTag::Eco
        }
    }

    /// Static prior bucket lookup for a side/round bucket.
    pub fn static_bucket(&self, side: Side, bucket: &str) -> Option<&StaticPriorBucket> {
        self.static_prior
            .iter()
            .find(|entry| entry.side == side && entry.bucket == bucket)
    }

    /// Outcome death-pattern distribution lookup.
    pub fn death_patterns(&self, side: Side, won: bool, bomb: &str) -> Option<&[DeathPattern]> {
        self.death_outcomes
            .iter()
            .find(|entry| entry.side == side && entry.won == won && entry.bomb == bomb)
            .map(|entry| entry.patterns.as_slice())
    }

    /// Fallback death patterns for a side/outcome when exact bomb category is absent.
    pub fn death_patterns_fallback(&self, side: Side, won: bool) -> Vec<DeathPattern> {
        let mut weights: BTreeMap<(u8, u8), f64> = BTreeMap::new();
        for entry in &self.death_outcomes {
            if entry.side == side && entry.won == won {
                for pattern in &entry.patterns {
                    *weights
                        .entry((pattern.enemy_deaths, pattern.local_deaths))
                        .or_insert(0.0) += pattern.weight;
                }
            }
        }
        if weights.is_empty() {
            for entry in &self.death_outcomes {
                if entry.side == side {
                    for pattern in &entry.patterns {
                        *weights
                            .entry((pattern.enemy_deaths, pattern.local_deaths))
                            .or_insert(0.0) += pattern.weight;
                    }
                }
            }
        }
        if weights.is_empty() {
            // Very conservative default patterns if calibration is empty.
            return vec![
                DeathPattern {
                    enemy_deaths: 0,
                    local_deaths: 0,
                    weight: 1.0,
                },
                DeathPattern {
                    enemy_deaths: 5,
                    local_deaths: 5,
                    weight: 1.0,
                },
            ];
        }
        weights
            .into_iter()
            .map(|((enemy_deaths, local_deaths), weight)| DeathPattern {
                enemy_deaths,
                local_deaths,
                weight,
            })
            .collect()
    }
}

/// Pre-buy cash bin used by hierarchical residual tables.
pub fn pre_bin(pre: f64) -> usize {
    if pre < 1500.0 {
        0
    } else if pre < 3000.0 {
        1
    } else if pre < 5000.0 {
        2
    } else if pre < 8000.0 {
        3
    } else {
        4
    }
}

/// Round bucket label used by static priors and feature vectors.
pub fn round_bucket(round: u32, expected_start_money: Option<i32>) -> &'static str {
    if expected_start_money == Some(800) || round == 1 || round == 13 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_fixture_parses_and_matches_feature_schemas() {
        let behavior = EnemyBehaviorCalibration::builtin();
        assert!(
            behavior.version.starts_with("behavior-"),
            "version {}",
            behavior.version
        );
        assert_eq!(behavior.spend_model.weights.len(), 16);
        assert_eq!(behavior.spend_model.feature_names.len(), 16);
        assert_eq!(behavior.equip_model.weights.len(), 14);
        assert_eq!(behavior.equip_model.feature_names.len(), 14);
        assert!(!behavior.spend_model.residual_quantiles.is_empty());
        assert!(!behavior.spend_model.residual_quantiles_by_group.is_empty());
        assert!(!behavior.equip_model.residual_quantiles_by_group.is_empty());
        assert!(!behavior.death_outcomes.is_empty());
        assert_eq!(behavior.static_prior.len(), 10);
        assert!(behavior.player_tag_thresholds[0] > behavior.player_tag_thresholds[1]);
        assert!(behavior.player_tag_thresholds[1] > behavior.player_tag_thresholds[2]);
        assert!(!behavior.kill_award_distribution.is_empty());
        behavior.validate().unwrap();
    }

    #[test]
    fn rng_and_inverse_cdf_are_deterministic() {
        let mut a = Rng::new(123);
        let mut b = Rng::new(123);
        for _ in 0..8 {
            assert_eq!(a.next_u64(), b.next_u64());
        }
        let mut rng = Rng::new(7);
        let probs = [0.1, 0.5, 0.9];
        let qs = [-100.0, 0.0, 100.0];
        for _ in 0..100 {
            let v = rng.sample_inverse_cdf(&probs, &qs);
            assert!((-100.0..=100.0).contains(&v));
        }
        let idx = rng.weighted_index(&[0.0, 1.0, 0.0]);
        assert_eq!(idx, 1);
    }

    #[test]
    fn player_tag_thresholds_align_with_ground_truth_heuristic() {
        let b = EnemyBehaviorCalibration::builtin();
        assert_eq!(b.player_tag_for_equip(3500.0), BuyTag::Full);
        assert_eq!(b.player_tag_for_equip(3499.0), BuyTag::Half);
        assert_eq!(b.player_tag_for_equip(2000.0), BuyTag::Half);
        assert_eq!(b.player_tag_for_equip(1999.0), BuyTag::Force);
        assert_eq!(b.player_tag_for_equip(1000.0), BuyTag::Force);
        assert_eq!(b.player_tag_for_equip(999.0), BuyTag::Eco);
    }

    #[test]
    fn calibration_overlay_parses_behavior_override() {
        let profile = crate::calibration::CalibrationProfile {
            enemy_behavior: Some(EnemyBehaviorCalibration::builtin()),
            ..Default::default()
        };
        assert!(profile.validate().is_ok());
        let model = crate::calibration::EconomyModel::from_profile(profile, "test").unwrap();
        assert!(model.enemy_behavior.is_some());
    }
}
