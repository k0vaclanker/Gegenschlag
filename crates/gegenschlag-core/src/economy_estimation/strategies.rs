//! Pluggable estimation strategies, default deterministic rule-baseline,
//! legacy enemy-economy adapters and the strategy registry.
//!
//! All implementations are pure/deterministic. `RuleBaselineEstimator` is the
//! default generic strategy and supports local player/own team/enemy team/
//! concrete sides/players using exact rules, calibrated behavior priors,
//! direct/scoreboard observations, manual overrides and optional online
//! behavior overlay. The existing enemy-economy particle/interval/static
//! estimators are adapted as alternative registered strategies preserving
//! their behavior.

use super::adaptive::OnlineBehaviorOverlay;
use super::estimates::{
    CategoricalEstimate, EconomyEstimate, EstimateBasis, EstimateResponse, EstimationUnknown,
    EvidenceSummary, ModelVersions, NumericEstimate, PlayerEconomyEstimate, METRIC_EQUIP_VALUE,
    METRIC_POST_BUY_MONEY, METRIC_PRE_BUY_MONEY, METRIC_SPENT, TAG_PLAYER_BUY, TAG_TEAM_BUY,
};
use super::forecast::{ForecastOptions, ForecastRequest, ForecastResponse, RuleScenarioForecaster};
use super::observations::{RoundObservationSnapshot, MOMENT_FREEZE_END};
use super::strategy::{StrategyDescriptor, StrategyError, StrategyKind};
use super::subjects::{
    normalize_identity_key, EconomyPerspective, EconomySubject, ResolvedSubject,
};
use crate::calibration::EconomyModel;
use crate::enemy_economy::{
    apply_manual_overrides as apply_legacy_manual_overrides, EnemyBehaviorCalibration,
    EnemyEconomyEstimator, EnemyEstimatorConfig, EnemyEstimatorMethod, EnemyTeamEstimate,
    FreezeObservation, RuleIntervalEstimator, ENEMY_ESTIMATOR_VERSION,
};
use crate::loadout::BuyTag;
use crate::overrides::{EnemyTeamOverride, ManualOverrides, PlayerOverride, TeamAggregateOverride};
use crate::provenance::{Confidence, Source};
use crate::rules::{LossBonusTracker, RuleTable, Side};
use crate::vision::BombEventKind;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version for the generic rules-baseline implementation.
pub const RULES_BASELINE_VERSION: &str = "economy-rules-baseline-2025.12.1";
/// Version for the deterministic scenario forecaster.
pub const SCENARIO_FORECAST_VERSION: &str = "economy-scenario-forecast-2025.12.1";

/// Options controlling an estimation request.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EstimateOptions {
    /// Optional strategy id override (registry/engine selection).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<String>,
    /// Deterministic PRNG seed.
    #[serde(default = "default_seed")]
    pub seed: u64,
    /// Particle count for particle strategies.
    #[serde(default = "default_particles")]
    pub particles: usize,
    /// Lower posterior quantile.
    #[serde(default = "default_low_q")]
    pub interval_low_quantile: f64,
    /// Upper posterior quantile.
    #[serde(default = "default_high_q")]
    pub interval_high_quantile: f64,
    /// Optional interval inflation override.
    #[serde(default)]
    pub interval_inflation: Option<f64>,
    /// Include per-player estimates when roster resolved.
    #[serde(default = "default_true")]
    pub include_players: bool,
    /// Assimilate scoreboard money/equipment rows.
    #[serde(default = "default_true")]
    pub use_scoreboard_money: bool,
    /// Assimilate direct spectated-manual rows.
    #[serde(default = "default_true")]
    pub use_direct_players: bool,
}

fn default_seed() -> u64 {
    0x4745_4745_4E53_4348
}
fn default_particles() -> usize {
    256
}
fn default_low_q() -> f64 {
    0.1
}
fn default_high_q() -> f64 {
    0.9
}
fn default_true() -> bool {
    true
}

impl Default for EstimateOptions {
    fn default() -> Self {
        Self {
            strategy: None,
            seed: default_seed(),
            particles: default_particles(),
            interval_low_quantile: default_low_q(),
            interval_high_quantile: default_high_q(),
            interval_inflation: None,
            include_players: true,
            use_scoreboard_money: true,
            use_direct_players: true,
        }
    }
}

/// Request for generic estimation of one or more subjects.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EstimateRequest {
    /// Round being estimated.
    pub round: u32,
    /// Observer perspective for relative subjects/manual overrides.
    #[serde(default)]
    pub perspective: EconomyPerspective,
    /// Requested subjects (empty => own+enemy teams by default in callers).
    pub subjects: Vec<EconomySubject>,
    /// Completed causal history frames before `observations` (ordered).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<RoundObservationSnapshot>,
    /// Current round freeze observations.
    #[serde(default)]
    pub observations: RoundObservationSnapshot,
    /// Manual overrides (first-class, precedence GSI > manual > vision > inferred).
    #[serde(default)]
    pub manual: ManualOverrides,
    /// Estimation options.
    #[serde(default)]
    pub options: EstimateOptions,
}

/// Strategy context created from the active economy model (+ optional online
/// behavior overlay).
#[derive(Clone, Debug)]
pub struct StrategyContext {
    /// Active rules table.
    pub rules: RuleTable,
    /// Active behavior calibration.
    pub behavior: EnemyBehaviorCalibration,
    /// Calibration version label.
    pub calibration_version: String,
    /// Ruleset version label.
    pub ruleset_version: String,
    /// Model/source label.
    pub model_source: String,
    /// Optional online behavior overlay.
    pub overlay: Option<OnlineBehaviorOverlay>,
    /// Optional calibrated future-outcome probability model override (None
    /// uses the embedded built-in fixture in the forecaster).
    pub future_outcome_model: Option<crate::economy_estimation::FutureOutcomeModel>,
    /// Optional forecast interval conformal calibration override (None uses
    /// the embedded built-in fixture in the forecaster).
    pub forecast_interval_calibration:
        Option<crate::economy_estimation::ForecastIntervalCalibration>,
}

impl StrategyContext {
    /// Build from an `EconomyModel`.
    pub fn from_model(model: &EconomyModel, overlay: Option<OnlineBehaviorOverlay>) -> Self {
        let behavior = model
            .enemy_behavior
            .clone()
            .unwrap_or_else(EnemyBehaviorCalibration::builtin);
        Self {
            rules: model.rules.clone(),
            calibration_version: model.calibration.version.clone(),
            ruleset_version: model.rules.ruleset_version.clone(),
            behavior,
            model_source: model.source.clone(),
            overlay,
            future_outcome_model: model.future_outcome_model.clone(),
            forecast_interval_calibration: model.forecast_interval_calibration.clone(),
        }
    }
}

/// Pluggable economy estimator.
pub trait EconomyEstimator {
    /// Strategy descriptor.
    fn descriptor(&self) -> StrategyDescriptor;
    /// Whether the strategy can estimate this subject selector.
    fn supports(&self, subject: &EconomySubject) -> bool;
    /// Estimate requested subjects.
    fn estimate(&mut self, request: &EstimateRequest) -> Result<EstimateResponse, StrategyError>;
}

/// Pluggable economy forecaster.
pub trait EconomyForecaster {
    /// Strategy descriptor.
    fn descriptor(&self) -> StrategyDescriptor;
    /// Whether the forecaster supports this subject selector.
    fn supports(&self, subject: &EconomySubject) -> bool;
    /// Forecast requested subjects.
    fn forecast(&self, request: &ForecastRequest) -> Result<ForecastResponse, StrategyError>;
}

/// Factory for estimator instances.
pub trait EstimatorFactory {
    /// Descriptor of created strategy.
    fn descriptor(&self) -> StrategyDescriptor;
    /// Create a new strategy instance from context.
    fn create(&self, context: &StrategyContext) -> Box<dyn EconomyEstimator>;
}

/// Factory for forecaster instances.
pub trait ForecasterFactory {
    /// Descriptor of created strategy.
    fn descriptor(&self) -> StrategyDescriptor;
    /// Create a new strategy instance from context.
    fn create(&self, context: &StrategyContext) -> Box<dyn EconomyForecaster>;
}

/// Registry of estimator/forecaster factories with default selection.
pub struct StrategyRegistry {
    estimators: BTreeMap<String, Box<dyn EstimatorFactory>>,
    forecasters: BTreeMap<String, Box<dyn ForecasterFactory>>,
    default_estimator: String,
    default_forecaster: String,
}

impl std::fmt::Debug for StrategyRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StrategyRegistry")
            .field("estimators", &self.estimators.keys().collect::<Vec<_>>())
            .field("forecasters", &self.forecasters.keys().collect::<Vec<_>>())
            .field("default_estimator", &self.default_estimator)
            .field("default_forecaster", &self.default_forecaster)
            .finish()
    }
}

impl Default for StrategyRegistry {
    fn default() -> Self {
        Self::builtin()
    }
}

impl StrategyRegistry {
    /// Create an empty registry.
    pub fn new() -> Self {
        Self {
            estimators: BTreeMap::new(),
            forecasters: BTreeMap::new(),
            default_estimator: "generic-rules".to_string(),
            default_forecaster: "scenario-rules".to_string(),
        }
    }

    /// Register default built-in strategies.
    pub fn builtin() -> Self {
        let mut registry = Self::new();
        registry.register_estimator(Box::new(RuleBaselineFactory));
        registry.register_estimator(Box::new(LegacyEstimatorFactory::new(
            "enemy-economy-particle",
            LegacyEstimatorKind::ParticleFilter,
        )));
        registry.register_estimator(Box::new(LegacyEstimatorFactory::new(
            "enemy-economy-intervals",
            LegacyEstimatorKind::RuleIntervals,
        )));
        registry.register_estimator(Box::new(LegacyEstimatorFactory::new(
            "static-prior",
            LegacyEstimatorKind::StaticPrior,
        )));
        registry.register_forecaster(Box::new(ScenarioForecastFactory));
        registry
    }

    /// Register an estimator factory.
    pub fn register_estimator(&mut self, factory: Box<dyn EstimatorFactory>) {
        self.estimators.insert(factory.descriptor().id, factory);
    }

    /// Register a forecaster factory.
    pub fn register_forecaster(&mut self, factory: Box<dyn ForecasterFactory>) {
        self.forecasters.insert(factory.descriptor().id, factory);
    }

    /// Set default estimator id.
    pub fn set_default_estimator(&mut self, id: impl Into<String>) {
        self.default_estimator = id.into();
    }

    /// Set default forecaster id.
    pub fn set_default_forecaster(&mut self, id: impl Into<String>) {
        self.default_forecaster = id.into();
    }

    /// Default estimator id.
    pub fn default_estimator(&self) -> &str {
        &self.default_estimator
    }

    /// Default forecaster id.
    pub fn default_forecaster(&self) -> &str {
        &self.default_forecaster
    }

    /// Registered estimator descriptors.
    pub fn estimator_descriptors(&self) -> Vec<StrategyDescriptor> {
        self.estimators
            .values()
            .map(|factory| factory.descriptor())
            .collect()
    }

    /// Registered forecaster descriptors.
    pub fn forecaster_descriptors(&self) -> Vec<StrategyDescriptor> {
        self.forecasters
            .values()
            .map(|factory| factory.descriptor())
            .collect()
    }

    /// Create an estimator by id (or default when `None`).
    pub fn create_estimator(
        &self,
        id: Option<&str>,
        context: &StrategyContext,
    ) -> Result<Box<dyn EconomyEstimator>, StrategyError> {
        let id = id.unwrap_or(&self.default_estimator);
        let factory = self
            .estimators
            .get(id)
            .ok_or_else(|| StrategyError::UnknownStrategy(id.to_string()))?;
        Ok(factory.create(context))
    }

    /// Create a forecaster by id (or default when `None`).
    pub fn create_forecaster(
        &self,
        id: Option<&str>,
        context: &StrategyContext,
    ) -> Result<Box<dyn EconomyForecaster>, StrategyError> {
        let id = id.unwrap_or(&self.default_forecaster);
        let factory = self
            .forecasters
            .get(id)
            .ok_or_else(|| StrategyError::UnknownStrategy(id.to_string()))?;
        Ok(factory.create(context))
    }
}

// ---------------------------------------------------------------------------
// Default deterministic rule/calibrated-prior baseline
// ---------------------------------------------------------------------------

/// Factory for [`RuleBaselineEstimator`].
#[derive(Clone, Debug)]
pub struct RuleBaselineFactory;

impl EstimatorFactory for RuleBaselineFactory {
    fn descriptor(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: "generic-rules".to_string(),
            description: "Deterministic rules + calibrated behavior mean-field baseline for any team/player subject".to_string(),
            kind: StrategyKind::Estimator,
            basis: EstimateBasis::CalibratedPrior,
            versions: ModelVersions {
                strategy_id: "generic-rules".to_string(),
                estimator_version: RULES_BASELINE_VERSION.to_string(),
                calibration_version: String::new(),
                ruleset_version: String::new(),
            },
        }
    }

    fn create(&self, context: &StrategyContext) -> Box<dyn EconomyEstimator> {
        Box::new(RuleBaselineEstimator::new(context))
    }
}

/// Default generic deterministic rule/behavior baseline estimator.
#[derive(Clone, Debug)]
pub struct RuleBaselineEstimator {
    rules: RuleTable,
    behavior: EnemyBehaviorCalibration,
    versions: ModelVersions,
    overlay: Option<OnlineBehaviorOverlay>,
    model_source: String,
}

#[derive(Clone, Copy, Debug, Default)]
struct BVal {
    p: f64,
    l: f64,
    h: f64,
}

impl BVal {
    fn exact(value: f64) -> Self {
        Self {
            p: value,
            l: value,
            h: value,
        }
    }

