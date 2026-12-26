//! Deterministic contextual bandit / adaptive strategy selection and a
//! bounded online behavioral adaptation overlay.
//!
//! Both mechanisms are pure, seeded/deterministic and versioned; no network or
//! hidden state. The bandit selects among registered estimation strategies
//! using hierarchical context statistics (offline-calibrated priors from
//! historical demos + online rewards from trusted observations). The behavior
//! overlay tracks observed purchase/save/equipment decisions from current
//! gameplay (local/spectated/scoreboard rows) and blends them with the global
//! calibrated behavioral prior with explicit shrinkage.

use super::estimates::EvidenceSummary;
use super::observations::ObservationLedger;
use crate::enemy_economy::behavior::{round_bucket, EnemyBehaviorCalibration, Rng};
use crate::loadout::BuyTag;
use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Embedded offline-calibrated adaptive policy fixture (aggregate statistics
/// only; no player identifiers or raw demo rows).
pub const BUILTIN_ADAPTIVE_POLICY_JSON: &str =
    include_str!("../../../../fixtures/economy-foundation/adaptive-2025.12.json");

/// Adaptive policy/bandit error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdaptiveError {
    /// Invalid JSON or schema.
    InvalidPolicy(String),
}

impl std::fmt::Display for AdaptiveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidPolicy(msg) => write!(f, "invalid adaptive policy: {msg}"),
        }
    }
}

impl std::error::Error for AdaptiveError {}

/// Context passed to the adaptive strategy selector for one estimate/forecast.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveContext {
    /// Target side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Round bucket (`pistol`/`early`/`mid`/`late`/`ot`).
    #[serde(default)]
    pub round_bucket: String,
    /// Score state bucket (`leading`/`tied`/`trailing`).
    #[serde(default)]
    pub score_state: String,
    /// Loss-streak bucket (`0`/`1`/`2`/`3`/`4plus`).
    #[serde(default)]
    pub loss_streak_bin: String,
    /// Subject kind (`team`/`player`).
    #[serde(default)]
    pub subject_kind: String,
    /// Available evidence channels sorted (`killfeed`, `scoreboard_money`, ...).
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Whether the target is the local player's own side (optional hint).
    #[serde(default)]
    pub own_side: Option<bool>,
}

impl AdaptiveContext {
    /// Normalize evidence labels (sorted/dedup) for deterministic keys.
    pub fn normalized(mut self) -> Self {
        self.round_bucket = self.round_bucket.trim().to_ascii_lowercase();
        self.score_state = self.score_state.trim().to_ascii_lowercase();
        self.loss_streak_bin = self.loss_streak_bin.trim().to_ascii_lowercase();
        self.subject_kind = self.subject_kind.trim().to_ascii_lowercase();
        self.evidence = self
            .evidence
            .into_iter()
            .map(|item| item.trim().to_ascii_lowercase())
            .filter(|item| !item.is_empty())
            .collect();
        self.evidence.sort();
        self.evidence.dedup();
        self
    }

    /// Build a context from a normalized observation snapshot and perspective.
    pub fn from_snapshot(
        snapshot: &super::observations::RoundObservationSnapshot,
        manual_active: bool,
        side: Side,
        subject_kind: &str,
        own_side: Option<bool>,
    ) -> Self {
        let public = snapshot.public.as_ref();
        let bucket = round_bucket(
            snapshot.round,
            crate::rules::start_money_for_round(snapshot.round),
        );
        let opp = side.opposite();
        let score = |s: Side| -> i32 {
            match (s, public) {
                (Side::CT, Some(p)) => p.score_ct.unwrap_or(0) as i32,
                (Side::T, Some(p)) => p.score_t.unwrap_or(0) as i32,
                _ => 0,
            }
        };
        let diff = score(side) - score(opp);
        let score_state = if diff > 0 {
            "leading"
        } else if diff < 0 {
            "trailing"
        } else {
            "tied"
        };
        let streak = match (side, public) {
            (Side::CT, Some(p)) => p.loss_streak_ct.unwrap_or(0),
            (Side::T, Some(p)) => p.loss_streak_t.unwrap_or(0),
            _ => 0,
        };
        let loss_streak_bin = match streak {
            0 => "0".to_string(),
            1 => "1".to_string(),
            2 => "2".to_string(),
            3 => "3".to_string(),
            _ => "4plus".to_string(),
        };
        let mut evidence = Vec::new();
        if public.is_some() {
            evidence.push("public".to_string());
        }
        if snapshot.kills_observed() {
            evidence.push("killfeed".to_string());
        }
        if snapshot
            .scoreboard
            .iter()
            .any(|row| row.money.is_some() || row.equipment_value.is_some())
        {
            evidence.push("scoreboard_money".to_string());
        }
        if snapshot
            .scoreboard
            .iter()
            .any(|row| row.kills.is_some() || row.deaths.is_some())
        {
            evidence.push("scoreboard_kda".to_string());
        }
        if !snapshot.players.is_empty() {
            evidence.push("direct_players".to_string());
        }
        if !snapshot.roster.is_empty() {
            evidence.push("roster".to_string());
        }
        if manual_active {
            evidence.push("manual".to_string());
        }
        Self {
            side: Some(side),
            round_bucket: bucket.to_string(),
            score_state: score_state.to_string(),
            loss_streak_bin,
            subject_kind: subject_kind.to_string(),
            evidence,
            own_side,
        }
        .normalized()
    }

    /// Build a context from a ledger round snapshot. Returns a normalized
    /// no-evidence context when the round has not been ingested yet.
    pub fn from_observations(
        ledger: &ObservationLedger,
        round: u32,
        side: Side,
        subject_kind: &str,
        own_side: Option<bool>,
    ) -> Self {
        let snapshot = ledger.round(round).cloned().unwrap_or_else(|| {
            super::observations::RoundObservationSnapshot {
                round,
                ..Default::default()
            }
        });
        Self::from_snapshot(&snapshot, ledger.manual_set(), side, subject_kind, own_side)
    }

