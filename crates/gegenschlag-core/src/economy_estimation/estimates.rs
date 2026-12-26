//! Generic economy estimate primitives, provenance/versioning metadata and
//! conversions to/from the legacy enemy-economy DTOs.
//!
//! Every estimate carries a point/interval/quantiles, source, confidence,
//! [`EstimateBasis`] (explicitly separating deterministic rules, direct
//! observations, calibrated priors and speculative guesswork), assumptions,
//! explicit unknowns, evidence summary and strategy/model versions.

use crate::enemy_economy::types::{
    EnemyNextRoundForecast, EnemyPlayerEstimate, EnemyTeamEstimate, EstimateUnknown, EvidenceUsed,
    MoneyEstimate, TagDistribution, TagEstimate,
};
use crate::loadout::BuyTag;
use crate::provenance::{Confidence, Source};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Team cash before freeze-time purchases.
pub const METRIC_PRE_BUY_MONEY: &str = "preBuyMoney";
/// Team/player cash after freeze-time purchases.
pub const METRIC_POST_BUY_MONEY: &str = "postBuyMoney";
/// Freeze-time spend.
pub const METRIC_SPENT: &str = "spent";
/// Post-buy equipment value.
pub const METRIC_EQUIP_VALUE: &str = "equipValue";
/// Next-round pre-buy cash (legacy enemy estimate/forecast field).
pub const METRIC_NEXT_PRE_BUY_MONEY: &str = "nextPreBuyMoney";
/// Forecast: target-round pre-buy cash.
pub const METRIC_NEXT_ROUND_PRE_BUY_MONEY: &str = "nextRoundPreBuyMoney";
/// Forecast: target-round post-buy cash after expected purchases.
pub const METRIC_NEXT_ROUND_POST_BUY_MONEY: &str = "nextRoundPostBuyMoney";
/// Forecast: target-round expected freeze-time spend.
pub const METRIC_NEXT_ROUND_SPENT: &str = "nextRoundSpent";
/// Forecast: target-round post-buy equipment value.
pub const METRIC_NEXT_ROUND_EQUIP_VALUE: &str = "nextRoundEquipValue";
/// Forecast: current-round round-end cash before next-round half reset.
pub const METRIC_ROUND_END_CASH: &str = "roundEndCash";

/// Structural team buy-tag distribution estimate key.
pub const TAG_TEAM_BUY: &str = "teamBuyTag";
/// Structural per-player buy-tag estimate key.
pub const TAG_PLAYER_BUY: &str = "playerBuyTag";

/// How an estimate was produced. This separates exact deterministic rules and
/// direct observations from calibrated priors and speculative guesswork.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum EstimateBasis {
    /// Exact deterministic game rules (`cs2-2025.12` etc.).
    DeterministicRules,
    /// Direct GSI/manual/vision observation of the value.
    DirectObservation,
    /// Learned/calibrated behavioral prior or statistical model.
    CalibratedPrior,
    /// Illustrative/unconditioned guesswork (e.g. default scenario priors).
    Speculative,
    /// Explicitly unknown/unavailable.
    #[default]
    Unknown,
}

impl EstimateBasis {
    /// Stable label for protocol/docs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::DeterministicRules => "deterministic_rules",
            Self::DirectObservation => "direct_observation",
            Self::CalibratedPrior => "calibrated_prior",
            Self::Speculative => "speculative",
            Self::Unknown => "unknown",
        }
    }

    /// Combine two bases, returning the least certain one.
    pub fn combine(self, other: Self) -> Self {
        fn rank(basis: EstimateBasis) -> u8 {
            match basis {
                EstimateBasis::DeterministicRules => 0,
                EstimateBasis::DirectObservation => 1,
                EstimateBasis::CalibratedPrior => 2,
                EstimateBasis::Speculative => 3,
                EstimateBasis::Unknown => 4,
            }
        }
        if rank(self) >= rank(other) {
            self
        } else {
            other
        }
    }
}

/// Weighted scalar sample set with deterministic summary statistics.
#[derive(Clone, Debug, Default)]
pub struct WeightedSamples {
    values: Vec<f64>,
    weights: Vec<f64>,
}

impl WeightedSamples {
    /// Create an empty sample set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Append a finite value with a non-negative weight (ignores invalid input).
    pub fn push(&mut self, value: f64, weight: f64) {
        if value.is_finite() && weight.is_finite() && weight > 0.0 {
            self.values.push(value);
            self.weights.push(weight);
        }
    }