    fn new(point: f64, low: f64, high: f64) -> Self {
        let (l, h) = if low <= high {
            (low, high)
        } else {
            (high, low)
        };
        Self {
            p: point,
            l: l.min(point),
            h: h.max(point),
        }
    }

    fn add(self, other: Self) -> Self {
        Self::new(self.p + other.p, self.l + other.l, self.h + other.h)
    }

    fn sub(self, other: Self) -> Self {
        Self::new(self.p - other.p, self.l - other.h, self.h - other.l)
    }

    fn scale(self, factor: f64) -> Self {
        Self::new(self.p * factor, self.l * factor, self.h * factor)
    }

    fn clamp(self, low: f64, high: f64) -> Self {
        Self::new(
            self.p.clamp(low, high),
            self.l.clamp(low, high),
            self.h.clamp(low, high),
        )
    }
}

#[derive(Clone, Debug)]
struct SimSlot {
    key: Option<String>,
    name: Option<String>,
    identified: bool,
    cash: BVal,
    equip: BVal,
    alive_prev: f64,
    pre_buy: BVal,
    post_buy: BVal,
    spent: BVal,
    buy_tag: BuyTag,
    direct_post_source: Option<Source>,
    direct_equip_source: Option<Source>,
}

impl SimSlot {
    fn new(key: Option<String>, name: Option<String>, cash: BVal) -> Self {
        let identified = key.is_some() || name.is_some();
        Self {
            key,
            name,
            identified,
            cash,
            equip: BVal::exact(0.0),
            alive_prev: 1.0,
            pre_buy: cash,
            post_buy: cash,
            spent: BVal::exact(0.0),
            buy_tag: BuyTag::Eco,
            direct_post_source: None,
            direct_equip_source: None,
        }
    }
}

#[derive(Clone, Debug)]
struct SideSim {
    side: Side,
    slots: Vec<SimSlot>,
    roster_known: bool,
}

impl RuleBaselineEstimator {
    /// Build a baseline estimator from context.
    pub fn new(context: &StrategyContext) -> Self {
        let versions = ModelVersions {
            strategy_id: "generic-rules".to_string(),
            estimator_version: RULES_BASELINE_VERSION.to_string(),
            calibration_version: context.calibration_version.clone(),
            ruleset_version: context.ruleset_version.clone(),
        };
        Self {
            rules: context.rules.clone(),
            behavior: context.behavior.clone(),
            versions,
            overlay: context.overlay.clone(),
            model_source: context.model_source.clone(),
        }
    }

    fn slot_count() -> usize {
        5
    }

    fn reset_side(&self, sim: &mut SideSim, round: u32) {
        let start = self.rules.start_money_for_round(round).unwrap_or(800) as f64;
        let existing: Vec<(Option<String>, Option<String>)> = sim
            .slots
            .iter()
            .map(|slot| (slot.key.clone(), slot.name.clone()))
            .collect();
        sim.slots = (0..Self::slot_count())
            .map(|idx| {
                let (key, name) = existing.get(idx).cloned().unwrap_or((None, None));
                let mut slot = SimSlot::new(key, name, BVal::exact(start));
                slot.equip = BVal::exact(0.0);
                slot.alive_prev = 1.0;
                slot
            })
            .collect();
    }

    fn ensure_slots(&self, sim: &mut SideSim, round: u32) {
        if sim.slots.is_empty() {
            let fallback_cash = self
                .rules
                .start_money_for_round(round)
                .map(|start| start as f64)
                .unwrap_or(800.0);
            sim.slots = (0..Self::slot_count())
                .map(|_| SimSlot::new(None, None, BVal::exact(fallback_cash)))
                .collect();
        }
    }

    fn align_roster(&self, sim: &mut SideSim, frame: &RoundObservationSnapshot) {
        let mut entries: Vec<(Option<String>, Option<String>)> = Vec::new();
        let mut push = |id: Option<String>, name: Option<String>| {
            if id.is_none() && name.is_none() {
                return;
            }
            let dup = entries.iter().any(|(existing_id, existing_name)| {
                (existing_id.is_some() && *existing_id == id)
                    || (existing_name.is_some() && *existing_name == name)
                    || (id.is_some()
                        && normalize_identity_key(existing_name.as_deref())
                            == normalize_identity_key(id.as_deref()))
            });
            if !dup {
                entries.push((id, name));
            }
        };
        for entry in &frame.roster {
            if entry.side.is_none() || entry.side == Some(sim.side) {
                push(entry.player_id.clone(), entry.name.clone());
            }
        }
        for player in &frame.players {
            if player.side.is_none() || player.side == Some(sim.side) {
                push(player.player_id.clone(), player.name.clone());
            }
        }
        for row in &frame.scoreboard {
            if row.side.is_none() || row.side == Some(sim.side) {
                push(row.player_id.clone(), row.name.clone());
            }
        }
        if entries.is_empty() {
            return;
        }
        self.ensure_slots(sim, frame.round);
        sim.roster_known = true;
        entries.truncate(sim.slots.len());
        let old = sim.slots.clone();
        let mut used = vec![false; old.len()];
        for (idx, (key, name)) in entries.into_iter().enumerate() {
            let key_norm = normalize_identity_key(key.as_deref().or(name.as_deref()));
            let found = old.iter().enumerate().position(|(old_idx, old_slot)| {
                !used[old_idx]
                    && ((key_norm.is_some()
                        && normalize_identity_key(
                            old_slot.key.as_deref().or(old_slot.name.as_deref()),
                        ) == key_norm)
                        || (name.is_some() && old_slot.name == name))
            });
            let src_idx = found
                .or_else(|| (0..old.len()).find(|old_idx| !used[*old_idx]))
                .unwrap_or(idx);
            used[src_idx] = true;
            let mut slot = old[src_idx].clone();
            if key.is_some() || slot.key.is_none() {
                slot.key = key;
            }
            if name.is_some() || slot.name.is_none() {
                slot.name = name;
            }
            slot.identified = slot.key.is_some() || slot.name.is_some();
            if idx < sim.slots.len() {
                sim.slots[idx] = slot;
            }
        }
    }

    fn public_relative(
        frame: &RoundObservationSnapshot,
        target_side: Side,
    ) -> (Option<u32>, Option<u32>, Option<u32>, Option<u32>) {
        let public = frame.public.as_ref();
        let opp = target_side.opposite();
        let score = |side: Side| match (side, public) {
            (Side::CT, Some(p)) => p.score_ct,
            (Side::T, Some(p)) => p.score_t,
            _ => None,
        };
        let loss = |side: Side| match (side, public) {
            (Side::CT, Some(p)) => p.loss_streak_ct,
            (Side::T, Some(p)) => p.loss_streak_t,
            _ => None,
        };
        (score(target_side), score(opp), loss(target_side), loss(opp))
    }

    fn team_policy_probs(
        &self,
        sim: &SideSim,
        frame: &RoundObservationSnapshot,
        round: u32,
        bucket: &str,
    ) -> [f64; 4] {
        let (score_enemy, score_local, loss_target, _) = Self::public_relative(frame, sim.side);
        let score_diff = score_enemy.unwrap_or(0) as f64 - score_local.unwrap_or(0) as f64;
        let loss_streak = loss_target.unwrap_or(0) as f64;
        let pre_sum: f64 = sim.slots.iter().map(|s| s.cash.p.max(0.0)).sum();
        let alive_prev: f64 = sim.slots.iter().map(|s| s.alive_prev.clamp(0.0, 1.0)).sum();
        let prev_equip_sum: f64 = sim
            .slots
            .iter()
            .map(|s| s.equip.p.max(0.0) * s.alive_prev.clamp(0.0, 1.0))
            .sum();
        let prev_n35: f64 = sim
            .slots
            .iter()
            .filter(|s| s.alive_prev >= 0.5 && s.equip.p >= 3500.0)
            .count() as f64;
        let features = vec![
            if sim.side == Side::T { 1.0 } else { 0.0 },
            if bucket == "pistol" { 1.0 } else { 0.0 },
            if bucket == "early" { 1.0 } else { 0.0 },
            if bucket == "late" { 1.0 } else { 0.0 },
            if bucket == "ot" { 1.0 } else { 0.0 },
            pre_sum,
            alive_prev,
            prev_equip_sum,
            prev_n35,
            loss_streak,
            score_diff,
            round as f64,
        ];
        let mut probs = self.behavior.team_policy_tree.predict(&features);
        if self.rules.start_money_for_round(round) == Some(self.rules.start_money_regulation) {
            probs = [0.0, 0.0, 0.0, 1.0];
        }
        probs
    }