    /// Hierarchical context keys from most specific to global.
    pub fn keys(&self) -> Vec<String> {
        let side = self
            .side
            .map(|side| match side {
                Side::CT => "CT",
                Side::T => "T",
            })
            .unwrap_or("any");
        let evidence = if self.evidence.is_empty() {
            "public".to_string()
        } else {
            self.evidence.join("+")
        };
        let subject = if self.subject_kind.is_empty() {
            "team"
        } else {
            self.subject_kind.as_str()
        };
        let role = match self.own_side {
            Some(true) => "own",
            Some(false) => "enemy",
            None => subject,
        };
        let score = if self.score_state.is_empty() {
            "unknown"
        } else {
            self.score_state.as_str()
        };
        let streak = if self.loss_streak_bin.is_empty() {
            "unknown"
        } else {
            self.loss_streak_bin.as_str()
        };
        let bucket = if self.round_bucket.is_empty() {
            "unknown"
        } else {
            self.round_bucket.as_str()
        };
        vec![
            format!("{side}|{bucket}|{score}|{streak}|{role}|{evidence}"),
            format!("{side}|{bucket}|{role}|{evidence}"),
            format!("{side}|{role}|{evidence}"),
            "*".to_string(),
        ]
    }
}

/// Configuration for the discounted contextual UCB/softmax bandit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptivePolicyConfig {
    /// Policy/calibration version identifier.
    pub version: String,
    /// Discount factor applied on each reward update (`0 < discount <= 1`).
    pub discount: f64,
    /// UCB exploration coefficient.
    pub exploration: f64,
    /// Softmax temperature for probabilistic seeded selection.
    pub temperature: f64,
    /// Minimum tuned samples before a specific context overrides fallback.
    pub min_context_samples: f64,
    /// Error scale (dollars) for turning absolute error into a reward 0..1.
    pub error_scale: f64,
    /// Penalty multiplier when the predicted interval did not cover truth.
    pub coverage_miss_penalty: f64,
    /// Default prior pseudo-count for untried arms.
    pub prior_count: f64,
}

impl Default for AdaptivePolicyConfig {
    fn default() -> Self {
        Self {
            version: "adaptive-2025.12.1".to_string(),
            discount: 0.97,
            exploration: 0.15,
            temperature: 0.08,
            min_context_samples: 4.0,
            error_scale: 16000.0,
            coverage_miss_penalty: 0.05,
            prior_count: 1.0,
        }
    }
}

/// Discounted arm statistics for one context.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveArmStats {
    /// Discounted sum of sample weights.
    pub weight: f64,
    /// Discounted sum of reward * weight.
    pub weighted_reward: f64,
    /// Discounted effective sample count.
    pub count: f64,
}

impl AdaptiveArmStats {
    /// Mean reward (0 when untrained).
    pub fn mean_reward(&self) -> f64 {
        if self.weight > 0.0 {
            self.weighted_reward / self.weight
        } else {
            0.0
        }
    }

    /// Apply one weighted reward observation.
    pub fn observe(&mut self, reward: f64, weight: f64, discount: f64) {
        let reward = reward.clamp(0.0, 1.0);
        let weight = weight.max(0.0);
        if weight <= 0.0 || !weight.is_finite() {
            return;
        }
        let discount = discount.clamp(0.0, 1.0);
        self.weight = self.weight * discount + weight;
        self.weighted_reward = self.weighted_reward * discount + reward * weight;
        self.count = self.count * discount + 1.0;
    }
}

/// Feedback used to update adaptive strategy statistics after trusted
/// observation/outcome evidence arrives.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveFeedback {
    /// Context at prediction time.
    pub context: AdaptiveContext,
    /// Chosen arm/strategy id.
    pub arm: String,
    /// Absolute numeric error in dollars (or metric units).
    pub absolute_error: f64,
    /// Whether the predicted interval covered the observed value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_covered: Option<bool>,
    /// Sample weight/confidence (0..=1).
    #[serde(default = "default_weight")]
    pub weight: f64,
    /// Round/timestamp reference for audit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<u32>,
}

fn default_weight() -> f64 {
    1.0
}

/// Convert prediction error/coverage into a reward in `[0, 1]`.
pub fn reward_from_error(
    absolute_error: f64,
    interval_covered: Option<bool>,
    config: &AdaptivePolicyConfig,
) -> f64 {
    let err = if absolute_error.is_finite() {
        absolute_error.max(0.0)
    } else {
        config.error_scale
    };
    let scale = config.error_scale.max(1.0);
    let accuracy = (1.0 - err / scale).clamp(0.0, 1.0);
    let miss_penalty = if interval_covered == Some(false) {
        config.coverage_miss_penalty.clamp(0.0, 0.9)
    } else {
        0.0
    };
    (accuracy * (1.0 - miss_penalty)).clamp(0.0, 1.0)
}

/// Selection output from the bandit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveSelection {
    /// Selected arm/strategy id.
    pub arm: String,
    /// Context key used for the decision (hierarchical fallback).
    pub context_key: String,
    /// Softmax probabilities per arm (for diagnostics/shadow evaluation).
    pub probabilities: BTreeMap<String, f64>,
    /// UCB utility per arm.
    pub utilities: BTreeMap<String, f64>,
    /// Whether this arm/context had historical/online samples.
    pub informed: bool,
}

/// Contextual discounted UCB/softmax bandit for strategy selection.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptivePolicy {
    /// Configuration/version.
    pub config: AdaptivePolicyConfig,
    /// Candidate arm ids (deterministic default order).
    pub arms: Vec<String>,
    /// Context-specific arm stats keyed by hierarchical context keys.
    #[serde(default)]
    pub contexts: BTreeMap<String, BTreeMap<String, AdaptiveArmStats>>,
    /// Global stats fallback.
    #[serde(default)]
    pub global: BTreeMap<String, AdaptiveArmStats>,
    /// Number of online updates applied.
    #[serde(default)]
    pub updates: u64,
    /// Bounded recent update audit log.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recent: Vec<AdaptiveFeedback>,
}