    /// Number of accepted samples.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// True when no valid samples were recorded.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Total accepted weight.
    pub fn total_weight(&self) -> f64 {
        self.weights.iter().sum()
    }

    /// Weighted mean (deterministic; 0 when empty).
    pub fn mean(&self) -> f64 {
        let total = self.total_weight();
        if total <= 0.0 {
            return 0.0;
        }
        self.values
            .iter()
            .zip(self.weights.iter())
            .map(|(value, weight)| value * weight)
            .sum::<f64>()
            / total
    }

    /// Weighted variance (population form; 0 when fewer than two weights).
    pub fn variance(&self) -> f64 {
        let total = self.total_weight();
        if total <= 0.0 {
            return 0.0;
        }
        let mean = self.mean();
        self.values
            .iter()
            .zip(self.weights.iter())
            .map(|(value, weight)| {
                let diff = value - mean;
                diff * diff * weight
            })
            .sum::<f64>()
            / total
    }

    /// Standard deviation.
    pub fn std_dev(&self) -> f64 {
        self.variance().sqrt()
    }

    /// Weighted quantile in `0..=1` (sorted deterministic interpolation at
    /// cumulative weight). Returns `0.0` when empty.
    pub fn quantile(&self, q: f64) -> f64 {
        let mut pairs: Vec<(f64, f64)> = self
            .values
            .iter()
            .zip(self.weights.iter())
            .map(|(value, weight)| (*value, *weight))
            .collect();
        if pairs.is_empty() {
            return 0.0;
        }
        pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let total: f64 = pairs.iter().map(|(_, weight)| *weight).sum();
        if total <= 0.0 {
            return pairs[0].0;
        }
        let target = q.clamp(0.0, 1.0) * total;
        let mut cumulative = 0.0;
        for (value, weight) in &pairs {
            cumulative += *weight;
            if cumulative >= target {
                return *value;
            }
        }
        pairs.last().map(|(value, _)| *value).unwrap_or(0.0)
    }

    /// Effective sample size `(sum w)^2 / sum(w^2)`.
    pub fn effective_sample_size(&self) -> f64 {
        let sum: f64 = self.weights.iter().sum();
        let squares: f64 = self.weights.iter().map(|weight| weight * weight).sum();
        if squares <= 0.0 {
            0.0
        } else {
            sum * sum / squares
        }
    }

    /// Estimated value summary with rounded interval bounds in dollars.
    pub fn to_numeric_estimate(
        &self,
        low_q: f64,
        high_q: f64,
        inflation: f64,
        source: Source,
        confidence: Confidence,
        basis: EstimateBasis,
    ) -> NumericEstimate {
        if self.is_empty() {
            return NumericEstimate::unknown();
        }
        let point = self.mean();
        let q_low = self.quantile(low_q);
        let q_high = self.quantile(high_q);
        let low = (point - inflation * (point - q_low)).max(0.0);
        let high = (point + inflation * (q_high - point)).max(low);
        let mut estimate = NumericEstimate::new(
            Some(point),
            Some(low),
            Some(high),
            source,
            confidence,
            basis,
        );
        estimate.median = Some(self.quantile(0.5));
        estimate.std_dev = Some(self.std_dev());
        estimate.nominal_coverage = Some((high_q - low_q).clamp(0.0, 1.0));
        estimate
            .quantiles
            .insert("p10".to_string(), self.quantile(0.1));
        estimate
            .quantiles
            .insert("p50".to_string(), self.quantile(0.5));
        estimate
            .quantiles
            .insert("p90".to_string(), self.quantile(0.9));
        estimate
    }
}

/// Generic numeric estimate with point/interval/quantiles and provenance.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NumericEstimate {
    /// Point estimate.
    pub point: Option<f64>,
    /// Lower interval bound.
    pub low: Option<f64>,
    /// Upper interval bound.
    pub high: Option<f64>,
    /// Median/50th percentile when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub median: Option<f64>,
    /// Standard deviation when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub std_dev: Option<f64>,
    /// Nominal interval coverage (e.g. 0.8 for p10..p90).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nominal_coverage: Option<f64>,
    /// Additional named quantiles (e.g. `p10`/`p50`/`p90`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub quantiles: BTreeMap<String, f64>,
    /// Provenance source.
    pub source: Source,
    /// Confidence tier.
    pub confidence: Confidence,
    /// Estimate basis (rules/direct/calibrated/speculative/unknown).
    pub basis: EstimateBasis,
    /// Transparent assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl Default for NumericEstimate {
    fn default() -> Self {
        Self::unknown()
    }
}