    #[allow(clippy::too_many_arguments)]
    fn simulate_buy(
        &self,
        sim: &mut SideSim,
        frame: &RoundObservationSnapshot,
        round: u32,
        bucket: &str,
        overlay: Option<&OnlineBehaviorOverlay>,
        overlay_active: bool,
    ) -> f64 {
        let before_prev_equip_sum: f64 = sim
            .slots
            .iter()
            .map(|slot| slot.equip.p.max(0.0) * slot.alive_prev.clamp(0.0, 1.0))
            .sum();
        let mut probs = self.team_policy_probs(sim, frame, round, bucket);
        if overlay_active {
            if let Some(overlay) = overlay {
                let (blended, _weight) = overlay.blend_tag_distribution(sim.side, bucket, probs);
                probs = blended;
            }
        }
        let tag_classes = [
            (BuyTag::Full, probs[0]),
            (BuyTag::Half, probs[1]),
            (BuyTag::Force, probs[2]),
            (BuyTag::Eco, probs[3]),
        ];
        let (spend_res_lo, spend_res_hi) = residual_range(&self.behavior.spend_model);
        let (equip_res_lo, equip_res_hi) = residual_range(&self.behavior.equip_model);
        for slot in &mut sim.slots {
            let pre = slot.cash.clamp(0.0, self.rules.money_cap as f64);
            let alive = slot.alive_prev.clamp(0.0, 1.0);
            let carry = slot.equip.p.max(0.0) * alive;
            let mut spend_point = 0.0;
            let mut spend_by_tag = [0.0; 4];
            for (tag_idx, (tag, prob)) in tag_classes.iter().enumerate() {
                if *prob <= 0.0 {
                    continue;
                }
                let pred_alive = self.behavior.spend_model.predict(&spend_feature_vec(
                    pre.p,
                    1.0,
                    carry,
                    *tag,
                    bucket,
                    sim.side == Side::T,
                )) + self.behavior.spend_model.residual_median_for_keys(
                    &spend_residual_keys(sim.side, true, *tag, bucket, pre.p),
                );
                let pred_dead = self.behavior.spend_model.predict(&spend_feature_vec(
                    pre.p,
                    0.0,
                    0.0,
                    *tag,
                    bucket,
                    sim.side == Side::T,
                )) + self.behavior.spend_model.residual_median_for_keys(
                    &spend_residual_keys(sim.side, false, *tag, bucket, pre.p),
                );
                let pred = alive * pred_alive.max(0.0).min(pre.p.max(0.0))
                    + (1.0 - alive) * pred_dead.max(0.0).min(pre.p.max(0.0));
                spend_by_tag[tag_idx] = pred;
                spend_point += pred * *prob;
            }
            if overlay_active {
                if let Some(overlay) = overlay {
                    let adjusted = overlay.adjust_spend(
                        &self.behavior,
                        sim.side,
                        bucket,
                        pre.p.max(0.0),
                        spend_point,
                    );
                    let delta = adjusted - spend_point;
                    spend_point = adjusted;
                    for value in &mut spend_by_tag {
                        *value = (*value + delta).max(0.0);
                    }
                }
            }
            let spend = BVal::new(
                spend_point,
                spend_point + spend_res_lo,
                spend_point + spend_res_hi,
            )
            .clamp(0.0, pre.h.max(0.0));
            let spent_k = spend.p / 1000.0;
            let prev_k = carry / 1000.0;
            let mut equip_point = 0.0;
            let mut equip_by_tag = [0.0; 4];
            for (tag_idx, (tag, prob)) in tag_classes.iter().enumerate() {
                if *prob <= 0.0 {
                    continue;
                }
                let pred_alive = self.behavior.equip_model.predict(&equip_feature_vec(
                    spent_k,
                    1.0,
                    prev_k,
                    *tag,
                    bucket,
                    sim.side == Side::T,
                )) + self
                    .behavior
                    .equip_model
                    .residual_median_for_keys(&equip_residual_keys(sim.side, true, *tag, bucket));
                let pred_dead = self.behavior.equip_model.predict(&equip_feature_vec(
                    spent_k,
                    0.0,
                    0.0,
                    *tag,
                    bucket,
                    sim.side == Side::T,
                )) + self
                    .behavior
                    .equip_model
                    .residual_median_for_keys(&equip_residual_keys(sim.side, false, *tag, bucket));
                let pred = alive * pred_alive.clamp(0.0, 8500.0)
                    + (1.0 - alive) * pred_dead.clamp(0.0, 8500.0);
                equip_by_tag[tag_idx] = pred;
                equip_point += pred * *prob;
            }
            if overlay_active {
                if let Some(overlay) = overlay {
                    let adjusted =
                        overlay.adjust_equip(&self.behavior, sim.side, bucket, equip_point);
                    let delta = adjusted - equip_point;
                    equip_point = adjusted;
                    for value in &mut equip_by_tag {
                        *value = (*value + delta).max(0.0);
                    }
                }
            }
            let equip = BVal::new(
                equip_point,
                equip_point + equip_res_lo,
                equip_point + equip_res_hi,
            )
            .clamp(0.0, 8500.0);
            let post = pre.sub(spend).clamp(0.0, self.rules.money_cap as f64);
            slot.pre_buy = pre;
            slot.post_buy = post;
            slot.spent = spend;
            slot.equip = equip;
            slot.direct_post_source = None;
            slot.direct_equip_source = None;
            let equip_point_for_tag = equip.p;
            slot.buy_tag = self.behavior.player_tag_for_equip(equip_point_for_tag);
        }
        before_prev_equip_sum
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_outcome(
        &self,
        sim: &mut SideSim,
        frame: &RoundObservationSnapshot,
        round: u32,
        tracker: &mut LossBonusTracker,
    ) {
        let Some(winner) = frame
            .outcome
            .as_ref()
            .and_then(|outcome| outcome.winner)
            .or_else(|| frame.public.as_ref().and_then(|public| public.round_winner))
        else {
            return;
        };
        let opponent_side = sim.side.opposite();
        let target_won = winner == sim.side;
        let outcome = frame.outcome.clone().unwrap_or_default();
        let mut planted = outcome.planted.unwrap_or(false);
        let mut defused = outcome.defused.unwrap_or(false);
        let mut exploded = outcome.exploded.unwrap_or(false);
        for event in &frame.bomb_events {
            match event.kind {
                BombEventKind::Planted => planted = true,
                BombEventKind::Defused => {
                    planted = true;
                    defused = true;
                }
                BombEventKind::Exploded => {
                    planted = true;
                    exploded = true;
                }
                BombEventKind::Dropped | BombEventKind::PickedUp => {}
            }
        }
        let objective = defused || exploded;
        let update = tracker.record_round_with(&self.rules, round, winner);
        let target_loss_paid = if target_won {
            None
        } else if sim.side == Side::CT {
            update.ct_loss_paid
        } else {
            update.t_loss_paid
        }
        .unwrap_or(0);
        let bomb_category = if exploded {
            "exploded"
        } else if defused {
            "defused"
        } else if planted {
            "planted"
        } else {
            "none"
        };
        let kills = &frame.kills;
        let observed = !kills.is_empty();
        let mut target_dead_keys: std::collections::BTreeSet<String> =
            std::collections::BTreeSet::new();
        let mut awards_by_key: BTreeMap<String, f64> = BTreeMap::new();
        let mut awards_unknown = 0.0;
        let mut target_deaths_unmatched = 0.0f64;
        let (
            target_deaths_point,
            target_deaths_low,
            target_deaths_high,
            opponent_deaths_point,
            t_deaths_point,
            t_deaths_low,
            t_deaths_high,
        ) = if observed {
            let mut target_dead_set: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut opponent_dead_set: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut t_dead_set: std::collections::BTreeSet<String> =
                std::collections::BTreeSet::new();
            let mut side_map: BTreeMap<String, Side> = BTreeMap::new();
            for slot in &sim.slots {
                if let Some(key) =
                    normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()))
                {
                    side_map.insert(key, sim.side);
                }
            }
            for entry in &frame.roster {
                if let (Some(key), Some(side)) = (
                    normalize_identity_key(entry.player_id.as_deref().or(entry.name.as_deref())),
                    entry.side,
                ) {
                    side_map.insert(key, side);
                }
            }
            for player in &frame.players {
                if let (Some(key), Some(side)) = (
                    normalize_identity_key(player.player_id.as_deref().or(player.name.as_deref())),
                    player.side,
                ) {
                    side_map.insert(key, side);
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
                let victim_side = kill
                    .victim_side
                    .or_else(|| victim_key.as_ref().and_then(|k| side_map.get(k).copied()));
                let attacker_side = kill
                    .attacker_side
                    .or_else(|| attacker_key.as_ref().and_then(|k| side_map.get(k).copied()));
                if let Some(key) = &victim_key {
                    match victim_side {
                        Some(side) if side == sim.side => {
                            target_dead_set.insert(key.clone());
                        }
                        Some(side) if side == opponent_side => {
                            opponent_dead_set.insert(key.clone());
                        }
                        _ => {}
                    }
                    if victim_side == Some(Side::T) {
                        t_dead_set.insert(key.clone());
                    }
                } else {
                    target_deaths_unmatched += 1.0;
                }
                let is_teamkill = kill.teamkill.unwrap_or(false)
                    || (attacker_side.is_some()
                        && victim_side.is_some()
                        && attacker_side == victim_side);
                if kill.suicide.unwrap_or(false) || attacker_key.is_none() {
                    continue;
                }
                let attacker_is_target = attacker_side == Some(sim.side)
                    || (attacker_side.is_none()
                        && attacker_key.as_ref().is_some_and(|key| {
                            sim.slots.iter().any(|slot| {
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
                    if sim.slots.iter().any(|slot| {
                        normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()))
                            .as_deref()
                            == Some(key.as_str())
                    }) {
                        *awards_by_key.entry(key).or_insert(0.0) += award;
                    } else {
                        awards_unknown += award;
                    }
                } else {
                    awards_unknown += award;
                }
            }
            target_dead_keys = target_dead_set.clone();
            target_deaths_unmatched += target_dead_set.len() as f64;
            let td = target_dead_set.len() as f64;
            let od = opponent_dead_set.len() as f64;
            let tdv = t_dead_set.len() as f64;
            (td, td, td, od, tdv, tdv, tdv)
        } else {
            let patterns = self
                .behavior
                .death_patterns(sim.side, target_won, bomb_category)
                .map(|p| p.to_vec())
                .unwrap_or_else(|| self.behavior.death_patterns_fallback(sim.side, target_won));
            let total: f64 = patterns.iter().map(|p| p.weight.max(0.0)).sum();
            let mut td = 0.0;
            let mut od = 0.0;
            let mut td_lo = f64::INFINITY;
            let mut td_hi = f64::NEG_INFINITY;
            let mut od_lo = f64::INFINITY;
            let mut od_hi = f64::NEG_INFINITY;
            if total > 0.0 {
                for p in &patterns {
                    let w = p.weight.max(0.0) / total;
                    let e = p.enemy_deaths as f64;
                    let l = p.local_deaths as f64;
                    td += e * w;
                    od += l * w;
                    td_lo = td_lo.min(e);
                    td_hi = td_hi.max(e);
                    od_lo = od_lo.min(l);
                    od_hi = od_hi.max(l);
                }
            } else {
                td_lo = 0.0;
                td_hi = 5.0;
                od_lo = 0.0;
                od_hi = 5.0;
            }
            let td_pt = td.clamp(0.0, 5.0);
            let od_pt = od.clamp(0.0, 5.0);
            let (t_lo, t_hi) = if sim.side == Side::T {
                (td_lo, td_hi)
            } else {
                (od_lo, od_hi)
            };
            let t_pt = if sim.side == Side::T { td_pt } else { od_pt };
            (td_pt, td_lo, td_hi, od_pt, t_pt, t_lo, t_hi)
        };
        let _ = target_deaths_low;
        let _ = target_deaths_high;
        let _ = t_deaths_low;
        let _ = t_deaths_high;
        let kill_award_mean = if self.behavior.kda_kill_award_mean > 0.0 {
            self.behavior.kda_kill_award_mean
        } else {
            self.behavior.unknown_weapon_award_mean
        };
        let late_prob = self.behavior.late_spend_probability.clamp(0.0, 1.0);
        let late_q = &self.behavior.late_spend_quantiles;
        let late_mean = if late_q.is_empty() {
            0.0
        } else {
            late_prob * late_q.iter().sum::<f64>() / late_q.len() as f64
        };
        let late_max = late_q.iter().copied().fold(0.0_f64, f64::max);
        let slot_count = sim.slots.len().max(1);
        let timeout_zero =
            !target_won && sim.side == Side::T && !planted && winner == Side::CT && !objective;
        // Allocate unmatched target deaths across unknown keys.
        let mut unmatched = target_deaths_unmatched;
        for (idx, slot) in sim.slots.iter_mut().enumerate() {
            let key_norm = normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()));
            let dead_known = key_norm
                .as_ref()
                .map(|key| target_dead_keys.contains(key))
                .unwrap_or(false);
            let alive_after = if observed {
                if dead_known {
                    0.0
                } else if unmatched > 0.0 && key_norm.is_none() {
                    unmatched = (unmatched - 1.0).max(0.0);
                    0.0
                } else {
                    1.0
                }
            } else {
                (1.0 - target_deaths_point / slot_count as f64).clamp(0.0, 1.0)
            };
            let death_prob = 1.0 - alive_after;
            let post_after_late = slot
                .post_buy
                .sub(BVal::new(late_mean, 0.0, late_max))
                .clamp(0.0, self.rules.money_cap as f64);
            let mut income_point = 0.0;
            let mut income_low = 0.0;
            let mut income_high = 0.0;
            if target_won {
                let reward = if objective {
                    self.rules.win_reward_objective as f64
                } else {
                    self.rules.win_reward_elimination as f64
                };
                income_point += reward;
                income_low += reward;
                income_high += reward;
            } else if timeout_zero {
                income_point += target_loss_paid as f64 * death_prob;
                income_low += 0.0;
                income_high += target_loss_paid as f64;
            } else {
                let loss = target_loss_paid as f64;
                income_point += loss;
                income_low += loss;
                income_high += loss;
                if sim.side == Side::T && planted && defused {
                    let bonus = self.rules.t_defused_bonus as f64;
                    income_point += bonus;
                    income_low += bonus;
                    income_high += bonus;
                }
                if sim.side == Side::CT {
                    let per_death = self.rules.ct_team_kill_bonus_per_death as f64;
                    income_point += per_death
                        * per_death_count(observed, &t_deaths_count_frame(frame), t_deaths_point);
                    income_low += per_death
                        * if observed {
                            per_death_count(observed, &t_deaths_count_frame(frame), t_deaths_point)
                        } else {
                            0.0
                        };
                    income_high +=
                        per_death * t_deaths_count_frame(frame).max(t_deaths_point).max(0.0);
                }
            }
            if sim.side == Side::T && planted {
                let bonus = self.rules.planter_bonus as f64 / slot_count as f64;
                income_point += bonus;
                income_low += bonus;
                income_high += bonus;
            }
            if sim.side == Side::CT && target_won && defused {
                let bonus = self.rules.defuser_bonus as f64 / slot_count as f64;
                income_point += bonus;
                income_low += bonus;
                income_high += bonus;
            }
            let awards = if observed {
                key_norm
                    .as_ref()
                    .and_then(|key| awards_by_key.get(key))
                    .copied()
                    .unwrap_or(0.0)
                    + awards_unknown / slot_count as f64
            } else {
                opponent_deaths_point * kill_award_mean / slot_count as f64
            };
            income_point += awards;
            if observed {
                income_low += awards;
                income_high += awards;
            } else {
                income_low += 0.0;
                income_high +=
                    t_deaths_count_frame(frame).max(1.0) * kill_award_mean / slot_count as f64;
            }
            let income = BVal::new(income_point, income_low, income_high);
            let end_cash = post_after_late
                .add(income)
                .clamp(0.0, self.rules.money_cap as f64);
            let carry_equip = if alive_after <= 0.0 {
                BVal::exact(0.0)
            } else {
                slot.equip.scale(alive_after).clamp(0.0, 8500.0)
            };
            let _ = idx;
            slot.cash = end_cash;
            slot.equip = carry_equip;
            slot.alive_prev = alive_after;
            slot.pre_buy = end_cash;
            slot.post_buy = end_cash;
            slot.spent = BVal::exact(0.0);
            slot.buy_tag = BuyTag::Eco;
        }
    }