impl Default for AdaptivePolicy {
    fn default() -> Self {
        Self {
            config: AdaptivePolicyConfig::default(),
            arms: vec![
                "generic-rules".to_string(),
                "enemy-economy-particle".to_string(),
                "enemy-economy-intervals".to_string(),
                "static-prior".to_string(),
            ],
            contexts: BTreeMap::new(),
            global: BTreeMap::new(),
            updates: 0,
            recent: Vec::new(),
        }
    }
}

impl AdaptivePolicy {
    /// Load the embedded offline-calibrated policy fixture.
    pub fn builtin() -> Self {
        Self::from_json_str(BUILTIN_ADAPTIVE_POLICY_JSON).unwrap_or_else(|err| {
            eprintln!(
                "warning: builtin adaptive policy parse failed ({err}); using neutral defaults"
            );
            Self::default()
        })
    }

    /// Parse/validate a policy JSON document.
    pub fn from_json_str(text: &str) -> Result<Self, AdaptiveError> {
        let policy: Self = serde_json::from_str(text)
            .map_err(|err| AdaptiveError::InvalidPolicy(err.to_string()))?;
        policy.validate()?;
        Ok(policy)
    }

    /// Validate configuration and stats.
    pub fn validate(&self) -> Result<(), AdaptiveError> {
        let invalid = |msg: String| AdaptiveError::InvalidPolicy(msg);
        if self.config.version.trim().is_empty() {
            return Err(invalid("version must not be empty".to_string()));
        }
        if self.arms.is_empty() || self.arms.iter().any(|arm| arm.trim().is_empty()) {
            return Err(invalid("arms must contain non-empty ids".to_string()));
        }
        for (name, value) in [
            ("discount", self.config.discount),
            ("exploration", self.config.exploration),
            ("temperature", self.config.temperature),
            ("minContextSamples", self.config.min_context_samples),
            ("errorScale", self.config.error_scale),
            ("coverageMissPenalty", self.config.coverage_miss_penalty),
            ("priorCount", self.config.prior_count),
        ] {
            if !value.is_finite() {
                return Err(invalid(format!("{name} must be finite")));
            }
        }
        if self.config.discount <= 0.0 || self.config.discount > 1.0 {
            return Err(invalid("discount must be in (0, 1]".to_string()));
        }
        if self.config.temperature <= 0.0 {
            return Err(invalid("temperature must be > 0".to_string()));
        }
        if self.config.error_scale <= 0.0 {
            return Err(invalid("errorScale must be > 0".to_string()));
        }
        Ok(())
    }

    /// Serialize the policy to pretty JSON.
    pub fn to_json_string(&self) -> Result<String, AdaptiveError> {
        serde_json::to_string_pretty(self)
            .map_err(|err| AdaptiveError::InvalidPolicy(err.to_string()))
    }

    /// Register an arm id if not already present (preserves order).
    pub fn register_arm(&mut self, arm: impl Into<String>) {
        let arm = arm.into();
        if !arm.trim().is_empty() && !self.arms.iter().any(|existing| existing == &arm) {
            self.arms.push(arm);
        }
    }