impl NumericEstimate {
    /// Explicitly unknown numeric estimate.
    pub fn unknown() -> Self {
        Self {
            point: None,
            low: None,
            high: None,
            median: None,
            std_dev: None,
            nominal_coverage: None,
            quantiles: BTreeMap::new(),
            source: Source::Unknown,
            confidence: Confidence::Unknown,
            basis: EstimateBasis::Unknown,
            assumptions: Vec::new(),
        }
    }

    /// Build a numeric estimate with ordered interval bounds.
    pub fn new(
        point: Option<f64>,
        low: Option<f64>,
        high: Option<f64>,
        source: Source,
        confidence: Confidence,
        basis: EstimateBasis,
    ) -> Self {
        let (low, high) = match (low, high) {
            (Some(mut l), Some(mut h)) => {
                if l > h {
                    std::mem::swap(&mut l, &mut h);
                }
                (Some(l), Some(h))
            }
            (l, h) => (l, h),
        };
        Self {
            point,
            low,
            high,
            median: None,
            std_dev: None,
            nominal_coverage: None,
            quantiles: BTreeMap::new(),
            source,
            confidence,
            basis,
            assumptions: Vec::new(),
        }
    }

    /// Exact deterministic rules value.
    pub fn rules(value: f64) -> Self {
        Self::new(
            Some(value),
            Some(value),
            Some(value),
            Source::Rules,
            Confidence::High,
            EstimateBasis::DeterministicRules,
        )
    }

    /// Direct observation value (GSI/manual/vision) with zero-width interval.
    pub fn observed(value: f64, source: Source, confidence: Confidence) -> Self {
        Self::new(
            Some(value),
            Some(value),
            Some(value),
            source,
            confidence,
            EstimateBasis::DirectObservation,
        )
    }

    /// Manual override value.
    pub fn manual(value: f64) -> Self {
        Self::observed(value, Source::Manual, Confidence::High)
    }

    /// Attach an assumption.
    pub fn with_assumption(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    /// Replace the basis label.
    pub fn with_basis(mut self, basis: EstimateBasis) -> Self {
        self.basis = basis;
        self
    }

    /// Replace the interval while keeping point/source/confidence.
    pub fn with_interval(mut self, low: f64, high: f64) -> Self {
        let (low, high) = if low <= high {
            (low, high)
        } else {
            (high, low)
        };
        self.low = Some(low);
        self.high = Some(high);
        self
    }

    /// Whether a concrete point value exists.
    pub fn is_known(&self) -> bool {
        self.point.is_some()
    }

    /// Point rounded to whole dollars.
    pub fn point_i32(&self) -> Option<i32> {
        self.point.map(round_i32)
    }

    /// Lower bound rounded to whole dollars.
    pub fn low_i32(&self) -> Option<i32> {
        self.low.map(round_i32)
    }

    /// Upper bound rounded to whole dollars.
    pub fn high_i32(&self) -> Option<i32> {
        self.high.map(round_i32)
    }

    /// Convert to the legacy [`MoneyEstimate`] shape.
    pub fn to_money_estimate(&self) -> MoneyEstimate {
        let mut out = MoneyEstimate::new(
            self.point_i32(),
            self.low_i32(),
            self.high_i32(),
            self.source,
            self.confidence,
        );
        out.assumptions = self.assumptions.clone();
        out
    }

    /// Convert from the legacy [`MoneyEstimate`] shape, inferring the basis.
    pub fn from_money_estimate(estimate: &MoneyEstimate) -> Self {
        let basis = basis_from_source(estimate.source, estimate.confidence);
        let mut out = Self::new(
            estimate.point.map(f64::from),
            estimate.low.map(f64::from),
            estimate.high.map(f64::from),
            estimate.source,
            estimate.confidence,
            basis,
        );
        out.assumptions = estimate.assumptions.clone();
        out
    }
}

/// Infer a generic estimate basis from legacy provenance fields.
pub fn basis_from_source(source: Source, confidence: Confidence) -> EstimateBasis {
    match source {
        Source::Rules => EstimateBasis::DeterministicRules,
        Source::Gsi | Source::Manual | Source::Vision => EstimateBasis::DirectObservation,
        Source::Inferred => {
            if confidence == Confidence::Unknown {
                EstimateBasis::Unknown
            } else {
                EstimateBasis::CalibratedPrior
            }
        }
        Source::Unknown => EstimateBasis::Unknown,
    }
}

/// Generic categorical distribution estimate (e.g. buy tags, outcome classes).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CategoricalEstimate {
    /// Most likely class.
    pub point: Option<String>,
    /// Normalized class probabilities.
    #[serde(default)]
    pub distribution: BTreeMap<String, f64>,
    /// Provenance source.
    pub source: Source,
    /// Confidence tier.
    pub confidence: Confidence,
    /// Estimate basis.
    pub basis: EstimateBasis,
    /// Transparent assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl Default for CategoricalEstimate {
    fn default() -> Self {
        Self::unknown()
    }
}