    fn apply_current_observations(
        &self,
        sim: &mut SideSim,
        observations: &RoundObservationSnapshot,
        options: &EstimateOptions,
        overlay_active: bool,
        assumptions: &mut Vec<String>,
    ) {
        let bucket = super::forecast::round_bucket_label(
            observations.round,
            self.rules.start_money_for_round(observations.round),
        )
        .to_string();
        // Direct/scoreboard freeze rows keyed by identity, highest precedence first.
        let mut rows: Vec<DirectRow> = Vec::new();
        if options.use_direct_players {
            for player in &observations.players {
                if player.side.is_some() && player.side != Some(sim.side) {
                    continue;
                }
                let moment = player.moment.as_deref().unwrap_or(MOMENT_FREEZE_END);
                if moment != MOMENT_FREEZE_END {
                    continue;
                }
                if player.money.is_none() && player.equipment_value.is_none() {
                    continue;
                }
                rows.push(DirectRow {
                    key: player.player_id.clone(),
                    name: player.name.clone(),
                    money: player.money,
                    equip: player.equipment_value,
                    source: player.source,
                    confidence: player.confidence,
                });
            }
        }
        if options.use_scoreboard_money {
            for row in &observations.scoreboard {
                if row.side.is_some() && row.side != Some(sim.side) {
                    continue;
                }
                let moment = row.moment.as_deref().unwrap_or(MOMENT_FREEZE_END);
                if moment != MOMENT_FREEZE_END {
                    continue;
                }
                if row.money.is_none() && row.equipment_value.is_none() {
                    continue;
                }
                rows.push(DirectRow {
                    key: row.player_id.clone(),
                    name: row.name.clone(),
                    money: row.money,
                    equip: row.equipment_value,
                    source: row.source,
                    confidence: row.confidence,
                });
            }
        }
        // Apply rows by source priority descending.
        rows.sort_by(|a, b| {
            source_priority(b.source)
                .cmp(&source_priority(a.source))
                .then_with(|| {
                    b.confidence
                        .partial_cmp(&a.confidence)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        });
        for row in rows {
            let row_key = normalize_identity_key(row.key.as_deref().or(row.name.as_deref()));
            let Some(slot_idx) = sim.slots.iter().position(|slot| {
                let slot_key = normalize_identity_key(slot.key.as_deref().or(slot.name.as_deref()));
                (row_key.is_some() && slot_key == row_key)
                    || (row.name.is_some() && slot.name == row.name)
            }) else {
                // Unmatched row: if roster not known assign sequential anonymous slots.
                if let Some(free_idx) = sim.slots.iter().position(|slot| !slot.identified) {
                    sim.slots[free_idx].key = row.key.clone();
                    sim.slots[free_idx].name = row.name.clone();
                    sim.slots[free_idx].identified = true;
                    sim.roster_known = true;
                    apply_direct_row(&mut sim.slots[free_idx], &row, assumptions);
                }
                continue;
            };
            apply_direct_row(&mut sim.slots[slot_idx], &row, assumptions);
        }
        let _ = overlay_active;
        let _ = bucket;
    }

    #[allow(clippy::too_many_arguments)]
    fn build_side_estimate(
        &self,
        sim: &SideSim,
        subject: EconomySubject,
        resolved: ResolvedSubject,
        round: u32,
        options: &EstimateOptions,
        overlay: Option<&OnlineBehaviorOverlay>,
        overlay_active: bool,
        frame: &RoundObservationSnapshot,
        manual: &ManualOverrides,
        perspective: &EconomyPerspective,
        extra_assumptions: &[String],
    ) -> EconomyEstimate {
        let side = resolved.side();
        let bucket =
            super::forecast::round_bucket_label(round, self.rules.start_money_for_round(round))
                .to_string();
        let is_half_start = self.rules.start_money_for_round(round).is_some();
        let mut assumptions: Vec<String> = extra_assumptions.to_vec();
        let mut unknowns = Vec::new();
        let slot_count = sim.slots.len().max(1) as f64;

        // Team pre-buy: half start exact rules; else sum pre-buy state.
        let team_pre = if is_half_start {
            let start = self.rules.start_money_for_round(round).unwrap_or(800) as f64;
            BVal::exact(start * slot_count)
        } else {
            let sum = sim
                .slots
                .iter()
                .fold(BVal::exact(0.0), |acc, slot| acc.add(slot.pre_buy));
            sum
        };
        let team_post = sim
            .slots
            .iter()
            .fold(BVal::exact(0.0), |acc, slot| acc.add(slot.post_buy));
        let team_spent = sim
            .slots
            .iter()
            .fold(BVal::exact(0.0), |acc, slot| acc.add(slot.spent));
        let team_equip = sim
            .slots
            .iter()
            .fold(BVal::exact(0.0), |acc, slot| acc.add(slot.equip));

        let all_post_direct = !sim.slots.is_empty()
            && sim
                .slots
                .iter()
                .all(|slot| slot.direct_post_source.is_some());
        let all_equip_direct = !sim.slots.is_empty()
            && sim
                .slots
                .iter()
                .all(|slot| slot.direct_equip_source.is_some());
        let any_post_direct = sim
            .slots
            .iter()
            .any(|slot| slot.direct_post_source.is_some());
        let any_equip_direct = sim
            .slots
            .iter()
            .any(|slot| slot.direct_equip_source.is_some());

        let dominant_source = |sources: Vec<Source>| -> Option<Source> {
            let mut best: Option<Source> = None;
            for source in sources {
                if best
                    .map(|current| source_priority(source) > source_priority(current))
                    .unwrap_or(true)
                {
                    best = Some(source);
                }
            }
            best
        };

        let pre_metric = if is_half_start {
            NumericEstimate::rules(team_pre.p)
                .with_assumption("half-start reset makes team pre-buy cash exact from rules")
        } else {
            NumericEstimate::new(
                Some(team_pre.p),
                Some(team_pre.l.max(0.0)),
                Some(team_pre.h),
                Source::Inferred,
                Confidence::Low,
                EstimateBasis::CalibratedPrior,
            )
            .with_assumption(
                "pre-buy cash propagated from rules/state + calibrated hidden-purchase model",
            )
        };
        let post_source = if all_post_direct {
            dominant_source(
                sim.slots
                    .iter()
                    .filter_map(|slot| slot.direct_post_source)
                    .collect(),
            )
            .unwrap_or(Source::Vision)
        } else {
            Source::Inferred
        };
        let post_metric = NumericEstimate::new(
            Some(team_post.p),
            Some(team_post.l.max(0.0)),
            Some(team_post.h),
            post_source,
            if all_post_direct {
                if post_source == Source::Gsi || post_source == Source::Manual {
                    Confidence::High
                } else {
                    Confidence::Medium
                }
            } else if any_post_direct {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            if all_post_direct {
                EstimateBasis::DirectObservation
            } else {
                EstimateBasis::CalibratedPrior
            },
        )
        .with_assumption(if all_post_direct {
            "team post-buy cash is sum of directly observed player post-buy rows"
        } else if any_post_direct {
            "team post-buy cash mixes directly observed rows with inferred unobserved players"
        } else {
            "team post-buy cash from calibrated behavioral model (hidden spend not directly observed)"
        });
        let spent_metric = NumericEstimate::new(
            Some(team_spent.p),
            Some(team_spent.l.max(0.0)),
            Some(team_spent.h),
            Source::Inferred,
            if any_post_direct {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            EstimateBasis::CalibratedPrior,
        )
        .with_assumption("team spend = pre-buy minus post-buy / calibrated purchase prior");
        let equip_source = if all_equip_direct {
            dominant_source(
                sim.slots
                    .iter()
                    .filter_map(|slot| slot.direct_equip_source)
                    .collect(),
            )
            .unwrap_or(Source::Vision)
        } else {
            Source::Inferred
        };
        let equip_metric = NumericEstimate::new(
            Some(team_equip.p),
            Some(team_equip.l.max(0.0)),
            Some(team_equip.h),
            equip_source,
            if all_equip_direct {
                if equip_source == Source::Gsi || equip_source == Source::Manual {
                    Confidence::High
                } else {
                    Confidence::Medium
                }
            } else if any_equip_direct {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            if all_equip_direct {
                EstimateBasis::DirectObservation
            } else {
                EstimateBasis::CalibratedPrior
            },
        )
        .with_assumption(if all_equip_direct {
            "team equipment value is sum of directly observed player equipment rows"
        } else if any_equip_direct {
            "team equipment value mixes observed rows with inferred unobserved players"
        } else {
            "team equipment value inferred from calibrated carry/purchase model (item price sums are not truth)"
        });

        // Team tag distribution from calibrated tree + overlay.
        let eq_min = sim
            .slots
            .iter()
            .map(|slot| slot.equip.p)
            .fold(f64::INFINITY, f64::min);
        let eq_max = sim
            .slots
            .iter()
            .map(|slot| slot.equip.p)
            .fold(f64::NEG_INFINITY, f64::max);
        let eq_mean = team_equip.p / slot_count;
        let count_ge = |threshold: f64| {
            sim.slots
                .iter()
                .filter(|slot| slot.equip.p >= threshold)
                .count() as f64
        };
        let votes =
            |tag: BuyTag| sim.slots.iter().filter(|slot| slot.buy_tag == tag).count() as f64;
        let alive_prev_sum: f64 = sim.slots.iter().map(|s| s.alive_prev.clamp(0.0, 1.0)).sum();
        let prev_equip_sum: f64 = sim.slots.iter().map(|s| s.equip.p.max(0.0)).sum();
        let tag_features = vec![
            if side == Side::T { 1.0 } else { 0.0 },
            if bucket == "pistol" { 1.0 } else { 0.0 },
            if bucket == "early" { 1.0 } else { 0.0 },
            if bucket == "late" { 1.0 } else { 0.0 },
            if bucket == "ot" { 1.0 } else { 0.0 },
            team_pre.p.max(0.0),
            team_post.p.max(0.0),
            team_spent.p.max(0.0),
            eq_mean,
            if eq_min.is_finite() { eq_min } else { 0.0 },
            if eq_max.is_finite() { eq_max } else { 0.0 },
            count_ge(3500.0),
            count_ge(2500.0),
            count_ge(2000.0),
            count_ge(1500.0),
            count_ge(1000.0),
            votes(BuyTag::Full),
            votes(BuyTag::Half),
            votes(BuyTag::Force),
            votes(BuyTag::Eco),
            alive_prev_sum,
            prev_equip_sum,
        ];
        let mut tag_probs = self.behavior.team_tag_tree.predict(&tag_features);
        if overlay_active {
            if let Some(overlay) = overlay {
                let (blended, weight) = overlay.blend_tag_distribution(side, &bucket, tag_probs);
                if weight > 0.0 {
                    tag_probs = blended;
                    assumptions.push(format!(
                        "online behavior overlay blended team buy-tag distribution (weight {weight:.2})"
                    ));
                }
            }
        }
        let tag_metric = CategoricalEstimate::from_weights(
            [
                ("full", tag_probs[0]),
                ("half", tag_probs[1]),
                ("force", tag_probs[2]),
                ("eco", tag_probs[3]),
            ],
            Source::Inferred,
            if all_equip_direct || all_post_direct {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            EstimateBasis::CalibratedPrior,
        )
        .with_assumption(
            "team structural buy-tag distribution from calibrated classifier on observed/expected state",
        );

        // Per-player estimates.
        let mut players = Vec::new();
        if options.include_players && sim.roster_known && sim.slots.iter().any(|s| s.identified) {
            for slot in &sim.slots {
                if !slot.identified {
                    continue;
                }
                let post_source = slot.direct_post_source;
                let equip_source = slot.direct_equip_source;
                let pre = if is_half_start {
                    NumericEstimate::rules(slot.pre_buy.p)
                        .with_assumption("half-start reset makes player pre-buy exact")
                } else {
                    NumericEstimate::new(
                        Some(slot.pre_buy.p),
                        Some(slot.pre_buy.l.max(0.0)),
                        Some(slot.pre_buy.h),
                        Source::Inferred,
                        Confidence::Low,
                        EstimateBasis::CalibratedPrior,
                    )
                };
                let post = NumericEstimate::new(
                    Some(slot.post_buy.p),
                    Some(slot.post_buy.l.max(0.0)),
                    Some(slot.post_buy.h),
                    post_source.unwrap_or(Source::Inferred),
                    if post_source.is_some() {
                        if post_source == Some(Source::Gsi) || post_source == Some(Source::Manual) {
                            Confidence::High
                        } else {
                            Confidence::Medium
                        }
                    } else {
                        Confidence::Low
                    },
                    if post_source.is_some() {
                        EstimateBasis::DirectObservation
                    } else {
                        EstimateBasis::CalibratedPrior
                    },
                );
                let spent = NumericEstimate::new(
                    Some(slot.spent.p),
                    Some(slot.spent.l.max(0.0)),
                    Some(slot.spent.h),
                    Source::Inferred,
                    if post_source.is_some() {
                        Confidence::Medium
                    } else {
                        Confidence::Low
                    },
                    EstimateBasis::CalibratedPrior,
                );
                let equip = NumericEstimate::new(
                    Some(slot.equip.p),
                    Some(slot.equip.l.max(0.0)),
                    Some(slot.equip.h),
                    equip_source.unwrap_or(Source::Inferred),
                    if equip_source.is_some() {
                        if equip_source == Some(Source::Gsi) || equip_source == Some(Source::Manual)
                        {
                            Confidence::High
                        } else {
                            Confidence::Medium
                        }
                    } else {
                        Confidence::Low
                    },
                    if equip_source.is_some() {
                        EstimateBasis::DirectObservation
                    } else {
                        EstimateBasis::CalibratedPrior
                    },
                );
                let player_tag = self.behavior.player_tag_for_equip(slot.equip.p);
                let mut tags = BTreeMap::new();
                tags.insert(
                    TAG_PLAYER_BUY.to_string(),
                    CategoricalEstimate::buy_tag(
                        player_tag,
                        if equip_source.is_some() { 0.85 } else { 0.75 },
                    )
                    .with_assumption(
                        "structural player buy tag derived from observed/expected equipment value thresholds",
                    ),
                );
                let player_source = post_source.or(equip_source).unwrap_or(Source::Inferred);
                players.push(PlayerEconomyEstimate {
                    player_id: slot.key.clone(),
                    name: slot.name.clone(),
                    side,
                    slot: None,
                    identified: slot.identified,
                    metrics: BTreeMap::from([
                        (METRIC_PRE_BUY_MONEY.to_string(), pre),
                        (METRIC_POST_BUY_MONEY.to_string(), post),
                        (METRIC_SPENT.to_string(), spent),
                        (METRIC_EQUIP_VALUE.to_string(), equip),
                    ]),
                    tags,
                    source: player_source,
                    confidence: if post_source.is_some() || equip_source.is_some() {
                        if player_source == Source::Gsi || player_source == Source::Manual {
                            Confidence::High
                        } else {
                            Confidence::Medium
                        }
                    } else {
                        Confidence::Low
                    },
                    basis: if post_source.is_some() || equip_source.is_some() {
                        EstimateBasis::DirectObservation
                    } else {
                        EstimateBasis::CalibratedPrior
                    },
                    assumptions: Vec::new(),
                    unknowns: Vec::new(),
                });
            }
        }

        let mut metrics = BTreeMap::new();
        metrics.insert(METRIC_PRE_BUY_MONEY.to_string(), pre_metric);
        metrics.insert(METRIC_POST_BUY_MONEY.to_string(), post_metric);
        metrics.insert(METRIC_SPENT.to_string(), spent_metric);
        metrics.insert(METRIC_EQUIP_VALUE.to_string(), equip_metric);
        let mut tags = BTreeMap::new();
        tags.insert(TAG_TEAM_BUY.to_string(), tag_metric);

        assumptions.push(
            "generic rules-baseline method: exact cs2-2025.12 resets/loss rules + calibrated mean-field behavior priors"
                .to_string(),
        );
        if !all_post_direct {
            assumptions.push(
                "hidden freeze-time spend/cash is not fully observed; team post-buy/spend carry calibrated behavioral uncertainty"
                    .to_string(),
            );
            unknowns.push(EstimationUnknown {
                path: format!("{}.postBuyMoney", subject_path_hint(&subject, side)),
                reason: "hidden purchases/remaining cash not directly observed for all players"
                    .to_string(),
                hint: Some(
                    "Capture scoreboard money rows or enter manual enemy/team estimates"
                        .to_string(),
                ),
            });
        }
        if !all_equip_direct {
            unknowns.push(EstimationUnknown {
                path: format!("{}.equipValue", subject_path_hint(&subject, side)),
                reason: "equipment value inferred from calibrated carry/purchase model; item price sums are not truth".to_string(),
                hint: Some("Capture scoreboard equipment rows or enter manual estimates".to_string()),
            });
        }
        if !sim.roster_known {
            unknowns.push(EstimationUnknown {
                path: format!("{}.players", subject_path_hint(&subject, side)),
                reason: "roster identities not resolved; team-level aggregate only".to_string(),
                hint: Some(
                    "Resolve roster via scoreboard/killfeed/GSI/manual player entries".to_string(),
                ),
            });
        }
        let evidence = merge_frame_evidence(frame, &assumptions);
        let overall_basis = if (is_half_start && (all_post_direct || all_equip_direct))
            || (all_post_direct && all_equip_direct)
        {
            EstimateBasis::DirectObservation
        } else {
            EstimateBasis::CalibratedPrior
        };
        let overall_source = if all_post_direct && all_equip_direct {
            post_source
        } else if is_half_start {
            Source::Rules
        } else {
            Source::Inferred
        };
        let interval_coverage =
            (options.interval_high_quantile - options.interval_low_quantile).clamp(0.0, 1.0);
        let mut estimate = EconomyEstimate {
            subject,
            resolved,
            round,
            phase: "freeze_end".to_string(),
            metrics,
            tags,
            players,
            source: overall_source,
            confidence: if all_post_direct && all_equip_direct {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            basis: overall_basis,
            assumptions,
            unknowns,
            evidence,
            versions: self.versions.clone(),
            method: "generic_rules_baseline".to_string(),
            interval_nominal_coverage: interval_coverage,
        };
        // Apply manual overrides with precedence GSI > manual > vision > inferred.
        apply_generic_manual(
            &mut estimate,
            manual,
            side,
            perspective,
            self.behavior.player_tag_for_equip(0.0),
        );
        let _ = &self.model_source;
        estimate
    }
}

fn per_death_count(_observed: bool, _unused: &f64, fallback: f64) -> f64 {
    fallback
}

fn t_deaths_count_frame(frame: &RoundObservationSnapshot) -> f64 {
    let mut victims = std::collections::BTreeSet::new();
    for kill in &frame.kills {
        if kill.victim_side == Some(Side::T) {
            if let Some(key) =
                normalize_identity_key(kill.victim_id.as_deref().or(kill.victim_name.as_deref()))
            {
                victims.insert(key);
            }
        }
    }
    victims.len() as f64
}

#[derive(Clone, Debug)]
struct DirectRow {
    key: Option<String>,
    name: Option<String>,
    money: Option<i32>,
    equip: Option<i32>,
    source: Source,
    confidence: f32,
}

fn apply_direct_row(slot: &mut SimSlot, row: &DirectRow, assumptions: &mut Vec<String>) {
    let source = if row.source == Source::Unknown {
        Source::Vision
    } else {
        row.source
    };
    if let Some(money) = row.money {
        let observed = BVal::exact(money as f64);
        // Direct observation overrides modeled post-buy; maintain pre-buy state
        // and reconcile spend = pre - post.
        if money as f64 > slot.pre_buy.h {
            assumptions.push(format!(
                "observed post-buy money {money} exceeds inferred pre-buy high bound; widened pre-buy"
            ));
            slot.pre_buy.h = money as f64;
            if slot.pre_buy.p < money as f64 {
                slot.pre_buy.p = money as f64;
            }
        }
        slot.post_buy = observed;
        slot.spent = slot
            .pre_buy
            .sub(observed)
            .clamp(0.0, slot.pre_buy.p.max(0.0));
        slot.direct_post_source = Some(source);
        slot.cash = observed;
    }
    if let Some(equip) = row.equip {
        slot.equip = BVal::exact(equip as f64).clamp(0.0, 8500.0);
        slot.direct_equip_source = Some(source);
    }
}

impl EconomyEstimator for RuleBaselineEstimator {
    fn descriptor(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: "generic-rules".to_string(),
            description: "Deterministic rules + calibrated behavior mean-field baseline for any team/player subject".to_string(),
            kind: StrategyKind::Estimator,
            basis: EstimateBasis::CalibratedPrior,
            versions: self.versions.clone(),
        }
    }

    fn supports(&self, _subject: &EconomySubject) -> bool {
        true
    }

    #[allow(clippy::map_entry)]
    fn estimate(&mut self, request: &EstimateRequest) -> Result<EstimateResponse, StrategyError> {
        if request.round == 0 {
            return Err(StrategyError::InvalidRequest(
                "round must be >= 1".to_string(),
            ));
        }
        let subjects = if request.subjects.is_empty() {
            vec![EconomySubject::OwnTeam, EconomySubject::EnemyTeam]
        } else {
            request.subjects.clone()
        };
        let mut response = EstimateResponse {
            versions: self.versions.clone(),
            ..Default::default()
        };
        // Cache per-side simulation for this request.
        let mut side_cache: BTreeMap<Side, SideSim> = BTreeMap::new();
        let mut side_assumptions: BTreeMap<Side, Vec<String>> = BTreeMap::new();
        let mut side_evidence: BTreeMap<Side, EvidenceSummary> = BTreeMap::new();
        for (index, subject) in subjects.into_iter().enumerate() {
            let Some(resolved) = subject.resolve(&request.perspective) else {
                response.assumptions.push(format!(
                    "subject {index} could not resolve (missing side/perspective); estimate omitted"
                ));
                response.unknowns.push(EstimationUnknown {
                    path: format!("estimates.subjects[{index}]"),
                    reason: "subject side/perspective unknown".to_string(),
                    hint: Some(
                        "Provide localSide/enemySide or concrete team/player subject".to_string(),
                    ),
                });
                continue;
            };
            let side = resolved.side();
            if !side_cache.contains_key(&side) {
                let mut sim = SideSim {
                    side,
                    slots: Vec::new(),
                    roster_known: false,
                };
                let mut tracker = LossBonusTracker::new();
                let mut assumptions = Vec::new();
                // Replay completed history frames (causal).
                for frame in &request.history {
                    if frame.round >= request.round {
                        continue;
                    }
                    let is_half = self.rules.is_half_start(frame.round);
                    if is_half || sim.slots.is_empty() {
                        self.reset_side(&mut sim, frame.round);
                    }
                    self.align_roster(&mut sim, frame);
                    let bucket = super::forecast::round_bucket_label(
                        frame.round,
                        self.rules.start_money_for_round(frame.round),
                    )
                    .to_string();
                    self.simulate_buy(&mut sim, frame, frame.round, &bucket, None, false);
                    self.commit_outcome(&mut sim, frame, frame.round, &mut tracker);
                }
                // Initialize current round.
                if self.rules.is_half_start(request.round) || sim.slots.is_empty() {
                    if sim.slots.is_empty() && !request.history.is_empty() {
                        // ensure existing identities copied into reset if needed
                    }
                    if self.rules.is_half_start(request.round) {
                        self.reset_side(&mut sim, request.round);
                    } else if let Some(stats) = self.behavior.static_bucket(
                        side,
                        super::forecast::round_bucket_label(
                            request.round,
                            self.rules.start_money_for_round(request.round),
                        ),
                    ) {
                        let per_pre = stats.pre_mean / 5.0;
                        let per_pre_lo = stats.pre_p10 / 5.0;
                        let per_pre_hi = stats.pre_p90 / 5.0;
                        sim.slots = (0..Self::slot_count())
                            .map(|_| {
                                let mut slot = SimSlot::new(
                                    None,
                                    None,
                                    BVal::new(per_pre, per_pre_lo, per_pre_hi),
                                );
                                slot.equip = BVal::new(
                                    stats.equip_mean / 5.0,
                                    stats.equip_p10 / 5.0,
                                    stats.equip_p90 / 5.0,
                                );
                                slot
                            })
                            .collect();
                        assumptions.push(format!(
                            "no complete causal history before round {}; seeded state from calibrated static prior bucket",
                            request.round
                        ));
                    } else {
                        self.reset_side(&mut sim, request.round);
                    }
                } else {
                    self.ensure_slots(&mut sim, request.round);
                }
                self.align_roster(&mut sim, &request.observations);
                if self.rules.is_half_start(request.round) {
                    self.reset_side(&mut sim, request.round);
                    self.align_roster(&mut sim, &request.observations);
                }
                let bucket = super::forecast::round_bucket_label(
                    request.round,
                    self.rules.start_money_for_round(request.round),
                )
                .to_string();
                let overlay_active = self.overlay.is_some();
                self.simulate_buy(
                    &mut sim,
                    &request.observations,
                    request.round,
                    &bucket,
                    self.overlay.as_ref(),
                    overlay_active,
                );
                self.apply_current_observations(
                    &mut sim,
                    &request.observations,
                    &request.options,
                    overlay_active,
                    &mut assumptions,
                );
                if overlay_active {
                    assumptions.push(
                        "bounded online behavior overlay blended current observed purchases with calibrated prior"
                            .to_string(),
                    );
                }
                side_cache.insert(side, sim);
                side_assumptions.insert(side, assumptions);
                side_evidence.insert(
                    side,
                    merge_frame_evidence(
                        &request.observations,
                        &request
                            .history
                            .iter()
                            .flat_map(|f| f.evidence.sources.clone())
                            .collect::<Vec<_>>(),
                    ),
                );
            }
            let sim = side_cache.get(&side).unwrap();
            let extra = side_assumptions.get(&side).cloned().unwrap_or_default();
            let mut estimate = self.build_side_estimate(
                sim,
                subject.clone(),
                resolved.clone(),
                request.round,
                &request.options,
                self.overlay.as_ref(),
                self.overlay.is_some(),
                &request.observations,
                &request.manual,
                &request.perspective,
                &extra,
            );
            // Player subject: project to the resolved player when available.
            if let ResolvedSubject::Player {
                side: _,
                player_id,
                name,
                slot,
            } = &resolved
            {
                let key_norm = normalize_identity_key(player_id.as_deref().or(name.as_deref()));
                let found = estimate.players.iter().find(|player| {
                    let player_norm = normalize_identity_key(
                        player.player_id.as_deref().or(player.name.as_deref()),
                    );
                    (key_norm.is_some() && player_norm == key_norm)
                        || (name.is_some() && player.name == *name)
                        || (player_id.is_some() && player.player_id == *player_id)
                });
                if let Some(player) = found {
                    let player_clone = player.clone();
                    estimate.metrics = player_clone.metrics;
                    estimate.tags = player_clone.tags;
                    estimate.players = Vec::new();
                    estimate.source = player_clone.source;
                    estimate.confidence = player_clone.confidence;
                    estimate.basis = player_clone.basis;
                    estimate.assumptions.extend(player_clone.assumptions);
                    if let Some(slot_hint) = slot {
                        estimate.assumptions.push(format!(
                            "player subject matched resolved roster/slot hint {slot_hint}"
                        ));
                    }
                } else {
                    estimate.assumptions.push(
                        "requested player not resolved in current observations/roster; metrics are team-level fallback"
                            .to_string(),
                    );
                    estimate.unknowns.push(EstimationUnknown {
                        path: format!(
                            "estimate.player.{}",
                            player_id.clone().or(name.clone()).unwrap_or_default()
                        ),
                        reason: "player identity not matched in roster/direct rows".to_string(),
                        hint: Some("Capture scoreboard/killfeed/manual roster entry".to_string()),
                    });
                    estimate.basis = EstimateBasis::Unknown;
                    estimate.source = Source::Unknown;
                }
            }
            if let Some(ev) = side_evidence.get(&side) {
                estimate.evidence.merge_from(ev);
            }
            response.evidence.merge_from(&estimate.evidence);
            for assumption in &estimate.assumptions {
                if !response.assumptions.iter().any(|a| a == assumption) {
                    response.assumptions.push(assumption.clone());
                }
            }
            for unknown in &estimate.unknowns {
                if !response
                    .unknowns
                    .iter()
                    .any(|u| u.path == unknown.path && u.reason == unknown.reason)
                {
                    response.unknowns.push(unknown.clone());
                }
            }
            response.estimates.push(estimate);
        }
        Ok(response)
    }
}

fn subject_path_hint(subject: &EconomySubject, side: Side) -> String {
    match subject {
        EconomySubject::LocalPlayer => "estimate.localPlayer".to_string(),
        EconomySubject::OwnTeam => "estimate.ownTeam".to_string(),
        EconomySubject::EnemyTeam => "estimate.enemyTeam".to_string(),
        EconomySubject::Team { .. } => format!("estimate.team.{side:?}"),
        EconomySubject::Player { .. } => "estimate.player".to_string(),
    }
}

fn merge_frame_evidence(frame: &RoundObservationSnapshot, extra: &[String]) -> EvidenceSummary {
    let mut evidence = frame.evidence.clone();
    if frame.public.is_some() {
        evidence.record_source("public");
    }
    if !frame.roster.is_empty() {
        evidence.record_source("roster");
    }
    if !frame.players.is_empty() {
        evidence.direct_rows_observed = evidence
            .direct_rows_observed
            .max(frame.players.len() as u32);
        for player in &frame.players {
            if player.source != Source::Unknown {
                evidence.record_source(source_provenance_label(player.source));
            }
        }
    }
    if !frame.scoreboard.is_empty() {
        let has_money = frame
            .scoreboard
            .iter()
            .any(|row| row.money.is_some() || row.equipment_value.is_some());
        let has_kda = frame
            .scoreboard
            .iter()
            .any(|row| row.kills.is_some() || row.deaths.is_some());
        for row in &frame.scoreboard {
            if row.source != Source::Unknown {
                evidence.record_source(source_provenance_label(row.source));
            }
        }
        if has_money {
            evidence.record_source("scoreboard_money");
        }
        if has_kda {
            evidence.record_source("scoreboard_kda");
        }
        evidence.scoreboard_rows_observed = evidence
            .scoreboard_rows_observed
            .max(frame.scoreboard.len() as u32);
    }
    if !frame.kills.is_empty() {
        evidence.record_source("killfeed");
        evidence.kills_observed = evidence.kills_observed.max(frame.kills.len() as u32);
    }
    for source in extra {
        if source.contains("online") {
            evidence.record_source("online_behavior");
        }
        if source.contains("static prior") {
            evidence.record_source("static_prior");
        }
    }
    evidence
}

fn source_provenance_label(source: Source) -> &'static str {
    match source {
        Source::Gsi => "gsi",
        Source::Manual => "manual",
        Source::Vision => "vision",
        Source::Rules => "rules",
        Source::Inferred => "inferred",
        Source::Unknown => "unknown",
    }
}

fn source_priority(source: Source) -> u8 {
    match source {
        Source::Gsi => 5,
        Source::Manual => 4,
        Source::Vision => 3,
        Source::Rules => 2,
        Source::Inferred => 1,
        Source::Unknown => 0,
    }
}

fn residual_range(model: &crate::enemy_economy::behavior::LinearModel) -> (f64, f64) {
    if model.residual_quantiles.is_empty() {
        (0.0, 0.0)
    } else {
        (
            model
                .residual_quantiles
                .first()
                .copied()
                .unwrap_or(0.0)
                .min(0.0),
            model
                .residual_quantiles
                .last()
                .copied()
                .unwrap_or(0.0)
                .max(0.0),
        )
    }
}

fn side_res_key(side: Side) -> &'static str {
    if side == Side::T {
        "t"
    } else {
        "c"
    }
}

fn alive_res_key(alive: bool) -> &'static str {
    if alive {
        "a"
    } else {
        "d"
    }
}

fn tag_res_key(tag: BuyTag) -> &'static str {
    match tag {
        BuyTag::Full => "full",
        BuyTag::Half => "half",
        BuyTag::Force => "force",
        BuyTag::Eco | BuyTag::Unknown => "eco",
    }
}

fn spend_residual_keys(
    side: Side,
    alive: bool,
    _tag: BuyTag,
    bucket: &str,
    pre: f64,
) -> Vec<String> {
    let ak = alive_res_key(alive);
    let sk = side_res_key(side);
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

fn equip_residual_keys(side: Side, alive: bool, tag: BuyTag, bucket: &str) -> Vec<String> {
    let ak = alive_res_key(alive);
    let sk = side_res_key(side);
    let tk = tag_res_key(tag);
    vec![
        format!("{sk}_{ak}_{tk}_{bucket}"),
        format!("{sk}_{ak}_{tk}"),
        format!("{sk}_{ak}_{bucket}"),
        format!("{sk}_{ak}"),
        ak.to_string(),
    ]
}

fn spend_feature_vec(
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

fn equip_feature_vec(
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

fn apply_generic_manual(
    estimate: &mut EconomyEstimate,
    manual: &ManualOverrides,
    target_side: Side,
    perspective: &EconomyPerspective,
    _default_tag: BuyTag,
) {
    if manual.is_empty() {
        return;
    }
    let own = perspective
        .local_side
        .map(|local| local == target_side)
        .or_else(|| {
            manual
                .team
                .as_ref()
                .and_then(|team| team.side())
                .map(|side| side == target_side)
        });
    let enemy_override = manual.enemy_team.as_ref().filter(|enemy| {
        enemy
            .side()
            .map(|side| side == target_side)
            .unwrap_or(own == Some(false) || perspective.local_side.is_some())
    });
    let team_override = manual.team.as_ref().filter(|team| {
        own == Some(true) || team.side().map(|side| side == target_side).unwrap_or(false)
    });
    let mut player_overrides: Vec<(String, PlayerOverride)> = Vec::new();
    if own == Some(true) {
        if let Some(players) = manual.teammates.as_ref() {
            for (key, row) in players {
                player_overrides.push((key.clone(), row.clone()));
            }
        }
        if let Some(local) = manual.local_player.as_ref() {
            let key = perspective
                .local_player_id
                .clone()
                .or_else(|| perspective.local_player_name.clone())
                .or_else(|| local.name.clone());
            if let Some(key) = key {
                let row = PlayerOverride {
                    name: local.name.clone(),
                    side: local.side,
                    alive: local.alive,
                    health: local.health,
                    armor: local.armor,
                    helmet: local.helmet,
                    defuse_kit: local.defuse_kit,
                    money: local.money,
                    equipment_value: local.equipment_value,
                    weapons: local.weapons.clone(),
                    buy_tag: local.buy_tag.clone(),
                    notes: local.notes.clone(),
                    extra: local.extra.clone(),
                };
                player_overrides.push((key, row));
            }
        }
    } else if let Some(enemy) = &manual.enemy_team {
        if let Some(players) = enemy.players.as_ref() {
            for (key, row) in players {
                player_overrides.push((key.clone(), row.clone()));
            }
        }
    }
    let mut assumptions = Vec::new();
    // Aggregate override handling (enemyTeam takes precedence over team when
    // targeting non-local side).
    let aggregate: Option<&TeamAggregateOverride> =
        if own == Some(false) || (own.is_none() && enemy_override.is_some()) {
            enemy_override.map(|enemy| &enemy.aggregate)
        } else {
            team_override.map(|team| &team.aggregate).or_else(|| {
                manual
                    .enemy_team
                    .as_ref()
                    .filter(|enemy| enemy.side() == Some(target_side))
                    .map(|enemy| &enemy.aggregate)
            })
        };
    if let Some(aggregate) = aggregate {
        let team_size = 5i32;
        let post_metric = estimate.metrics.get(METRIC_POST_BUY_MONEY).cloned();
        let spent = estimate
            .metrics
            .get(METRIC_SPENT)
            .and_then(|metric| metric.point)
            .unwrap_or(0.0)
            .max(0.0);
        if let Some(avg_money) = aggregate.average_money {
            let post_value = avg_money as f64 * team_size as f64;
            let gsi = estimate
                .metrics
                .get(METRIC_POST_BUY_MONEY)
                .map(|metric| metric.source == Source::Gsi && metric.point != Some(post_value))
                .unwrap_or(false);
            if gsi {
                assumptions.push(
                    "manual enemy/team averageMoney conflicts with direct GSI observation; GSI takes precedence"
                        .to_string(),
                );
            } else {
                if post_metric
                    .as_ref()
                    .map(|metric| metric.source == Source::Vision)
                    .unwrap_or(false)
                {
                    assumptions.push(
                        "manual averageMoney overrides vision-derived team post-buy estimate"
                            .to_string(),
                    );
                }
                estimate.metrics.insert(
                    METRIC_POST_BUY_MONEY.to_string(),
                    NumericEstimate::manual(post_value).with_assumption(
                        "manual team averageMoney override (average per player × team size)",
                    ),
                );
                let pre_value = post_value + spent;
                if estimate
                    .metrics
                    .get(METRIC_PRE_BUY_MONEY)
                    .map(|metric| metric.source != Source::Gsi)
                    .unwrap_or(true)
                {
                    estimate.metrics.insert(
                        METRIC_PRE_BUY_MONEY.to_string(),
                        NumericEstimate::manual(pre_value).with_assumption(
                            "manual pre-buy derived from manual post-buy + inferred team spend",
                        ),
                    );
                }
                estimate.metrics.insert(
                    METRIC_SPENT.to_string(),
                    NumericEstimate::new(
                        Some(spent),
                        Some(spent),
                        Some(spent),
                        Source::Inferred,
                        Confidence::Low,
                        EstimateBasis::CalibratedPrior,
                    ),
                );
            }
        }
        if let Some(avg_equip) = aggregate.equipment_value {
            let equip_value = avg_equip as f64 * team_size as f64;
            let equip_metric = estimate.metrics.get(METRIC_EQUIP_VALUE);
            let gsi = equip_metric
                .map(|metric| metric.source == Source::Gsi && metric.point != Some(equip_value))
                .unwrap_or(false);
            if gsi {
                assumptions.push(
                    "manual equipmentValue conflicts with direct GSI observation; GSI takes precedence"
                        .to_string(),
                );
            } else {
                estimate.metrics.insert(
                    METRIC_EQUIP_VALUE.to_string(),
                    NumericEstimate::manual(equip_value).with_assumption(
                        "manual team equipmentValue override (average per player × team size)",
                    ),
                );
            }
        }
        if let Some(tag_raw) = aggregate.buy_tag.as_deref() {
            if let Some(tag) = BuyTag::parse(tag_raw)
                .or_else(|| (tag_raw.trim().eq_ignore_ascii_case("pistol")).then_some(BuyTag::Eco))
            {
                if tag != BuyTag::Unknown {
                    estimate.tags.insert(
                        TAG_TEAM_BUY.to_string(),
                        CategoricalEstimate::buy_tag(tag, 0.85)
                            .with_assumption("manual team buyTag override"),
                    );
                }
            }
        }
    }
    // Player overrides.
    if !player_overrides.is_empty() {
        for (key, row) in player_overrides {
            let key_norm = normalize_identity_key(Some(key.as_str())).unwrap_or_default();
            let row_name_norm = normalize_identity_key(row.name.as_deref());
            let idx = estimate.players.iter().position(|player| {
                normalize_identity_key(player.player_id.as_deref())
                    .map(|k| k == key_norm)
                    .unwrap_or(false)
                    || (row_name_norm.is_some()
                        && normalize_identity_key(player.name.as_deref()) == row_name_norm)
                    || normalize_identity_key(player.player_id.as_deref()) == row_name_norm
            });
            let idx = match idx {
                Some(idx) => idx,
                None => {
                    estimate.players.push(PlayerEconomyEstimate {
                        player_id: Some(key.clone()),
                        name: row.name.clone().or_else(|| Some(key.clone())),
                        side: target_side,
                        slot: None,
                        identified: true,
                        metrics: BTreeMap::new(),
                        tags: BTreeMap::new(),
                        source: Source::Manual,
                        confidence: Confidence::High,
                        basis: EstimateBasis::DirectObservation,
                        assumptions: vec!["created from manual player override".to_string()],
                        unknowns: Vec::new(),
                    });
                    estimate.players.len() - 1
                }
            };
            let player = &mut estimate.players[idx];
            if let Some(name) = &row.name {
                player.name = Some(name.clone());
            }
            if let Some(money) = row.money {
                let existing_post = player.metrics.get(METRIC_POST_BUY_MONEY);
                let gsi_conflict = existing_post
                    .map(|metric| {
                        metric.source == Source::Gsi && metric.point != Some(money as f64)
                    })
                    .unwrap_or(false);
                if gsi_conflict {
                    assumptions.push(format!(
                        "manual player {key} money conflicts with direct GSI observation; GSI takes precedence"
                    ));
                } else {
                    let spent = player
                        .metrics
                        .get(METRIC_SPENT)
                        .and_then(|metric| metric.point)
                        .unwrap_or(0.0)
                        .max(0.0);
                    player.metrics.insert(
                        METRIC_POST_BUY_MONEY.to_string(),
                        NumericEstimate::manual(money as f64)
                            .with_assumption("manual enemy/team player money override"),
                    );
                    player.metrics.insert(
                        METRIC_PRE_BUY_MONEY.to_string(),
                        NumericEstimate::manual(money as f64 + spent).with_assumption(
                            "manual player pre-buy derived from manual post-buy + inferred spend",
                        ),
                    );
                    player.source = Source::Manual;
                    player.confidence = Confidence::High;
                }
            }
            if let Some(equip) = row.equipment_value {
                let existing_equip = player.metrics.get(METRIC_EQUIP_VALUE);
                let gsi_conflict = existing_equip
                    .map(|metric| {
                        metric.source == Source::Gsi && metric.point != Some(equip as f64)
                    })
                    .unwrap_or(false);
                if gsi_conflict {
                    assumptions.push(format!(
                        "manual player {key} equipmentValue conflicts with direct GSI observation; GSI takes precedence"
                    ));
                } else {
                    player.metrics.insert(
                        METRIC_EQUIP_VALUE.to_string(),
                        NumericEstimate::manual(equip as f64)
                            .with_assumption("manual player equipment value override"),
                    );
                    if row.buy_tag.is_none() {
                        let tag = if equip >= 3500 {
                            BuyTag::Full
                        } else if equip >= 2000 {
                            BuyTag::Half
                        } else if equip >= 1000 {
                            BuyTag::Force
                        } else {
                            BuyTag::Eco
                        };
                        player.tags.insert(
                            TAG_PLAYER_BUY.to_string(),
                            CategoricalEstimate::buy_tag(tag, 0.85)
                                .with_assumption("derived from manual equipment value"),
                        );
                    }
                    player.source = Source::Manual;
                    player.confidence = Confidence::High;
                }
            }
            if let Some(tag_raw) = row.buy_tag.as_deref() {
                if let Some(tag) = BuyTag::parse(tag_raw).or_else(|| {
                    (tag_raw.trim().eq_ignore_ascii_case("pistol")).then_some(BuyTag::Eco)
                }) {
                    if tag != BuyTag::Unknown {
                        player.tags.insert(
                            TAG_PLAYER_BUY.to_string(),
                            CategoricalEstimate::buy_tag(tag, 0.85)
                                .with_assumption("manual player buyTag override"),
                        );
                    }
                }
            }
            if let Some(note) = &row.notes {
                if !note.trim().is_empty() {
                    player.assumptions.push(note.clone());
                }
            }
        }
        assumptions
            .push("manual player rows included; team totals may not equal player sum".to_string());
    }
    if !manual.assumptions.is_empty() {
        assumptions.extend(manual.assumptions.clone());
    }
    if let Some(notes) = &manual.notes {
        if !notes.trim().is_empty() {
            assumptions.push(notes.clone());
        }
    }
    if !assumptions.is_empty() {
        estimate.assumptions.extend(assumptions);
        estimate.evidence.record_source("manual");
    }
}

// ---------------------------------------------------------------------------
// Legacy enemy-economy strategy adapters
// ---------------------------------------------------------------------------

/// Which existing enemy-economy method to adapt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyEstimatorKind {
    /// Existing causal particle filter.
    ParticleFilter,
    /// Existing deterministic rule interval estimator.
    RuleIntervals,
    /// Existing static prior baseline.
    StaticPrior,
}

impl LegacyEstimatorKind {
    /// Registry/strategy id.
    pub fn id(self) -> &'static str {
        match self {
            Self::ParticleFilter => "enemy-economy-particle",
            Self::RuleIntervals => "enemy-economy-intervals",
            Self::StaticPrior => "static-prior",
        }
    }

    /// Method label.
    pub fn method(self) -> &'static str {
        match self {
            Self::ParticleFilter => "particle_filter",
            Self::RuleIntervals => "rule_intervals",
            Self::StaticPrior => "static_prior",
        }
    }
}

/// Factory for the legacy enemy-economy adapter.
#[derive(Clone, Debug)]
pub struct LegacyEstimatorFactory {
    kind: LegacyEstimatorKind,
}

impl LegacyEstimatorFactory {
    /// Create factory for a method kind.
    pub fn new(id: &str, kind: LegacyEstimatorKind) -> Self {
        let _ = id;
        Self { kind }
    }
}

impl EstimatorFactory for LegacyEstimatorFactory {
    fn descriptor(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: self.kind.id().to_string(),
            description: format!(
                "Adapted legacy enemy-economy {} estimator via generic subject/observation API",
                self.kind.method()
            ),
            kind: StrategyKind::Estimator,
            basis: EstimateBasis::CalibratedPrior,
            versions: ModelVersions {
                strategy_id: self.kind.id().to_string(),
                estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
                calibration_version: String::new(),
                ruleset_version: String::new(),
            },
        }
    }

    fn create(&self, context: &StrategyContext) -> Box<dyn EconomyEstimator> {
        Box::new(LegacyEconomyEstimator::new(self.kind, context))
    }
}

/// Adapter exposing the existing enemy-economy estimator(s) through the
/// generic subject/observation estimation API.
#[derive(Clone, Debug)]
pub struct LegacyEconomyEstimator {
    kind: LegacyEstimatorKind,
    rules: RuleTable,
    behavior: EnemyBehaviorCalibration,
    versions: ModelVersions,
}

impl LegacyEconomyEstimator {
    /// Create adapter from context.
    pub fn new(kind: LegacyEstimatorKind, context: &StrategyContext) -> Self {
        Self {
            kind,
            rules: context.rules.clone(),
            behavior: context.behavior.clone(),
            versions: ModelVersions {
                strategy_id: kind.id().to_string(),
                estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
                calibration_version: context.calibration_version.clone(),
                ruleset_version: context.ruleset_version.clone(),
            },
        }
    }