    /// Lookup arm stats using hierarchical context fallback.
    fn arm_stats_for<'a>(
        &'a self,
        context: &AdaptiveContext,
        arm: &str,
    ) -> (&'a AdaptiveArmStats, String) {
        let keys = context.keys();
        for key in &keys {
            if let Some(stats) = self
                .contexts
                .get(key)
                .and_then(|map| map.get(arm))
                .filter(|stats| stats.count >= self.config.min_context_samples)
            {
                return (stats, key.clone());
            }
        }
        // Use sparse higher-context stats even below min_context_samples if no
        // fully tuned level exists (with lower weight naturally from count).
        for key in &keys[..keys.len().saturating_sub(1)] {
            if let Some(stats) = self.contexts.get(key).and_then(|map| map.get(arm)) {
                if stats.count > 0.0 {
                    return (stats, key.clone());
                }
            }
        }
        let global = self.global.get(arm).unwrap_or(&EMPTY_ARM_STATS);
        (global, "*".to_string())
    }

    /// Compute per-arm UCB utilities and softmax probabilities.
    pub fn utilities(
        &self,
        context: &AdaptiveContext,
    ) -> (BTreeMap<String, f64>, BTreeMap<String, f64>, String) {
        let mut final_utilities = BTreeMap::new();
        let mut resolved_key = "*".to_string();
        let mut total_count = 0.0;
        let mut arm_stats = Vec::new();
        for arm in &self.arms {
            let (stats, key) = self.arm_stats_for(context, arm);
            resolved_key = key;
            let count = stats.count.max(0.0);
            total_count += count + self.config.prior_count;
            arm_stats.push((arm.clone(), count, stats.mean_reward(), stats.count > 0.0));
        }
        let exploration = self.config.exploration;
        for (arm, count, mean_reward, trained) in arm_stats {
            let mean = if trained { mean_reward } else { 0.5 };
            let bonus = exploration
                * ((total_count + 1.0).ln() / (count + self.config.prior_count + 1.0)).sqrt();
            final_utilities.insert(arm, mean + bonus);
        }
        let max_utility = final_utilities
            .values()
            .cloned()
            .fold(f64::NEG_INFINITY, f64::max);
        let temperature = self.config.temperature.max(1e-6);
        let mut exp_weights = BTreeMap::new();
        let mut sum = 0.0;
        for (arm, utility) in &final_utilities {
            let value = ((utility - max_utility) / temperature).exp();
            exp_weights.insert(arm.clone(), value);
            sum += value;
        }
        let probabilities = exp_weights
            .into_iter()
            .map(|(arm, weight)| {
                (
                    arm,
                    if sum > 0.0 {
                        weight / sum
                    } else {
                        1.0 / self.arms.len() as f64
                    },
                )
            })
            .collect();
        (final_utilities, probabilities, resolved_key)
    }

    /// Deterministically select an arm for a context using the seeded RNG.
    pub fn select(&self, context: &AdaptiveContext, rng: &mut Rng) -> Option<AdaptiveSelection> {
        if self.arms.is_empty() {
            return None;
        }
        let normalized = context.clone().normalized();
        let (utilities, probabilities, context_key) = self.utilities(&normalized);
        let probs: Vec<f64> = self
            .arms
            .iter()
            .map(|arm| probabilities.get(arm).copied().unwrap_or(0.0))
            .collect();
        let idx = rng.weighted_index(&probs);
        let arm = self
            .arms
            .get(idx)
            .cloned()
            .unwrap_or_else(|| self.arms[0].clone());
        let informed = context_key != "*"
            || self
                .global
                .get(&arm)
                .map(|stats| stats.count > 0.0)
                .unwrap_or(false);
        Some(AdaptiveSelection {
            arm,
            context_key,
            probabilities,
            utilities,
            informed,
        })
    }

    /// Deterministically select using a seed (convenience for stateless calls).
    pub fn select_seeded(&self, context: &AdaptiveContext, seed: u64) -> Option<AdaptiveSelection> {
        let mut rng = Rng::new(seed);
        self.select(context, &mut rng)
    }

    /// Apply one feedback update to full/coarse/global context stats.
    pub fn observe_feedback(&mut self, feedback: &AdaptiveFeedback) {
        let context = feedback.context.clone().normalized();
        let reward = reward_from_error(
            feedback.absolute_error,
            feedback.interval_covered,
            &self.config,
        );
        let weight = if feedback.weight.is_finite() {
            feedback.weight.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if weight <= 0.0 {
            return;
        }
        self.register_arm(feedback.arm.clone());
        let keys = context.keys();
        for key in keys.iter().take(2) {
            self.contexts
                .entry(key.clone())
                .or_default()
                .entry(feedback.arm.clone())
                .or_default()
                .observe(reward, weight, self.config.discount);
        }
        self.global
            .entry(feedback.arm.clone())
            .or_default()
            .observe(reward, weight, self.config.discount);
        self.updates = self.updates.saturating_add(1);
        self.recent.push(feedback.clone());
        if self.recent.len() > 128 {
            let excess = self.recent.len() - 128;
            self.recent.drain(..excess);
        }
    }

    /// Observe a trusted measurement error for a chosen strategy/context.
    pub fn observe_error(
        &mut self,
        context: &AdaptiveContext,
        arm: &str,
        absolute_error: f64,
        interval_covered: Option<bool>,
        round: Option<u32>,
    ) {
        self.observe_feedback(&AdaptiveFeedback {
            context: context.clone(),
            arm: arm.to_string(),
            absolute_error,
            interval_covered,
            weight: 1.0,
            round,
        });
    }

    /// Merge/seed context stats from another policy (e.g. LODO/offline fit).
    pub fn merge_priors_from(&mut self, other: &AdaptivePolicy) {
        for arm in &other.arms {
            self.register_arm(arm.clone());
        }
        for (key, map) in &other.contexts {
            let target = self.contexts.entry(key.clone()).or_default();
            for (arm, stats) in map {
                let target_stats = target.entry(arm.clone()).or_default();
                target_stats.weight += stats.weight;
                target_stats.weighted_reward += stats.weighted_reward;
                target_stats.count += stats.count;
            }
        }
        for (arm, stats) in &other.global {
            let target = self.global.entry(arm.clone()).or_default();
            target.weight += stats.weight;
            target.weighted_reward += stats.weighted_reward;
            target.count += stats.count;
        }
    }

    /// Compact adaptive policy summary for protocol/diagnostics.
    pub fn summary(&self) -> AdaptivePolicySummary {
        AdaptivePolicySummary {
            version: self.config.version.clone(),
            arms: self.arms.clone(),
            updates: self.updates,
            context_count: self.contexts.len() as u32,
            global: self
                .arms
                .iter()
                .map(|arm| {
                    let stats = self.global.get(arm).cloned().unwrap_or_default();
                    (
                        arm.clone(),
                        AdaptiveArmSummary {
                            count: stats.count,
                            mean_reward: stats.mean_reward(),
                        },
                    )
                })
                .collect(),
        }
    }
}

static EMPTY_ARM_STATS: AdaptiveArmStats = AdaptiveArmStats {
    weight: 0.0,
    weighted_reward: 0.0,
    count: 0.0,
};

/// Compact per-arm summary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptiveArmSummary {
    /// Effective discounted count.
    pub count: f64,
    /// Mean reward 0..1.
    pub mean_reward: f64,
}

/// Adaptive policy summary for protocol/diagnostics.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct AdaptivePolicySummary {
    /// Policy/config version.
    pub version: String,
    /// Registered arms.
    pub arms: Vec<String>,
    /// Online updates applied in this state.
    pub updates: u64,
    /// Number of tuned context buckets.
    pub context_count: u32,
    /// Global stats per arm.
    pub global: BTreeMap<String, AdaptiveArmSummary>,
}

/// Online behavioral adaptation configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineBehaviorConfig {
    /// Overlay/adaptation version.
    pub version: String,
    /// Prior strength in pseudo-observations: weight of current gameplay data
    /// is `n / (n + prior_strength)` per context bucket.
    pub prior_strength: f64,
    /// Minimum observations before adjusting estimates.
    pub min_observations: f64,
    /// Maximum absolute multiplier/deviation bounds for safety.
    pub min_ratio: f64,
    /// Upper bound for ratios.
    pub max_ratio: f64,
}

impl Default for OnlineBehaviorConfig {
    fn default() -> Self {
        Self {
            version: "adaptive-behavior-2025.12.1".to_string(),
            prior_strength: 2.5,
            min_observations: 1.0,
            min_ratio: 0.05,
            max_ratio: 1.0,
        }
    }
}