impl CategoricalEstimate {
    /// Explicitly unknown categorical estimate.
    pub fn unknown() -> Self {
        Self {
            point: None,
            distribution: BTreeMap::new(),
            source: Source::Unknown,
            confidence: Confidence::Unknown,
            basis: EstimateBasis::Unknown,
            assumptions: Vec::new(),
        }
    }

    /// Build a normalized categorical estimate from arbitrary class weights.
    pub fn from_weights<I, S>(
        weights: I,
        source: Source,
        confidence: Confidence,
        basis: EstimateBasis,
    ) -> Self
    where
        I: IntoIterator<Item = (S, f64)>,
        S: Into<String>,
    {
        let mut dist = BTreeMap::new();
        for (class, weight) in weights {
            if weight.is_finite() && weight > 0.0 {
                *dist.entry(class.into()).or_insert(0.0) += weight;
            }
        }
        let total: f64 = dist.values().sum();
        if total <= 0.0 {
            return Self::unknown();
        }
        for weight in dist.values_mut() {
            *weight /= total;
        }
        let point = dist
            .iter()
            .max_by(|a, b| {
                a.1.partial_cmp(b.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(b.0))
            })
            .map(|(class, _)| class.clone());
        Self {
            point,
            distribution: dist,
            source,
            confidence,
            basis,
            assumptions: Vec::new(),
        }
    }

    /// Probability of a class (0 when absent).
    pub fn probability(&self, class: &str) -> f64 {
        self.distribution.get(class).copied().unwrap_or(0.0)
    }

    /// Add an assumption.
    pub fn with_assumption(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    /// Convert from a legacy tag estimate.
    pub fn from_tag_estimate(estimate: &TagEstimate) -> Self {
        let dist = estimate.distribution.normalized();
        let distribution = BTreeMap::from([
            ("full".to_string(), dist.full),
            ("half".to_string(), dist.half),
            ("force".to_string(), dist.force),
            ("eco".to_string(), dist.eco),
        ]);
        let point =
            (estimate.point != BuyTag::Unknown).then(|| estimate.point.as_str().to_string());
        Self {
            point,
            distribution,
            source: estimate.source,
            confidence: estimate.confidence,
            basis: basis_from_source(estimate.source, estimate.confidence),
            assumptions: estimate.assumptions.clone(),
        }
    }

    /// Convert to a legacy tag estimate (unknown point -> uniform fallback).
    pub fn to_tag_estimate(&self) -> TagEstimate {
        let dist = TagDistribution {
            full: self.probability("full"),
            half: self.probability("half"),
            force: self.probability("force"),
            eco: self.probability("eco"),
        };
        let mut out = TagEstimate::from_distribution(dist, self.source, self.confidence);
        out.assumptions = self.assumptions.clone();
        out
    }

    /// Distributions over structural buy tags (`full/half/force/eco`).
    pub fn buy_tag(point: BuyTag, confidence: f64) -> Self {
        let mut weights = BTreeMap::from([
            ("full".to_string(), 0.05),
            ("half".to_string(), 0.05),
            ("force".to_string(), 0.05),
            ("eco".to_string(), 0.05),
        ]);
        let class = point.as_str();
        if let Some(entry) = weights.get_mut(class) {
            *entry = confidence.clamp(0.05, 0.95);
        }
        Self::from_weights(
            weights,
            Source::Manual,
            Confidence::High,
            EstimateBasis::DirectObservation,
        )
    }
}

/// Explicit unknown attached to a generic estimate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EstimationUnknown {
    /// Field path.
    pub path: String,
    /// Why the value is unknown/uncertain.
    pub reason: String,
    /// Suggested action to resolve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl From<&EstimateUnknown> for EstimationUnknown {
    fn from(value: &EstimateUnknown) -> Self {
        Self {
            path: value.path.clone(),
            reason: value.reason.clone(),
            hint: value.hint.clone(),
        }
    }
}