    fn descriptor_inner(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: self.kind.id().to_string(),
            description: format!(
                "Adapted legacy enemy-economy {} estimator via generic subject/observation API",
                self.kind.method()
            ),
            kind: StrategyKind::Estimator,
            basis: EstimateBasis::CalibratedPrior,
            versions: self.versions.clone(),
        }
    }

    fn legacy_config(&self, request: &EstimateRequest) -> EnemyEstimatorConfig {
        let method = match self.kind {
            LegacyEstimatorKind::ParticleFilter => EnemyEstimatorMethod::ParticleFilter,
            LegacyEstimatorKind::RuleIntervals => EnemyEstimatorMethod::RuleIntervals,
            LegacyEstimatorKind::StaticPrior => EnemyEstimatorMethod::StaticPrior,
        };
        EnemyEstimatorConfig {
            method,
            particles: request.options.particles.clamp(1, 4096),
            seed: request.options.seed,
            interval_low_quantile: request.options.interval_low_quantile,
            interval_high_quantile: request.options.interval_high_quantile,
            interval_inflation: request.options.interval_inflation,
            use_scoreboard_money: request.options.use_scoreboard_money,
            use_spectated_enemy: request.options.use_direct_players,
            ..Default::default()
        }
    }

    fn local_player_for_frame(
        &self,
        frame: &RoundObservationSnapshot,
        perspective: &EconomyPerspective,
        target_side: Side,
    ) -> Option<crate::enemy_economy::LocalPlayerObservation> {
        if perspective.local_side == Some(target_side) {
            return None;
        }
        let local_id = perspective.local_player_id.clone();
        let local_name = perspective.local_player_name.clone();
        let local_side = perspective.local_side;
        let player = frame.players.iter().find(|player| {
            (local_id.is_some()
                && normalize_identity_key(player.player_id.as_deref())
                    == normalize_identity_key(local_id.as_deref()))
                || (local_name.is_some()
                    && normalize_identity_key(player.name.as_deref())
                        == normalize_identity_key(local_name.as_deref()))
                || (player.side == local_side
                    && local_side.is_some()
                    && player.moment.as_deref() == Some(MOMENT_FREEZE_END)
                    && frame.players.len() == 1)
        });
        let player = player.or_else(|| {
            if frame.public.as_ref().and_then(|p| p.local_side) == local_side {
                frame.players.iter().find(|p| p.side == local_side)
            } else {
                None
            }
        })?;
        Some(crate::enemy_economy::LocalPlayerObservation {
            steam_id: player.player_id.clone().or_else(|| local_id.clone()),
            name: player.name.clone().or_else(|| local_name.clone()),
            side: player.side.or(local_side),
            post_buy_money: player.money,
            equip_value: player.equipment_value,
            armor: player.armor,
            helmet: player.helmet,
            defuse_kit: player.defuse_kit,
            weapons: player.weapons.clone(),
            match_stats: player.match_stats.as_ref().map(|stats| {
                crate::enemy_economy::MatchStatsObservation {
                    kills: stats.kills,
                    assists: stats.assists,
                    deaths: stats.deaths,
                    headshots: stats.headshots,
                    damage: stats.damage,
                }
            }),
        })
    }

