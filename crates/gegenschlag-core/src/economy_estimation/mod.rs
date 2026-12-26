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
pub mod forecast_calibration;
pub mod interval_calibration;
pub mod observations;
pub mod outcome_model;
pub mod smoothing;
pub mod smoothing_calibration;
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
    EconomyForecast, ExpectedIntervalMode, ForecastBranch, ForecastOptions, ForecastRequest,
    ForecastResponse, ForecastScenario, ForecastStep, FutureOutcomeProbabilitySource,
    RuleScenarioForecaster, MAX_FORECAST_HORIZON,
};
pub use forecast_calibration::{
    forecast_target_key, ForecastIntervalCalibration, BUILTIN_FORECAST_INTERVAL_CALIBRATION_JSON,
    FORECAST_INTERVAL_CALIBRATION_VERSION,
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
pub use outcome_model::{
    FutureOutcomeContext, FutureOutcomeModel, FutureOutcomeProbabilities, LogisticModel,
    OutcomeEconomyBucket, BUILTIN_FUTURE_OUTCOME_MODEL_JSON, FUTURE_OUTCOME_MODEL_VERSION,
    OBJECTIVE_MODEL_FEATURES, PLANTED_MODEL_FEATURES, WIN_MODEL_FEATURES,
};
pub use smoothing::{
    smooth_player_rounds, smooth_team_rounds, PlayerSmoothingRoundInput, SmoothedPlayerRound,
    SmoothedTeamRound, SmoothingBand, SmoothingError, SmoothingRoundInput, TeamSmoothingConfig,
    DEFAULT_PLAYER_CASH_CAP, DEFAULT_PLAYER_PARTICLES, DEFAULT_PLAYER_SEED,
    DEFAULT_PLAYER_TRAJECTORIES, PLAYER_FACTORED_SMOOTHING_METHOD,
    PLAYER_FACTORED_SMOOTHING_VERSION, PLAYER_SMOOTHING_METHOD, PLAYER_SMOOTHING_VERSION,
    SMOOTHING_INTERVAL_NOMINAL_COVERAGE, SMOOTHING_METHOD, SMOOTHING_VERSION,
};
pub use smoothing_calibration::{
    resolve_smoothing_calibration, SmoothingCalibrationLevel, SmoothingIntervalCalibration,
    BUILTIN_SMOOTHING_INTERVAL_CALIBRATION_JSON, SMOOTHING_EVIDENCE_INTERPOLATED,
    SMOOTHING_EVIDENCE_OBSERVED, SMOOTHING_EVIDENCE_PRIOR_ONLY,
    SMOOTHING_INTERVAL_CALIBRATION_VERSION, TARGET_END_CASH, TARGET_PLAYER_END_CASH,
    TARGET_PLAYER_POST, TARGET_PLAYER_PRE, TARGET_PLAYER_SPENT, TARGET_PLAYER_TEAM_END_CASH,
    TARGET_PLAYER_TEAM_POST, TARGET_PLAYER_TEAM_PRE, TARGET_PLAYER_TEAM_SPENT,
};
pub use strategies::{
    EconomyEstimator, EconomyForecaster, EstimateOptions, EstimateRequest, EstimatorFactory,
    ForecasterFactory, LegacyEconomyEstimator, LegacyEstimatorKind, RuleBaselineEstimator,
    StrategyContext, StrategyRegistry, RULES_BASELINE_VERSION, SCENARIO_FORECAST_VERSION,
};
pub use strategy::{StrategyDescriptor, StrategyError, StrategyKind};
pub use subjects::{EconomyPerspective, EconomySubject, ResolvedSubject};