impl From<&EstimationUnknown> for EstimateUnknown {
    fn from(value: &EstimationUnknown) -> Self {
        Self {
            path: value.path.clone(),
            reason: value.reason.clone(),
            hint: value.hint.clone(),
        }
    }
}

/// Generic evidence summary used by estimates/forecasts/ingestion.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceSummary {
    /// Canonical source/channel labels (e.g. `public`, `gsi_local`, `killfeed`).
    #[serde(default)]
    pub sources: Vec<String>,
    /// Observations submitted/seen.
    #[serde(default)]
    pub observations_ingested: u64,
    /// Observations accepted into the normalized state.
    #[serde(default)]
    pub observations_accepted: u64,
    /// Observations rejected (malformed/low confidence/out of window).
    #[serde(default)]
    pub observations_rejected: u64,
    /// Duplicate observations suppressed by dedup.
    #[serde(default)]
    pub duplicates_rejected: u64,
    /// Observation conflicts surfaced (manual/vision/GSI precedence).
    #[serde(default)]
    pub conflicts_recorded: u64,
    /// Completed rounds committed into temporal state.
    #[serde(default)]
    pub rounds_committed: u32,
    /// Kill observations used.
    #[serde(default)]
    pub kills_observed: u32,
    /// Scoreboard rows ingested.
    #[serde(default)]
    pub scoreboard_rows_observed: u32,
    /// Direct player rows ingested.
    #[serde(default)]
    pub direct_rows_observed: u32,
    /// Non-fatal notes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl EvidenceSummary {
    /// Record a source/channel label once.
    pub fn record_source(&mut self, source: impl Into<String>) {
        let source = source.into();
        if !source.trim().is_empty() && !self.sources.iter().any(|existing| existing == &source) {
            self.sources.push(source);
        }
    }

    /// Merge another evidence summary into this one.
    pub fn merge_from(&mut self, other: &EvidenceSummary) {
        for source in &other.sources {
            self.record_source(source.clone());
        }
        self.observations_ingested += other.observations_ingested;
        self.observations_accepted += other.observations_accepted;
        self.observations_rejected += other.observations_rejected;
        self.duplicates_rejected += other.duplicates_rejected;
        self.conflicts_recorded += other.conflicts_recorded;
        self.rounds_committed += other.rounds_committed;
        self.kills_observed += other.kills_observed;
        self.scoreboard_rows_observed += other.scoreboard_rows_observed;
        self.direct_rows_observed += other.direct_rows_observed;
        for note in &other.notes {
            if !self.notes.iter().any(|existing| existing == note) {
                self.notes.push(note.clone());
            }
        }
    }

    /// Convert from the legacy evidence summary.
    pub fn from_enemy_evidence(evidence: &EvidenceUsed) -> Self {
        Self {
            sources: evidence.sources.clone(),
            observations_ingested: 0,
            observations_accepted: 0,
            observations_rejected: 0,
            duplicates_rejected: 0,
            conflicts_recorded: 0,
            rounds_committed: evidence.rounds_committed,
            kills_observed: evidence.kills_observed,
            scoreboard_rows_observed: evidence.scoreboard_rows_observed,
            direct_rows_observed: evidence.direct_rows_assimilated,
            notes: evidence.notes.clone(),
        }
    }

    /// Convert to the legacy evidence summary.
    pub fn to_enemy_evidence(&self) -> EvidenceUsed {
        EvidenceUsed {
            sources: self.sources.clone(),
            rounds_committed: self.rounds_committed,
            kills_observed: self.kills_observed,
            scoreboard_rows_observed: self.scoreboard_rows_observed,
            money_rows_assimilated: self.scoreboard_rows_observed,
            direct_rows_assimilated: self.direct_rows_observed,
            notes: self.notes.clone(),
        }
    }
}

/// Strategy/calibration/ruleset version metadata attached to estimates.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelVersions {
    /// Strategy/estimator id.
    pub strategy_id: String,
    /// Estimator implementation version.
    pub estimator_version: String,
    /// Behavior/calibration version.
    pub calibration_version: String,
    /// Ruleset version.
    pub ruleset_version: String,
}