impl OnlineBehaviorConfig {
    /// Validate configuration.
    pub fn validate(&self) -> Result<(), AdaptiveError> {
        if self.version.trim().is_empty() {
            return Err(AdaptiveError::InvalidPolicy(
                "behavior overlay version must not be empty".to_string(),
            ));
        }
        if !self.prior_strength.is_finite() || self.prior_strength <= 0.0 {
            return Err(AdaptiveError::InvalidPolicy(
                "priorStrength must be finite and > 0".to_string(),
            ));
        }
        if !self.min_observations.is_finite() || self.min_observations < 0.0 {
            return Err(AdaptiveError::InvalidPolicy(
                "minObservations must be finite and >= 0".to_string(),
            ));
        }
        if self.min_ratio < 0.0
            || self.max_ratio < self.min_ratio
            || !self.min_ratio.is_finite()
            || !self.max_ratio.is_finite()
        {
            return Err(AdaptiveError::InvalidPolicy(
                "ratio bounds must be finite and ordered".to_string(),
            ));
        }
        Ok(())
    }
}

/// Trusted observed player-round purchase sample for online adaptation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObservedPlayerRound {
    /// Stable player key (dedup id; not stored in committed aggregate files).
    pub player_key: String,
    /// Round number.
    pub round: u32,
    /// Side.
    pub side: Side,
    /// Round bucket label.
    pub round_bucket: String,
    /// Pre-buy cash.
    pub pre_buy_money: i32,
    /// Post-buy cash.
    pub post_buy_money: i32,
    /// Freeze-time spend.
    pub spent: i32,
    /// Post-buy equipment value.
    pub equip_value: i32,
    /// Whether the player was alive entering the round.
    pub alive_prev: bool,
    /// Observed structural buy tag if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buy_tag: Option<BuyTag>,
    /// Observation weight/confidence (0..=1).
    #[serde(default = "default_weight")]
    pub weight: f64,
}

/// Aggregate observed behavior bucket.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BehaviorObservationBucket {
    /// Weighted observations.
    pub observations: f64,
    /// Sum of weighted spend ratio (`spent / pre_buy`).
    pub spend_ratio_sum: f64,
    /// Sum of weighted equipment ratio (`equip / pre_buy`).
    pub equip_ratio_sum: f64,
    /// Sum of weighted pre-buy cash.
    pub pre_sum: f64,
    /// Sum of weighted spent.
    pub spent_sum: f64,
    /// Sum of weighted equipment value.
    pub equip_sum: f64,
    /// Weighted buy-tag counts.
    #[serde(default)]
    pub tag_counts: BTreeMap<String, f64>,
}

impl BehaviorObservationBucket {
    /// Mean spend ratio (0 when empty).
    pub fn mean_spend_ratio(&self) -> f64 {
        if self.observations > 0.0 {
            self.spend_ratio_sum / self.observations
        } else {
            0.0
        }
    }

    /// Mean equipment/pre-buy ratio (0 when empty).
    pub fn mean_equip_ratio(&self) -> f64 {
        if self.observations > 0.0 {
            self.equip_ratio_sum / self.observations
        } else {
            0.0
        }
    }

    /// Normalized tag distribution if tags were observed.
    pub fn tag_distribution(&self) -> Option<[f64; 4]> {
        let total: f64 = self.tag_counts.values().sum();
        if total <= 0.0 {
            return None;
        }
        let get = |key: &str| self.tag_counts.get(key).copied().unwrap_or(0.0) / total;
        Some([get("full"), get("half"), get("force"), get("eco")])
    }
}

/// Bounded online behavioral overlay derived from current gameplay.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineBehaviorOverlay {
    /// Configuration/version.
    pub config: OnlineBehaviorConfig,
    /// Bucketed observed behavior keyed by `side|bucket`, `side`, and `*`.
    #[serde(default)]
    pub buckets: BTreeMap<String, BehaviorObservationBucket>,
    /// Seen sample dedup ids (bounded).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seen: Vec<String>,
    /// Global evidence summary of samples used.
    #[serde(default)]
    pub evidence: EvidenceSummary,
}

/// Adjustment supplied to an estimator/forecaster from the online overlay.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BehaviorOverlayAdjustment {
    /// Number of effective observations in the matched bucket.
    pub observations: f64,
    /// Blend weight `n / (n + prior_strength)` (0 when no data).
    pub blend_weight: f64,
    /// Observed mean spend ratio when data exists.
    pub observed_spend_ratio: Option<f64>,
    /// Observed mean equipment/pre ratio when data exists.
    pub observed_equip_ratio: Option<f64>,
    /// Observed tag distribution when observed.
    pub observed_tag_distribution: Option<[f64; 4]>,
    /// Bucket key used.
    pub bucket_key: String,
    /// Version label.
    pub version: String,
}

impl BehaviorOverlayAdjustment {
    /// Whether the overlay has enough data to influence estimates.
    pub fn is_active(&self, config: &OnlineBehaviorConfig) -> bool {
        self.observations >= config.min_observations && self.blend_weight > 0.0
    }
}

impl OnlineBehaviorOverlay {
    /// Create an empty overlay with default config.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create from a config.
    pub fn with_config(config: OnlineBehaviorConfig) -> Self {
        Self {
            config,
            ..Default::default()
        }
    }