    fn freeze_for_frame(
        &self,
        frame: &RoundObservationSnapshot,
        perspective: &EconomyPerspective,
        target_side: Side,
        manual: Option<EnemyTeamOverride>,
    ) -> FreezeObservation {
        let local_player = self.local_player_for_frame(frame, perspective, target_side);
        frame.to_legacy_freeze(target_side, perspective, local_player, manual)
    }
}

impl EconomyEstimator for LegacyEconomyEstimator {
    fn descriptor(&self) -> StrategyDescriptor {
        self.descriptor_inner()
    }

    fn supports(&self, _subject: &EconomySubject) -> bool {
        true
    }

    fn estimate(&mut self, request: &EstimateRequest) -> Result<EstimateResponse, StrategyError> {
        if request.round == 0 {
            return Err(StrategyError::InvalidRequest(
                "round must be >= 1".to_string(),
            ));
        }
        let subjects = if request.subjects.is_empty() {
            vec![EconomySubject::OwnTeam, EconomySubject::EnemyTeam]
        } else {
            request.subjects.clone()
        };
        let mut response = EstimateResponse {
            versions: self.versions.clone(),
            ..Default::default()
        };
        for (index, subject) in subjects.into_iter().enumerate() {
            let Some(resolved) = subject.resolve(&request.perspective) else {
                response.assumptions.push(format!(
                    "subject {index} could not resolve; legacy estimate omitted"
                ));
                continue;
            };
            let target_side = resolved.side();
            let manual = manual_enemy_for_side(&request.manual, target_side, &request.perspective);
            let config = self.legacy_config(request);
            let freeze_current = self.freeze_for_frame(
                &request.observations,
                &request.perspective,
                target_side,
                manual.clone(),
            );
            let (legacy_estimate, versions) = match self.kind {
                LegacyEstimatorKind::StaticPrior => {
                    let mut estimator = EnemyEconomyEstimator::with_rules(
                        config,
                        self.behavior.clone(),
                        self.rules.clone(),
                    );
                    let estimate = estimator.predict_static_prior(&freeze_current);
                    (estimate, self.versions.clone())
                }
                LegacyEstimatorKind::RuleIntervals => {
                    let mut interval =
                        RuleIntervalEstimator::new(self.behavior.clone(), self.rules.clone());
                    // Replay causal history for interval state.
                    for frame in request.history.iter().filter(|f| f.round < request.round) {
                        let freeze =
                            self.freeze_for_frame(frame, &request.perspective, target_side, None);
                        let _ = interval.predict_round(&freeze);
                        let outcome = frame.to_legacy_outcome();
                        if outcome.winner.is_some() || !outcome.kills.is_empty() {
                            interval.on_round_end(&outcome);
                        }
                    }
                    let estimate = interval.predict_round(&freeze_current);
                    (estimate, self.versions.clone())
                }
                LegacyEstimatorKind::ParticleFilter => {
                    let mut estimator = EnemyEconomyEstimator::with_rules(
                        config,
                        self.behavior.clone(),
                        self.rules.clone(),
                    );
                    for frame in request.history.iter().filter(|f| f.round < request.round) {
                        let freeze =
                            self.freeze_for_frame(frame, &request.perspective, target_side, None);
                        let _ = estimator.predict_round(&freeze);
                        let outcome = frame.to_legacy_outcome();
                        if outcome.winner.is_some() || !outcome.kills.is_empty() {
                            estimator.on_round_end(&outcome);
                        }
                    }
                    let estimate = estimator.predict_round(&freeze_current);
                    (estimate, self.versions.clone())
                }
            };
            let mut estimate = EconomyEstimate::from_enemy_team_estimate(
                subject.clone(),
                resolved.clone(),
                &legacy_estimate,
                versions,
            );
            if self.kind == LegacyEstimatorKind::StaticPrior {
                estimate.method = "static_prior".to_string();
            }
            if let Some(manual) = manual.as_ref() {
                // Legacy estimator already applied manual overrides internally
                // when `freeze.manual` was set; ensure generic conversion preserves
                // manual provenance for players/team (conversion does).
                let _ = manual;
            }
            // Player subject: project from legacy player estimate.
            if let ResolvedSubject::Player {
                player_id, name, ..
            } = &resolved
            {
                let key_norm = normalize_identity_key(player_id.as_deref().or(name.as_deref()));
                let found = estimate.players.iter().find(|player| {
                    let player_norm = normalize_identity_key(
                        player.player_id.as_deref().or(player.name.as_deref()),
                    );
                    (key_norm.is_some() && player_norm == key_norm)
                        || (name.is_some() && player.name == *name)
                        || (player_id.is_some() && player.player_id == *player_id)
                });
                if let Some(player) = found {
                    let cloned = player.clone();
                    estimate.metrics = cloned.metrics;
                    estimate.tags = cloned.tags;
                    estimate.players = Vec::new();
                    estimate.source = cloned.source;
                    estimate.confidence = cloned.confidence;
                    estimate.basis = cloned.basis;
                    estimate.assumptions.extend(cloned.assumptions);
                } else {
                    estimate.assumptions.push(
                        "requested player not resolved in legacy estimate; team-level fallback returned"
                            .to_string(),
                    );
                    estimate.unknowns.push(EstimationUnknown {
                        path: format!(
                            "estimate.player.{}",
                            player_id.clone().or(name.clone()).unwrap_or_default()
                        ),
                        reason: "player identity not resolved in legacy estimator roster"
                            .to_string(),
                        hint: Some("Capture scoreboard/killfeed/manual roster entry".to_string()),
                    });
                }
            }
            response.evidence.merge_from(&estimate.evidence);
            for assumption in &estimate.assumptions {
                if !response.assumptions.iter().any(|a| a == assumption) {
                    response.assumptions.push(assumption.clone());
                }
            }
            for unknown in &estimate.unknowns {
                if !response
                    .unknowns
                    .iter()
                    .any(|u| u.path == unknown.path && u.reason == unknown.reason)
                {
                    response.unknowns.push(unknown.clone());
                }
            }
            response.estimates.push(estimate);
        }
        Ok(response)
    }
}