/// Generic per-player economy estimate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerEconomyEstimate {
    /// Stable identity key when resolved.
    pub player_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Player side.
    pub side: crate::rules::Side,
    /// Optional zero-based slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slot: Option<u32>,
    /// Whether identity was resolved (not an anonymous slot).
    pub identified: bool,
    /// Named numeric metrics (`preBuyMoney`, `postBuyMoney`, `spent`, ...).
    #[serde(default)]
    pub metrics: BTreeMap<String, NumericEstimate>,
    /// Named categorical estimates (e.g. `playerBuyTag`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, CategoricalEstimate>,
    /// Dominant provenance source.
    pub source: Source,
    /// Dominant confidence.
    pub confidence: Confidence,
    /// Dominant basis.
    pub basis: EstimateBasis,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
}

impl PlayerEconomyEstimate {
    /// Read a metric by name.
    pub fn metric(&self, key: &str) -> Option<&NumericEstimate> {
        self.metrics.get(key)
    }

    /// Read a tag/categorical estimate by name.
    pub fn tag(&self, key: &str) -> Option<&CategoricalEstimate> {
        self.tags.get(key)
    }

    /// Convert from the legacy enemy player estimate.
    pub fn from_enemy_player(player: &EnemyPlayerEstimate) -> Self {
        let metrics = BTreeMap::from([
            (
                METRIC_PRE_BUY_MONEY.to_string(),
                NumericEstimate::from_money_estimate(&player.pre_buy_money),
            ),
            (
                METRIC_POST_BUY_MONEY.to_string(),
                NumericEstimate::from_money_estimate(&player.post_buy_money),
            ),
            (
                METRIC_SPENT.to_string(),
                NumericEstimate::from_money_estimate(&player.spent),
            ),
            (
                METRIC_EQUIP_VALUE.to_string(),
                NumericEstimate::from_money_estimate(&player.equip_value),
            ),
        ]);
        let tags = BTreeMap::from([(
            TAG_PLAYER_BUY.to_string(),
            CategoricalEstimate::from_tag_estimate(&player.buy_tag),
        )]);
        let source = player.post_buy_money.source;
        let confidence = player.post_buy_money.confidence;
        Self {
            player_id: player.player_id.clone(),
            name: player.name.clone(),
            side: player.side,
            slot: None,
            identified: player.identified,
            metrics,
            tags,
            source,
            confidence,
            basis: basis_from_source(source, confidence),
            assumptions: player.assumptions.clone(),
            unknowns: Vec::new(),
        }
    }
}

/// Generic economy estimate for any subject (team or player).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EconomyEstimate {
    /// Requested subject selector.
    pub subject: crate::economy_estimation::subjects::EconomySubject,
    /// Concrete resolved subject.
    pub resolved: crate::economy_estimation::subjects::ResolvedSubject,
    /// Round number.
    pub round: u32,
    /// Observation/evaluation phase label (e.g. `freeze_end`).
    pub phase: String,
    /// Named numeric metrics.
    #[serde(default)]
    pub metrics: BTreeMap<String, NumericEstimate>,
    /// Named categorical/tag estimates.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, CategoricalEstimate>,
    /// Per-player breakdown (for team subjects).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<PlayerEconomyEstimate>,
    /// Dominant provenance source.
    pub source: Source,
    /// Dominant confidence.
    pub confidence: Confidence,
    /// Dominant basis.
    pub basis: EstimateBasis,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
    /// Evidence summary.
    pub evidence: EvidenceSummary,
    /// Strategy/model/ruleset versions.
    pub versions: ModelVersions,
    /// Method label.
    pub method: String,
    /// Nominal interval coverage.
    pub interval_nominal_coverage: f64,
}

impl EconomyEstimate {
    /// Read a metric by name.
    pub fn metric(&self, key: &str) -> Option<&NumericEstimate> {
        self.metrics.get(key)
    }

    /// Read a tag/categorical estimate by name.
    pub fn tag(&self, key: &str) -> Option<&CategoricalEstimate> {
        self.tags.get(key)
    }