    /// Ingest a trusted observed player-round purchase sample.
    ///
    /// Duplicate `(side, round, player_key)` samples are ignored so snapshot
    /// rebuilds/replays never double-count the same observation. Invalid/
    /// non-finite inputs are ignored.
    pub fn observe_player_round(&mut self, sample: &ObservedPlayerRound) -> bool {
        if sample.player_key.trim().is_empty() || sample.round == 0 {
            return false;
        }
        let weight = if sample.weight.is_finite() {
            sample.weight.clamp(0.05, 1.0)
        } else {
            return false;
        };
        if sample.pre_buy_money <= 0 {
            return false;
        }
        let pre = sample.pre_buy_money as f64;
        let spent = sample.spent.max(0) as f64;
        let post = sample.post_buy_money.max(0) as f64;
        let equip = sample.equip_value.max(0) as f64;
        if !(spent.is_finite() && post.is_finite() && equip.is_finite()) {
            return false;
        }
        let spend_ratio = (spent / pre).clamp(self.config.min_ratio, self.config.max_ratio);
        let equip_ratio = (equip / pre).clamp(0.0, 2.0);
        let dedup = format!(
            "{}:{}:{}",
            sample.side.as_str(),
            sample.round,
            sample.player_key.trim().to_ascii_lowercase()
        );
        if self.seen.iter().any(|item| item == &dedup) {
            return false;
        }
        self.seen.push(dedup);
        if self.seen.len() > 512 {
            let excess = self.seen.len() - 512;
            self.seen.drain(..excess);
        }
        let bucket = sample.round_bucket.trim().to_ascii_lowercase();
        let side_key = sample.side.as_str().to_ascii_lowercase();
        let keys = [
            format!("{side_key}|{bucket}"),
            side_key.clone(),
            "*".to_string(),
        ];
        let inferred_tag = sample.buy_tag.or({
            // Coarse observed loadout tag fallback from equipment value.
            if equip <= 0.0 {
                None
            } else if equip >= 3500.0 {
                Some(BuyTag::Full)
            } else if equip >= 2000.0 {
                Some(BuyTag::Half)
            } else if equip >= 1000.0 {
                Some(BuyTag::Force)
            } else {
                Some(BuyTag::Eco)
            }
        });
        for key in keys {
            let bucket_stats = self.buckets.entry(key).or_default();
            bucket_stats.observations += weight;
            bucket_stats.spend_ratio_sum += spend_ratio * weight;
            bucket_stats.equip_ratio_sum += equip_ratio * weight;
            bucket_stats.pre_sum += pre * weight;
            bucket_stats.spent_sum += spent * weight;
            bucket_stats.equip_sum += equip * weight;
            if let Some(tag) = inferred_tag {
                *bucket_stats
                    .tag_counts
                    .entry(tag.as_str().to_string())
                    .or_insert(0.0) += weight;
            }
        }
        self.evidence.record_source("online_behavior");
        self.evidence.observations_accepted += 1;
        true
    }

    /// Compute the overlay adjustment for a side/round bucket.
    pub fn adjustment(&self, side: Side, bucket: &str) -> BehaviorOverlayAdjustment {
        let side_key = side.as_str().to_ascii_lowercase();
        let bucket_key = bucket.trim().to_ascii_lowercase();
        let keys = [format!("{side_key}|{bucket_key}"), side_key.clone()];
        for key in keys {
            if let Some(stats) = self.buckets.get(&key) {
                if stats.observations > 0.0 {
                    let blend = stats.observations
                        / (stats.observations + self.config.prior_strength.max(1e-6));
                    return BehaviorOverlayAdjustment {
                        observations: stats.observations,
                        blend_weight: blend.clamp(0.0, 1.0),
                        observed_spend_ratio: Some(stats.mean_spend_ratio()),
                        observed_equip_ratio: Some(stats.mean_equip_ratio()),
                        observed_tag_distribution: stats.tag_distribution(),
                        bucket_key: key,
                        version: self.config.version.clone(),
                    };
                }
            }
        }
        BehaviorOverlayAdjustment {
            version: self.config.version.clone(),
            bucket_key: format!("{side_key}|{bucket_key}"),
            ..Default::default()
        }
    }

    /// Apply the overlay to a model spend prediction and pre-buy cash.
    pub fn adjust_spend(
        &self,
        behavior: &EnemyBehaviorCalibration,
        side: Side,
        bucket: &str,
        pre_buy: f64,
        model_spend: f64,
    ) -> f64 {
        let adjustment = self.adjustment(side, bucket);
        if !adjustment.is_active(&self.config) {
            return model_spend.clamp(0.0, pre_buy.max(0.0));
        }
        let Some(obs_ratio) = adjustment.observed_spend_ratio else {
            return model_spend.clamp(0.0, pre_buy.max(0.0));
        };
        let prior_ratio = behavior
            .static_bucket(side, bucket)
            .map(|stats| {
                if stats.pre_mean > 0.0 {
                    (stats.spent_mean / stats.pre_mean).clamp(0.0, 1.0)
                } else {
                    0.65
                }
            })
            .unwrap_or(0.65);
        let blended_ratio =
            (1.0 - adjustment.blend_weight) * prior_ratio + adjustment.blend_weight * obs_ratio;
        let observed_target = pre_buy.max(0.0) * blended_ratio;
        let model_weight = (1.0 - adjustment.blend_weight).clamp(0.0, 1.0);
        (model_weight * model_spend + (1.0 - model_weight) * observed_target)
            .clamp(0.0, pre_buy.max(0.0))
    }

    /// Apply the overlay as an equipment-value ratio multiplier bounded safely.
    pub fn adjust_equip(
        &self,
        behavior: &EnemyBehaviorCalibration,
        side: Side,
        bucket: &str,
        model_equip: f64,
    ) -> f64 {
        let adjustment = self.adjustment(side, bucket);
        if !adjustment.is_active(&self.config) {
            return model_equip.max(0.0);
        }
        let (Some(obs_ratio), Some(prior)) = (
            adjustment.observed_equip_ratio,
            behavior.static_bucket(side, bucket),
        ) else {
            return model_equip.max(0.0);
        };
        let prior_ratio = if prior.pre_mean > 0.0 {
            prior.equip_mean / prior.pre_mean
        } else {
            0.0
        };
        if prior_ratio <= 1e-6 {
            return model_equip.max(0.0);
        }
        let blended_ratio =
            (1.0 - adjustment.blend_weight) * prior_ratio + adjustment.blend_weight * obs_ratio;
        let multiplier = (blended_ratio / prior_ratio).clamp(0.6, 1.6);
        let blended_multiplier = 1.0 + adjustment.blend_weight * (multiplier - 1.0);
        (model_equip.max(0.0) * blended_multiplier).clamp(0.0, 8500.0)
    }