fn manual_enemy_for_side(
    manual: &ManualOverrides,
    target_side: Side,
    perspective: &EconomyPerspective,
) -> Option<EnemyTeamOverride> {
    if manual.is_empty() {
        return None;
    }
    if perspective.local_side == Some(target_side) {
        // Own team: build an adapter override from team/teammates/local player
        // only if present; legacy overrides schema is enemy-oriented.
        let team = manual.team.as_ref()?;
        let mut override_value = EnemyTeamOverride {
            aggregate: team.aggregate.clone(),
            players: manual.teammates.clone(),
        };
        if override_value.aggregate.side.is_none() {
            override_value.aggregate.side = Some(target_side);
        }
        return Some(override_value);
    }
    if let Some(enemy) = &manual.enemy_team {
        if enemy.side().is_none() || enemy.side() == Some(target_side) {
            return Some(enemy.clone());
        }
        return None;
    }
    // If perspective/local side unknown but concrete side given, match enemy/team side.
    if let Some(enemy) = &manual.enemy_team {
        if enemy.side() == Some(target_side) {
            return Some(enemy.clone());
        }
    }
    if let Some(team) = &manual.team {
        if team.side() == Some(target_side) {
            return Some(EnemyTeamOverride {
                aggregate: team.aggregate.clone(),
                players: manual.teammates.clone(),
            });
        }
    }
    None
}