    /// Find a player breakdown by identity key/name.
    pub fn player(&self, key_or_name: &str) -> Option<&PlayerEconomyEstimate> {
        let normalized = key_or_name.trim().to_ascii_lowercase();
        self.players.iter().find(|player| {
            player
                .player_id
                .as_deref()
                .map(|value| value.trim().to_ascii_lowercase() == normalized)
                .unwrap_or(false)
                || player
                    .name
                    .as_deref()
                    .map(|value| value.trim().to_ascii_lowercase() == normalized)
                    .unwrap_or(false)
        })
    }

    /// Add an explicit unknown if the path is not already present.
    pub fn push_unknown(
        &mut self,
        path: impl Into<String>,
        reason: impl Into<String>,
        hint: Option<String>,
    ) {
        let path = path.into();
        if self.unknowns.iter().any(|item| item.path == path) {
            return;
        }
        self.unknowns.push(EstimationUnknown {
            path,
            reason: reason.into(),
            hint,
        });
    }

    /// Convert the legacy enemy team estimate for a team subject.
    pub fn from_enemy_team_estimate(
        subject: crate::economy_estimation::subjects::EconomySubject,
        resolved: crate::economy_estimation::subjects::ResolvedSubject,
        estimate: &EnemyTeamEstimate,
        versions: ModelVersions,
    ) -> Self {
        let mut metrics = BTreeMap::from([
            (
                METRIC_PRE_BUY_MONEY.to_string(),
                NumericEstimate::from_money_estimate(&estimate.team_pre_buy_money),
            ),
            (
                METRIC_POST_BUY_MONEY.to_string(),
                NumericEstimate::from_money_estimate(&estimate.team_post_buy_money),
            ),
            (
                METRIC_SPENT.to_string(),
                NumericEstimate::from_money_estimate(&estimate.team_spent),
            ),
            (
                METRIC_EQUIP_VALUE.to_string(),
                NumericEstimate::from_money_estimate(&estimate.team_equip_value),
            ),
        ]);
        if let Some(next) = estimate.team_next_pre_buy_money.as_ref() {
            metrics.insert(
                METRIC_NEXT_PRE_BUY_MONEY.to_string(),
                NumericEstimate::from_money_estimate(next),
            );
        }
        let tags = BTreeMap::from([(
            TAG_TEAM_BUY.to_string(),
            CategoricalEstimate::from_tag_estimate(&estimate.team_buy_tag),
        )]);
        let players = estimate
            .players
            .iter()
            .map(PlayerEconomyEstimate::from_enemy_player)
            .collect();
        let source = estimate.team_post_buy_money.source;
        let confidence = estimate.confidence;
        let basis = if estimate.method == "static_prior" {
            EstimateBasis::CalibratedPrior
        } else if estimate.team_post_buy_money.source == Source::Manual
            || estimate.team_post_buy_money.source == Source::Gsi
        {
            EstimateBasis::DirectObservation
        } else if estimate.team_pre_buy_money.source == Source::Rules
            && estimate.team_post_buy_money.source == Source::Rules
        {
            EstimateBasis::DeterministicRules
        } else {
            EstimateBasis::CalibratedPrior
        };
        Self {
            subject,
            resolved,
            round: estimate.round,
            phase: estimate.phase.clone(),
            metrics,
            tags,
            players,
            source,
            confidence,
            basis,
            assumptions: estimate.assumptions.clone(),
            unknowns: estimate
                .unknowns
                .iter()
                .map(EstimationUnknown::from)
                .collect(),
            evidence: EvidenceSummary::from_enemy_evidence(&estimate.evidence),
            versions,
            method: estimate.method.clone(),
            interval_nominal_coverage: estimate.interval_nominal_coverage,
        }
    }
}

/// Response returned by an estimation strategy.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EstimateResponse {
    /// Estimates for the requested subjects (in request order when resolvable).
    #[serde(default)]
    pub estimates: Vec<EconomyEstimate>,
    /// Combined evidence summary.
    #[serde(default)]
    pub evidence: EvidenceSummary,
    /// Combined assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Combined explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
    /// Active versions.
    pub versions: ModelVersions,
}

/// One legacy next-round forecast converted into a generic numeric estimate.
pub fn numeric_from_enemy_forecast(forecast: &EnemyNextRoundForecast) -> NumericEstimate {
    NumericEstimate::from_money_estimate(&forecast.team_next_pre_buy_money)
}