    /// Blend observed buy-tag distribution with a model distribution.
    pub fn blend_tag_distribution(
        &self,
        side: Side,
        bucket: &str,
        model_probs: [f64; 4],
    ) -> ([f64; 4], f64) {
        let adjustment = self.adjustment(side, bucket);
        if !adjustment.is_active(&self.config) {
            return (model_probs, 0.0);
        }
        let Some(observed) = adjustment.observed_tag_distribution else {
            return (model_probs, 0.0);
        };
        let w = adjustment.blend_weight.clamp(0.0, 1.0);
        let mut out = [0.0; 4];
        let mut sum = 0.0;
        for idx in 0..4 {
            out[idx] = (1.0 - w) * model_probs[idx] + w * observed[idx];
            sum += out[idx];
        }
        if sum > 0.0 {
            for value in &mut out {
                *value /= sum;
            }
        }
        (out, w)
    }

    /// Compact summary for protocol/diagnostics.
    pub fn summary(&self) -> OnlineBehaviorOverlaySummary {
        OnlineBehaviorOverlaySummary {
            version: self.config.version.clone(),
            observations: self.evidence.observations_accepted,
            buckets: self
                .buckets
                .iter()
                .filter(|(key, _)| *key == "*")
                .map(|(key, stats)| {
                    (
                        key.clone(),
                        OnlineBehaviorBucketSummary {
                            observations: stats.observations,
                            mean_spend_ratio: stats.mean_spend_ratio(),
                            mean_equip_ratio: stats.mean_equip_ratio(),
                        },
                    )
                })
                .collect(),
            evidence: self.evidence.clone(),
        }
    }

    /// Rebuild an overlay from normalized round snapshots' trusted direct
    /// observations that expose pre-buy/spend fields (GSI/vision/manual
    /// sources; inferred rows ignored; observations deduplicated).
    pub fn from_snapshots<'a>(
        snapshots: impl IntoIterator<Item = &'a super::observations::RoundObservationSnapshot>,
    ) -> Self {
        let mut overlay = Self::new();
        for snapshot in snapshots {
            let round = snapshot.round;
            let bucket =
                round_bucket(round, crate::rules::start_money_for_round(round)).to_string();
            for player in &snapshot.players {
                if player.source != crate::provenance::Source::Gsi
                    && player.source != crate::provenance::Source::Vision
                {
                    continue;
                }
                let Some(key) = player.player_id.clone().or_else(|| player.name.clone()) else {
                    continue;
                };
                let (Some(side), Some(pre), Some(post), Some(equip)) = (
                    player.side,
                    player.pre_buy_money,
                    player.money,
                    player.equipment_value,
                ) else {
                    continue;
                };
                let spent = player.spent.unwrap_or((pre - post).max(0));
                overlay.observe_player_round(&ObservedPlayerRound {
                    player_key: key,
                    round,
                    side,
                    round_bucket: bucket.clone(),
                    pre_buy_money: pre,
                    post_buy_money: post,
                    spent,
                    equip_value: equip,
                    alive_prev: player.alive.unwrap_or(true),
                    buy_tag: None,
                    weight: if player.source == crate::provenance::Source::Gsi {
                        1.0
                    } else {
                        f64::from(player.confidence.clamp(0.3, 0.9))
                    },
                });
            }
            for row in &snapshot.scoreboard {
                if row.source != crate::provenance::Source::Gsi
                    && row.source != crate::provenance::Source::Vision
                {
                    continue;
                }
                let Some(key) = row.player_id.clone().or_else(|| row.name.clone()) else {
                    continue;
                };
                let (Some(side), Some(pre), Some(post), Some(equip)) =
                    (row.side, row.pre_buy_money, row.money, row.equipment_value)
                else {
                    continue;
                };
                let spent = row.spent.unwrap_or((pre - post).max(0));
                overlay.observe_player_round(&ObservedPlayerRound {
                    player_key: key,
                    round,
                    side,
                    round_bucket: bucket.clone(),
                    pre_buy_money: pre,
                    post_buy_money: post,
                    spent,
                    equip_value: equip,
                    alive_prev: row.alive.unwrap_or(true),
                    buy_tag: None,
                    weight: if row.source == crate::provenance::Source::Gsi {
                        1.0
                    } else {
                        f64::from(row.confidence.clamp(0.3, 0.9))
                    },
                });
            }
        }
        overlay
    }

    /// Rebuild an overlay from a ledger's normalized rounds.
    pub fn from_ledger(ledger: &ObservationLedger) -> Self {
        Self::from_snapshots(ledger.rounds())
    }

    /// Rebuild an overlay from explicit observed player-round samples.
    pub fn from_samples(samples: &[ObservedPlayerRound]) -> Self {
        let mut overlay = Self::new();
        for sample in samples {
            overlay.observe_player_round(sample);
        }
        overlay
    }
}

/// Compact bucket summary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineBehaviorBucketSummary {
    /// Effective observations.
    pub observations: f64,
    /// Mean observed spend ratio.
    pub mean_spend_ratio: f64,
    /// Mean observed equipment/pre ratio.
    pub mean_equip_ratio: f64,
}

