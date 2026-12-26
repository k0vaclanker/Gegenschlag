//! Generic causal scenario/horizon forecasting for any economy subject.
//!
//! Given current freeze-end estimates and current-round outcome/events (or
//! explicit/implicit scenario branches), forecasts next-round pre-buy cash,
//! expected next-round purchases/equipment and buy-tag distributions using
//! exact `cs2-2025.12` income rules plus the calibrated behavioral prior (and
//! optional bounded online behavior overlay). Every branch carries explicit
//! provenance, interval/basis labels (rules vs calibrated prior vs
//! speculative scenario probabilities), assumptions and unknowns.

use super::adaptive::{AdaptiveContext, OnlineBehaviorOverlay};
use super::estimates::{
    basis_from_source, CategoricalEstimate, EconomyEstimate, EstimateBasis, EstimationUnknown,
    EvidenceSummary, ModelVersions, NumericEstimate, PlayerEconomyEstimate, METRIC_EQUIP_VALUE,
    METRIC_NEXT_PRE_BUY_MONEY, METRIC_NEXT_ROUND_EQUIP_VALUE, METRIC_NEXT_ROUND_POST_BUY_MONEY,
    METRIC_NEXT_ROUND_PRE_BUY_MONEY, METRIC_NEXT_ROUND_SPENT, METRIC_POST_BUY_MONEY,
    METRIC_PRE_BUY_MONEY, METRIC_ROUND_END_CASH, METRIC_SPENT, TAG_PLAYER_BUY, TAG_TEAM_BUY,
};
use super::forecast_calibration::{forecast_target_key, ForecastIntervalCalibration};
use super::interval_calibration::IntervalRegime;
use super::observations::{
    BombObservation, KillObservation, RoundObservationSnapshot, MOMENT_FREEZE_END,
};
use super::outcome_model::{FutureOutcomeContext, FutureOutcomeModel, FutureOutcomeProbabilities};
use super::strategy::{StrategyDescriptor, StrategyError, StrategyKind};
use super::subjects::{
    normalize_identity_key, EconomyPerspective, EconomySubject, ResolvedSubject,
};
use crate::enemy_economy::behavior::{round_bucket, EnemyBehaviorCalibration};
use crate::loadout::BuyTag;
use crate::provenance::{Confidence, Source};
use crate::rules::{LossBonusTracker, RuleTable, Side};
use crate::vision::BombEventKind;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Forecast strategy method label.
pub const FORECAST_METHOD: &str = "rule_scenario";
/// Maximum supported multi-round forecast horizon (branch tree is bounded to
/// keep payloads/evaluation deterministic and small).
pub const MAX_FORECAST_HORIZON: u32 = 4;

/// Source of unobserved future-round outcome probabilities.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum FutureOutcomeProbabilitySource {
    /// Use the embedded/overridden calibrated [`FutureOutcomeModel`] when
    /// available; fall back to transparent defaults if unavailable.
    #[default]
    Calibrated,
    /// Force transparent default scenario probabilities (unconditioned
    /// `default_win_probability` / `default_objective_probability`).
    Speculative,
}

/// Interval construction mode for the probability-weighted expected branch.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ExpectedIntervalMode {
    /// Deterministic probability-weighted quantile mixture of branch metric
    /// distributions at the requested interval quantile levels.
    #[default]
    QuantileMixture,
    /// Conservative union envelope across branch intervals (legacy behavior,
    /// nominal coverage 100%).
    Envelope,
}

/// Forecast scenario branch input/output.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastScenario {
    /// Branch label (e.g. `observed_outcome`, `target_win_objective`).
    pub label: String,
    /// Optional probability for this branch (within the forecast round).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub probability: Option<f64>,
    /// Scenario winner side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<Side>,
    /// Bomb planted flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planted: Option<bool>,
    /// Bomb defused flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defused: Option<bool>,
    /// Bomb exploded flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exploded: Option<bool>,
    /// Basis of the scenario assumption/probability.
    #[serde(default)]
    pub basis: EstimateBasis,
    /// Scenario assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl ForecastScenario {
    /// Construct a scenario with defaults/basis.
    pub fn new(label: impl Into<String>, winner: Side) -> Self {
        Self {
            label: label.into(),
            probability: None,
            winner: Some(winner),
            planted: None,
            defused: None,
            exploded: None,
            basis: EstimateBasis::Speculative,
            assumptions: Vec::new(),
        }
    }
}

/// Forecast options.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastOptions {
    /// Forecast horizon in rounds (`1..=MAX_FORECAST_HORIZON`).
    ///
    /// Horizon 1 produces the legacy next-round scenario branches. Horizon
    /// `h > 1` recursively propagates through `h - 1` unobserved future round
    /// outcomes using handled scenario branches (default transparent
    /// speculative branches or explicit `future_step_scenarios`). Every
    /// multi-round forecast keeps deterministic rules exact (half/OT resets,
    /// loss ladder, win/objective rewards, caps) and marks future outcome
    /// probabilities as speculative unless supplied by the caller.
    #[serde(default = "default_horizon")]
    pub horizon: u32,
    /// Explicit scenario branches for the current/observed round; empty =>
    /// derive observed outcome or default transparent branches.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<ForecastScenario>,
    /// Optional per-step explicit scenarios for future unobserved rounds:
    /// index 0 supplies scenarios for step 2 (round `from_round + 2` consuming
    /// the outcome of `from_round + 1`), index 1 for step 3, etc. Missing or
    /// empty entries fall back to transparent default branches built from
    /// `default_win_probability`/`default_objective_probability`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub future_step_scenarios: Vec<Vec<ForecastScenario>>,
    /// Default uninformative win probability for generated scenarios.
    #[serde(default)]
    pub default_win_probability: Option<f64>,
    /// Default split of wins into objective vs elimination.
    #[serde(default)]
    pub default_objective_probability: Option<f64>,
    /// Source of unobserved future-round outcome probabilities. Explicit
    /// `default_win_probability`/`default_objective_probability` values or
    /// explicit `future_step_scenarios` take precedence over this model.
    #[serde(default)]
    pub future_outcome_model: FutureOutcomeProbabilitySource,
    /// Interval construction mode for `expected` bands.
    #[serde(default)]
    pub expected_interval_mode: ExpectedIntervalMode,
    /// Apply the versioned forecast interval conformal calibration fixture
    /// to quantile-mixture expected bands (default true; envelope mode is
    /// never recalibrated).
    #[serde(default = "default_true")]
    pub use_forecast_interval_calibration: bool,
    /// Include expected next-round purchase/equipment/buy-tag estimates.
    #[serde(default = "default_true")]
    pub include_next_buy: bool,
    /// Lower quantile coverage fraction (for reporting metadata).
    #[serde(default = "default_low_q")]
    pub interval_low_quantile: f64,
    /// Upper quantile coverage fraction.
    #[serde(default = "default_high_q")]
    pub interval_high_quantile: f64,
}

fn default_horizon() -> u32 {
    1
}
fn default_true() -> bool {
    true
}
fn default_low_q() -> f64 {
    0.1
}
fn default_high_q() -> f64 {
    0.9
}

impl Default for ForecastOptions {
    fn default() -> Self {
        Self {
            horizon: 1,
            scenarios: Vec::new(),
            future_step_scenarios: Vec::new(),
            default_win_probability: None,
            default_objective_probability: None,
            future_outcome_model: FutureOutcomeProbabilitySource::Calibrated,
            expected_interval_mode: ExpectedIntervalMode::QuantileMixture,
            use_forecast_interval_calibration: true,
            include_next_buy: true,
            interval_low_quantile: 0.1,
            interval_high_quantile: 0.9,
        }
    }
}

/// Forecast request for one or more subjects.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastRequest {
    /// Round whose outcome/events are consumed (current round).
    pub from_round: u32,
    /// Observer perspective.
    #[serde(default)]
    pub perspective: EconomyPerspective,
    /// Requested subjects (must correspond to estimates by index or subject).
    pub subjects: Vec<EconomySubject>,
    /// Completed round frames available before/at `from_round` (causal history).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<RoundObservationSnapshot>,
    /// Current round observations (freeze + any observed outcome/kills/bomb).
    #[serde(default)]
    pub current_observations: RoundObservationSnapshot,
    /// Current freeze-end/end-of-round estimates for the subjects.
    #[serde(default)]
    pub estimates: Vec<EconomyEstimate>,
    /// Forecast options.
    #[serde(default)]
    pub options: ForecastOptions,
    /// Evidence summary inherited from the estimation step.
    #[serde(default)]
    pub evidence: EvidenceSummary,
}

/// One scenario branch of a forecast.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastBranch {
    /// Scenario applied.
    pub scenario: ForecastScenario,
    /// Target round (forecast round).
    pub target_round: u32,
    /// Numeric metrics for the target round (next-round pre-buy/post-buy/
    /// spent/equip and current round-end cash).
    #[serde(default)]
    pub metrics: BTreeMap<String, NumericEstimate>,
    /// Categorical tags for the target round.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, CategoricalEstimate>,
    /// Optional per-player breakdown for team subjects.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<PlayerEconomyEstimate>,
    /// Branch provenance source.
    pub source: Source,
    /// Branch confidence.
    pub confidence: Confidence,
    /// Combined branch basis (worst of scenario/metrics).
    pub basis: EstimateBasis,
    /// Branch assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
}

/// One per-step horizon slice of a multi-round forecast.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastStep {
    /// 1-based step index (`1` is the next round, `horizon` is the terminal
    /// forecast round).
    pub step: u32,
    /// Target round for this step (`from_round + step`).
    pub target_round: u32,
    /// Scenario/path branches reaching this step's target round.
    #[serde(default)]
    pub branches: Vec<ForecastBranch>,
    /// Probability-weighted expected branch when every branch has a
    /// probability (joint path probability for steps > 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<ForecastBranch>,
    /// Step-specific assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Step-specific explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
}

/// Generic economy forecast for one subject.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EconomyForecast {
    /// Requested subject selector.
    pub subject: EconomySubject,
    /// Concrete resolved subject.
    pub resolved: ResolvedSubject,
    /// Round whose outcome/events were consumed.
    pub from_round: u32,
    /// Target forecast round (`from_round + horizon`; `from_round + 1` for
    /// horizon 1).
    pub target_round: u32,
    /// Forecast horizon in rounds.
    pub horizon: u32,
    /// Scenario branches for the terminal target round. For horizon > 1 this
    /// mirrors the terminal entry in `horizon_steps`; earlier steps are in
    /// `horizon_steps`.
    #[serde(default)]
    pub branches: Vec<ForecastBranch>,
    /// Per-step horizon slices (1..=horizon) when `horizon > 1`; empty for
    /// horizon 1 to preserve the original shape.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub horizon_steps: Vec<ForecastStep>,
    /// Probability-weighted expected branch (only when all scenario
    /// probabilities are provided); includes a conservative interval envelope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected: Option<ForecastBranch>,
    /// Provenance source.
    pub source: Source,
    /// Confidence.
    pub confidence: Confidence,
    /// Basis (worst across branches).
    pub basis: EstimateBasis,
    /// Evidence summary.
    pub evidence: EvidenceSummary,
    /// Method label.
    pub method: String,
    /// Version of the calibrated future-outcome model used for any
    /// unobserved future round probabilities, when active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome_model_version: Option<String>,
    /// Versions.
    pub versions: ModelVersions,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
    /// Nominal interval coverage.
    pub interval_nominal_coverage: f64,
    /// Adaptive context used (if adaptive selection is active).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_context: Option<AdaptiveContext>,
}

/// Forecast response for a request.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForecastResponse {
    /// Forecasts in request order (when resolvable).
    #[serde(default)]
    pub forecasts: Vec<EconomyForecast>,
    /// Combined evidence summary.
    #[serde(default)]
    pub evidence: EvidenceSummary,
    /// Combined assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Combined unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimationUnknown>,
    /// Active versions.
    pub versions: ModelVersions,
}

/// Deterministic rule/calibrated-prior scenario forecaster.
#[derive(Clone, Debug)]
pub struct RuleScenarioForecaster {
    rules: RuleTable,
    behavior: EnemyBehaviorCalibration,
    versions: ModelVersions,
    overlay: Option<OnlineBehaviorOverlay>,
    outcome_model: Option<FutureOutcomeModel>,
    forecast_interval_calibration: Option<ForecastIntervalCalibration>,
}

/// Bounded numeric band used internally for deterministic interval propagation.
#[derive(Clone, Copy, Debug, Default)]
struct Band {
    point: f64,
    low: f64,
    high: f64,
    known: bool,
}

impl Band {
    fn unknown() -> Self {
        Self::default()
    }

    fn exact(value: f64) -> Self {
        Self {
            point: value,
            low: value,
            high: value,
            known: true,
        }
    }

    fn new(point: f64, low: f64, high: f64) -> Self {
        let (low, high) = if low <= high {
            (low, high)
        } else {
            (high, low)
        };
        Self {
            point,
            low: low.min(point),
            high: high.max(point),
            known: true,
        }
    }

    fn from_numeric(estimate: &NumericEstimate) -> Self {
        let Some(point) = estimate.point.filter(|value| value.is_finite()) else {
            return Self::unknown();
        };
        let low = estimate
            .low
            .filter(|value| value.is_finite())
            .unwrap_or(point);
        let high = estimate
            .high
            .filter(|value| value.is_finite())
            .unwrap_or(point);
        Self::new(point, low, high)
    }

    fn add(self, other: Band) -> Band {
        if !self.known || !other.known {
            return Self::unknown();
        }
        Band::new(
            self.point + other.point,
            self.low + other.low,
            self.high + other.high,
        )
    }

    fn sub(self, other: Band) -> Band {
        if !self.known || !other.known {
            return Self::unknown();
        }
        Band::new(
            self.point - other.point,
            self.low - other.high,
            self.high - other.low,
        )
    }

    fn scale(self, factor: f64) -> Band {
        if !self.known {
            return Self::unknown();
        }
        let a = self.low * factor;
        let b = self.high * factor;
        Band::new(self.point * factor, a.min(b), a.max(b))
    }

    fn clamp(self, low: f64, high: f64) -> Band {
        if !self.known {
            return Self::unknown();
        }
        let point = self.point.clamp(low, high);
        let clamp = |value: f64| value.clamp(low, high);
        Band::new(point, clamp(self.low), clamp(self.high))
    }
}

#[derive(Clone, Debug)]
struct SlotState {
    key: Option<String>,
    name: Option<String>,
    identified: bool,
    pre_buy: Band,
    post_buy: Band,
    spent: Band,
    equip: Band,
}

#[derive(Clone, Debug, Default)]
struct KillFacts {
    observed: bool,
    all_deaths_known: bool,
    target_deaths_point: f64,
    target_deaths_low: f64,
    target_deaths_high: f64,
    opponent_deaths_point: f64,
    opponent_deaths_low: f64,
    opponent_deaths_high: f64,
    t_deaths_point: f64,
    t_deaths_low: f64,
    t_deaths_high: f64,
    target_death_keys: BTreeSet<String>,
    target_deaths_unmatched: f64,
    awards_by_key: BTreeMap<String, f64>,
    awards_unknown_pool: f64,
    awards_team_point: f64,
}

impl RuleScenarioForecaster {
    /// Create a forecaster with explicit rules/behavior/versions and optional
    /// online behavior overlay.
    pub fn new(
        rules: RuleTable,
        behavior: EnemyBehaviorCalibration,
        versions: ModelVersions,
        overlay: Option<OnlineBehaviorOverlay>,
    ) -> Self {
        Self {
            rules,
            behavior,
            versions,
            overlay,
            outcome_model: Some(FutureOutcomeModel::builtin()),
            forecast_interval_calibration: Some(ForecastIntervalCalibration::builtin()),
        }
    }

    /// Override the calibrated future-outcome probability model (None keeps
    /// transparent fallback defaults only).
    pub fn with_outcome_model(mut self, model: Option<FutureOutcomeModel>) -> Self {
        self.outcome_model = model;
        self
    }

    /// Override the versioned forecast interval calibration fixture (None
    /// disables post-hoc forecast interval calibration).
    pub fn with_forecast_interval_calibration(
        mut self,
        calibration: Option<ForecastIntervalCalibration>,
    ) -> Self {
        self.forecast_interval_calibration = calibration;
        self
    }

    /// Active calibrated future-outcome model version, when available.
    pub fn outcome_model_version(&self) -> Option<&str> {
        self.outcome_model
            .as_ref()
            .map(|model| model.version.as_str())
    }

