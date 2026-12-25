//! Enemy-team money/budget estimation from causal, live-observable evidence.
//!
//! The estimator is pure and deterministic (seeded PRNG, no IO/network) and
//! exposes typed observations, estimates with provenance/confidence/intervals/
//! unknowns, manual-override merging, versioned behavior calibration and
//! several methods (static prior, deterministic rule intervals and a sequential
//! Monte Carlo / particle state-space filter). See
//! `docs/enemy-economy-estimation.md` for the research/evaluation details.

pub mod behavior;
pub mod estimator;
pub mod interval;
pub mod types;

pub use behavior::{DecisionTree, EnemyBehaviorCalibration, LinearModel, Rng, StaticPriorBucket};
pub use estimator::{
    apply_manual_overrides, enemy_behavior_from_model, seed_for_session, EnemyEconomyEstimator,
    EnemyEstimatorConfig, EnemyEstimatorMethod,
};
pub use interval::RuleIntervalEstimator;
pub use types::{
    EnemyNextRoundForecast, EnemyPlayerEstimate, EnemyTeamEstimate, EstimateUnknown, EvidenceUsed,
    FreezeObservation, KillEventObservation, LocalPlayerObservation, MatchStatsObservation,
    MoneyEstimate, PlayerDirectObservation, PublicRoundContext, RosterEntry,
    RoundOutcomeObservation, ScoreboardRowObservation, TagDistribution, TagEstimate,
    ENEMY_ESTIMATOR_VERSION,
};