/// Compact overlay summary for protocol/diagnostics.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OnlineBehaviorOverlaySummary {
    /// Overlay version.
    pub version: String,
    /// Accepted observations.
    pub observations: u64,
    /// Summary buckets.
    pub buckets: BTreeMap<String, OnlineBehaviorBucketSummary>,
    /// Evidence summary.
    pub evidence: EvidenceSummary,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enemy_economy::behavior::EnemyBehaviorCalibration;

    fn context(evidence: &[&str]) -> AdaptiveContext {
        AdaptiveContext {
            side: Some(Side::T),
            round_bucket: "mid".into(),
            score_state: "trailing".into(),
            loss_streak_bin: "2".into(),
            subject_kind: "team".into(),
            evidence: evidence.iter().map(|value| (*value).to_string()).collect(),
            own_side: Some(false),
        }
        .normalized()
    }

    #[test]
    fn bandit_is_deterministic_and_learns_better_arm() {
        let mut policy = AdaptivePolicy::default();
        let ctx = context(&["killfeed"]);
        policy.observe_error(&ctx, "generic-rules", 3000.0, Some(false), Some(1));
        policy.observe_error(&ctx, "generic-rules", 3200.0, Some(false), Some(2));
        policy.observe_error(&ctx, "enemy-economy-particle", 500.0, Some(true), Some(1));
        policy.observe_error(&ctx, "enemy-economy-particle", 450.0, Some(true), Some(2));
        policy.observe_error(&ctx, "enemy-economy-intervals", 4000.0, Some(true), Some(1));
        policy.observe_error(&ctx, "static-prior", 6000.0, Some(true), Some(1));
        let a = policy.select_seeded(&ctx, 123).unwrap();
        let b = policy.select_seeded(&ctx, 123).unwrap();
        assert_eq!(a, b);
        // Strong enough prior differences should favor the low-error arm.
        let mut best = 0usize;
        for seed in 0..64 {
            if policy.select_seeded(&ctx, seed).unwrap().arm == "enemy-economy-particle" {
                best += 1;
            }
        }
        assert!(
            best > 40,
            "expected strong preference for best arm, got {best}/64"
        );
        assert_eq!(policy.updates, 6);
    }

    #[test]
    fn bandit_hierarchical_fallback_uses_coarse_or_global_context() {
        let mut policy = AdaptivePolicy::default();
        let coarse = AdaptiveContext {
            side: Some(Side::T),
            round_bucket: "mid".into(),
            subject_kind: "team".into(),
            evidence: vec!["killfeed".into()],
            ..Default::default()
        }
        .normalized();
        // Update full/coarse/global keys via observe_error.
        policy.observe_error(&coarse, "generic-rules", 100.0, Some(true), Some(1));
        let specific = AdaptiveContext {
            score_state: "trailing".into(),
            loss_streak_bin: "3".into(),
            ..coarse.clone()
        };
        let selection = policy.select_seeded(&specific, 7).unwrap();
        assert!(selection.informed);
        assert!(selection.probabilities.values().all(|p| *p > 0.0));
        assert!((selection.probabilities.values().sum::<f64>() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn builtin_calibrated_policy_parses_and_has_context_priors() {
        let policy = AdaptivePolicy::builtin();
        policy.validate().unwrap();
        assert_eq!(policy.config.version, "adaptive-2025.12.1");
        assert_eq!(policy.arms.len(), 4);
        assert!(!policy.global.is_empty());
        assert!(!policy.contexts.is_empty());
        for (key, arms) in &policy.contexts {
            assert!(!key.is_empty());
            for stats in arms.values() {
                assert!(stats.count > 0.0);
                assert!(stats.weight > 0.0);
                assert!(stats.weighted_reward >= 0.0);
            }
        }
    }

    #[test]
    fn policy_validate_and_round_trip() {
        let policy = AdaptivePolicy::default();
        policy.validate().unwrap();
        let text = policy.to_json_string().unwrap();
        let parsed = AdaptivePolicy::from_json_str(&text).unwrap();
        assert_eq!(parsed, policy);
        let mut bad = policy.clone();
        bad.config.discount = 0.0;
        assert!(bad.validate().is_err());
        let mut bad = policy;
        bad.arms.clear();
        assert!(bad.validate().is_err());
    }

    #[test]
    fn online_behavior_overlay_blends_observed_decisions_and_dedups() {
        let behavior = EnemyBehaviorCalibration::builtin();
        let mut overlay = OnlineBehaviorOverlay::new();
        let sample = ObservedPlayerRound {
            player_key: "local".into(),
            round: 5,
            side: Side::T,
            round_bucket: "mid".into(),
            pre_buy_money: 4000,
            post_buy_money: 500,
            spent: 3500,
            equip_value: 3800,
            alive_prev: true,
            buy_tag: Some(BuyTag::Full),
            weight: 1.0,
        };
        assert!(overlay.observe_player_round(&sample));
        assert!(!overlay.observe_player_round(&sample), "duplicate ignored");
        for round in 6..=9 {
            overlay.observe_player_round(&ObservedPlayerRound {
                round,
                pre_buy_money: 4000,
                post_buy_money: 1000,
                spent: 3000,
                equip_value: 3600,
                ..sample.clone()
            });
        }
        let adjustment = overlay.adjustment(Side::T, "mid");
        assert!(adjustment.observations >= 5.0);
        assert!(adjustment.blend_weight > 0.6);
        assert!(adjustment.observed_spend_ratio.unwrap() > 0.7);
        let model_spend = 2000.0;
        let adjusted = overlay.adjust_spend(&behavior, Side::T, "mid", 4000.0, model_spend);
        assert!(
            adjusted > model_spend,
            "observed high spend ratio should adjust upward"
        );
        let (tag_probs, weight) =
            overlay.blend_tag_distribution(Side::T, "mid", [0.4, 0.3, 0.2, 0.1]);
        assert!(weight > 0.6);
        assert!((tag_probs.iter().sum::<f64>() - 1.0).abs() < 1e-9);
        // Different side has no data.
        let other = overlay.adjustment(Side::CT, "mid");
        assert_eq!(other.observations, 0.0);
        let unchanged = overlay.adjust_spend(&behavior, Side::CT, "mid", 4000.0, model_spend);
        assert_eq!(unchanged, model_spend);
    }
}