    /// Strategy descriptor for registry/protocol.
    pub fn descriptor(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: "scenario-rules".to_string(),
            description: "Deterministic rules + calibrated behavior scenario/horizon forecaster"
                .to_string(),
            kind: StrategyKind::Forecaster,
            basis: EstimateBasis::CalibratedPrior,
            versions: self.versions.clone(),
        }
    }

    /// Run the forecast for all requested subjects.
    pub fn forecast(&self, request: &ForecastRequest) -> Result<ForecastResponse, StrategyError> {
        if request.from_round == 0 {
            return Err(StrategyError::InvalidRequest(
                "fromRound must be >= 1".to_string(),
            ));
        }
        if request.options.horizon == 0 || request.options.horizon > MAX_FORECAST_HORIZON {
            return Err(StrategyError::InvalidRequest(format!(
                "forecast horizon must be in 1..={MAX_FORECAST_HORIZON}; got {}",
                request.options.horizon
            )));
        }
        if request.options.horizon > 1 && !request.options.include_next_buy {
            return Err(StrategyError::InvalidRequest(
                "forecast horizon > 1 requires includeNextBuy=true (next-round purchases are needed to propagate later rounds)"
                    .to_string(),
            ));
        }
        if request.subjects.is_empty() {
            return Err(StrategyError::InvalidRequest(
                "forecast subjects must not be empty".to_string(),
            ));
        }
        let mut response = ForecastResponse {
            evidence: request.evidence.clone(),
            versions: self.versions.clone(),
            ..Default::default()
        };
        for (index, subject) in request.subjects.iter().enumerate() {
            let Some(resolved) = subject.resolve(&request.perspective) else {
                response.assumptions.push(format!(
                    "subject {index} could not resolve (missing side/perspective); forecast omitted"
                ));
                response.unknowns.push(EstimationUnknown {
                    path: format!("forecast.subjects[{index}]"),
                    reason: "subject side/perspective unknown".to_string(),
                    hint: Some(
                        "Provide localSide/enemySide or a concrete team/player subject".to_string(),
                    ),
                });
                continue;
            };
            let estimate = request
                .estimates
                .iter()
                .find(|estimate| estimate.resolved == resolved)
                .or_else(|| request.estimates.get(index))
                .cloned();
            let Some(estimate) = estimate else {
                response.assumptions.push(format!(
                    "no current estimate provided for subject {subject:?}; forecast omitted"
                ));
                response.unknowns.push(EstimationUnknown {
                    path: format!("forecast.subjects[{index}]"),
                    reason: "current estimate unavailable".to_string(),
                    hint: Some("Run economy estimation before forecasting".to_string()),
                });
                continue;
            };
            let forecast = self.forecast_subject(subject.clone(), resolved, &estimate, request)?;
            response.evidence.merge_from(&forecast.evidence);
            for assumption in &forecast.assumptions {
                if !response.assumptions.iter().any(|a| a == assumption) {
                    response.assumptions.push(assumption.clone());
                }
            }
            for unknown in &forecast.unknowns {
                if !response
                    .unknowns
                    .iter()
                    .any(|u| u.path == unknown.path && u.reason == unknown.reason)
                {
                    response.unknowns.push(unknown.clone());
                }
            }
            response.forecasts.push(forecast);
        }
        Ok(response)
    }

    fn forecast_subject(
        &self,
        subject: EconomySubject,
        resolved: ResolvedSubject,
        estimate: &EconomyEstimate,
        request: &ForecastRequest,
    ) -> Result<EconomyForecast, StrategyError> {
        let target_side = resolved.side();
        let opponent_side = target_side.opposite();
        let opponent_resolved = ResolvedSubject::Team {
            side: opponent_side,
        };
        let initial_opponent_estimate = request
            .estimates
            .iter()
            .find(|candidate| candidate.resolved == opponent_resolved)
            .cloned();
        let from_round = request.from_round;
        let horizon = request.options.horizon;
        let next_round = from_round + 1;
        let target_round = from_round + horizon;
        let mut common_assumptions = Vec::new();
        let mut common_unknowns = Vec::new();

        // Loss-bonus state before current round from causal history.
        let mut tracker = LossBonusTracker::new();
        let mut history_rounds = 0u32;
        for frame in &request.history {
            if frame.round >= from_round {
                continue;
            }
            if let Some(winner) = outcome_winner(frame) {
                tracker.record_round_with(&self.rules, frame.round, winner);
                history_rounds += 1;
            }
        }
        if history_rounds == 0 && from_round > 1 && !self.rules.is_half_start(from_round) {
            common_assumptions.push(
                "no completed-round history supplied before current round; loss-bonus state may be incomplete"
                    .to_string(),
            );
            common_unknowns.push(EstimationUnknown {
                path: "forecast.lossBonusState".to_string(),
                reason: "missing prior round winners/history".to_string(),
                hint: Some("Supply causal round history or join from half start".to_string()),
            });
        }
        let current_outcome_observed = request
            .current_observations
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.winner)
            .is_some()
            || outcome_winner(&request.current_observations).is_some();
        if !current_outcome_observed {
            common_assumptions.push(
                "current round outcome not observed; scenario branches generated from explicit options or future-outcome probability model/defaults"
                    .to_string(),
            );
        }
        if horizon > 1 {
            common_assumptions.push(format!(
                "multi-round forecast horizon {horizon}: future rounds propagate through explicit, calibrated-model or speculative scenario paths; deterministic rules (half/OT resets, loss ladder, win rewards, caps) remain exact conditioned on each path"
            ));
            common_unknowns.push(EstimationUnknown {
                path: "forecast.horizonFutureRounds".to_string(),
                reason: format!(
                    "outcomes, deaths and kill awards for {} future round(s) beyond the current round are not observed; represented by scenario branches",
                    horizon - 1
                ),
                hint: Some(
                    "Supply futureStepScenarios for explicit forecasts; otherwise calibrated future-outcome probabilities (or transparent defaults when disabled/unavailable) weight scenario paths"
                        .to_string(),
                ),
            });
        }

        let (scenarios, scenario_basis, mut used_outcome_model) = self.scenarios_for(
            &request.options,
            &request.current_observations,
            estimate,
            initial_opponent_estimate.as_ref(),
            target_side,
            from_round,
        )?;
        if current_outcome_observed {
            common_assumptions.push(
                "current round outcome observed; future unobserved rounds use the active future-outcome probability source"
                    .to_string(),
            );
        }

        // Each node carries the state needed to recursively expand the next
        // unobserved round. Step 1 expands from the request's current estimate.
        struct NodeState {
            estimate: EconomyEstimate,
            opponent_estimate: Option<EconomyEstimate>,
            frame: RoundObservationSnapshot,
            tracker_before: LossBonusTracker,
            round: u32,
            path_label: String,
            path_probability: Option<f64>,
        }
        let mut nodes = vec![NodeState {
            estimate: estimate.clone(),
            opponent_estimate: initial_opponent_estimate.clone(),
            frame: request.current_observations.clone(),
            tracker_before: tracker.clone(),
            round: from_round,
            path_label: String::new(),
            path_probability: Some(1.0),
        }];

        let evidence_regime = IntervalRegime::from_frame(&request.current_observations);
        let role = if request.perspective.local_side == Some(target_side) {
            "own"
        } else {
            "enemy"
        };
        let mut steps: Vec<ForecastStep> = Vec::with_capacity(horizon as usize);
        let mut worst_basis = scenario_basis;
        let mut final_branches: Vec<ForecastBranch> = Vec::new();
        let mut final_expected: Option<ForecastBranch> = None;

        for step in 1..=horizon {
            let step_target = from_round + step;
            let mut step_branches = Vec::new();
            let mut next_nodes = Vec::new();
            let mut step_scenario_count = 0usize;
            for node in &nodes {
                let (node_scenarios, _node_basis, node_used_model) = if step == 1 {
                    (scenarios.clone(), scenario_basis, false)
                } else {
                    self.future_scenarios_for_node(
                        &request.options,
                        step,
                        target_side,
                        &node.frame,
                        &node.estimate,
                        node.opponent_estimate.as_ref(),
                        node.round,
                    )?
                };
                if node_used_model {
                    used_outcome_model = true;
                }
                step_scenario_count = node_scenarios.len();
                for scenario in &node_scenarios {
                    let mut effective = scenario.clone();
                    let parent_probability = node.path_probability;
                    let child_name = effective.label.clone();
                    let joint_probability = match (parent_probability, effective.probability) {
                        (Some(parent), Some(child)) => Some(parent * child),
                        _ if step == 1 => effective.probability,
                        _ => None,
                    };
                    if !node.path_label.is_empty() {
                        effective.label = format!("{}>{}", node.path_label, child_name);
                    }
                    effective.probability = joint_probability;
                    let branch = self.forecast_branch(
                        target_side,
                        resolved.clone(),
                        &node.estimate,
                        node.round,
                        step_target,
                        &node.tracker_before,
                        &effective,
                        &node.frame,
                        &request.options,
                        &mut common_assumptions,
                        &mut common_unknowns,
                    )?;
                    worst_basis = worst_basis.combine(branch.basis);
                    if step < horizon {
                        let next_estimate = self.estimate_from_branch(&node.estimate, &branch);
                        let winner = effective.winner.ok_or_else(|| {
                            StrategyError::InvalidRequest(format!(
                                "scenario '{}' is missing winner",
                                branch.scenario.label
                            ))
                        })?;
                        let mut tracker_after = node.tracker_before.clone();
                        let _ = tracker_after.record_round_with(&self.rules, node.round, winner);
                        if let Some(estimate) = next_estimate {
                            let next_frame =
                                self.advance_frame(&node.frame, winner, node.round + 1);
                            let next_opponent_estimate = match &node.opponent_estimate {
                                Some(opponent_estimate) => {
                                    let use_opponent = self
                                        .outcome_model
                                        .as_ref()
                                        .is_some_and(FutureOutcomeModel::uses_opponent_features);
                                    if !use_opponent {
                                        Some(opponent_estimate.clone())
                                    } else {
                                        let mut opp_assumptions = Vec::new();
                                        let mut opp_unknowns = Vec::new();
                                        let opp_branch = self
                                            .forecast_branch(
                                                opponent_side,
                                                opponent_resolved.clone(),
                                                opponent_estimate,
                                                node.round,
                                                step_target,
                                                &node.tracker_before,
                                                &effective,
                                                &node.frame,
                                                &request.options,
                                                &mut opp_assumptions,
                                                &mut opp_unknowns,
                                            )
                                            .ok();
                                        opp_branch
                                            .and_then(|branch| {
                                                self.estimate_from_branch(
                                                    opponent_estimate,
                                                    &branch,
                                                )
                                            })
                                            .or_else(|| Some(opponent_estimate.clone()))
                                    }
                                }
                                None => None,
                            };
                            next_nodes.push(NodeState {
                                estimate,
                                opponent_estimate: next_opponent_estimate,
                                frame: next_frame,
                                tracker_before: tracker_after,
                                round: node.round + 1,
                                path_label: effective.label.clone(),
                                path_probability: joint_probability,
                            });
                        }
                    }
                    step_branches.push(branch);
                }
            }
            if step_branches.is_empty() {
                return Err(StrategyError::Failed(
                    "no forecast scenario branches were generated".to_string(),
                ));
            }
            let step_expected = self.expected_branch(
                step,
                evidence_regime,
                role,
                &step_branches,
                &request.options,
            );
            let mut step_assumptions = Vec::new();
            if step > 1 {
                step_assumptions.push(format!(
                    "horizon step {step} (target round {step_target}) expands through {} unobserved future round outcome(s) via scenario paths",
                    step - 1
                ));
            }
            if nodes.len() > 1 {
                step_assumptions.push(format!(
                    "horizon step {step} contains {} path branches ({} parent state(s) x {} scenario(s) per state)",
                    step_branches.len(),
                    nodes.len(),
                    step_scenario_count
                ));
            }
            steps.push(ForecastStep {
                step,
                target_round: step_target,
                branches: step_branches.clone(),
                expected: step_expected.clone(),
                assumptions: step_assumptions,
                unknowns: Vec::new(),
            });
            if step == horizon {
                final_branches = step_branches;
                final_expected = step_expected;
            } else {
                nodes = next_nodes;
                if nodes.is_empty() {
                    return Err(StrategyError::Failed(format!(
                        "multi-round forecast could not build state for step {}",
                        step + 1
                    )));
                }
            }
        }

        let source = if worst_basis == EstimateBasis::DeterministicRules {
            Source::Rules
        } else if worst_basis == EstimateBasis::DirectObservation {
            Source::Gsi
        } else if worst_basis == EstimateBasis::Unknown {
            Source::Unknown
        } else {
            Source::Inferred
        };
        let confidence = if worst_basis == EstimateBasis::DeterministicRules {
            Confidence::High
        } else if worst_basis == EstimateBasis::DirectObservation {
            Confidence::Medium
        } else if worst_basis == EstimateBasis::Unknown {
            Confidence::Unknown
        } else {
            Confidence::Low
        };
        let mut evidence = request.evidence.clone();
        evidence.record_source("forecast_scenario");
        if !request.current_observations.kills.is_empty() {
            evidence.record_source("killfeed");
        }
        if self.overlay.is_some() {
            evidence.record_source("online_behavior");
        }
        let adaptive_context = Some(
            AdaptiveContext {
                side: Some(target_side),
                round_bucket: round_bucket(
                    next_round,
                    self.rules.start_money_for_round(next_round),
                )
                .to_string(),
                score_state: score_state_from_frame(&request.current_observations, target_side),
                loss_streak_bin: "0".to_string(),
                subject_kind: if resolved.is_team() {
                    "team".to_string()
                } else {
                    "player".to_string()
                },
                evidence: vec!["forecast".to_string()],
                own_side: request
                    .perspective
                    .local_side
                    .map(|side| side == target_side),
            }
            .normalized(),
        );
        let horizon_steps = if horizon > 1 { steps } else { Vec::new() };
        Ok(EconomyForecast {
            subject,
            resolved,
            from_round,
            target_round,
            horizon,
            branches: final_branches,
            horizon_steps,
            expected: final_expected,
            source,
            confidence,
            basis: worst_basis,
            evidence,
            method: FORECAST_METHOD.to_string(),
            outcome_model_version: if used_outcome_model {
                self.outcome_model
                    .as_ref()
                    .map(|model| model.version.clone())
            } else {
                None
            },
            versions: self.versions.clone(),
            assumptions: common_assumptions,
            unknowns: common_unknowns,
            interval_nominal_coverage: (request.options.interval_high_quantile
                - request.options.interval_low_quantile)
                .clamp(0.0, 1.0),
            adaptive_context,
        })
    }

    fn scenarios_for(
        &self,
        options: &ForecastOptions,
        current: &RoundObservationSnapshot,
        estimate: &EconomyEstimate,
        opponent_estimate: Option<&EconomyEstimate>,
        target_side: Side,
        target_round: u32,
    ) -> Result<(Vec<ForecastScenario>, EstimateBasis, bool), StrategyError> {
        let observed_winner = current
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.winner)
            .or_else(|| {
                current
                    .public
                    .as_ref()
                    .and_then(|public| public.round_winner)
            });
        if let Some(winner) = observed_winner {
            let outcome = current.outcome.clone().unwrap_or_default();
            let mut planted = outcome.planted;
            let mut defused = outcome.defused;
            let mut exploded = outcome.exploded;
            for event in &current.bomb_events {
                match event.kind {
                    BombEventKind::Planted => planted = Some(true),
                    BombEventKind::Defused => {
                        planted = planted.or(Some(true));
                        defused = Some(true);
                    }
                    BombEventKind::Exploded => {
                        planted = planted.or(Some(true));
                        exploded = Some(true);
                    }
                    BombEventKind::Dropped | BombEventKind::PickedUp => {}
                }
            }
            let scenario = ForecastScenario {
                label: "observed_outcome".to_string(),
                probability: Some(1.0),
                winner: Some(winner),
                planted,
                defused,
                exploded,
                basis: EstimateBasis::DirectObservation,
                assumptions: vec![
                    "current round winner/outcome observed; downstream purchases/latent deaths use calibrated behavior when not directly observed"
                        .to_string(),
                ],
            };
            return Ok((vec![scenario], EstimateBasis::DirectObservation, false));
        }
        if !options.scenarios.is_empty() {
            let mut scenarios = options.scenarios.clone();
            self.validate_scenarios(&mut scenarios, "options.scenarios")?;
            return Ok((scenarios, EstimateBasis::Speculative, false));
        }
        if self.uses_speculative_future_outcomes(options) {
            let scenarios = Self::default_scenarios(
                options.default_win_probability,
                options.default_objective_probability,
                target_side,
            )?;
            return Ok((scenarios, EstimateBasis::Speculative, false));
        }
        if let Some(model) = &self.outcome_model {
            let scenarios = self.calibrated_scenarios(
                model,
                target_side,
                current,
                estimate,
                opponent_estimate,
                target_round,
            );
            return Ok((scenarios, EstimateBasis::CalibratedPrior, true));
        }
        let scenarios = Self::default_scenarios(
            options.default_win_probability,
            options.default_objective_probability,
            target_side,
        )?;
        Ok((scenarios, EstimateBasis::Speculative, false))
    }

    fn uses_speculative_future_outcomes(&self, options: &ForecastOptions) -> bool {
        options.future_outcome_model == FutureOutcomeProbabilitySource::Speculative
            || options.default_win_probability.is_some()
            || options.default_objective_probability.is_some()
            || self.outcome_model.is_none()
    }

    #[allow(clippy::too_many_arguments)]
    fn future_scenarios_for_node(
        &self,
        options: &ForecastOptions,
        step: u32,
        target_side: Side,
        frame: &RoundObservationSnapshot,
        estimate: &EconomyEstimate,
        opponent_estimate: Option<&EconomyEstimate>,
        target_round: u32,
    ) -> Result<(Vec<ForecastScenario>, EstimateBasis, bool), StrategyError> {
        let index = step.saturating_sub(2) as usize;
        if let Some(provided) = options.future_step_scenarios.get(index) {
            if !provided.is_empty() {
                let mut scenarios = provided.clone();
                self.validate_scenarios(
                    &mut scenarios,
                    &format!("options.futureStepScenarios[{index}]"),
                )?;
                let basis = scenarios
                    .iter()
                    .map(|scenario| scenario.basis)
                    .fold(EstimateBasis::DeterministicRules, |acc, basis| {
                        acc.combine(basis)
                    });
                return Ok((scenarios, basis, false));
            }
        }
        if self.uses_speculative_future_outcomes(options) {
            let scenarios = Self::default_scenarios(
                options.default_win_probability,
                options.default_objective_probability,
                target_side,
            )?;
            return Ok((scenarios, EstimateBasis::Speculative, false));
        }
        if let Some(model) = &self.outcome_model {
            let scenarios = self.calibrated_scenarios(
                model,
                target_side,
                frame,
                estimate,
                opponent_estimate,
                target_round,
            );
            return Ok((scenarios, EstimateBasis::CalibratedPrior, true));
        }
        let scenarios = Self::default_scenarios(
            options.default_win_probability,
            options.default_objective_probability,
            target_side,
        )?;
        Ok((scenarios, EstimateBasis::Speculative, false))
    }

    fn outcome_context(
        &self,
        target_side: Side,
        frame: &RoundObservationSnapshot,
        estimate: &EconomyEstimate,
        opponent_estimate: Option<&EconomyEstimate>,
        target_round: u32,
    ) -> FutureOutcomeContext {
        let public = frame.public.as_ref();
        let start_money = public
            .and_then(|public| public.start_money)
            .or_else(|| self.rules.start_money_for_round(target_round));
        let half_start = public
            .and_then(|public| public.half_start)
            .unwrap_or_else(|| self.rules.is_half_start(target_round));
        let overtime = public
            .and_then(|public| public.overtime)
            .unwrap_or(target_round >= 25);
        let opponent_side = target_side.opposite();
        let (score_diff, loss_streak) = match public {
            Some(public) => {
                let score = |side: Side| match side {
                    Side::CT => public.score_ct.unwrap_or(0) as f64,
                    Side::T => public.score_t.unwrap_or(0) as f64,
                };
                let streak = |side: Side| match side {
                    Side::CT => public.loss_streak_ct.unwrap_or(0) as f64,
                    Side::T => public.loss_streak_t.unwrap_or(0) as f64,
                };
                (
                    score(target_side) - score(opponent_side),
                    streak(target_side),
                )
            }
            None => (0.0, 0.0),
        };
        let pre_buy_money = estimate
            .metrics
            .get(METRIC_PRE_BUY_MONEY)
            .and_then(|metric| metric.point)
            .filter(|value| value.is_finite());
        let equip_value = estimate
            .metrics
            .get(METRIC_EQUIP_VALUE)
            .and_then(|metric| metric.point)
            .filter(|value| value.is_finite());
        let opponent_pre_buy_money = opponent_estimate
            .and_then(|opponent| opponent.metrics.get(METRIC_PRE_BUY_MONEY))
            .and_then(|metric| metric.point)
            .filter(|value| value.is_finite());
        let opponent_equip_value = opponent_estimate
            .and_then(|opponent| opponent.metrics.get(METRIC_EQUIP_VALUE))
            .and_then(|metric| metric.point)
            .filter(|value| value.is_finite());
        FutureOutcomeContext {
            side: target_side,
            round: target_round,
            half_start,
            overtime,
            start_money,
            score_diff,
            loss_streak,
            pre_buy_money,
            equip_value,
            opponent_pre_buy_money,
            opponent_equip_value,
        }
    }

    fn calibrated_scenarios(
        &self,
        model: &FutureOutcomeModel,
        target_side: Side,
        frame: &RoundObservationSnapshot,
        estimate: &EconomyEstimate,
        opponent_estimate: Option<&EconomyEstimate>,
        target_round: u32,
    ) -> Vec<ForecastScenario> {
        let context = self.outcome_context(
            target_side,
            frame,
            estimate,
            opponent_estimate,
            target_round,
        );
        let probabilities = model.predict(&context);
        let assumption = format!(
            "probabilities from calibrated future-outcome model {} using causal public context + estimated target/opponent pre-buy/equipment and planted/non-objective split (basis calibrated_prior, not observed outcome)",
            model.version
        );
        Self::calibrated_scenarios_from_probabilities(
            target_side,
            &probabilities,
            EstimateBasis::CalibratedPrior,
            &assumption,
        )
    }

    fn calibrated_scenarios_from_probabilities(
        target_side: Side,
        probabilities: &FutureOutcomeProbabilities,
        basis: EstimateBasis,
        assumption: &str,
    ) -> Vec<ForecastScenario> {
        let opponent_side = target_side.opposite();
        let objective_flags = |side: Side| -> (Option<bool>, Option<bool>, Option<bool>) {
            match side {
                Side::T => (Some(true), Some(false), Some(true)),
                Side::CT => (Some(true), Some(true), Some(false)),
            }
        };
        let elimination_flags = |planted: bool| -> (Option<bool>, Option<bool>, Option<bool>) {
            (Some(planted), Some(false), Some(false))
        };
        let mut scenarios = Vec::new();
        let win_objective = probabilities.target_win * probabilities.objective_given_target_win;
        let loss_objective =
            (1.0 - probabilities.target_win) * probabilities.objective_given_target_loss;
        if win_objective > 1e-9 {
            let (planted, defused, exploded) = objective_flags(target_side);
            scenarios.push(ForecastScenario {
                label: "target_win_objective".to_string(),
                probability: Some(win_objective),
                winner: Some(target_side),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        let push_elimination = |scenarios: &mut Vec<ForecastScenario>,
                                winner_side: Side,
                                win_probability: f64,
                                objective_probability: f64,
                                planted_probability: f64,
                                label_prefix: &str| {
            let elimination_probability = win_probability * (1.0 - objective_probability);
            if elimination_probability <= 1e-9 {
                return;
            }
            // Fold negligible planted/not-planted tails into the dominant
            // branch so scenario probabilities stay normalized and branch
            // counts stay bounded (only T-side elimination typically splits).
            let planted_probability = planted_probability.clamp(0.0, 1.0);
            let (planted_mass, no_plant_mass) = if planted_probability <= 0.02 {
                (0.0, elimination_probability)
            } else if planted_probability >= 0.98 {
                (elimination_probability, 0.0)
            } else {
                (
                    elimination_probability * planted_probability,
                    elimination_probability * (1.0 - planted_probability),
                )
            };
            if planted_mass > 1e-9 {
                let (planted, defused, exploded) = elimination_flags(true);
                scenarios.push(ForecastScenario {
                    label: format!("{label_prefix}_planted"),
                    probability: Some(planted_mass),
                    winner: Some(winner_side),
                    planted,
                    defused,
                    exploded,
                    basis,
                    assumptions: vec![assumption.to_string()],
                });
            }
            if no_plant_mass > 1e-9 {
                let (planted, defused, exploded) = elimination_flags(false);
                scenarios.push(ForecastScenario {
                    label: format!("{label_prefix}_no_plant"),
                    probability: Some(no_plant_mass),
                    winner: Some(winner_side),
                    planted,
                    defused,
                    exploded,
                    basis,
                    assumptions: vec![assumption.to_string()],
                });
            }
        };
        push_elimination(
            &mut scenarios,
            target_side,
            probabilities.target_win,
            probabilities.objective_given_target_win,
            probabilities.planted_given_target_win_no_objective,
            "target_win_elimination",
        );
        if loss_objective > 1e-9 {
            let (planted, defused, exploded) = objective_flags(opponent_side);
            scenarios.push(ForecastScenario {
                label: "target_loss_objective".to_string(),
                probability: Some(loss_objective),
                winner: Some(opponent_side),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        push_elimination(
            &mut scenarios,
            opponent_side,
            1.0 - probabilities.target_win,
            probabilities.objective_given_target_loss,
            probabilities.planted_given_target_loss_no_objective,
            "target_loss_elimination",
        );
        scenarios
    }

    #[allow(clippy::too_many_arguments)]
    fn scenario_quad(
        target_side: Side,
        wp_obj: f64,
        wp_elim: f64,
        lp_obj: f64,
        lp_no: f64,
        basis: EstimateBasis,
        assumption: &str,
    ) -> Vec<ForecastScenario> {
        let opp = target_side.opposite();
        let objective_flags = |side: Side| -> (Option<bool>, Option<bool>, Option<bool>) {
            match side {
                Side::T => (Some(true), Some(false), Some(true)),
                Side::CT => (Some(true), Some(true), Some(false)),
            }
        };
        let elimination_flags = |_side: Side| -> (Option<bool>, Option<bool>, Option<bool>) {
            (Some(false), Some(false), Some(false))
        };
        let mut scenarios = Vec::new();
        if wp_obj > 1e-9 {
            let (planted, defused, exploded) = objective_flags(target_side);
            scenarios.push(ForecastScenario {
                label: "target_win_objective".to_string(),
                probability: Some(wp_obj),
                winner: Some(target_side),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        if wp_elim > 1e-9 {
            let (planted, defused, exploded) = elimination_flags(target_side);
            scenarios.push(ForecastScenario {
                label: "target_win_elimination".to_string(),
                probability: Some(wp_elim),
                winner: Some(target_side),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        if lp_obj > 1e-9 {
            let (planted, defused, exploded) = objective_flags(opp);
            scenarios.push(ForecastScenario {
                label: "target_loss_objective".to_string(),
                probability: Some(lp_obj),
                winner: Some(opp),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        if lp_no > 1e-9 {
            let (planted, defused, exploded) = elimination_flags(opp);
            scenarios.push(ForecastScenario {
                label: "target_loss_no_plant".to_string(),
                probability: Some(lp_no),
                winner: Some(opp),
                planted,
                defused,
                exploded,
                basis,
                assumptions: vec![assumption.to_string()],
            });
        }
        scenarios
    }

    fn validate_scenarios(
        &self,
        scenarios: &mut [ForecastScenario],
        context_label: &str,
    ) -> Result<(), StrategyError> {
        for scenario in scenarios {
            if scenario.winner.is_none() {
                return Err(StrategyError::InvalidRequest(format!(
                    "{context_label} scenario '{}' is missing winner",
                    scenario.label
                )));
            }
            if scenario.basis == EstimateBasis::Unknown {
                scenario.basis = EstimateBasis::Speculative;
            }
            if scenario
                .probability
                .is_some_and(|p| !p.is_finite() || p < 0.0)
            {
                return Err(StrategyError::InvalidRequest(format!(
                    "{context_label} scenario '{}' probability must be finite and >= 0",
                    scenario.label
                )));
            }
        }
        Ok(())
    }

    fn default_scenarios(
        default_win_probability: Option<f64>,
        default_objective_probability: Option<f64>,
        target_side: Side,
    ) -> Result<Vec<ForecastScenario>, StrategyError> {
        // Default transparent branches derived from uninformative priors.
        let win_p = default_win_probability.unwrap_or(0.5);
        let obj_p = default_objective_probability.unwrap_or(0.3);
        if !win_p.is_finite() || !(0.0..=1.0).contains(&win_p) {
            return Err(StrategyError::InvalidRequest(
                "defaultWinProbability must be in 0..=1".to_string(),
            ));
        }
        if !obj_p.is_finite() || !(0.0..=1.0).contains(&obj_p) {
            return Err(StrategyError::InvalidRequest(
                "defaultObjectiveProbability must be in 0..=1".to_string(),
            ));
        }
        let scenarios = Self::scenario_quad(
            target_side,
            win_p * obj_p,
            win_p * (1.0 - obj_p),
            (1.0 - win_p) * obj_p,
            (1.0 - win_p) * (1.0 - obj_p),
            EstimateBasis::Speculative,
            "default transparent scenario probability; override with calibrated or explicit scenarios",
        );
        if scenarios.is_empty() {
            return Err(StrategyError::InvalidRequest(
                "generated no scenarios from default probabilities".to_string(),
            ));
        }
        Ok(scenarios)
    }

    fn estimate_from_branch(
        &self,
        current: &EconomyEstimate,
        branch: &ForecastBranch,
    ) -> Option<EconomyEstimate> {
        let remap = |metrics: &BTreeMap<String, NumericEstimate>| {
            let mut out = BTreeMap::new();
            for (from, to) in [
                (METRIC_NEXT_ROUND_PRE_BUY_MONEY, METRIC_PRE_BUY_MONEY),
                (METRIC_NEXT_ROUND_POST_BUY_MONEY, METRIC_POST_BUY_MONEY),
                (METRIC_NEXT_ROUND_SPENT, METRIC_SPENT),
                (METRIC_NEXT_ROUND_EQUIP_VALUE, METRIC_EQUIP_VALUE),
            ] {
                if let Some(metric) = metrics.get(from) {
                    out.insert(to.to_string(), metric.clone());
                }
            }
            out
        };
        let metrics = remap(&branch.metrics);
        if !metrics.contains_key(METRIC_PRE_BUY_MONEY)
            || !metrics.contains_key(METRIC_POST_BUY_MONEY)
        {
            return None;
        }
        let mut players = Vec::with_capacity(branch.players.len());
        for player in &branch.players {
            let mut next = player.clone();
            next.metrics = remap(&player.metrics);
            next.source = Source::Inferred;
            next.confidence = Confidence::Low;
            next.basis = next
                .basis
                .combine(EstimateBasis::CalibratedPrior)
                .combine(EstimateBasis::Speculative);
            players.push(next);
        }
        Some(EconomyEstimate {
            subject: current.subject.clone(),
            resolved: current.resolved.clone(),
            round: branch.target_round,
            phase: "freeze_end".to_string(),
            metrics,
            tags: branch.tags.clone(),
            players,
            source: Source::Inferred,
            confidence: Confidence::Low,
            basis: branch
                .basis
                .combine(EstimateBasis::CalibratedPrior)
                .combine(EstimateBasis::Speculative),
            assumptions: branch.assumptions.clone(),
            unknowns: branch.unknowns.clone(),
            evidence: current.evidence.clone(),
            versions: self.versions.clone(),
            method: format!("{}:horizon", FORECAST_METHOD),
            interval_nominal_coverage: current.interval_nominal_coverage,
        })
    }

    fn advance_frame(
        &self,
        frame: &RoundObservationSnapshot,
        winner: Side,
        next_round: u32,
    ) -> RoundObservationSnapshot {
        let mut next = frame.clone();
        next.round = next_round;
        next.outcome = None;
        next.kills.clear();
        next.bomb_events.clear();
        next.scoreboard.clear();
        next.players.clear();
        next.name_mentions.clear();
        if let Some(public) = next.public.as_mut() {
            let ct_score = public.score_ct.unwrap_or(0);
            let t_score = public.score_t.unwrap_or(0);
            let ct_streak = public.loss_streak_ct.unwrap_or(0);
            let t_streak = public.loss_streak_t.unwrap_or(0);
            match winner {
                Side::CT => {
                    public.score_ct = Some(ct_score.saturating_add(1));
                    public.score_t = Some(t_score);
                    public.loss_streak_ct = Some(0);
                    public.loss_streak_t = Some(t_streak.saturating_add(1));
                }
                Side::T => {
                    public.score_ct = Some(ct_score);
                    public.score_t = Some(t_score.saturating_add(1));
                    public.loss_streak_ct = Some(ct_streak.saturating_add(1));
                    public.loss_streak_t = Some(0);
                }
            }
            public.round_winner = None;
            public.bomb_state = None;
            public.half_start = Some(self.rules.is_half_start(next_round));
            public.overtime = Some(next_round >= 25);
            public.start_money = self.rules.start_money_for_round(next_round);
        }
        next
    }

    #[allow(clippy::too_many_arguments)]
    fn forecast_branch(
        &self,
        target_side: Side,
        resolved: ResolvedSubject,
        estimate: &EconomyEstimate,
        from_round: u32,
        target_round: u32,
        tracker: &LossBonusTracker,
        scenario: &ForecastScenario,
        current: &RoundObservationSnapshot,
        options: &ForecastOptions,
        common_assumptions: &mut Vec<String>,
        common_unknowns: &mut Vec<EstimationUnknown>,
    ) -> Result<ForecastBranch, StrategyError> {
        let winner = scenario.winner.ok_or_else(|| {
            StrategyError::InvalidRequest(format!("scenario '{}' missing winner", scenario.label))
        })?;
        let planted = scenario.planted.unwrap_or(false);
        let defused = scenario.defused.unwrap_or(false);
        let exploded = scenario.exploded.unwrap_or(false);
        let objective = defused || exploded;
        let target_won = winner == target_side;
        let opponent_side = target_side.opposite();
        let is_team = resolved.is_team();
        let next_round = from_round + 1;
        let next_start_money = self.rules.start_money_for_round(next_round);
        let _bucket =
            round_bucket(from_round, self.rules.start_money_for_round(from_round)).to_string();
        let next_bucket = round_bucket(next_round, next_start_money).to_string();

        let mut assumptions = Vec::new();
        let mut unknowns = Vec::new();
        if scenario.basis == EstimateBasis::Speculative {
            assumptions.push(format!(
                "scenario '{}' uses speculative/transparent default assumptions (not a calibrated win-probability model)",
                scenario.label
            ));
        }
        assumptions.extend(scenario.assumptions.clone());

        // Loss bonus update for current round from the cloned history state.
        let mut tracker_now = tracker.clone();
        let update = tracker_now.record_round_with(&self.rules, from_round, winner);
        let target_loss_paid = if !target_won {
            if target_side == Side::CT {
                update.ct_loss_paid
            } else {
                update.t_loss_paid
            }
        } else {
            None
        }
        .unwrap_or_else(|| tracker.preview_loss_paid_with(&self.rules, target_side, from_round));

        // Build slot states from subject estimate.
        let (mut slots, team_synthetic, _original_player_keys) =
            self.slots_from_estimate(&resolved, estimate, common_unknowns);
        if slots.is_empty() {
            return Err(StrategyError::Failed(
                "no numeric state available from estimate".to_string(),
            ));
        }
        let slot_count = slots.len();
        let kill_facts = self.kill_facts(
            target_side,
            opponent_side,
            winner,
            objective,
            bomb_category(planted, defused, exploded),
            current,
            &slots,
            &mut assumptions,
        );

        // Late-spend behavior.
        let late_prob = self.behavior.late_spend_probability.clamp(0.0, 1.0);
        let late_quantiles = &self.behavior.late_spend_quantiles;
        let late_mean = if late_quantiles.is_empty() {
            0.0
        } else {
            late_prob * late_quantiles.iter().sum::<f64>() / late_quantiles.len() as f64
        };
        let late_max = late_quantiles
            .iter()
            .copied()
            .fold(0.0_f64, f64::max)
            .max(0.0);
        if late_max > 0.0 {
            assumptions.push(
                "late (post-freeze) purchases modeled as bounded/expected noise from calibrated behavior"
                    .to_string(),
            );
        }

        // Per-slot round-end state.
        let bonus_planter = if target_side == Side::T && planted {
            Some(self.rules.planter_bonus as f64)
        } else {
            None
        };
        let bonus_defuser = if target_side == Side::CT && target_won && defused {
            Some(self.rules.defuser_bonus as f64)
        } else {
            None
        };
        let t_defused_bonus = if target_side == Side::T && planted && defused && !target_won {
            Some(self.rules.t_defused_bonus as f64)
        } else {
            None
        };
        let ct_team_bonus = if target_side == Side::CT {
            Some(self.rules.ct_team_kill_bonus_per_death as f64)
        } else {
            None
        };
        let timeout_zero =
            !target_won && target_side == Side::T && !planted && winner == Side::CT && !objective;
        if timeout_zero {
            assumptions.push(
                "T loses without plant on CT win: alive T modeled with timeout-zero round-end income; dead T keep loss bonus"
                    .to_string(),
            );
        }
        if bonus_planter.is_some() || bonus_defuser.is_some() {
            assumptions.push(
                "individual planter/defuser identity not observed: team total exact, per-player allocation distributed evenly as explicit assumption"
                    .to_string(),
            );
        }
        if kill_facts.observed {
            assumptions.push(
                "killfeed/round kill observations used for deaths, kill awards and timeout-zero state"
                    .to_string(),
            );
        } else {
            assumptions.push(
                "no killfeed observed: target/opponent deaths and kill awards sampled/estimated from calibrated outcome-conditioned behavior priors"
                    .to_string(),
            );
            unknowns.push(EstimationUnknown {
                path: format!("forecast.round{from_round}.deathsAndKillAwards"),
                reason: "killfeed/KDA deaths and individual kill awards unavailable".to_string(),
                hint: Some("Capture killfeed/vision observations or scoreboard deltas".to_string()),
            });
        }

        let mut round_end_cash_slots = Vec::with_capacity(slot_count);
        let mut carry_equip_slots = Vec::with_capacity(slot_count);
        let mut survival_slots = Vec::with_capacity(slot_count);
        let mut pre_buy_total;
        let post_buy_total;
        let spent_total;
        let equip_total;

        // Compute per-slot end cash / carry.
        let win_reward = if target_won {
            if objective {
                self.rules.win_reward_objective as f64
            } else {
                self.rules.win_reward_elimination as f64
            }
        } else {
            0.0
        };
        let kill_award_mean = if self.behavior.kda_kill_award_mean > 0.0 {
            self.behavior.kda_kill_award_mean
        } else {
            self.behavior.unknown_weapon_award_mean
        };
        let kill_award_max = self
            .behavior
            .kill_award_distribution
            .iter()
            .map(|value| value.value)
            .fold(
                kill_award_mean.max(self.behavior.unknown_weapon_award_mean),
                f64::max,
            )
            .max(0.0);
        let team_deaths_target = kill_facts.target_deaths_point.max(0.0);
        for slot in slots.iter_mut() {
            let key_norm = normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()));
            let dead_known = key_norm
                .as_ref()
                .map(|key| kill_facts.target_death_keys.contains(key))
                .unwrap_or(false);
            let alive_probability = if kill_facts.observed {
                if dead_known {
                    0.0
                } else if kill_facts.target_deaths_unmatched > 0.0 && !slot.identified {
                    (1.0 - (kill_facts.target_deaths_unmatched / slot_count as f64)).clamp(0.0, 1.0)
                } else {
                    1.0
                }
            } else {
                (1.0 - team_deaths_target / slot_count as f64).clamp(0.0, 1.0)
            };
            let dead_probability = (1.0 - alive_probability).clamp(0.0, 1.0);

            let post_after_late = slot
                .post_buy
                .sub(Band::new(late_mean, 0.0, late_max))
                .clamp(0.0, self.rules.money_cap as f64);

            // Round-end income per slot.
            let mut income_point = 0.0;
            let mut income_low = 0.0;
            let mut income_high = 0.0;
            if target_won {
                income_point += win_reward;
                income_low += win_reward;
                income_high += win_reward;
            } else if timeout_zero {
                income_point += target_loss_paid as f64 * dead_probability;
                income_low += 0.0;
                income_high += target_loss_paid as f64;
            } else {
                let loss = target_loss_paid as f64;
                income_point += loss;
                income_low += loss;
                income_high += loss;
                if let Some(bonus) = t_defused_bonus {
                    income_point += bonus;
                    income_low += bonus;
                    income_high += bonus;
                }
                if let Some(per_death) = ct_team_bonus {
                    let t_deaths_pt = kill_facts.t_deaths_point.max(0.0);
                    let t_deaths_lo = kill_facts.t_deaths_low.max(0.0);
                    let t_deaths_hi = kill_facts.t_deaths_high.max(0.0);
                    income_point += per_death * t_deaths_pt;
                    income_low += per_death
                        * (if kill_facts.observed {
                            t_deaths_lo
                        } else {
                            0.0
                        });
                    income_high += per_death * t_deaths_hi.max(t_deaths_pt);
                }
            }
            if let Some(bonus) = bonus_planter {
                income_point += bonus / slot_count as f64;
                income_low += bonus / slot_count as f64;
                income_high += bonus / slot_count as f64;
            }
            if let Some(bonus) = bonus_defuser {
                income_point += bonus / slot_count as f64;
                income_low += bonus / slot_count as f64;
                income_high += bonus / slot_count as f64;
            }
            // Kill awards per slot.
            let awards = if kill_facts.observed {
                key_norm
                    .as_ref()
                    .and_then(|key| kill_facts.awards_by_key.get(key))
                    .copied()
                    .unwrap_or(0.0)
                    + if slot_count > 0 {
                        kill_facts.awards_unknown_pool / slot_count as f64
                    } else {
                        0.0
                    }
            } else {
                kill_facts.awards_team_point / slot_count as f64
            };
            income_point += awards;
            if kill_facts.observed {
                income_low += awards;
                income_high += awards;
            } else {
                let max_opp_deaths = kill_facts.opponent_deaths_high.max(1.0);
                let per_slot_max = max_opp_deaths * kill_award_max / slot_count as f64;
                income_low += 0.0;
                income_high += per_slot_max.max(awards);
            }
            let income_band = Band::new(income_point, income_low, income_high);
            let end_cash = post_after_late
                .add(income_band)
                .clamp(0.0, self.rules.money_cap as f64);
            let carry_factor = alive_probability.clamp(0.0, 1.0);
            let carry_equip = if carry_factor <= 0.0 {
                Band::exact(0.0)
            } else if carry_factor >= 1.0 {
                slot.equip.clamp(0.0, 8500.0)
            } else {
                Band::new(
                    slot.equip.point * carry_factor,
                    slot.equip.low * carry_factor,
                    slot.equip.high * carry_factor,
                )
                .clamp(0.0, 8500.0)
            };
            // Next round pre-buy: half-start resets exact; otherwise end cash.
            let next_pre_buy = if let Some(start) = next_start_money {
                Band::exact(start as f64)
            } else {
                end_cash
            };
            round_end_cash_slots.push(end_cash);
            carry_equip_slots.push(carry_equip);
            survival_slots.push(alive_probability);
            slot.pre_buy = next_pre_buy;
            slot.post_buy = Band::unknown();
            slot.spent = Band::unknown();
            slot.equip = carry_equip;
        }
        let round_end_cash_total = sum_bands(&round_end_cash_slots);
        pre_buy_total = sum_bands(&slots.iter().map(|slot| slot.pre_buy).collect::<Vec<_>>());

        // Next-round purchase/equipment/tag forecast unless half-start (still
        // computed from static prior) or include_next_buy false.
        let mut next_tag_dist = [0.25; 4];
        let mut next_tag_basis = EstimateBasis::CalibratedPrior;
        let mut next_buy_assumptions = Vec::new();
        let mut next_buy_unknowns = Vec::new();
        if options.include_next_buy {
            let next_start = next_start_money;
            if let Some(start) = next_start {
                // Half start: pre-buy exact, purchases from static calibrated bucket.
                let bucket_stats = self.behavior.static_bucket(target_side, &next_bucket);
                let start_total = start as f64 * slot_count as f64;
                pre_buy_total = Band::exact(start_total);
                for slot in &mut slots {
                    slot.pre_buy = Band::exact(start as f64);
                }
                let (spent_b, post_b, equip_b, tag_probs) = match bucket_stats {
                    Some(stats) => {
                        let n = slot_count as f64;
                        let spent_mean = stats.spent_mean.max(0.0).min(start_total);
                        let spent_lo = stats.spent_p10.min(spent_mean).max(0.0);
                        let spent_hi = stats.spent_p90.max(spent_mean).min(start_total);
                        let spent = Band::new(spent_mean, spent_lo, spent_hi);
                        let post_mean = stats.post_mean.clamp(0.0, start_total);
                        let post_lo = stats.post_p10.min(post_mean).clamp(0.0, start_total);
                        let post_hi = stats.post_p90.max(post_mean).clamp(0.0, start_total);
                        let post = Band::new(post_mean, post_lo, post_hi);
                        let equip_mean = stats.equip_mean.max(0.0);
                        let equip = Band::new(
                            equip_mean,
                            stats.equip_p10.min(equip_mean).max(0.0),
                            stats.equip_p90.max(equip_mean),
                        );
                        let _ = n;
                        (spent, post, equip, stats.buy_tag)
                    }
                    None => {
                        let spent = Band::new(start_total * 0.6, 0.0, start_total);
                        let post = Band::new(start_total * 0.4, 0.0, start_total);
                        let equip = Band::new(start_total * 0.7, 0.0, 8500.0 * slot_count as f64);
                        (spent, post, equip, [0.25; 4])
                    }
                };
                spent_total = spent_b;
                post_buy_total = post_b;
                equip_total = equip_b;
                next_tag_dist = tag_probs;
                next_tag_basis = EstimateBasis::CalibratedPrior;
                next_buy_assumptions.push(
                    "next round is a half start: pre-buy cash reset is deterministic rules; next-round purchases/equipment/buy tag from calibrated static bucket prior"
                        .to_string(),
                );
                if let Some(overlay) = &self.overlay {
                    let (blended, weight) =
                        overlay.blend_tag_distribution(target_side, &next_bucket, next_tag_dist);
                    if weight > 0.0 {
                        next_tag_dist = blended;
                        next_buy_assumptions.push(format!(
                            "online behavior overlay blended buy-tag distribution (weight {weight:.2})"
                        ));
                    }
                }
            } else {
                let (spent, post, equip, tags) = self.forecast_next_buy(
                    target_side,
                    opponent_side,
                    next_round,
                    &next_bucket,
                    &winner,
                    &tracker_now,
                    &slots,
                    &carry_equip_slots,
                    &survival_slots,
                    &kill_facts,
                    current,
                    &mut next_buy_assumptions,
                    &mut next_buy_unknowns,
                );
                spent_total = spent;
                post_buy_total = post;
                equip_total = equip;
                next_tag_dist = tags;
                next_tag_basis = EstimateBasis::CalibratedPrior;
            }
        } else {
            post_buy_total = Band::unknown();
            spent_total = Band::unknown();
            equip_total = Band::unknown();
        }

        // Build metrics map.
        let mut metrics = BTreeMap::new();
        let metric_note = if next_round_half_start(self.rules.is_half_start(next_round)) {
            "half-start reset exact"
        } else {
            "rule recurrence from current state + calibrated hidden purchases"
        };
        metrics.insert(
            METRIC_NEXT_ROUND_PRE_BUY_MONEY.to_string(),
            band_to_numeric(
                pre_buy_total,
                if next_start_money.is_some() {
                    Source::Rules
                } else {
                    Source::Inferred
                },
                if next_start_money.is_some() {
                    Confidence::High
                } else {
                    Confidence::Low
                },
                if next_start_money.is_some() {
                    EstimateBasis::DeterministicRules
                } else {
                    EstimateBasis::CalibratedPrior
                },
                vec![format!(
                    "forecast next-round pre-buy cash ({metric_note} + scenario '{}')",
                    scenario.label
                )],
            ),
        );
        metrics.insert(
            METRIC_NEXT_PRE_BUY_MONEY.to_string(),
            metrics
                .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
                .unwrap()
                .clone(),
        );
        metrics.insert(
            METRIC_ROUND_END_CASH.to_string(),
            band_to_numeric(
                round_end_cash_total,
                Source::Inferred,
                Confidence::Low,
                if scenario.basis == EstimateBasis::DirectObservation
                    && kill_facts.observed
                    && kill_facts.all_deaths_known
                {
                    EstimateBasis::DirectObservation
                } else {
                    EstimateBasis::CalibratedPrior
                },
                vec![format!(
                    "current round-end cash recurrence under scenario '{}' (exact rules conditioned on scenario outcome)",
                    scenario.label
                )],
            ),
        );
        if options.include_next_buy {
            metrics.insert(
                METRIC_NEXT_ROUND_POST_BUY_MONEY.to_string(),
                band_to_numeric(
                    post_buy_total,
                    Source::Inferred,
                    Confidence::Low,
                    next_tag_basis,
                    vec!["forecast next-round post-buy cash = pre-buy minus calibrated expected spend".to_string()],
                ),
            );
            metrics.insert(
                METRIC_NEXT_ROUND_SPENT.to_string(),
                band_to_numeric(
                    spent_total,
                    Source::Inferred,
                    Confidence::Low,
                    next_tag_basis,
                    vec!["forecast next-round spend from calibrated behavior prior conditoned on next pre-buy/carry".to_string()],
                ),
            );
            metrics.insert(
                METRIC_NEXT_ROUND_EQUIP_VALUE.to_string(),
                band_to_numeric(
                    equip_total,
                    Source::Inferred,
                    Confidence::Low,
                    next_tag_basis,
                    vec![
                        "forecast next-round equipment value from calibrated carry/purchase prior"
                            .to_string(),
                    ],
                ),
            );
        }

        // Tags.
        let mut tags = BTreeMap::new();
        let team_tag_key = if is_team {
            TAG_TEAM_BUY
        } else {
            TAG_PLAYER_BUY
        };
        if options.include_next_buy {
            tags.insert(
                team_tag_key.to_string(),
                CategoricalEstimate::from_weights(
                    [
                        ("full", next_tag_dist[0]),
                        ("half", next_tag_dist[1]),
                        ("force", next_tag_dist[2]),
                        ("eco", next_tag_dist[3]),
                    ],
                    Source::Inferred,
                    Confidence::Low,
                    next_tag_basis,
                )
                .with_assumption(format!(
                    "next-round structural buy tag forecast under scenario '{}'",
                    scenario.label
                )),
            );
        }

        // Per-player breakdown for team subjects (only when source estimate
        // had roster players or resolved subject is a player).
        let mut branch_players = Vec::new();
        if is_team && !estimate.players.is_empty() && !team_synthetic {
            let next_equip_share = if slot_count > 0 {
                equip_total.point / slot_count as f64
            } else {
                0.0
            };
            let next_spent_share = if slot_count > 0 {
                spent_total.point / slot_count as f64
            } else {
                0.0
            };
            let next_post_share = if slot_count > 0 {
                post_buy_total.point / slot_count as f64
            } else {
                0.0
            };
            let w = (slot_count as f64).max(1.0);
            for (idx, slot) in slots.iter().enumerate() {
                let Some(orig) = estimate.players.get(idx) else {
                    continue;
                };
                let pre_band = slot.pre_buy;
                let carry = if next_start_money.is_some() {
                    Band::exact(0.0)
                } else {
                    carry_equip_slots
                        .get(idx)
                        .copied()
                        .unwrap_or(Band::exact(0.0))
                };
                let equip_band = Band::new(
                    next_equip_share,
                    carry.low,
                    carry.high.max(next_equip_share * 1.5).max(next_equip_share),
                );
                let spent_band =
                    Band::new(next_spent_share, 0.0, pre_band.high.max(next_spent_share));
                let post_band = pre_band
                    .sub(spent_band)
                    .clamp(0.0, self.rules.money_cap as f64);
                let mut player_metrics = BTreeMap::new();
                player_metrics.insert(
                    METRIC_NEXT_ROUND_PRE_BUY_MONEY.to_string(),
                    band_to_numeric(
                        pre_band,
                        if next_start_money.is_some() {
                            Source::Rules
                        } else {
                            Source::Inferred
                        },
                        Confidence::Low,
                        if next_start_money.is_some() {
                            EstimateBasis::DeterministicRules
                        } else {
                            EstimateBasis::CalibratedPrior
                        },
                        vec![format!(
                            "per-player forecast share from team scenario '{}'",
                            scenario.label
                        )],
                    ),
                );
                if options.include_next_buy {
                    player_metrics.insert(
                        METRIC_NEXT_ROUND_POST_BUY_MONEY.to_string(),
                        band_to_numeric(
                            post_band,
                            Source::Inferred,
                            Confidence::Low,
                            next_tag_basis,
                            vec!["per-player post-buy forecast share".to_string()],
                        ),
                    );
                    player_metrics.insert(
                        METRIC_NEXT_ROUND_SPENT.to_string(),
                        band_to_numeric(
                            spent_band,
                            Source::Inferred,
                            Confidence::Low,
                            next_tag_basis,
                            vec!["per-player spend forecast share".to_string()],
                        ),
                    );
                    player_metrics.insert(
                        METRIC_NEXT_ROUND_EQUIP_VALUE.to_string(),
                        band_to_numeric(
                            equip_band,
                            Source::Inferred,
                            Confidence::Low,
                            next_tag_basis,
                            vec!["per-player equipment jump share".to_string()],
                        ),
                    );
                }
                let equip_point = mid_or_point(equip_band);
                let player_tag = self.behavior.player_tag_for_equip(equip_point);
                let mut player_tags = BTreeMap::new();
                if options.include_next_buy {
                    player_tags.insert(
                        TAG_PLAYER_BUY.to_string(),
                        CategoricalEstimate::buy_tag(player_tag, 0.8).with_assumption(
                            "derived from forecast next-round equipment value threshold",
                        ),
                    );
                }
                let _ = (next_post_share, w, orig);
                branch_players.push(PlayerEconomyEstimate {
                    player_id: slot.key.clone(),
                    name: slot.name.clone(),
                    side: target_side,
                    slot: orig.slot,
                    identified: slot.identified,
                    metrics: player_metrics,
                    tags: player_tags,
                    source: Source::Inferred,
                    confidence: Confidence::Low,
                    basis: if next_start_money.is_some() {
                        EstimateBasis::DeterministicRules
                    } else {
                        next_tag_basis
                    },
                    assumptions: vec![format!(
                        "forecast branch '{}' per-player allocation uses model state/shares",
                        scenario.label
                    )],
                    unknowns: Vec::new(),
                });
            }
        }
        if is_team && team_synthetic {
            unknowns.push(EstimationUnknown {
                path: format!("forecast.round{next_round}.players"),
                reason: "per-player forecast omitted: roster/player states unavailable; team-level forecast aggregate only".to_string(),
                hint: Some("Resolve roster via scoreboard/killfeed or manual player rows".to_string()),
            });
            assumptions.push(
                "team-level forecast distributes state evenly across 5 anonymous slots and applies per-player cash cap before summing"
                    .to_string(),
            );
        }
        if next_start_money.is_none() && !options.include_next_buy {
            assumptions
                .push("next-round purchase/equipment/tag forecast disabled by options".to_string());
        }

        assumptions.extend(next_buy_assumptions);
        unknowns.extend(next_buy_unknowns);
        for assumption in &assumptions {
            if !common_assumptions
                .iter()
                .any(|existing| existing == assumption)
            {
                // Avoid multiplying path-specific scenario notes across a
                // multi-round branch tree at the top-level; each branch keeps
                // its own full assumption list.
                if assumption.starts_with("scenario '") && assumption.contains('>') {
                    continue;
                }
                common_assumptions.push(assumption.clone());
            }
        }
        for unknown in &unknowns {
            if !common_unknowns
                .iter()
                .any(|existing| existing.path == unknown.path && existing.reason == unknown.reason)
            {
                common_unknowns.push(unknown.clone());
            }
        }

        let mut branch_basis = scenario.basis;
        for metric in metrics.values() {
            branch_basis = branch_basis.combine(metric.basis);
        }
        for tag in tags.values() {
            branch_basis = branch_basis.combine(tag.basis);
        }
        if kill_facts.observed {
            branch_basis = branch_basis.combine(EstimateBasis::DirectObservation);
        } else if !kill_facts.observed && scenario.basis != EstimateBasis::Speculative {
            branch_basis = branch_basis.combine(EstimateBasis::CalibratedPrior);
        }
        let source = if branch_basis == EstimateBasis::DeterministicRules {
            Source::Rules
        } else if branch_basis == EstimateBasis::DirectObservation {
            Source::Gsi
        } else if branch_basis == EstimateBasis::Unknown {
            Source::Unknown
        } else {
            Source::Inferred
        };
        let confidence = if branch_basis == EstimateBasis::DeterministicRules {
            Confidence::High
        } else if branch_basis == EstimateBasis::DirectObservation {
            Confidence::Medium
        } else if branch_basis == EstimateBasis::Unknown {
            Confidence::Unknown
        } else {
            Confidence::Low
        };

        Ok(ForecastBranch {
            scenario: scenario.clone(),
            target_round,
            metrics,
            tags,
            players: branch_players,
            source,
            confidence,
            basis: branch_basis,
            assumptions,
            unknowns,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn slots_from_estimate(
        &self,
        resolved: &ResolvedSubject,
        estimate: &EconomyEstimate,
        unknowns: &mut Vec<EstimationUnknown>,
    ) -> (Vec<SlotState>, bool, Vec<String>) {
        let mut slots = Vec::new();
        let mut original_keys = Vec::new();
        if let ResolvedSubject::Player {
            side,
            player_id,
            name,
            slot,
        } = resolved
        {
            let pre = estimate
                .metric(METRIC_PRE_BUY_MONEY)
                .map(Band::from_numeric)
                .unwrap_or(Band::unknown());
            let post = estimate
                .metric(METRIC_POST_BUY_MONEY)
                .map(Band::from_numeric)
                .unwrap_or(Band::unknown());
            let spent = estimate
                .metric(METRIC_SPENT)
                .map(Band::from_numeric)
                .unwrap_or(Band::unknown());
            let equip = estimate
                .metric(METRIC_EQUIP_VALUE)
                .map(Band::from_numeric)
                .unwrap_or(Band::unknown());
            slots.push(SlotState {
                key: player_id.clone(),
                name: name.clone(),
                identified: player_id.is_some() || name.is_some(),
                pre_buy: pre,
                post_buy: post,
                spent,
                equip,
            });
            if !post.known || !equip.known {
                unknowns.push(EstimationUnknown {
                    path: format!(
                        "forecast.{side:?}.{}.state",
                        name.clone().unwrap_or_default()
                    ),
                    reason: "current player post-buy/equipment estimate unavailable".to_string(),
                    hint: Some("Provide a resolved estimate with numeric metrics".to_string()),
                });
            }
            let _ = slot;
            return (slots, false, original_keys);
        }
        // Team-level totals from the estimate.
        let team_pre = estimate
            .metric(METRIC_PRE_BUY_MONEY)
            .map(Band::from_numeric)
            .unwrap_or(Band::unknown());
        let team_post = estimate
            .metric(METRIC_POST_BUY_MONEY)
            .map(Band::from_numeric)
            .unwrap_or(Band::unknown());
        let team_spent = estimate
            .metric(METRIC_SPENT)
            .map(Band::from_numeric)
            .unwrap_or(Band::unknown());
        let team_equip = estimate
            .metric(METRIC_EQUIP_VALUE)
            .map(Band::from_numeric)
            .unwrap_or(Band::unknown());
        if !estimate.players.is_empty() {
            let mut known_slots = Vec::new();
            let mut sums = [Band::exact(0.0); 4];
            for player in estimate.players.iter().take(5) {
                let pre = player
                    .metric(METRIC_PRE_BUY_MONEY)
                    .map(Band::from_numeric)
                    .unwrap_or(Band::unknown());
                let post = player
                    .metric(METRIC_POST_BUY_MONEY)
                    .map(Band::from_numeric)
                    .unwrap_or(Band::unknown());
                let spent = player
                    .metric(METRIC_SPENT)
                    .map(Band::from_numeric)
                    .unwrap_or(Band::unknown());
                let equip = player
                    .metric(METRIC_EQUIP_VALUE)
                    .map(Band::from_numeric)
                    .unwrap_or(Band::unknown());
                if let Some(key) = player.player_id.clone().or_else(|| player.name.clone()) {
                    original_keys.push(key);
                }
                if pre.known {
                    sums[0] = sums[0].add(pre);
                }
                if post.known {
                    sums[1] = sums[1].add(post);
                }
                if spent.known {
                    sums[2] = sums[2].add(spent);
                }
                if equip.known {
                    sums[3] = sums[3].add(equip);
                }
                known_slots.push(SlotState {
                    key: player.player_id.clone(),
                    name: player.name.clone(),
                    identified: player.identified,
                    pre_buy: pre,
                    post_buy: post,
                    spent,
                    equip,
                });
            }
            let remaining = 5usize.saturating_sub(known_slots.len());
            if remaining > 0 {
                let residual = |team: Band, known: Band| -> Band {
                    if !team.known || !known.known {
                        return Band::unknown();
                    }
                    let rem = team.sub(known).scale(1.0 / remaining as f64);
                    Band::new(rem.point.max(0.0), rem.low.max(0.0), rem.high.max(0.0))
                };
                let pre_anon = residual(team_pre, sums[0]);
                let post_anon = residual(team_post, sums[1]);
                let spent_anon = residual(team_spent, sums[2]);
                let equip_anon = residual(team_equip, sums[3]);
                for _ in 0..remaining {
                    known_slots.push(SlotState {
                        key: None,
                        name: None,
                        identified: false,
                        pre_buy: pre_anon,
                        post_buy: post_anon,
                        spent: spent_anon,
                        equip: equip_anon,
                    });
                }
            }
            if !team_post.known || !team_equip.known {
                unknowns.push(EstimationUnknown {
                    path: format!("forecast.round{}.teamState", estimate.round),
                    reason: "current team post-buy/equipment estimate unavailable".to_string(),
                    hint: Some("Provide a resolved team estimate with numeric metrics".to_string()),
                });
            }
            return (known_slots, false, original_keys);
        }
        // Team-level estimate with no roster: synthesize 5 anonymous slots.
        let pre_team = team_pre;
        let post_team = team_post;
        let spent_team = team_spent;
        let equip_team = team_equip;
        if !post_team.known || !equip_team.known {
            unknowns.push(EstimationUnknown {
                path: format!("forecast.round{}.teamState", estimate.round),
                reason: "current team post-buy/equipment estimate unavailable".to_string(),
                hint: Some("Provide a resolved team estimate with numeric metrics".to_string()),
            });
        }
        for _ in 0..5 {
            slots.push(SlotState {
                key: None,
                name: None,
                identified: false,
                pre_buy: pre_team.scale(0.2),
                post_buy: post_team.scale(0.2),
                spent: spent_team.scale(0.2),
                equip: equip_team.scale(0.2),
            });
        }
        (slots, true, original_keys)
    }

    #[allow(clippy::too_many_arguments)]
    fn kill_facts(
        &self,
        target_side: Side,
        opponent_side: Side,
        winner: Side,
        objective: bool,
        bomb_category: &str,
        current: &RoundObservationSnapshot,
        slots: &[SlotState],
        assumptions: &mut Vec<String>,
    ) -> KillFacts {
        let kills: &[KillObservation] = &current.kills;
        if !kills.is_empty() {
            let mut facts = KillFacts {
                observed: true,
                all_deaths_known: true,
                ..Default::default()
            };
            let mut target_deaths: BTreeSet<String> = BTreeSet::new();
            let mut opponent_deaths: BTreeSet<String> = BTreeSet::new();
            let mut t_deaths: BTreeSet<String> = BTreeSet::new();
            let mut victim_sides: BTreeMap<String, Side> = BTreeMap::new();
            // Seed victim sides from roster/player records.
            for entry in &current.roster {
                if let (Some(key), Some(side)) = (
                    normalize_identity_key(entry.player_id.as_deref().or(entry.name.as_deref())),
                    entry.side,
                ) {
                    victim_sides.insert(key, side);
                }
            }
            for player in &current.players {
                if let (Some(key), Some(side)) = (
                    normalize_identity_key(player.player_id.as_deref().or(player.name.as_deref())),
                    player.side,
                ) {
                    victim_sides.insert(key, side);
                }
            }
            for slot in slots {
                if let (Some(key), Some(_)) = (
                    normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref())),
                    Some(target_side),
                ) {
                    victim_sides.entry(key).or_insert(target_side);
                }
            }
            for kill in kills {
                let victim_key = normalize_identity_key(
                    kill.victim_id.as_deref().or(kill.victim_name.as_deref()),
                );
                let attacker_key = normalize_identity_key(
                    kill.attacker_id
                        .as_deref()
                        .or(kill.attacker_name.as_deref()),
                );
                let victim_side = kill.victim_side.or_else(|| {
                    victim_key
                        .as_ref()
                        .and_then(|key| victim_sides.get(key).copied())
                });
                let attacker_side = kill.attacker_side.or_else(|| {
                    attacker_key
                        .as_ref()
                        .and_then(|key| victim_sides.get(key).copied())
                });
                if let Some(key) = &victim_key {
                    if let Some(side) = victim_side {
                        victim_sides.insert(key.clone(), side);
                        if side == target_side {
                            target_deaths.insert(key.clone());
                        } else if side == opponent_side {
                            opponent_deaths.insert(key.clone());
                        }
                        if side == Side::T {
                            t_deaths.insert(key.clone());
                        }
                    } else {
                        facts.all_deaths_known = false;
                        if kill.victim_side.is_none() {
                            // Fall back to side of target if key matches a slot.
                            if slots.iter().any(|slot| {
                                normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()))
                                    .as_deref()
                                    == Some(key.as_str())
                            }) {
                                target_deaths.insert(key.clone());
                            } else {
                                opponent_deaths.insert(key.clone());
                            }
                        }
                    }
                } else {
                    facts.all_deaths_known = false;
                }
                let is_teamkill = kill.teamkill.unwrap_or(false)
                    || (attacker_side.is_some()
                        && victim_side.is_some()
                        && attacker_side == victim_side);
                let is_suicide = kill.suicide.unwrap_or(false);
                if is_suicide || attacker_key.is_none() {
                    continue;
                }
                let attacker_is_target = attacker_side == Some(target_side)
                    || (attacker_side.is_none()
                        && attacker_key.as_ref().is_some_and(|key| {
                            slots.iter().any(|slot| {
                                normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()))
                                    .as_deref()
                                    == Some(key.as_str())
                            })
                        }));
                if !attacker_is_target {
                    continue;
                }
                let award = if is_teamkill {
                    self.rules.teamkill_penalty as f64
                } else if let Some(weapon) = kill.weapon.as_deref() {
                    let value = self.rules.kill_award(weapon, false);
                    if value == 0
                        && !matches!(
                            crate::rules::canonical_weapon_key(weapon).as_str(),
                            "world" | "planted_c4" | "c4" | ""
                        )
                    {
                        self.behavior.unknown_weapon_award_mean
                    } else {
                        value as f64
                    }
                } else {
                    self.behavior.unknown_weapon_award_mean
                };
                if let Some(key) = attacker_key {
                    if slots.iter().any(|slot| {
                        normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()))
                            .as_deref()
                            == Some(key.as_str())
                    }) {
                        *facts.awards_by_key.entry(key).or_insert(0.0) += award;
                    } else {
                        facts.awards_unknown_pool += award;
                    }
                } else {
                    facts.awards_unknown_pool += award;
                }
                facts.awards_team_point += award;
            }
            facts.target_death_keys = target_deaths.clone();
            facts.target_deaths_point = target_deaths.len() as f64;
            facts.target_deaths_low = facts.target_deaths_point;
            facts.target_deaths_high = facts.target_deaths_point;
            facts.opponent_deaths_point = opponent_deaths.len() as f64;
            facts.opponent_deaths_low = facts.opponent_deaths_point;
            facts.opponent_deaths_high = facts.opponent_deaths_point;
            facts.t_deaths_point = t_deaths.len() as f64;
            facts.t_deaths_low = facts.t_deaths_point;
            facts.t_deaths_high = facts.t_deaths_point;
            // If killfeed misses deaths on target side for timeout-zero etc
            // we mark partial and leave potential deaths unassigned.
            if facts.target_deaths_point > 5.0 || facts.opponent_deaths_point > 5.0 {
                facts.all_deaths_known = false;
                assumptions.push(
                    "killfeed observed more than 5 deaths on one side; duplicate/noisy rows limited to behavior priors"
                        .to_string(),
                );
            }
            return facts;
        }
        // No kills observed: use calibrated outcome-conditioned death patterns.
        let patterns = self
            .behavior
            .death_patterns(
                target_side,
                target_won_for(winner, target_side),
                bomb_category,
            )
            .map(|p| p.to_vec())
            .unwrap_or_else(|| {
                self.behavior
                    .death_patterns_fallback(target_side, target_won_for(winner, target_side))
            });
        let total: f64 = patterns.iter().map(|p| p.weight.max(0.0)).sum();
        let mut enemy_pt = 0.0;
        let mut local_pt = 0.0;
        let mut enemy_lo = f64::INFINITY;
        let mut enemy_hi = f64::NEG_INFINITY;
        let mut local_lo = f64::INFINITY;
        let mut local_hi = f64::NEG_INFINITY;
        if total > 0.0 {
            for pattern in &patterns {
                let w = pattern.weight.max(0.0) / total;
                let e = pattern.enemy_deaths as f64;
                let l = pattern.local_deaths as f64;
                enemy_pt += e * w;
                local_pt += l * w;
                enemy_lo = enemy_lo.min(e);
                enemy_hi = enemy_hi.max(e);
                local_lo = local_lo.min(l);
                local_hi = local_hi.max(l);
            }
        } else {
            enemy_lo = 0.0;
            enemy_hi = 5.0;
            local_lo = 0.0;
            local_hi = 5.0;
        }
        let _ = objective;
        let target_deaths_point = enemy_pt.clamp(0.0, 5.0);
        let opponent_deaths_point = local_pt.clamp(0.0, 5.0);
        let t_deaths_point = if target_side == Side::T {
            target_deaths_point
        } else {
            opponent_deaths_point
        };
        let t_deaths_low = if target_side == Side::T {
            enemy_lo
        } else {
            local_lo
        };
        let t_deaths_high = if target_side == Side::T {
            enemy_hi
        } else {
            local_hi
        };
        let kill_award_mean = if self.behavior.kda_kill_award_mean > 0.0 {
            self.behavior.kda_kill_award_mean
        } else {
            self.behavior.unknown_weapon_award_mean
        };
        KillFacts {
            observed: false,
            all_deaths_known: false,
            target_deaths_point,
            target_deaths_low: enemy_lo,
            target_deaths_high: enemy_hi,
            opponent_deaths_point,
            opponent_deaths_low: local_lo,
            opponent_deaths_high: local_hi,
            t_deaths_point,
            t_deaths_low,
            t_deaths_high,
            target_death_keys: BTreeSet::new(),
            target_deaths_unmatched: 0.0,
            awards_by_key: BTreeMap::new(),
            awards_unknown_pool: 0.0,
            awards_team_point: opponent_deaths_point * kill_award_mean,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn forecast_next_buy(
        &self,
        target_side: Side,
        opponent_side: Side,
        next_round: u32,
        bucket: &str,
        winner: &Side,
        _tracker: &LossBonusTracker,
        slots: &[SlotState],
        carry_equip: &[Band],
        survival: &[f64],
        kill_facts: &KillFacts,
        current: &RoundObservationSnapshot,
        assumptions: &mut Vec<String>,
        unknowns: &mut Vec<EstimationUnknown>,
    ) -> (Band, Band, Band, [f64; 4]) {
        let slot_count = slots.len().max(1);
        let pre_sum = sum_bands(&slots.iter().map(|slot| slot.pre_buy).collect::<Vec<_>>());
        let alive_count: f64 = survival.iter().map(|value| value.clamp(0.0, 1.0)).sum();
        let carried_sum = sum_bands(carry_equip);
        let carried_ge3500 = carry_equip
            .iter()
            .enumerate()
            .filter(|(idx, band)| {
                band.known
                    && band.point >= 3500.0
                    && survival.get(*idx).copied().unwrap_or(1.0) >= 0.5
            })
            .count() as f64;
        // Post-current score/streak for policy context from absolute public state.
        let (score_diff, loss_streak) = {
            let public = current.public.as_ref();
            let mut ct = public.and_then(|p| p.score_ct).unwrap_or(0) as f64;
            let mut t = public.and_then(|p| p.score_t).unwrap_or(0) as f64;
            let mut ct_streak = public.and_then(|p| p.loss_streak_ct).unwrap_or(0) as f64;
            let mut t_streak = public.and_then(|p| p.loss_streak_t).unwrap_or(0) as f64;
            match winner {
                Side::CT => {
                    ct += 1.0;
                    ct_streak = 0.0;
                    t_streak += 1.0;
                }
                Side::T => {
                    t += 1.0;
                    t_streak = 0.0;
                    ct_streak += 1.0;
                }
            }
            let (target_score, opp_score, target_streak) = if target_side == Side::CT {
                (ct, t, ct_streak)
            } else {
                (t, ct, t_streak)
            };
            (target_score - opp_score, target_streak)
        };
        let policy_features = vec![
            if target_side == Side::T { 1.0 } else { 0.0 },
            if bucket == "pistol" { 1.0 } else { 0.0 },
            if bucket == "early" { 1.0 } else { 0.0 },
            if bucket == "late" { 1.0 } else { 0.0 },
            if bucket == "ot" { 1.0 } else { 0.0 },
            pre_sum.point.max(0.0),
            alive_count,
            carried_sum.point.max(0.0),
            carried_ge3500,
            loss_streak,
            score_diff,
            next_round as f64,
        ];
        let mut tag_probs = self.behavior.team_policy_tree.predict(&policy_features);
        if self.rules.start_money_for_round(next_round) == Some(self.rules.start_money_regulation) {
            tag_probs = [0.0, 0.0, 0.0, 1.0];
        }
        if let Some(overlay) = &self.overlay {
            let (blended, weight) = overlay.blend_tag_distribution(target_side, bucket, tag_probs);
            if weight > 0.0 {
                tag_probs = blended;
                assumptions.push(format!(
                    "online behavior overlay blended next-round buy-tag prior (weight {weight:.2})"
                ));
            }
        }
        let _ = opponent_side;
        let _ = kill_facts;
        let tag_classes = [
            (BuyTag::Full, tag_probs[0]),
            (BuyTag::Half, tag_probs[1]),
            (BuyTag::Force, tag_probs[2]),
            (BuyTag::Eco, tag_probs[3]),
        ];
        let mut spent_slots = Vec::with_capacity(slot_count);
        let mut equip_slots = Vec::with_capacity(slot_count);
        let mut post_slots = Vec::with_capacity(slot_count);
        let (spend_res_lo, spend_res_hi) = residual_range(&self.behavior.spend_model);
        let (equip_res_lo, equip_res_hi) = residual_range(&self.behavior.equip_model);
        for (idx, slot) in slots.iter().enumerate() {
            let pre = slot.pre_buy.clamp(0.0, self.rules.money_cap as f64);
            let carry = carry_equip.get(idx).copied().unwrap_or(Band::exact(0.0));
            let slot_alive_prob = survival.get(idx).copied().unwrap_or(1.0).clamp(0.0, 1.0);
            let mut spend_point = 0.0;
            let mut spend_by_tag = [0.0; 4];
            for (idx_tag, (tag, prob)) in tag_classes.iter().enumerate() {
                if *prob <= 0.0 {
                    continue;
                }
                let pred_alive = self.behavior.spend_model.predict(&spend_features_raw(
                    pre.point,
                    1.0,
                    carry.point,
                    *tag,
                    bucket,
                    target_side == Side::T,
                )) + self.behavior.spend_model.residual_median_for_keys(
                    &spend_residual_keys_fc(target_side, true, *tag, bucket, pre.point),
                );
                let pred_dead = self.behavior.spend_model.predict(&spend_features_raw(
                    pre.point,
                    0.0,
                    0.0,
                    *tag,
                    bucket,
                    target_side == Side::T,
                )) + self.behavior.spend_model.residual_median_for_keys(
                    &spend_residual_keys_fc(target_side, false, *tag, bucket, pre.point),
                );
                let clamped_alive = pred_alive.max(0.0).min(pre.point.max(0.0));
                let clamped_dead = pred_dead.max(0.0).min(pre.point.max(0.0));
                let pred = slot_alive_prob * clamped_alive + (1.0 - slot_alive_prob) * clamped_dead;
                spend_by_tag[idx_tag] = pred;
                spend_point += pred * *prob;
            }
            let mut spend_band = Band::new(
                spend_point,
                spend_point + spend_res_lo,
                spend_point + spend_res_hi,
            )
            .clamp(0.0, pre.high.max(0.0));
            if let Some(overlay) = &self.overlay {
                let adjusted = overlay.adjust_spend(
                    &self.behavior,
                    target_side,
                    bucket,
                    pre.point,
                    spend_point,
                );
                if (adjusted - spend_point).abs() > 1e-6 {
                    let delta = adjusted - spend_point;
                    spend_band = Band::new(
                        adjusted,
                        spend_point + spend_res_lo + delta,
                        spend_point + spend_res_hi + delta,
                    )
                    .clamp(0.0, pre.high.max(0.0));
                    assumptions.push(format!(
                        "online behavior overlay adjusted next-round spend for {target_side:?}/{bucket} from {spend_point:.0} to {adjusted:.0}"
                    ));
                }
            }
            let spent_k = spend_band.point.max(0.0) / 1000.0;
            let prev_k = carry.point.max(0.0) / 1000.0;
            let mut equip_point = 0.0;
            for (tag, prob) in &tag_classes {
                if *prob <= 0.0 {
                    continue;
                }
                let pred_alive = self.behavior.equip_model.predict(&equip_features_raw(
                    spent_k,
                    1.0,
                    prev_k,
                    *tag,
                    bucket,
                    target_side == Side::T,
                )) + self.behavior.equip_model.residual_median_for_keys(
                    &equip_residual_keys_fc(target_side, true, *tag, bucket),
                );
                let pred_dead = self.behavior.equip_model.predict(&equip_features_raw(
                    spent_k,
                    0.0,
                    0.0,
                    *tag,
                    bucket,
                    target_side == Side::T,
                )) + self.behavior.equip_model.residual_median_for_keys(
                    &equip_residual_keys_fc(target_side, false, *tag, bucket),
                );
                let pred = slot_alive_prob * pred_alive.clamp(0.0, 8500.0)
                    + (1.0 - slot_alive_prob) * pred_dead.clamp(0.0, 8500.0);
                equip_point += pred * *prob;
            }
            let mut equip_band = Band::new(
                equip_point,
                equip_point + equip_res_lo,
                equip_point + equip_res_hi,
            )
            .clamp(0.0, 8500.0);
            if let Some(overlay) = &self.overlay {
                let adjusted =
                    overlay.adjust_equip(&self.behavior, target_side, bucket, equip_point);
                if (adjusted - equip_point).abs() > 1e-6 {
                    let delta = adjusted - equip_point;
                    equip_band = Band::new(
                        adjusted,
                        equip_point + equip_res_lo + delta,
                        equip_point + equip_res_hi + delta,
                    )
                    .clamp(0.0, 8500.0);
                }
            }
            let post_band = pre.sub(spend_band).clamp(0.0, self.rules.money_cap as f64);
            spent_slots.push(spend_band);
            equip_slots.push(equip_band);
            post_slots.push(post_band);
            let _ = spend_by_tag;
        }
        let _ = unknowns;
        (
            sum_bands(&spent_slots),
            sum_bands(&post_slots),
            sum_bands(&equip_slots),
            tag_probs,
        )
    }

    fn expected_branch(
        &self,
        step: u32,
        regime: IntervalRegime,
        role: &str,
        branches: &[ForecastBranch],
        options: &ForecastOptions,
    ) -> Option<ForecastBranch> {
        if branches.is_empty() {
            return None;
        }
        let mut weights = Vec::with_capacity(branches.len());
        let mut sum = 0.0;
        for branch in branches {
            let probability = branch.scenario.probability?;
            if !probability.is_finite() || probability < 0.0 {
                return None;
            }
            weights.push(probability);
            sum += probability;
        }
        if sum <= 0.0 {
            return None;
        }
        for weight in &mut weights {
            *weight /= sum;
        }
        let interval_low_q = options.interval_low_quantile.clamp(0.0, 1.0);
        let interval_high_q = options.interval_high_quantile.clamp(0.0, 1.0);
        let mixture = options.expected_interval_mode == ExpectedIntervalMode::QuantileMixture;
        let interval_assumption = if mixture {
            format!(
                "probability-weighted quantile mixture of branch metric distributions at quantiles {:.2}/{:.2} (nominal coverage {:.2})",
                interval_low_q,
                interval_high_q,
                (interval_high_q - interval_low_q).clamp(0.0, 1.0)
            )
        } else {
            "probability-weighted mixture of scenario branch point estimates; interval envelope spans branch scenarios (nominal coverage 1.00)"
                .to_string()
        };
        let mut metric_keys: BTreeSet<String> = BTreeSet::new();
        let mut tag_keys: BTreeSet<String> = BTreeSet::new();
        for branch in branches {
            metric_keys.extend(branch.metrics.keys().cloned());
            tag_keys.extend(branch.tags.keys().cloned());
        }
        let mut metrics = BTreeMap::new();
        for key in metric_keys {
            let mut components: Vec<MixtureComponent> = Vec::with_capacity(branches.len());
            let mut point = 0.0;
            let mut known = true;
            let mut basis = EstimateBasis::DeterministicRules;
            for (branch, weight) in branches.iter().zip(weights.iter()) {
                let Some(metric) = branch.metrics.get(&key) else {
                    known = false;
                    break;
                };
                let Some(p) = metric.point.filter(|value| value.is_finite()) else {
                    known = false;
                    break;
                };
                let low = metric
                    .low
                    .filter(|value| value.is_finite())
                    .unwrap_or(p)
                    .min(p);
                let high = metric
                    .high
                    .filter(|value| value.is_finite())
                    .unwrap_or(p)
                    .max(p);
                point += p * weight;
                components.push(MixtureComponent {
                    weight: *weight,
                    point: p,
                    low,
                    high,
                });
                basis = basis.combine(metric.basis);
            }
            if !known || components.is_empty() {
                continue;
            }
            let (low, high, nominal) =
                mixture_interval(&components, point, options, interval_low_q, interval_high_q);
            let mut estimate = NumericEstimate::new(
                Some(point),
                Some(low),
                Some(high),
                Source::Inferred,
                Confidence::Low,
                basis,
            );
            estimate.nominal_coverage = Some(nominal);
            estimate.assumptions.push(interval_assumption.clone());
            metrics.insert(key, estimate);
        }
        if mixture && options.use_forecast_interval_calibration {
            if let Some(calibration) = &self.forecast_interval_calibration {
                for (key, estimate) in metrics.iter_mut() {
                    if let Some(target) = forecast_target_key(key) {
                        calibration.apply_numeric(step, regime, role, target, estimate);
                    }
                }
            }
        }
        let mut tags = BTreeMap::new();
        for key in tag_keys {
            let mut dist: BTreeMap<String, f64> = BTreeMap::new();
            let mut basis = EstimateBasis::DeterministicRules;
            for (branch, weight) in branches.iter().zip(weights.iter()) {
                let Some(tag) = branch.tags.get(&key) else {
                    continue;
                };
                basis = basis.combine(tag.basis);
                for (class, prob) in &tag.distribution {
                    *dist.entry(class.clone()).or_insert(0.0) += prob * weight;
                }
            }
            let class_weights: Vec<(String, f64)> =
                dist.iter().map(|(k, v)| (k.clone(), *v)).collect();
            let mut estimate = CategoricalEstimate::from_weights(
                class_weights,
                Source::Inferred,
                Confidence::Low,
                basis,
            );
            estimate.assumptions.push(
                "probability-weighted mixture of scenario branch tag distributions".to_string(),
            );
            tags.insert(key, estimate);
        }
        // Expected players: weighted per-player metrics for matching keys.
        let mut players: Vec<PlayerEconomyEstimate> = Vec::new();
        if branches.iter().any(|branch| !branch.players.is_empty()) {
            let mut keys: Vec<String> = Vec::new();
            for branch in branches {
                for player in &branch.players {
                    let key = player
                        .player_id
                        .clone()
                        .or_else(|| player.name.clone())
                        .unwrap_or_default();
                    if !key.is_empty() && !keys.iter().any(|existing| existing == &key) {
                        keys.push(key);
                    }
                }
            }
            for key in keys {
                let mut template: Option<&PlayerEconomyEstimate> = None;
                let mut player_metrics: BTreeMap<String, NumericEstimate> = BTreeMap::new();
                let mut player_tags: BTreeMap<String, CategoricalEstimate> = BTreeMap::new();
                let mut player_metric_keys: BTreeSet<String> = BTreeSet::new();
                let mut player_tag_keys: BTreeSet<String> = BTreeSet::new();
                for branch in branches {
                    if let Some(player) = branch.players.iter().find(|player| {
                        player
                            .player_id
                            .clone()
                            .or_else(|| player.name.clone())
                            .as_deref()
                            == Some(key.as_str())
                    }) {
                        template = Some(player);
                        player_metric_keys.extend(player.metrics.keys().cloned());
                        player_tag_keys.extend(player.tags.keys().cloned());
                    }
                }
                let Some(template) = template else {
                    continue;
                };
                for metric_key in player_metric_keys {
                    let mut components: Vec<MixtureComponent> = Vec::with_capacity(branches.len());
                    let mut point = 0.0;
                    let mut known = true;
                    let mut basis = EstimateBasis::DeterministicRules;
                    for (branch, weight) in branches.iter().zip(weights.iter()) {
                        let Some(player) = branch.players.iter().find(|player| {
                            player
                                .player_id
                                .clone()
                                .or_else(|| player.name.clone())
                                .as_deref()
                                == Some(key.as_str())
                        }) else {
                            known = false;
                            break;
                        };
                        let Some(metric) = player.metrics.get(&metric_key) else {
                            known = false;
                            break;
                        };
                        let Some(p) = metric.point.filter(|value| value.is_finite()) else {
                            known = false;
                            break;
                        };
                        let low = metric
                            .low
                            .filter(|value| value.is_finite())
                            .unwrap_or(p)
                            .min(p);
                        let high = metric
                            .high
                            .filter(|value| value.is_finite())
                            .unwrap_or(p)
                            .max(p);
                        point += p * weight;
                        components.push(MixtureComponent {
                            weight: *weight,
                            point: p,
                            low,
                            high,
                        });
                        basis = basis.combine(metric.basis);
                    }
                    if known && !components.is_empty() {
                        let (low, high, nominal) = mixture_interval(
                            &components,
                            point,
                            options,
                            interval_low_q,
                            interval_high_q,
                        );
                        let mut estimate = NumericEstimate::new(
                            Some(point),
                            Some(low),
                            Some(high),
                            Source::Inferred,
                            Confidence::Low,
                            basis,
                        );
                        estimate.nominal_coverage = Some(nominal);
                        estimate.assumptions.push(interval_assumption.clone());
                        if mixture && options.use_forecast_interval_calibration {
                            if let Some(calibration) = &self.forecast_interval_calibration {
                                if let Some(target) = forecast_target_key(&metric_key) {
                                    calibration.apply_numeric(
                                        step,
                                        regime,
                                        role,
                                        target,
                                        &mut estimate,
                                    );
                                }
                            }
                        }
                        player_metrics.insert(metric_key, estimate);
                    }
                }
                for tag_key in player_tag_keys {
                    let mut dist: BTreeMap<String, f64> = BTreeMap::new();
                    let mut basis = EstimateBasis::DeterministicRules;
                    for (branch, weight) in branches.iter().zip(weights.iter()) {
                        if let Some(player) = branch.players.iter().find(|player| {
                            player
                                .player_id
                                .clone()
                                .or_else(|| player.name.clone())
                                .as_deref()
                                == Some(key.as_str())
                        }) {
                            if let Some(tag) = player.tags.get(&tag_key) {
                                basis = basis.combine(tag.basis);
                                for (class, prob) in &tag.distribution {
                                    *dist.entry(class.clone()).or_insert(0.0) += prob * weight;
                                }
                            }
                        }
                    }
                    let class_weights: Vec<(String, f64)> = dist.into_iter().collect();
                    player_tags.insert(
                        tag_key,
                        CategoricalEstimate::from_weights(
                            class_weights,
                            Source::Inferred,
                            Confidence::Low,
                            basis,
                        ),
                    );
                }
                let mut player = template.clone();
                player.metrics = player_metrics;
                player.tags = player_tags;
                player.source = Source::Inferred;
                player.confidence = Confidence::Low;
                players.push(player);
            }
        }
        let mut basis = EstimateBasis::DeterministicRules;
        for branch in branches {
            basis = basis.combine(branch.basis);
        }
        let source = if basis == EstimateBasis::Unknown {
            Source::Unknown
        } else {
            Source::Inferred
        };
        let confidence = if basis == EstimateBasis::DeterministicRules {
            Confidence::High
        } else {
            Confidence::Low
        };
        let scenario_has_speculative = branches
            .iter()
            .any(|branch| branch.scenario.basis == EstimateBasis::Speculative);
        let scenario_has_calibrated = branches
            .iter()
            .any(|branch| branch.scenario.basis == EstimateBasis::CalibratedPrior);
        let probability_assumption = if scenario_has_speculative {
            "scenario probabilities include transparent speculative/default assumptions; treat as illustrative"
                .to_string()
        } else if scenario_has_calibrated {
            "scenario probabilities use calibrated future-outcome model/context probabilities (causal estimates, not observed outcomes)"
                .to_string()
        } else {
            "scenario probabilities come from observed outcomes or explicit scenarios".to_string()
        };
        let mut assumptions = vec![interval_assumption, probability_assumption];
        if basis == EstimateBasis::Speculative {
            assumptions.push(
                "expected branch includes speculative scenario probabilities; treat as illustrative"
                    .to_string(),
            );
        }
        Some(ForecastBranch {
            scenario: ForecastScenario {
                label: "expected".to_string(),
                probability: Some(1.0),
                winner: None,
                planted: None,
                defused: None,
                exploded: None,
                basis,
                assumptions: Vec::new(),
            },
            target_round: branches[0].target_round,
            metrics,
            tags,
            players,
            source,
            confidence,
            basis,
            assumptions,
            unknowns: Vec::new(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
struct MixtureComponent {
    weight: f64,
    point: f64,
    low: f64,
    high: f64,
}

fn mixture_interval(
    components: &[MixtureComponent],
    point: f64,
    options: &ForecastOptions,
    low_q: f64,
    high_q: f64,
) -> (f64, f64, f64) {
    match options.expected_interval_mode {
        ExpectedIntervalMode::Envelope => {
            let mut low = f64::INFINITY;
            let mut high = f64::NEG_INFINITY;
            for component in components {
                low = low.min(component.low.min(component.point));
                high = high.max(component.high.max(component.point));
            }
            if !low.is_finite() || !high.is_finite() {
                return (point.max(0.0), point.max(0.0), 1.0);
            }
            (low.min(point).max(0.0), high.max(point).max(0.0), 1.0)
        }
        ExpectedIntervalMode::QuantileMixture => {
            let mut samples = mixture_quantile_samples(components, low_q, high_q);
            if samples.is_empty() {
                return (point.max(0.0), point.max(0.0), 0.0);
            }
            samples.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
            let total: f64 = samples.iter().map(|(_, weight)| *weight).sum();
            if total <= 0.0 || !total.is_finite() {
                return (point.max(0.0), point.max(0.0), 0.0);
            }
            let quantile = |q: f64| -> f64 {
                let target = q.clamp(0.0, 1.0) * total;
                let mut acc = 0.0;
                for (value, weight) in &samples {
                    acc += weight;
                    if acc >= target - 1e-12 {
                        return *value;
                    }
                }
                samples.last().map(|(value, _)| *value).unwrap_or(point)
            };
            let low = quantile(low_q).min(point).max(0.0);
            let high = quantile(high_q).max(point).max(0.0);
            (low, high, (high_q - low_q).clamp(0.0, 1.0))
        }
    }
}

/// Deterministic weighted samples approximating the mixture of branch
/// quantile functions under asymmetric-normal branch assumptions.
fn mixture_quantile_samples(
    components: &[MixtureComponent],
    low_q: f64,
    high_q: f64,
) -> Vec<(f64, f64)> {
    const QUANTILE_SAMPLES: usize = 64;
    let z_low = inv_norm_cdf(low_q.clamp(1e-4, 0.5 - 1e-6)).abs().max(0.1);
    let z_high = inv_norm_cdf(high_q.clamp(0.5 + 1e-6, 1.0 - 1e-4)).max(0.1);
    let mut samples = Vec::with_capacity(components.len() * QUANTILE_SAMPLES);
    for component in components {
        if !component.weight.is_finite() || component.weight <= 0.0 {
            continue;
        }
        let sigma_low = (component.point - component.low).max(0.0) / z_low;
        let sigma_high = (component.high - component.point).max(0.0) / z_high;
        if sigma_low <= 1e-9 && sigma_high <= 1e-9 {
            samples.push((component.point.max(0.0), component.weight));
            continue;
        }
        let sample_weight = component.weight / QUANTILE_SAMPLES as f64;
        for index in 0..QUANTILE_SAMPLES {
            let u = (index as f64 + 0.5) / QUANTILE_SAMPLES as f64;
            let z = inv_norm_cdf(u);
            let value = if z < 0.0 {
                component.point + sigma_low * z
            } else {
                component.point + sigma_high * z
            };
            samples.push((value.max(0.0), sample_weight));
        }
    }
    samples
}

/// Inverse standard normal CDF (Acklam approximation; deterministic).
fn inv_norm_cdf(p: f64) -> f64 {
    const A: [f64; 6] = [
        -3.969683028665376e+01,
        2.209460984245205e+02,
        -2.759285104469687e+02,
        1.383_577_518_672_69e2,
        -3.066479806614716e+01,
        2.506628277459239e+00,
    ];
    const B: [f64; 5] = [
        -5.447609879822406e+01,
        1.615858368580409e+02,
        -1.556989798598866e+02,
        6.680131188771972e+01,
        -1.328068155288572e+01,
    ];
    const C: [f64; 6] = [
        -7.784894002430293e-03,
        -3.223964580411365e-01,
        -2.400758277161838e+00,
        -2.549732539343734e+00,
        4.374664141464968e+00,
        2.938163982698783e+00,
    ];
    const D: [f64; 4] = [
        7.784695709041462e-03,
        3.224671290700398e-01,
        2.445134137142996e+00,
        3.754408661907416e+00,
    ];
    let plow = 0.02425;
    let phigh = 1.0 - plow;
    if !p.is_finite() || p <= 0.0 {
        return -6.0;
    }
    if p >= 1.0 {
        return 6.0;
    }
    if p < plow {
        let q = (-2.0 * p.ln()).sqrt();
        (((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else if p > phigh {
        let q = (-2.0 * (1.0 - p).ln()).sqrt();
        -(((((C[0] * q + C[1]) * q + C[2]) * q + C[3]) * q + C[4]) * q + C[5])
            / ((((D[0] * q + D[1]) * q + D[2]) * q + D[3]) * q + 1.0)
    } else {
        let q = p - 0.5;
        let r = q * q;
        (((((A[0] * r + A[1]) * r + A[2]) * r + A[3]) * r + A[4]) * r + A[5]) * q
            / (((((B[0] * r + B[1]) * r + B[2]) * r + B[3]) * r + B[4]) * r + 1.0)
    }
}

fn residual_range(model: &crate::enemy_economy::behavior::LinearModel) -> (f64, f64) {
    if !model.residual_quantiles.is_empty() {
        let first = model
            .residual_quantiles
            .first()
            .copied()
            .unwrap_or(0.0)
            .min(0.0);
        let last = model
            .residual_quantiles
            .last()
            .copied()
            .unwrap_or(0.0)
            .max(0.0);
        (first, last)
    } else {
        (0.0, 0.0)
    }
}

fn sum_bands(bands: &[Band]) -> Band {
    if bands.is_empty() {
        return Band::unknown();
    }
    let mut sum = Band::exact(0.0);
    for band in bands {
        if !band.known {
            return Band::unknown();
        }
        sum = sum.add(*band);
    }
    sum
}

fn band_to_numeric(
    band: Band,
    source: Source,
    confidence: Confidence,
    basis: EstimateBasis,
    assumptions: Vec<String>,
) -> NumericEstimate {
    if !band.known {
        return NumericEstimate::unknown();
    }
    let mut estimate = NumericEstimate::new(
        Some(band.point),
        Some(band.low.min(band.point)),
        Some(band.high.max(band.point)),
        source,
        confidence,
        basis,
    );
    estimate.assumptions = assumptions;
    estimate
}

fn mid_or_point(band: Band) -> f64 {
    if band.known {
        band.point
    } else {
        0.0
    }
}

fn outcome_winner(frame: &RoundObservationSnapshot) -> Option<Side> {
    frame
        .outcome
        .as_ref()
        .and_then(|outcome| outcome.winner)
        .or_else(|| frame.public.as_ref().and_then(|public| public.round_winner))
}

fn target_won_for(winner: Side, target_side: Side) -> bool {
    winner == target_side
}

fn bomb_category(planted: bool, defused: bool, exploded: bool) -> &'static str {
    if exploded {
        "exploded"
    } else if defused {
        "defused"
    } else if planted {
        "planted"
    } else {
        "none"
    }
}

fn next_round_half_start(is_half_start: bool) -> bool {
    is_half_start
}

fn score_state_from_frame(frame: &RoundObservationSnapshot, target_side: Side) -> String {
    let Some(public) = &frame.public else {
        return "unknown".to_string();
    };
    let score = |side: Side| match side {
        Side::CT => public.score_ct.unwrap_or(0) as i32,
        Side::T => public.score_t.unwrap_or(0) as i32,
    };
    let diff = score(target_side) - score(target_side.opposite());
    if diff > 0 {
        "leading".to_string()
    } else if diff < 0 {
        "trailing".to_string()
    } else {
        "tied".to_string()
    }
}

fn side_res_key_fc(side: Side) -> &'static str {
    if side == Side::T {
        "t"
    } else {
        "c"
    }
}

fn alive_res_key_fc(alive: bool) -> &'static str {
    if alive {
        "a"
    } else {
        "d"
    }
}

fn tag_res_key_fc(tag: BuyTag) -> &'static str {
    match tag {
        BuyTag::Full => "full",
        BuyTag::Half => "half",
        BuyTag::Force => "force",
        BuyTag::Eco | BuyTag::Unknown => "eco",
    }
}

fn spend_residual_keys_fc(
    side: Side,
    alive: bool,
    tag: BuyTag,
    bucket: &str,
    pre: f64,
) -> Vec<String> {
    let ak = alive_res_key_fc(alive);
    let sk = side_res_key_fc(side);
    let _ = tag;
    vec![
        format!(
            "{sk}_{ak}_{bucket}_pb{}",
            crate::enemy_economy::behavior::pre_bin(pre)
        ),
        format!("{sk}_{ak}_{bucket}"),
        format!("{sk}_{ak}"),
        ak.to_string(),
    ]
}

fn equip_residual_keys_fc(side: Side, alive: bool, tag: BuyTag, bucket: &str) -> Vec<String> {
    let ak = alive_res_key_fc(alive);
    let sk = side_res_key_fc(side);
    let tk = tag_res_key_fc(tag);
    vec![
        format!("{sk}_{ak}_{tk}_{bucket}"),
        format!("{sk}_{ak}_{tk}"),
        format!("{sk}_{ak}_{bucket}"),
        format!("{sk}_{ak}"),
        ak.to_string(),
    ]
}

fn spend_features_raw(
    pre: f64,
    alive: f64,
    prev_equip: f64,
    tag: BuyTag,
    bucket: &str,
    side_t: bool,
) -> Vec<f64> {
    let pre = pre.max(0.0);
    let prev_k = if alive > 0.0 {
        prev_equip.max(0.0) / 1000.0
    } else {
        0.0
    };
    let half = if tag == BuyTag::Half { 1.0 } else { 0.0 };
    let force = if tag == BuyTag::Force { 1.0 } else { 0.0 };
    let eco = if tag == BuyTag::Eco { 1.0 } else { 0.0 };
    vec![
        1.0,
        if side_t { 1.0 } else { 0.0 },
        alive,
        prev_k,
        pre / 1000.0,
        (pre - 5200.0).max(0.0) / 1000.0,
        if bucket == "pistol" { 1.0 } else { 0.0 },
        if bucket == "early" { 1.0 } else { 0.0 },
        if bucket == "late" { 1.0 } else { 0.0 },
        if bucket == "ot" { 1.0 } else { 0.0 },
        half,
        half * alive,
        force,
        force * alive,
        eco,
        eco * alive,
    ]
}

fn equip_features_raw(
    spent_k: f64,
    alive: f64,
    prev_k: f64,
    tag: BuyTag,
    bucket: &str,
    side_t: bool,
) -> Vec<f64> {
    let spent_k = spent_k.max(0.0);
    let prev_k = if alive > 0.0 { prev_k.max(0.0) } else { 0.0 };
    let half = if tag == BuyTag::Half { 1.0 } else { 0.0 };
    let force = if tag == BuyTag::Force { 1.0 } else { 0.0 };
    let eco = if tag == BuyTag::Eco { 1.0 } else { 0.0 };
    vec![
        1.0,
        if side_t { 1.0 } else { 0.0 },
        alive,
        prev_k,
        spent_k,
        if bucket == "pistol" { 1.0 } else { 0.0 },
        if bucket == "early" { 1.0 } else { 0.0 },
        if bucket == "late" { 1.0 } else { 0.0 },
        if bucket == "ot" { 1.0 } else { 0.0 },
        alive * spent_k,
        alive * prev_k,
        half,
        force,
        eco,
    ]
}

/// Round bucket label aligned with calibrated behavior buckets.
pub fn round_bucket_label(round: u32, start_money: Option<i32>) -> &'static str {
    round_bucket(round, start_money)
}

/// Helper for building a default forecast scenario without boilerplate.
pub fn scenario_with_flags(
    label: &str,
    winner: Side,
    probability: Option<f64>,
    planted: Option<bool>,
    defused: Option<bool>,
    exploded: Option<bool>,
) -> ForecastScenario {
    ForecastScenario {
        label: label.to_string(),
        probability,
        winner: Some(winner),
        planted,
        defused,
        exploded,
        basis: EstimateBasis::Speculative,
        assumptions: Vec::new(),
    }
}

#[allow(dead_code)]
fn _unused_imports_anchor(_: Option<BombObservation>, _: &EconomyPerspective) {}

#[allow(dead_code)]
fn _basis_anchor(value: Source) -> EstimateBasis {
    basis_from_source(value, Confidence::Low)
}

#[allow(dead_code)]
fn _source_anchor() -> &'static str {
    MOMENT_FREEZE_END
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::economy_estimation::estimates::{
        EconomyEstimate, EvidenceSummary, ModelVersions, NumericEstimate, PlayerEconomyEstimate,
    };
    use crate::economy_estimation::observations::{RoundOutcomeObservation, MOMENT_FREEZE_END};
    use crate::economy_estimation::subjects::{EconomySubject, ResolvedSubject};

    fn versions() -> ModelVersions {
        ModelVersions {
            strategy_id: "rules-baseline".into(),
            estimator_version: "test".into(),
            calibration_version: EnemyBehaviorCalibration::builtin().version,
            ruleset_version: "cs2-2025.12".into(),
        }
    }

    fn team_estimate(round: u32, side: Side, post: f64, equip: f64, pre: f64) -> EconomyEstimate {
        let mut metrics = BTreeMap::new();
        metrics.insert(METRIC_PRE_BUY_MONEY.into(), NumericEstimate::rules(pre));
        metrics.insert(
            METRIC_POST_BUY_MONEY.into(),
            NumericEstimate::new(
                Some(post),
                Some((post - 2000.0).max(0.0)),
                Some(post + 2000.0),
                Source::Inferred,
                Confidence::Low,
                EstimateBasis::CalibratedPrior,
            ),
        );
        metrics.insert(
            METRIC_SPENT.into(),
            NumericEstimate::new(
                Some((pre - post).max(0.0)),
                Some(0.0),
                Some(pre),
                Source::Inferred,
                Confidence::Low,
                EstimateBasis::CalibratedPrior,
            ),
        );
        metrics.insert(
            METRIC_EQUIP_VALUE.into(),
            NumericEstimate::new(
                Some(equip),
                Some((equip - 2000.0).max(0.0)),
                Some(equip + 2000.0),
                Source::Inferred,
                Confidence::Low,
                EstimateBasis::CalibratedPrior,
            ),
        );
        let mut players = Vec::new();
        for idx in 0..5 {
            let mut pm = BTreeMap::new();
            pm.insert(
                METRIC_PRE_BUY_MONEY.into(),
                NumericEstimate::rules(pre / 5.0),
            );
            pm.insert(
                METRIC_POST_BUY_MONEY.into(),
                NumericEstimate::new(
                    Some(post / 5.0),
                    Some((post / 5.0 - 400.0).max(0.0)),
                    Some(post / 5.0 + 400.0),
                    Source::Inferred,
                    Confidence::Low,
                    EstimateBasis::CalibratedPrior,
                ),
            );
            pm.insert(
                METRIC_SPENT.into(),
                NumericEstimate::new(
                    Some((pre - post) / 5.0),
                    Some(0.0),
                    Some(pre / 5.0),
                    Source::Inferred,
                    Confidence::Low,
                    EstimateBasis::CalibratedPrior,
                ),
            );
            pm.insert(
                METRIC_EQUIP_VALUE.into(),
                NumericEstimate::new(
                    Some(equip / 5.0),
                    Some((equip / 5.0 - 400.0).max(0.0)),
                    Some(equip / 5.0 + 400.0),
                    Source::Inferred,
                    Confidence::Low,
                    EstimateBasis::CalibratedPrior,
                ),
            );
            players.push(PlayerEconomyEstimate {
                player_id: Some(format!("e{idx}")),
                name: Some(format!("e{idx}")),
                side,
                slot: Some(idx as u32),
                identified: true,
                metrics: pm,
                tags: BTreeMap::new(),
                source: Source::Inferred,
                confidence: Confidence::Low,
                basis: EstimateBasis::CalibratedPrior,
                assumptions: Vec::new(),
                unknowns: Vec::new(),
            });
        }
        EconomyEstimate {
            subject: EconomySubject::team(side),
            resolved: ResolvedSubject::Team { side },
            round,
            phase: "freeze_end".into(),
            metrics,
            tags: BTreeMap::new(),
            players,
            source: Source::Inferred,
            confidence: Confidence::Low,
            basis: EstimateBasis::CalibratedPrior,
            assumptions: Vec::new(),
            unknowns: Vec::new(),
            evidence: EvidenceSummary::default(),
            versions: versions(),
            method: "test".into(),
            interval_nominal_coverage: 0.8,
        }
    }

    #[test]
    fn scenario_forecast_next_round_half_start_is_exact_rules() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(12, Side::T, 3000.0, 12000.0, 25000.0);
        let request = ForecastRequest {
            from_round: 12,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 12,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let response = forecaster.forecast(&request).unwrap();
        assert_eq!(response.forecasts.len(), 1);
        let forecast = &response.forecasts[0];
        assert_eq!(forecast.target_round, 13);
        assert_eq!(forecast.branches.len(), 1);
        let branch = &forecast.branches[0];
        assert_eq!(branch.scenario.label, "observed_outcome");
        let pre = branch.metrics.get(METRIC_NEXT_ROUND_PRE_BUY_MONEY).unwrap();
        assert_eq!(pre.point, Some(4000.0));
        assert_eq!(pre.low, Some(4000.0));
        assert_eq!(pre.high, Some(4000.0));
        assert_eq!(pre.basis, EstimateBasis::DeterministicRules);
        assert!(branch.tags.contains_key(TAG_TEAM_BUY));
        assert!(forecast.expected.is_some());
    }

    #[test]
    fn forecast_scales_partial_roster_to_five_slots_and_ot_half_reset() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        // Only one identified player (local) while team metrics represent 5 players.
        let mut estimate = team_estimate(12, Side::CT, 3000.0, 12000.0, 25000.0);
        estimate.players.truncate(1);
        let request = ForecastRequest {
            from_round: 12,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::CT)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 12,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let forecast = forecaster.forecast(&request).unwrap().forecasts.remove(0);
        let pre = forecast.branches[0]
            .metrics
            .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
            .unwrap();
        assert_eq!(
            pre.point,
            Some(4000.0),
            "round 13 half start is $800 x 5 team slots"
        );
        assert_eq!(pre.low, Some(4000.0));
        assert_eq!(pre.high, Some(4000.0));

        // Overtime half start (round 25) resets to $12,500 x 5 = $62,500.
        let mut ot_estimate = team_estimate(24, Side::CT, 10000.0, 15000.0, 30000.0);
        ot_estimate.players.truncate(2);
        let ot_request = ForecastRequest {
            from_round: 24,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::CT)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 24,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![ot_estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let ot_forecast = forecaster
            .forecast(&ot_request)
            .unwrap()
            .forecasts
            .remove(0);
        let ot_pre = ot_forecast.branches[0]
            .metrics
            .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
            .unwrap();
        assert_eq!(ot_pre.point, Some(62_500.0));
        assert_eq!(ot_pre.basis, EstimateBasis::DeterministicRules);
    }

    #[test]
    fn scenario_forecast_observed_win_loss_uses_rules_and_unknowns() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        // T wins objective against CT with no killfeed.
        let estimate = team_estimate(5, Side::T, 3000.0, 15000.0, 20000.0);
        let request = ForecastRequest {
            from_round: 5,
            perspective: EconomyPerspective::with_local_side(Side::T),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 5,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::T),
                    planted: Some(true),
                    defused: Some(false),
                    exploded: Some(true),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let forecast = forecaster.forecast(&request).unwrap().forecasts.remove(0);
        let branch = &forecast.branches[0];
        let end_cash = branch.metrics.get(METRIC_ROUND_END_CASH).unwrap();
        assert!(end_cash.point.unwrap() > 3000.0);
        assert!(end_cash.point.unwrap() <= 30000.0);
        assert!(branch.assumptions.iter().any(|a| a.contains("killfeed")));
        assert!(!branch.unknowns.is_empty());
        // Expected branch present for single observed branch.
        assert!(forecast.expected.is_some());
    }

    #[test]
    fn default_scenarios_generate_branches_and_expected_mixture() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(5, Side::CT, 5000.0, 18000.0, 24000.0);
        let request = ForecastRequest {
            from_round: 5,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::CT)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 5,
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let forecast = forecaster.forecast(&request).unwrap().forecasts.remove(0);
        // T-side elimination branches split into planted/unplanted (5 total).
        assert_eq!(forecast.branches.len(), 5);
        assert!(forecast
            .branches
            .iter()
            .all(|b| b.basis == EstimateBasis::Speculative
                || b.basis == EstimateBasis::CalibratedPrior));
        let expected = forecast.expected.as_ref().unwrap();
        assert!(expected
            .metrics
            .contains_key(METRIC_NEXT_ROUND_PRE_BUY_MONEY));
        assert!(
            expected.metrics[METRIC_NEXT_ROUND_PRE_BUY_MONEY]
                .low
                .unwrap()
                <= expected.metrics[METRIC_NEXT_ROUND_PRE_BUY_MONEY]
                    .high
                    .unwrap()
        );
    }

    #[test]
    fn deterministic_forecast_for_same_input() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let run = || {
            let forecaster = RuleScenarioForecaster::new(
                RuleTable::default(),
                behavior.clone(),
                versions(),
                None,
            );
            let estimate = team_estimate(7, Side::T, 4000.0, 13000.0, 21000.0);
            let request = ForecastRequest {
                from_round: 7,
                perspective: EconomyPerspective::with_local_side(Side::CT),
                subjects: vec![EconomySubject::team(Side::T)],
                history: Vec::new(),
                current_observations: RoundObservationSnapshot {
                    round: 7,
                    outcome: Some(RoundOutcomeObservation {
                        winner: Some(Side::T),
                        planted: Some(false),
                        defused: Some(false),
                        exploded: Some(false),
                        source: Source::Gsi,
                        confidence: 1.0,
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                estimates: vec![estimate],
                options: ForecastOptions::default(),
                evidence: EvidenceSummary::default(),
            };
            forecaster.forecast(&request).unwrap()
        };
        assert_eq!(run(), run());
        let _ = MOMENT_FREEZE_END;
    }

    #[test]
    fn horizon_two_forecasts_half_reset_and_future_scenarios() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(11, Side::T, 5000.0, 15000.0, 24000.0);
        let request = ForecastRequest {
            from_round: 11,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 11,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions {
                horizon: 2,
                ..Default::default()
            },
            evidence: EvidenceSummary::default(),
        };
        let forecast = forecaster.forecast(&request).unwrap().forecasts.remove(0);
        assert_eq!(forecast.horizon, 2);
        assert_eq!(forecast.target_round, 13);
        assert_eq!(forecast.horizon_steps.len(), 2);
        assert_eq!(forecast.horizon_steps[0].target_round, 12);
        assert_eq!(forecast.horizon_steps[1].target_round, 13);
        assert_eq!(forecast.horizon_steps[1].branches.len(), 5);
        for branch in &forecast.horizon_steps[1].branches {
            assert_eq!(branch.target_round, 13);
            assert!(branch.scenario.label.contains('>'));
            let pre = branch
                .metrics
                .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
                .expect("next-round pre-buy at half start");
            assert_eq!(pre.point, Some(4000.0));
            assert_eq!(pre.low, Some(4000.0));
            assert_eq!(pre.high, Some(4000.0));
            assert_eq!(pre.basis, EstimateBasis::DeterministicRules);
        }
        let expected = forecast.expected.as_ref().expect("expected mixture");
        let pre = expected
            .metrics
            .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
            .unwrap();
        assert!((pre.point.unwrap() - 4000.0).abs() < 1e-6);
        // Terminal branches mirror the final horizon step (5 planted-split branches).
        assert_eq!(forecast.branches.len(), 5);
        assert_eq!(forecast.branches[0].target_round, 13);

        // Overtime half start at round 25 is also exact inside horizon 2
        // (from round 23 -> step 2 target round 25).
        let ot_estimate = team_estimate(23, Side::CT, 8000.0, 12000.0, 20000.0);
        let ot_request = ForecastRequest {
            from_round: 23,
            perspective: EconomyPerspective::with_local_side(Side::T),
            subjects: vec![EconomySubject::team(Side::CT)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 23,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::T),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![ot_estimate],
            options: ForecastOptions {
                horizon: 2,
                default_win_probability: Some(0.5),
                default_objective_probability: Some(0.3),
                ..Default::default()
            },
            evidence: EvidenceSummary::default(),
        };
        let ot_forecast = forecaster
            .forecast(&ot_request)
            .unwrap()
            .forecasts
            .remove(0);
        assert_eq!(ot_forecast.target_round, 25);
        for branch in &ot_forecast.horizon_steps[1].branches {
            let pre = branch.metrics.get(METRIC_NEXT_ROUND_PRE_BUY_MONEY).unwrap();
            assert_eq!(pre.point, Some(62_500.0));
            assert_eq!(pre.low, Some(62_500.0));
            assert_eq!(pre.high, Some(62_500.0));
            assert_eq!(pre.basis, EstimateBasis::DeterministicRules);
        }

        // Explicit future-step scenario removes step-2 branch ambiguity and
        // keeps the path probability product.
        let mut explicit_request = request.clone();
        explicit_request.options.horizon = 2;
        explicit_request.options.future_step_scenarios = vec![vec![ForecastScenario {
            label: "unit_round12".into(),
            probability: Some(1.0),
            winner: Some(Side::T),
            planted: Some(false),
            defused: Some(false),
            exploded: Some(false),
            basis: EstimateBasis::Speculative,
            assumptions: Vec::new(),
        }]];
        let explicit = forecaster
            .forecast(&explicit_request)
            .unwrap()
            .forecasts
            .remove(0);
        assert_eq!(explicit.horizon_steps[1].branches.len(), 1);
        assert!(explicit.horizon_steps[1].branches[0]
            .scenario
            .label
            .ends_with("unit_round12"));
        assert!(explicit.expected.is_some());
    }

    #[test]
    fn calibrated_future_outcome_model_drives_future_probabilities_and_can_be_disabled() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(5, Side::T, 5000.0, 15000.0, 22000.0);
        let base = ForecastRequest {
            from_round: 5,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 5,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate.clone()],
            options: ForecastOptions {
                horizon: 2,
                ..Default::default()
            },
            evidence: EvidenceSummary::default(),
        };
        let calibrated = forecaster.forecast(&base).unwrap().forecasts.remove(0);
        assert_eq!(
            calibrated.outcome_model_version.as_deref(),
            Some(super::super::outcome_model::FUTURE_OUTCOME_MODEL_VERSION)
        );
        assert_eq!(calibrated.basis, EstimateBasis::CalibratedPrior);
        // Target is T: elimination wins split into planted/unplanted branches
        // (5 branches) while CT non-objective eliminations stay unplanted.
        assert_eq!(calibrated.horizon_steps[1].branches.len(), 5);
        assert!(calibrated.horizon_steps[1].branches.iter().any(|branch| {
            branch
                .scenario
                .label
                .ends_with("target_win_elimination_planted")
                && branch.scenario.planted == Some(true)
        }));
        assert!(calibrated.horizon_steps[1].branches.iter().any(|branch| {
            branch
                .scenario
                .label
                .ends_with("target_win_elimination_no_plant")
                && branch.scenario.planted == Some(false)
        }));
        let prob_sum: f64 = calibrated.horizon_steps[1]
            .branches
            .iter()
            .filter_map(|branch| branch.scenario.probability)
            .sum();
        assert!((prob_sum - 1.0).abs() < 1e-6);
        assert!(calibrated.horizon_steps[1].branches.iter().all(|branch| {
            branch.scenario.basis == EstimateBasis::CalibratedPrior
                && branch
                    .scenario
                    .assumptions
                    .iter()
                    .any(|a| a.contains("calibrated future-outcome model"))
        }));

        // Speculative option restores transparent defaults and basis.
        let mut speculative_request = base.clone();
        speculative_request.options.future_outcome_model =
            super::FutureOutcomeProbabilitySource::Speculative;
        let speculative = forecaster
            .forecast(&speculative_request)
            .unwrap()
            .forecasts
            .remove(0);
        assert_eq!(speculative.outcome_model_version, None);
        assert_eq!(speculative.basis, EstimateBasis::Speculative);
        assert!(speculative.horizon_steps[1].branches.iter().all(|branch| {
            branch.scenario.basis == EstimateBasis::Speculative
                && (branch.scenario.probability.unwrap_or(0.0) - 0.35).abs() < 1e-6
                || (branch.scenario.probability.unwrap_or(0.0) - 0.15).abs() < 1e-6
        }));

        // Explicit default probabilities still take precedence.
        let mut explicit_default = base.clone();
        explicit_default.options.default_win_probability = Some(0.7);
        explicit_default.options.default_objective_probability = Some(0.4);
        let defaulted = forecaster
            .forecast(&explicit_default)
            .unwrap()
            .forecasts
            .remove(0);
        assert_eq!(defaulted.outcome_model_version, None);
        assert!(defaulted.horizon_steps[1].branches.iter().any(|branch| {
            branch.scenario.label.ends_with("target_win_objective")
                && (branch.scenario.probability.unwrap_or(0.0) - 0.28).abs() < 1e-6
        }));
    }

    #[test]
    fn quantile_mixture_expected_interval_is_tighter_than_envelope_and_calibrated() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(5, Side::T, 5000.0, 15000.0, 22000.0);
        let make_request = |mode, calibration| ForecastRequest {
            from_round: 5,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 5,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate.clone()],
            options: ForecastOptions {
                horizon: 2,
                expected_interval_mode: mode,
                use_forecast_interval_calibration: calibration,
                ..Default::default()
            },
            evidence: EvidenceSummary::default(),
        };
        let envelope = forecaster
            .forecast(&make_request(ExpectedIntervalMode::Envelope, false))
            .unwrap()
            .forecasts
            .remove(0);
        let raw_mixture = forecaster
            .forecast(&make_request(ExpectedIntervalMode::QuantileMixture, false))
            .unwrap()
            .forecasts
            .remove(0);
        let calibrated = forecaster
            .forecast(&make_request(ExpectedIntervalMode::QuantileMixture, true))
            .unwrap()
            .forecasts
            .remove(0);
        let width = |forecast: &EconomyForecast| {
            let metric = forecast
                .expected
                .as_ref()
                .unwrap()
                .metrics
                .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
                .unwrap();
            metric.high.unwrap() - metric.low.unwrap()
        };
        let env_width = width(&envelope);
        let raw_width = width(&raw_mixture);
        let cal_width = width(&calibrated);
        assert!(raw_width <= env_width + 1e-6);
        assert!(cal_width <= env_width + 1e-6);
        assert!(
            raw_mixture
                .expected
                .as_ref()
                .unwrap()
                .metrics
                .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
                .unwrap()
                .nominal_coverage
                .unwrap()
                < 1.0
        );
        assert!(calibrated
            .expected
            .as_ref()
            .unwrap()
            .metrics
            .get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)
            .unwrap()
            .assumptions
            .iter()
            .any(|a| a.contains("forecast interval calibrated")));
    }

    #[test]
    fn horizon_validation_errors_are_explicit() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let forecaster =
            RuleScenarioForecaster::new(RuleTable::default(), behavior, versions(), None);
        let estimate = team_estimate(5, Side::T, 3000.0, 12000.0, 20000.0);
        let base = ForecastRequest {
            from_round: 5,
            perspective: EconomyPerspective::with_local_side(Side::CT),
            subjects: vec![EconomySubject::team(Side::T)],
            history: Vec::new(),
            current_observations: RoundObservationSnapshot {
                round: 5,
                outcome: Some(RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                ..Default::default()
            },
            estimates: vec![estimate],
            options: ForecastOptions::default(),
            evidence: EvidenceSummary::default(),
        };
        let mut zero = base.clone();
        zero.options.horizon = 0;
        assert!(forecaster.forecast(&zero).is_err());
        let mut too_far = base.clone();
        too_far.options.horizon = MAX_FORECAST_HORIZON + 1;
        assert!(forecaster.forecast(&too_far).is_err());
        let mut no_buy = base.clone();
        no_buy.options.horizon = 2;
        no_buy.options.include_next_buy = false;
        assert!(forecaster.forecast(&no_buy).is_err());
        let mut missing_winner = base.clone();
        missing_winner.options.horizon = 2;
        missing_winner.options.future_step_scenarios = vec![vec![ForecastScenario {
            label: "bad".into(),
            probability: Some(1.0),
            winner: None,
            planted: None,
            defused: None,
            exploded: None,
            basis: EstimateBasis::Speculative,
            assumptions: Vec::new(),
        }]];
        assert!(forecaster.forecast(&missing_winner).is_err());
    }
}
