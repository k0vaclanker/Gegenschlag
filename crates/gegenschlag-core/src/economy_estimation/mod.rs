//! Generic economy estimation/forecasting foundation.
//!
//! This module generalizes the single-purpose enemy-team estimator into
//! reusable, versioned primitives: concrete/relative subjects (local player,
//! own team, enemy team, side/team/player), generic estimates with explicit
//! basis/provenance/intervals/unknowns/evidence, bounded observation ingestion
//! (GSI, scoreboard, killfeed, evidence and vision adapters, manual overrides),
//! pluggable estimation/forecast strategy registries and scenario forecasts.
//!
//! Pure core: no IO, network, game access or model loading.

pub mod adaptive;
pub mod estimates;
pub mod forecast;
pub mod interval_calibration;
pub mod observations;
pub mod smoothing;
pub mod strategies;
pub mod strategy;
pub mod subjects;

pub use adaptive::{
    AdaptiveArmStats, AdaptiveContext, AdaptiveError, AdaptiveFeedback, AdaptivePolicy,
    AdaptivePolicyConfig, AdaptivePolicySummary, AdaptiveSelection, BehaviorOverlayAdjustment,
    ObservedPlayerRound, OnlineBehaviorBucketSummary, OnlineBehaviorConfig, OnlineBehaviorOverlay,
    OnlineBehaviorOverlaySummary, BUILTIN_ADAPTIVE_POLICY_JSON,
};
pub use estimates::{
    basis_from_source, CategoricalEstimate, EconomyEstimate, EstimateBasis, EstimateResponse,
    EstimationUnknown, EvidenceSummary, ModelVersions, NumericEstimate, PlayerEconomyEstimate,
    WeightedSamples, METRIC_EQUIP_VALUE, METRIC_NEXT_PRE_BUY_MONEY, METRIC_NEXT_ROUND_EQUIP_VALUE,
    METRIC_NEXT_ROUND_POST_BUY_MONEY, METRIC_NEXT_ROUND_PRE_BUY_MONEY, METRIC_NEXT_ROUND_SPENT,
    METRIC_POST_BUY_MONEY, METRIC_PRE_BUY_MONEY, METRIC_ROUND_END_CASH, METRIC_SPENT,
    TAG_PLAYER_BUY, TAG_TEAM_BUY,
};
pub use forecast::{
    EconomyForecast, ForecastBranch, ForecastOptions, ForecastRequest, ForecastResponse,
    ForecastScenario, ForecastStep, RuleScenarioForecaster, MAX_FORECAST_HORIZON,
};
pub use interval_calibration::{
    IntervalCalibration, IntervalRegime, IntervalScale, BUILTIN_INTERVAL_CALIBRATION_JSON,
    INTERVAL_CALIBRATION_VERSION, TARGET_EQUIP, TARGET_NEXT, TARGET_POST, TARGET_PRE, TARGET_SPENT,
};
pub use observations::{
    adapt_vision_batch, BombObservation, EconomyObservation, EconomyObservationBatch, IngestReport,
    KillObservation, NameMentionObservation, ObservationConflict, ObservationError,
    ObservationIngestConfig, ObservationLedger, ObservationRejectReason, ObservationRejection,
    ObservationSummary, PlayerMatchStats, PlayerStateObservation, PublicContextObservation,
    RosterObservation, RoundObservationSnapshot, RoundOutcomeObservation, ScoreboardRowObservation,
};
pub use smoothing::{
    smooth_team_rounds, SmoothedTeamRound, SmoothingBand, SmoothingError, SmoothingRoundInput,
    TeamSmoothingConfig, SMOOTHING_INTERVAL_NOMINAL_COVERAGE, SMOOTHING_METHOD, SMOOTHING_VERSION,
};
pub use strategies::{
    EconomyEstimator, EconomyForecaster, EstimateOptions, EstimateRequest, EstimatorFactory,
    ForecasterFactory, LegacyEconomyEstimator, LegacyEstimatorKind, RuleBaselineEstimator,
    StrategyContext, StrategyRegistry, RULES_BASELINE_VERSION, SCENARIO_FORECAST_VERSION,
};
pub use strategy::{StrategyDescriptor, StrategyError, StrategyKind};
pub use subjects::{EconomyPerspective, EconomySubject, ResolvedSubject};