// ---------------------------------------------------------------------------
// Forecaster adapter/factory
// ---------------------------------------------------------------------------

/// Factory for [`RuleScenarioForecaster`].
#[derive(Clone, Debug)]
pub struct ScenarioForecastFactory;

impl ForecasterFactory for ScenarioForecastFactory {
    fn descriptor(&self) -> StrategyDescriptor {
        StrategyDescriptor {
            id: "scenario-rules".to_string(),
            description: "Deterministic rules + calibrated behavior scenario/horizon forecaster"
                .to_string(),
            kind: StrategyKind::Forecaster,
            basis: EstimateBasis::CalibratedPrior,
            versions: ModelVersions {
                strategy_id: "scenario-rules".to_string(),
                estimator_version: SCENARIO_FORECAST_VERSION.to_string(),
                calibration_version: String::new(),
                ruleset_version: String::new(),
            },
        }
    }

    fn create(&self, context: &StrategyContext) -> Box<dyn EconomyForecaster> {
        let outcome_model = context
            .future_outcome_model
            .clone()
            .or_else(|| Some(crate::economy_estimation::FutureOutcomeModel::builtin()));
        let interval_calibration = context
            .forecast_interval_calibration
            .clone()
            .or_else(|| Some(crate::economy_estimation::ForecastIntervalCalibration::builtin()));
        Box::new(
            RuleScenarioForecaster::new(
                context.rules.clone(),
                context.behavior.clone(),
                ModelVersions {
                    strategy_id: "scenario-rules".to_string(),
                    estimator_version: SCENARIO_FORECAST_VERSION.to_string(),
                    calibration_version: context.calibration_version.clone(),
                    ruleset_version: context.ruleset_version.clone(),
                },
                context.overlay.clone(),
            )
            .with_outcome_model(outcome_model)
            .with_forecast_interval_calibration(interval_calibration),
        )
    }
}

impl EconomyForecaster for RuleScenarioForecaster {
    fn descriptor(&self) -> StrategyDescriptor {
        RuleScenarioForecaster::descriptor(self)
    }

    fn supports(&self, _subject: &EconomySubject) -> bool {
        true
    }

    fn forecast(&self, request: &ForecastRequest) -> Result<ForecastResponse, StrategyError> {
        RuleScenarioForecaster::forecast(self, request)
    }
}

#[allow(dead_code)]
fn _legacy_manual_anchor(
    _: fn(&mut EnemyTeamEstimate, &EnemyTeamOverride, Side, &EnemyBehaviorCalibration),
) {
    let _ = apply_legacy_manual_overrides;
    let _ = ForecastOptions::default();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::economy_estimation::observations::PlayerStateObservation;
    use crate::economy_estimation::subjects::EconomySubject;
    use crate::overrides::parse_overrides;

    fn context() -> StrategyContext {
        StrategyContext {
            rules: RuleTable::default(),
            behavior: EnemyBehaviorCalibration::builtin(),
            calibration_version: "behavior-2025.12.1".into(),
            ruleset_version: "cs2-2025.12".into(),
            model_source: "test".into(),
            overlay: None,
            future_outcome_model: None,
            forecast_interval_calibration: None,
        }
    }

    fn freeze_with_local_and_enemy(round: u32, local_side: Side) -> RoundObservationSnapshot {
        let enemy = local_side.opposite();
        let mut snapshot = RoundObservationSnapshot {
            round,
            ..Default::default()
        };
        snapshot.public = Some(
            crate::economy_estimation::observations::PublicContextObservation {
                map_name: Some("de_dust2".into()),
                phase: Some("freezetime".into()),
                local_side: Some(local_side),
                enemy_side: Some(enemy),
                score_ct: Some(2),
                score_t: Some(1),
                loss_streak_ct: Some(0),
                loss_streak_t: Some(1),
                half_start: Some(round == 1 || round == 13),
                overtime: Some(round >= 25),
                start_money: crate::rules::start_money_for_round(round),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                source: Source::Gsi,
                confidence: 1.0,
                ..Default::default()
            },
        );
        snapshot.players.push(PlayerStateObservation {
            moment: Some(MOMENT_FREEZE_END.into()),
            player_id: Some("local".into()),
            name: Some("alice".into()),
            side: Some(local_side),
            money: Some(3200),
            equipment_value: Some(4100),
            source: Source::Gsi,
            confidence: 1.0,
            ..Default::default()
        });
        snapshot.players.push(PlayerStateObservation {
            moment: Some(MOMENT_FREEZE_END.into()),
            player_id: Some("e1".into()),
            name: Some("bob".into()),
            side: Some(enemy),
            money: Some(1800),
            equipment_value: Some(2400),
            source: Source::Gsi,
            confidence: 1.0,
            ..Default::default()
        });
        snapshot
            .roster
            .push(crate::economy_estimation::observations::RosterObservation {
                player_id: Some("local".into()),
                name: Some("alice".into()),
                side: Some(local_side),
                source: Source::Gsi,
                confidence: 1.0,
                ..Default::default()
            });
        snapshot
            .roster
            .push(crate::economy_estimation::observations::RosterObservation {
                player_id: Some("e1".into()),
                name: Some("bob".into()),
                side: Some(enemy),
                source: Source::Gsi,
                confidence: 1.0,
                ..Default::default()
            });
        snapshot
    }

    #[test]
    fn rules_baseline_supports_own_enemy_and_player_subjects() {
        let mut estimator = RuleBaselineEstimator::new(&context());
        let request = EstimateRequest {
            round: 1,
            perspective: EconomyPerspective {
                local_side: Some(Side::CT),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                enemy_side: Some(Side::T),
            },
            subjects: vec![
                EconomySubject::OwnTeam,
                EconomySubject::EnemyTeam,
                EconomySubject::LocalPlayer,
            ],
            history: Vec::new(),
            observations: freeze_with_local_and_enemy(1, Side::CT),
            manual: ManualOverrides::default(),
            options: EstimateOptions::default(),
        };
        let response = estimator.estimate(&request).unwrap();
        assert_eq!(response.estimates.len(), 3);
        let own = &response.estimates[0];
        let enemy = &response.estimates[1];
        let local = &response.estimates[2];
        // Half-start pre-buy is exact rules for both teams.
        assert_eq!(
            own.metric(METRIC_PRE_BUY_MONEY).unwrap().point,
            Some(4000.0)
        );
        assert_eq!(
            own.metric(METRIC_PRE_BUY_MONEY).unwrap().basis,
            EstimateBasis::DeterministicRules
        );
        assert_eq!(
            enemy.metric(METRIC_PRE_BUY_MONEY).unwrap().point,
            Some(4000.0)
        );
        // Direct local observation reflected in own team's players/post and local subject.
        assert!(!own.players.is_empty());
        assert!(own
            .players
            .iter()
            .any(|p| p.player_id.as_deref() == Some("local")));
        assert_eq!(
            local.metric(METRIC_POST_BUY_MONEY).unwrap().point,
            Some(3200.0)
        );
        assert_eq!(
            local.metric(METRIC_POST_BUY_MONEY).unwrap().source,
            Source::Gsi
        );
        assert_eq!(
            local.metric(METRIC_POST_BUY_MONEY).unwrap().basis,
            EstimateBasis::DirectObservation
        );
        assert!(own.evidence.sources.iter().any(|s| s == "gsi"));
    }

    #[test]
    fn rules_baseline_applies_manual_override_precedence() {
        let mut estimator = RuleBaselineEstimator::new(&context());
        let manual = parse_overrides(&serde_json::json!({
            "enemyTeam": {"averageMoney": 4000, "equipmentValue": 3000, "buyTag": "force",
                "players": {"e1": {"money": 500, "equipmentValue": 5100, "buyTag": "full"}}}
        }))
        .unwrap();
        let request = EstimateRequest {
            round: 1,
            perspective: EconomyPerspective {
                local_side: Some(Side::CT),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                enemy_side: Some(Side::T),
            },
            subjects: vec![EconomySubject::EnemyTeam],
            history: Vec::new(),
            observations: freeze_with_local_and_enemy(1, Side::CT),
            manual,
            options: EstimateOptions::default(),
        };
        let response = estimator.estimate(&request).unwrap();
        let estimate = &response.estimates[0];
        assert_eq!(
            estimate.metric(METRIC_POST_BUY_MONEY).unwrap().point,
            Some(20000.0)
        );
        assert_eq!(
            estimate.metric(METRIC_POST_BUY_MONEY).unwrap().source,
            Source::Manual
        );
        assert_eq!(
            estimate.metric(METRIC_EQUIP_VALUE).unwrap().point,
            Some(15000.0)
        );
        assert_eq!(estimate.tags[TAG_TEAM_BUY].point.as_deref(), Some("force"));
        // e1 has a direct GSI observation in the fixture: GSI wins over manual
        // and the conflict is surfaced as an assumption.
        let player = estimate.player("e1").unwrap();
        assert_eq!(
            player.metric(METRIC_POST_BUY_MONEY).unwrap().point,
            Some(1800.0)
        );
        assert_eq!(
            player.metric(METRIC_EQUIP_VALUE).unwrap().point,
            Some(2400.0)
        );
        assert!(estimate
            .assumptions
            .iter()
            .any(|a| a.contains("conflicts with direct GSI observation")));
    }

    #[test]
    fn rules_baseline_round_history_commits_rules_income() {
        let mut estimator = RuleBaselineEstimator::new(&context());
        // Round 1 CT wins; enemy T loses first-loss-of-half $1900 each.
        let frame1 = {
            let mut frame = freeze_with_local_and_enemy(1, Side::CT);
            frame.outcome = Some(
                crate::economy_estimation::observations::RoundOutcomeObservation {
                    winner: Some(Side::CT),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                },
            );
            frame
        };
        let current = freeze_with_local_and_enemy(2, Side::CT);
        let request = EstimateRequest {
            round: 2,
            perspective: EconomyPerspective {
                local_side: Some(Side::CT),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                enemy_side: Some(Side::T),
            },
            subjects: vec![EconomySubject::EnemyTeam],
            history: vec![frame1],
            observations: current,
            manual: ManualOverrides::default(),
            options: EstimateOptions::default(),
        };
        let response = estimator.estimate(&request).unwrap();
        let estimate = &response.estimates[0];
        let pre = estimate.metric(METRIC_PRE_BUY_MONEY).unwrap();
        assert!(
            pre.point.unwrap() > 4000.0,
            "T received loss bonus income/state progression"
        );
        assert!(pre.point.unwrap() >= 8000.0);
    }

    #[test]
    fn registry_creates_default_and_legacy_estimators_and_forecaster() {
        let registry = StrategyRegistry::builtin();
        let ids: Vec<String> = registry
            .estimator_descriptors()
            .into_iter()
            .map(|d| d.id)
            .collect();
        for id in [
            "generic-rules",
            "enemy-economy-particle",
            "enemy-economy-intervals",
            "static-prior",
        ] {
            assert!(ids.contains(&id.to_string()), "missing estimator {id}");
        }
        let ctx = context();
        let mut estimator = registry.create_estimator(None, &ctx).unwrap();
        assert_eq!(estimator.descriptor().id, "generic-rules");
        let mut legacy = registry
            .create_estimator(Some("enemy-economy-particle"), &ctx)
            .unwrap();
        let request = EstimateRequest {
            round: 1,
            perspective: EconomyPerspective {
                local_side: Some(Side::CT),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                enemy_side: Some(Side::T),
            },
            subjects: vec![EconomySubject::EnemyTeam],
            history: Vec::new(),
            observations: freeze_with_local_and_enemy(1, Side::CT),
            manual: ManualOverrides::default(),
            options: EstimateOptions {
                particles: 32,
                ..Default::default()
            },
        };
        let generic = estimator.estimate(&request).unwrap();
        let legacy_response = legacy.estimate(&request).unwrap();
        assert_eq!(generic.estimates.len(), 1);
        assert_eq!(legacy_response.estimates.len(), 1);
        assert_eq!(legacy_response.estimates[0].method, "particle_filter");
        let forecaster = registry.create_forecaster(None, &ctx).unwrap();
        assert_eq!(forecaster.descriptor().id, "scenario-rules");
        assert!(registry.create_estimator(Some("missing"), &ctx).is_err());
    }

    #[test]
    fn legacy_adapter_estimates_enemy_and_own_team_subjects_deterministically() {
        let ctx = context();
        let mut estimator = LegacyEconomyEstimator::new(LegacyEstimatorKind::ParticleFilter, &ctx);
        let obs = freeze_with_local_and_enemy(1, Side::CT);
        let request = EstimateRequest {
            round: 1,
            perspective: EconomyPerspective {
                local_side: Some(Side::CT),
                local_player_id: Some("local".into()),
                local_player_name: Some("alice".into()),
                enemy_side: Some(Side::T),
            },
            subjects: vec![EconomySubject::EnemyTeam, EconomySubject::OwnTeam],
            history: Vec::new(),
            observations: obs,
            manual: ManualOverrides::default(),
            options: EstimateOptions {
                particles: 32,
                ..Default::default()
            },
        };
        let first = estimator.estimate(&request).unwrap();
        let second = estimator.estimate(&request).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.estimates.len(), 2);
        assert_eq!(
            first.estimates[0].resolved,
            ResolvedSubject::Team { side: Side::T }
        );
        assert_eq!(
            first.estimates[1].resolved,
            ResolvedSubject::Team { side: Side::CT }
        );
        // Direct local GSI observation should be assimilated for own team.
        let own_player = first.estimates[1].player("local");
        assert!(own_player.is_some());
        if let Some(player) = own_player {
            assert_eq!(
                player.metric(METRIC_POST_BUY_MONEY).unwrap().point,
                Some(3200.0)
            );
        }
    }
}