fn round_i32(value: f64) -> i32 {
    if value.is_finite() {
        value.round() as i32
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_samples_summary_and_quantiles_are_deterministic() {
        let mut samples = WeightedSamples::new();
        for (value, weight) in [(100.0, 1.0), (200.0, 2.0), (300.0, 1.0)] {
            samples.push(value, weight);
        }
        assert_eq!(samples.len(), 3);
        assert_eq!(samples.total_weight(), 4.0);
        assert!((samples.mean() - 200.0).abs() < 1e-9);
        assert_eq!(samples.std_dev(), 70.71067811865476);
        assert_eq!(samples.quantile(0.0), 100.0);
        assert_eq!(samples.quantile(0.5), 200.0);
        assert_eq!(samples.quantile(1.0), 300.0);
        let estimate = samples.to_numeric_estimate(
            0.1,
            0.9,
            1.0,
            Source::Inferred,
            Confidence::Low,
            EstimateBasis::CalibratedPrior,
        );
        assert_eq!(estimate.point_i32(), Some(200));
        assert_eq!(estimate.low_i32(), Some(100));
        assert_eq!(estimate.high_i32(), Some(300));
        assert_eq!(estimate.nominal_coverage, Some(0.8));
        assert_eq!(estimate.basis, EstimateBasis::CalibratedPrior);
        // Invalid samples are ignored.
        samples.push(f64::NAN, 1.0);
        samples.push(150.0, 0.0);
        assert_eq!(samples.len(), 3);
    }

    #[test]
    fn basis_combine_keeps_least_certain_and_tags_round_trip() {
        assert_eq!(
            EstimateBasis::DeterministicRules.combine(EstimateBasis::CalibratedPrior),
            EstimateBasis::CalibratedPrior
        );
        assert_eq!(
            EstimateBasis::Speculative.combine(EstimateBasis::Unknown),
            EstimateBasis::Unknown
        );
        let tags = CategoricalEstimate::buy_tag(BuyTag::Full, 0.85);
        assert_eq!(tags.point.as_deref(), Some("full"));
        assert!((tags.probability("full") - 0.85).abs() < 1e-9);
        let legacy = tags.to_tag_estimate();
        assert_eq!(legacy.point, BuyTag::Full);
        let round_trip = CategoricalEstimate::from_tag_estimate(&legacy);
        assert_eq!(round_trip.point.as_deref(), Some("full"));
        assert!((round_trip.probability("full") - 0.85).abs() < 1e-9);
    }

    #[test]
    fn money_estimate_conversion_preserves_provenance_and_bounds() {
        let legacy = MoneyEstimate::new(
            Some(1234),
            Some(500),
            Some(2000),
            Source::Inferred,
            Confidence::Low,
        )
        .with_assumption("test assumption");
        let numeric = NumericEstimate::from_money_estimate(&legacy);
        assert_eq!(numeric.point_i32(), Some(1234));
        assert_eq!(numeric.low_i32(), Some(500));
        assert_eq!(numeric.high_i32(), Some(2000));
        assert_eq!(numeric.basis, EstimateBasis::CalibratedPrior);
        let back = numeric.to_money_estimate();
        assert_eq!(back.point, Some(1234));
        assert_eq!(back.low, Some(500));
        assert_eq!(back.high, Some(2000));
        assert_eq!(back.source, Source::Inferred);
        assert_eq!(back.assumptions, vec!["test assumption".to_string()]);
        let unknown = NumericEstimate::from_money_estimate(&MoneyEstimate::unknown());
        assert_eq!(unknown.basis, EstimateBasis::Unknown);
        assert!(!unknown.is_known());
    }

    #[test]
    fn evidence_summary_conversion_round_trips_counts() {
        let legacy = EvidenceUsed {
            sources: vec!["public".into(), "killfeed".into()],
            rounds_committed: 4,
            kills_observed: 7,
            scoreboard_rows_observed: 5,
            money_rows_assimilated: 3,
            direct_rows_assimilated: 2,
            notes: vec!["note".into()],
        };
        let summary = EvidenceSummary::from_enemy_evidence(&legacy);
        assert_eq!(summary.rounds_committed, 4);
        assert_eq!(summary.kills_observed, 7);
        let mut merged = EvidenceSummary::default();
        merged.merge_from(&summary);
        assert_eq!(merged.sources, legacy.sources);
        assert_eq!(merged.observations_accepted, 0);
        let back = summary.to_enemy_evidence();
        assert_eq!(back.sources, legacy.sources);
        assert_eq!(back.kills_observed, 7);
        assert_eq!(back.notes, legacy.notes);
    }
}
