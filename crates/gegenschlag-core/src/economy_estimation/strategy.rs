//! Shared strategy metadata/error types for the economy estimation foundation.

use super::estimates::{EstimateBasis, ModelVersions};
use serde::{Deserialize, Serialize};

/// Strategy kind for descriptors/registries.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    /// Freeze-end/round-state estimator.
    Estimator,
    /// Scenario/horizon forecaster.
    Forecaster,
    /// Adaptive selector/policy.
    Adaptive,
}

/// Strategy metadata shown in protocol/diagnostics/docs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct StrategyDescriptor {
    /// Stable strategy id.
    pub id: String,
    /// Short human description.
    pub description: String,
    /// Strategy kind.
    pub kind: StrategyKind,
    /// Default estimate basis for outputs.
    pub basis: EstimateBasis,
    /// Implementation version metadata.
    pub versions: ModelVersions,
}

/// Strategy/registry error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StrategyError {
    /// Requested strategy id is not registered.
    UnknownStrategy(String),
    /// Strategy does not support the requested subject/phase.
    UnsupportedSubject(String),
    /// Malformed or inconsistent request.
    InvalidRequest(String),
    /// Estimation/forecast mechanics failed (e.g. missing required input).
    Failed(String),
}

impl std::fmt::Display for StrategyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::UnknownStrategy(id) => write!(f, "unknown strategy: {id}"),
            Self::UnsupportedSubject(msg) => write!(f, "unsupported subject: {msg}"),
            Self::InvalidRequest(msg) => write!(f, "invalid request: {msg}"),
            Self::Failed(msg) => write!(f, "strategy failed: {msg}"),
        }
    }
}

impl std::error::Error for StrategyError {}
