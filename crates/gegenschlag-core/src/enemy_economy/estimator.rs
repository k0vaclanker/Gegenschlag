//! Causal enemy-team economy estimator state machine.
//!
//! The estimator replays public round outcomes plus optional killfeed,
//! scoreboard KDA/money and direct/spectated observations through a
//! deterministic particle filter over enemy player cash/gear states, applies
//! the validated CS2 rules (`cs2-2025.12`) for income/caps/half resets, and
//! emits honest point estimates with intervals, provenance, confidence and
//! explicit unknowns. A deterministic static-prior method is also exposed for
//! baseline comparison; rule-interval propagation lives in [`super::interval`].

use super::behavior::{
    hash_seed, mix_seed, pre_bin, round_bucket, EnemyBehaviorCalibration, Rng, TAG_CLASSES,
    TEAM_SIZE,
};
use super::types::{
    EnemyNextRoundForecast, EnemyPlayerEstimate, EnemyTeamEstimate, EstimateUnknown, EvidenceUsed,
    FreezeObservation, LocalPlayerObservation, MatchStatsObservation, MoneyEstimate, RosterEntry,
    RoundOutcomeObservation, ScoreboardRowObservation, TagDistribution, TagEstimate,
    ENEMY_ESTIMATOR_VERSION,
};
use crate::economy_estimation::interval_calibration::{
    IntervalCalibration, IntervalRegime, TARGET_NEXT,
};
use crate::loadout::{weapon_class, BuyTag, WeaponClass};
use crate::overrides::{EnemyTeamOverride, PlayerOverride};
use crate::provenance::{Confidence, Source};
use crate::rules::{kill_award, LossBonusTracker, RuleTable, Side};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Estimation method selector.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EnemyEstimatorMethod {
    /// Calibrated static context prior only (no temporal state).
    StaticPrior,
    /// Deterministic rules + calibrated interval bounds (no Monte Carlo).
    RuleIntervals,
    /// Deterministic seeded particle / sequential Monte Carlo state-space filter.
    #[default]
    ParticleFilter,
}

/// Configuration for [`EnemyEconomyEstimator`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyEstimatorConfig {
    /// Estimation method.
    pub method: EnemyEstimatorMethod,
    /// Number of particles (particle filter only; clamped to 1..=4096).
    pub particles: usize,
    /// Deterministic PRNG seed.
    pub seed: u64,
    /// Lower posterior quantile for reported intervals.
    pub interval_low_quantile: f64,
    /// Upper posterior quantile for reported intervals.
    pub interval_high_quantile: f64,
    /// Optional interval inflation override (defaults to calibration value).
    pub interval_inflation: Option<f64>,
    /// Observation-error sigma for scoreboard money rows (defaults to calibration).
    pub scoreboard_money_sigma: Option<f64>,
    /// Observation-error sigma for scoreboard equipment-value rows.
    pub scoreboard_equip_sigma: Option<f64>,
    /// Whether to assimilate scoreboard money/equipment rows when provided.
    pub use_scoreboard_money: bool,
    /// Whether to assimilate a direct spectated enemy observation.
    pub use_spectated_enemy: bool,
    /// Apply versioned post-hoc interval calibration (default true for the
    /// particle filter; exact rules/direct intervals are unchanged).
    #[serde(default = "default_use_interval_calibration")]
    pub use_interval_calibration: bool,
    /// Optional explicit interval-calibration overlay; defaults to the
    /// embedded versioned fixture when `use_interval_calibration` is true.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_calibration: Option<IntervalCalibration>,
}

fn default_use_interval_calibration() -> bool {
    true
}

impl Default for EnemyEstimatorConfig {
    fn default() -> Self {
        Self {
            method: EnemyEstimatorMethod::ParticleFilter,
            particles: 512,
            seed: 0x4745_4745_4e53_4348,
            interval_low_quantile: 0.1,
            interval_high_quantile: 0.9,
            interval_inflation: None,
            scoreboard_money_sigma: None,
            scoreboard_equip_sigma: None,
            use_scoreboard_money: true,
            use_spectated_enemy: true,
            use_interval_calibration: true,
            interval_calibration: None,
        }
    }
}

#[derive(Clone, Debug)]
struct SlotState {
    key: Option<String>,
    name: Option<String>,
    pre_buy: f64,
    post_buy: f64,
    spent: f64,
    equip: f64,
    prev_equip: f64,
    alive_prev: bool,
    tag: BuyTag,
}

impl SlotState {
    fn anonymous(cash: f64) -> Self {
        Self {
            key: None,
            name: None,
            pre_buy: cash,
            post_buy: 0.0,
            spent: 0.0,
            equip: 0.0,
            prev_equip: 0.0,
            alive_prev: true,
            tag: BuyTag::Eco,
        }
    }
}

#[derive(Clone, Debug)]
struct Particle {
    slots: Vec<SlotState>,
    weight: f64,
    team_tag: BuyTag,
}

impl Particle {
    fn new(cash: f64) -> Self {
        Self {
            slots: (0..TEAM_SIZE).map(|_| SlotState::anonymous(cash)).collect(),
            weight: 1.0,
            team_tag: BuyTag::Eco,
        }
    }

    fn sum_pre(&self) -> f64 {
        self.slots.iter().map(|s| s.pre_buy).sum()
    }
    fn sum_post(&self) -> f64 {
        self.slots.iter().map(|s| s.post_buy).sum()
    }
    fn sum_spent(&self) -> f64 {
        self.slots.iter().map(|s| s.spent).sum()
    }
    fn sum_equip(&self) -> f64 {
        self.slots.iter().map(|s| s.equip).sum()
    }
}

#[derive(Clone, Debug)]
struct PendingRound {
    outcome: RoundOutcomeObservation,
    enemy_loss_paid: Option<i32>,
    local_loss_paid: Option<i32>,
}

#[derive(Clone, Debug, Default)]
struct KdaCounters {
    kills: Option<i32>,
    deaths: Option<i32>,
    side: Option<Side>,
}

#[derive(Clone, Debug, Default)]
struct KdaDeltas {
    /// Per enemy slot/key known death flag (None = unknown).
    enemy_death_by_key: BTreeMap<String, bool>,
    /// Per enemy slot/key known kill count.
    enemy_kills_by_key: BTreeMap<String, i32>,
    /// Known death count for all keys (deaths delta >= 1).
    death_keys: BTreeSet<String>,
    local_death_keys: BTreeSet<String>,
    /// T-side death keys when sides known.
    t_death_keys: BTreeSet<String>,
    /// Number of local-side rows with known death delta.
    local_rows_known: usize,
    /// Number of total rows with known death delta.
    total_rows_known: usize,
    available: bool,
}

#[derive(Clone, Debug)]
struct ObservationFlags {
    enemy_money_observed: [bool; TEAM_SIZE],
    enemy_equip_observed: [bool; TEAM_SIZE],
    enemy_money_precise: [bool; TEAM_SIZE],
    enemy_equip_precise: [bool; TEAM_SIZE],
    enemy_source: [Option<Source>; TEAM_SIZE],
    any_money_row: bool,
    any_equip_row: bool,
    any_spectated: bool,
    rows_assimilated: u32,
    direct_rows_assimilated: u32,
}

impl Default for ObservationFlags {
    fn default() -> Self {
        Self {
            enemy_money_observed: [false; TEAM_SIZE],
            enemy_equip_observed: [false; TEAM_SIZE],
            enemy_money_precise: [false; TEAM_SIZE],
            enemy_equip_precise: [false; TEAM_SIZE],
            enemy_source: [None; TEAM_SIZE],
            any_money_row: false,
            any_equip_row: false,
            any_spectated: false,
            rows_assimilated: 0,
            direct_rows_assimilated: 0,
        }
    }
}

fn normalize_key(raw: Option<&str>) -> Option<String> {
    raw.map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

fn slot_matches_key(slot: &SlotState, key: &str) -> bool {
    let slot_key = normalize_key(slot.key.as_deref());
    let slot_name = normalize_key(slot.name.as_deref());
    Some(key) == slot_key.as_deref() || Some(key) == slot_name.as_deref()
}

fn weighted_mean(values: &[f64], weights: &[f64]) -> f64 {
    let mut sum = 0.0;
    let mut weight_sum = 0.0;
    for (value, weight) in values.iter().zip(weights.iter()) {
        if value.is_finite() && weight.is_finite() && *weight > 0.0 {
            sum += value * weight;
            weight_sum += weight;
        }
    }
    if weight_sum > 0.0 {
        sum / weight_sum
    } else if !values.is_empty() {
        values.iter().sum::<f64>() / values.len() as f64
    } else {
        0.0
    }
}

fn weighted_quantile(values: &[f64], weights: &[f64], q: f64) -> f64 {
    let mut pairs: Vec<(f64, f64)> = values
        .iter()
        .zip(weights.iter())
        .filter(|(v, w)| v.is_finite() && w.is_finite() && **w > 0.0)
        .map(|(v, w)| (*v, *w))
        .collect();
    if pairs.is_empty() {
        return 0.0;
    }
    pairs.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total: f64 = pairs.iter().map(|(_, w)| *w).sum();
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
    pairs.last().map(|(v, _)| *v).unwrap_or(0.0)
}

fn weighted_variance(values: &[f64], weights: &[f64], mean: f64) -> f64 {
    let mut sum = 0.0;
    let mut weight_sum = 0.0;
    for (value, weight) in values.iter().zip(weights.iter()) {
        if value.is_finite() && weight.is_finite() && *weight > 0.0 {
            let diff = *value - mean;
            sum += diff * diff * weight;
            weight_sum += weight;
        }
    }
    if weight_sum > 0.0 {
        sum / weight_sum
    } else {
        0.0
    }
}

fn round_i32(value: f64) -> i32 {
    if !value.is_finite() {
        0
    } else {
        value.round() as i32
    }
}

fn clamp_money(value: f64) -> f64 {
    value.clamp(0.0, crate::rules::MONEY_CAP as f64)
}

fn clamp_equip(value: f64) -> f64 {
    value.clamp(0.0, 8500.0)
}

/// Causal enemy-team economy estimator.
#[derive(Clone, Debug)]
pub struct EnemyEconomyEstimator {
    config: EnemyEstimatorConfig,
    behavior: EnemyBehaviorCalibration,
    rules: RuleTable,
    rng_seed: u64,
    particles: Vec<Particle>,
    roster: Vec<RosterEntry>,
    pending: Option<PendingRound>,
    loss_tracker: LossBonusTracker,
    last_kda: Option<(u32, BTreeMap<String, KdaCounters>)>,
    last_local_stats: Option<MatchStatsObservation>,
    last_local_kills: i32,
    last_local_deaths: i32,
    evidence: EvidenceUsed,
    interval_calibration: Option<IntervalCalibration>,
    last_interval_regime: IntervalRegime,
    seen_money_evidence: bool,
    last_money_precise: Option<bool>,
    killfeed_noisy: bool,
    last_predicted_round: Option<u32>,
    last_enemy_side: Option<Side>,
    last_manual: Option<EnemyTeamOverride>,
    local_kills_accum: i32,
    local_deaths_accum: i32,
}

impl EnemyEconomyEstimator {
    /// Create an estimator with an explicit behavior calibration and default
    /// `cs2-2025.12` rule table.
    pub fn new(config: EnemyEstimatorConfig, behavior: EnemyBehaviorCalibration) -> Self {
        Self::with_rules(config, behavior, RuleTable::default())
    }

    /// Create an estimator with explicit behavior calibration and rule table.
    pub fn with_rules(
        config: EnemyEstimatorConfig,
        behavior: EnemyBehaviorCalibration,
        rules: RuleTable,
    ) -> Self {
        let seed = config.seed;
        let interval_calibration = if config.use_interval_calibration {
            Some(
                config
                    .interval_calibration
                    .clone()
                    .unwrap_or_else(IntervalCalibration::builtin),
            )
        } else {
            None
        };
        let mut evidence = EvidenceUsed::default();
        evidence.sources.push("public".to_string());
        Self {
            config,
            behavior,
            rules,
            rng_seed: seed,
            particles: Vec::new(),
            roster: Vec::new(),
            pending: None,
            loss_tracker: LossBonusTracker::new(),
            last_kda: None,
            last_local_stats: None,
            last_local_kills: 0,
            last_local_deaths: 0,
            evidence,
            interval_calibration,
            last_interval_regime: IntervalRegime::Public,
            seen_money_evidence: false,
            last_money_precise: None,
            killfeed_noisy: false,
            last_predicted_round: None,
            last_enemy_side: None,
            last_manual: None,
            local_kills_accum: 0,
            local_deaths_accum: 0,
        }
    }

    /// Access the active behavior calibration.
    pub fn behavior(&self) -> &EnemyBehaviorCalibration {
        &self.behavior
    }

    /// Access the accumulated evidence summary.
    pub fn evidence(&self) -> &EvidenceUsed {
        &self.evidence
    }

    /// Last observable interval-calibration regime used by the estimator
    /// (includes sticky evidence history: sparse money snapshots after an
    /// earlier money observation stay in the scoreboard-money regime, and
    /// noisy killfeed observations are tracked separately).
    pub fn last_interval_regime(&self) -> IntervalRegime {
        self.last_interval_regime
    }

    /// Particle count clamped to a safe range.
    fn particle_count(&self) -> usize {
        self.config.particles.clamp(1, 4096)
    }

    fn interval_inflation_money(&self) -> f64 {
        self.config
            .interval_inflation
            .unwrap_or(self.behavior.interval_inflation_money)
            .max(0.0)
    }

    fn interval_inflation_equip(&self) -> f64 {
        self.config
            .interval_inflation
            .unwrap_or(self.behavior.interval_inflation_equip)
            .max(0.0)
    }

    fn money_sigma(&self) -> f64 {
        self.config
            .scoreboard_money_sigma
            .unwrap_or(self.behavior.scoreboard_money_sigma)
            .max(0.0)
    }

    fn equip_sigma(&self) -> f64 {
        self.config
            .scoreboard_equip_sigma
            .unwrap_or(self.behavior.scoreboard_equip_sigma)
            .max(0.0)
    }

    fn record_source(&mut self, source: &str) {
        if !self.evidence.sources.iter().any(|s| s == source) {
            self.evidence.sources.push(source.to_string());
        }
    }

    fn round_seed(&self, round: u32, salt: u64) -> u64 {
        mix_seed(
            mix_seed(self.rng_seed, round as u64),
            mix_seed(salt, self.last_enemy_side.map(|s| s as u64).unwrap_or(0)),
        )
    }

    /// Start of round freeze-end prediction.
    ///
    /// Consumes freeze observations (roster, scoreboard KDA deltas for the
    /// previous round, scoreboard money and direct rows), finalizes the
    /// previous round using pending outcome events plus newly available KDA
    /// deltas, simulates the current freeze buys and returns the estimate.
    pub fn predict_round(&mut self, freeze: &FreezeObservation) -> EnemyTeamEstimate {
        let round = freeze.public.round;
        let local_side = freeze
            .public
            .local_side
            .or_else(|| freeze.public.local_player.as_ref().and_then(|p| p.side));
        let enemy_side = freeze
            .public
            .enemy_side
            .or_else(|| local_side.map(Side::opposite));
        let enemy_side = match enemy_side {
            Some(side) => side,
            None => return self.unknown_estimate(round, Side::CT, "enemy/local side unknown"),
        };
        self.last_enemy_side = Some(enemy_side);
        self.last_manual = freeze.manual.clone();
        let local_side = local_side.unwrap_or(enemy_side.opposite());
        let start_money = self.rules.start_money_for_round(round);
        let is_half_start = start_money.is_some();
        let bucket = round_bucket(round, start_money).to_string();

        // Roster identities for this round (from roster + scoreboard rows).
        let roster = self.resolve_roster(freeze, enemy_side);
        if !roster.is_empty() {
            self.roster = roster.clone();
            self.record_source("roster");
        }

        // KDA snapshot handling.
        let kda_rows = if !freeze.scoreboard_kda.is_empty() {
            self.record_source("scoreboard_kda");
            freeze.scoreboard_kda.clone()
        } else {
            Vec::new()
        };
        let kda_deltas = if !kda_rows.is_empty() {
            self.update_kda_snapshot(round, &kda_rows)
        } else {
            KdaDeltas::default()
        };

        // Local player match stats delta (public GSI) → local kills/deaths in
        // the previous round. Used only as weak constraint for latent deaths.
        let (local_kills_delta, local_deaths_delta) =
            self.consume_local_match_stats(freeze.public.local_player.as_ref());

        // Finalize previous round state.
        let pending = self.pending.take();
        if is_half_start {
            if pending.as_ref().map(|p| p.outcome.round) == Some(round - 1) {
                self.evidence.rounds_committed += 1;
            }
            self.reset_particles_for_half_start(start_money.unwrap_or(800), &roster);
        } else if self.particles.is_empty() {
            self.pending = pending;
            self.seed_from_static_prior(round, enemy_side, &bucket, &roster);
        } else {
            match pending {
                Some(pending_round) => {
                    self.align_roster_before_commit(&roster);
                    self.commit_round(
                        &pending_round,
                        enemy_side,
                        &kda_deltas,
                        local_kills_delta,
                        local_deaths_delta,
                        false,
                        None,
                    );
                    self.evidence.rounds_committed += 1;
                }
                None => {
                    // No outcome observed for previous round: reseed from prior.
                    self.seed_from_static_prior(round, enemy_side, &bucket, &roster);
                }
            }
        }

        // Ensure roster slots aligned for current round.
        if !roster.is_empty() {
            self.align_roster_for_buy(&roster);
        }
        if self.particles.is_empty() {
            self.reset_particles_for_half_start(start_money.unwrap_or(800), &roster);
        }

        // Simulate freeze-time buys.
        let _ = local_side;
        let side_ctx = SideContext {
            enemy_side,
            round,
            bucket: bucket.clone(),
            is_half_start,
            start_money,
            score_enemy: freeze.public.score_enemy,
            score_local: freeze.public.score_local,
            enemy_loss_streak: freeze.public.enemy_loss_streak,
        };
        self.simulate_buy_round(&side_ctx);

        // Assimilate current freeze measurements.
        let mut flags = ObservationFlags::default();
        self.assimilate_scoreboard_money(freeze, enemy_side, &mut flags);
        self.assimilate_spectated(freeze, enemy_side, &mut flags);
        self.record_source("public");
        if freeze.public.local_player.is_some() {
            self.record_source("local_player");
        }
        if freeze
            .public
            .local_player
            .as_ref()
            .and_then(|p| p.match_stats.as_ref())
            .is_some()
        {
            self.record_source("local_match_stats");
        }
        if freeze.manual.is_some() {
            self.record_source("manual");
        }
        self.evidence.money_rows_assimilated += flags.rows_assimilated;
        self.evidence.direct_rows_assimilated += flags.direct_rows_assimilated;
        if flags.any_money_row || flags.any_equip_row {
            self.evidence.scoreboard_rows_observed +=
                flags.rows_assimilated + flags.direct_rows_assimilated;
        }

        // Build estimate.
        let mut estimate = self.build_estimate(&side_ctx, &bucket, &flags);
        if let Some(manual) = freeze.manual.as_ref() {
            apply_manual_overrides(&mut estimate, manual, enemy_side, &self.behavior);
        }
        let money_rows: Vec<_> = freeze
            .scoreboard_money
            .iter()
            .filter(|row| row.money.is_some())
            .collect();
        let precise_money = if money_rows.is_empty() {
            None
        } else {
            Some(
                money_rows
                    .iter()
                    .all(|row| row.confidence.unwrap_or(0.85) >= 0.999),
            )
        };
        if let Some(precise) = precise_money {
            self.seen_money_evidence = true;
            self.last_money_precise = Some(precise);
        }
        let has_equip_rows = freeze
            .scoreboard_money
            .iter()
            .any(|row| row.equipment_value.is_some());
        let regime = if let Some(precise) = precise_money {
            if precise {
                IntervalRegime::ScoreboardMoneyPrecise
            } else {
                IntervalRegime::ScoreboardMoney
            }
        } else if self.seen_money_evidence {
            if self.last_money_precise.unwrap_or(false) {
                IntervalRegime::ScoreboardMoneyPrecise
            } else {
                IntervalRegime::ScoreboardMoney
            }
        } else if has_equip_rows {
            IntervalRegime::ScoreboardEquipOnly
        } else if estimate
            .evidence
            .sources
            .iter()
            .any(|source| source == "killfeed")
        {
            if self.killfeed_noisy {
                IntervalRegime::KillfeedNoisy
            } else {
                IntervalRegime::Killfeed
            }
        } else if !freeze.scoreboard_kda.is_empty() {
            let noisy = freeze
                .scoreboard_kda
                .iter()
                .any(|row| row.confidence.unwrap_or(0.85) < 0.999);
            if noisy {
                IntervalRegime::KdaNoisy
            } else {
                IntervalRegime::KdaOnly
            }
        } else {
            IntervalRegime::Public
        };
        self.last_interval_regime = regime;
        if self.config.method == EnemyEstimatorMethod::ParticleFilter {
            if let Some(calibration) = &self.interval_calibration {
                calibration.apply_enemy_estimate(&mut estimate, regime);
            }
        }
        self.last_predicted_round = Some(round);
        estimate
    }

    /// Record observations for the round that was just predicted. Must be
    /// called after `predict_round` for the same round and before the next
    /// `predict_round`.
    pub fn on_round_end(&mut self, outcome: &RoundOutcomeObservation) {
        let round = outcome.round;
        let enemy_side = self.last_enemy_side;
        let (enemy_loss_paid, local_loss_paid) = if let Some(winner) = outcome.winner {
            let update = self
                .loss_tracker
                .record_round_with(&self.rules, round, winner);
            if let Some(enemy_side) = enemy_side {
                let local_side = enemy_side.opposite();
                let enemy_paid = if winner == enemy_side {
                    None
                } else if enemy_side == Side::CT {
                    update.ct_loss_paid
                } else {
                    update.t_loss_paid
                };
                let local_paid = if winner == local_side {
                    None
                } else if local_side == Side::CT {
                    update.ct_loss_paid
                } else {
                    update.t_loss_paid
                };
                (enemy_paid, local_paid)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };
        self.pending = Some(PendingRound {
            outcome: outcome.clone(),
            enemy_loss_paid,
            local_loss_paid,
        });
    }

    /// Forecast next round pre-buy cash after `on_round_end` using current
    /// post-buy posterior and only end-of-round evidence (outcome + killfeed if
    /// observed). Does not mutate the estimator state.
    pub fn forecast_next_pre_buy(&self) -> Option<EnemyNextRoundForecast> {
        let last_round = self.last_predicted_round?;
        let enemy_side = self.last_enemy_side?;
        let next_round = last_round + 1;
        let next_start = self.rules.start_money_for_round(next_round);
        let mut evidence = self.evidence.clone();
        if self
            .pending
            .as_ref()
            .map(|p| !p.outcome.kills.is_empty())
            .unwrap_or(false)
            && !evidence.sources.iter().any(|s| s == "killfeed")
        {
            evidence.sources.push("killfeed".to_string());
        }
        let mut assumptions = Vec::new();
        if let Some(start) = next_start {
            let total = start * TEAM_SIZE as i32;
            assumptions
                .push("next round is a half start; all players reset to start money".to_string());
            let estimate = MoneyEstimate::rules(total)
                .with_assumption("half-start reset overrides round outcome/income");
            return Some(EnemyNextRoundForecast {
                from_round: last_round,
                next_round,
                enemy_side,
                team_next_pre_buy_money: estimate,
                evidence,
                assumptions,
                estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
                calibration_version: self.behavior.version.clone(),
            });
        }
        let pending = self.pending.as_ref()?;
        let mut particles = self.particles.clone();
        if particles.is_empty() {
            return None;
        }
        let kda_deltas = if !pending.outcome.end_scoreboard_kda.is_empty() {
            // End-of-round scoreboard capture supplied directly.
            let mut deltas = KdaDeltas::default();
            for row in &pending.outcome.end_scoreboard_kda {
                if let Some(deaths) = row.deaths {
                    if deaths > 0 {
                        if let Some(key) =
                            normalize_key(row.player_id.as_deref().or(row.name.as_deref()))
                        {
                            deltas.death_keys.insert(key);
                        }
                    }
                }
            }
            deltas
        } else {
            KdaDeltas::default()
        };
        let pending_wrapper = PendingRound {
            outcome: pending.outcome.clone(),
            enemy_loss_paid: pending.enemy_loss_paid,
            local_loss_paid: pending.local_loss_paid,
        };
        let mut rng = Rng::new(self.round_seed(next_round, 0xFA57));
        commit_particles(
            &mut particles,
            &self.behavior,
            &self.rules,
            &pending_wrapper,
            enemy_side,
            &kda_deltas,
            0,
            0,
            true,
            Some(&mut rng),
        );
        let weights: Vec<f64> = particles.iter().map(|p| p.weight).collect();
        let values: Vec<f64> = particles.iter().map(|p| p.sum_pre()).collect();
        let point = weighted_mean(&values, &weights);
        let low = weighted_quantile(&values, &weights, self.config.interval_low_quantile);
        let high = weighted_quantile(&values, &weights, self.config.interval_high_quantile);
        let inflation = self.interval_inflation_money();
        let low =
            (point - inflation * (point - low)).clamp(0.0, crate::rules::MONEY_CAP as f64 * 5.0);
        let high =
            (point + inflation * (high - point)).clamp(0.0, crate::rules::MONEY_CAP as f64 * 5.0);
        let complete_obs = self.evidence.money_rows_assimilated > 0
            && self.evidence.money_rows_assimilated as usize >= TEAM_SIZE;
        let confidence = if complete_obs {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        assumptions.push(
            "next-round pre-buy forecast uses current post-buy posterior + observed round outcome/income; hidden late purchases modeled".to_string(),
        );
        if pending.outcome.kills.is_empty() {
            assumptions.push(
                "killfeed/scoreboard death details unavailable at round end; latent deaths/kill awards sampled from calibrated outcome priors".to_string(),
            );
        }
        let mut estimate = MoneyEstimate::new(
            Some(round_i32(point)),
            Some(round_i32(low.min(point))),
            Some(round_i32(high.max(point))),
            Source::Inferred,
            confidence,
        );
        if self.config.method == EnemyEstimatorMethod::ParticleFilter {
            if let Some(calibration) = &self.interval_calibration {
                calibration.apply_money(self.last_interval_regime, TARGET_NEXT, &mut estimate);
            }
        }
        estimate.assumptions.extend(assumptions.clone());
        Some(EnemyNextRoundForecast {
            from_round: last_round,
            next_round,
            enemy_side,
            team_next_pre_buy_money: estimate,
            evidence,
            assumptions,
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
        })
    }

    /// Static context-prior baseline (no temporal state propagation).
    pub fn predict_static_prior(&mut self, freeze: &FreezeObservation) -> EnemyTeamEstimate {
        let round = freeze.public.round;
        let local_side = freeze
            .public
            .local_side
            .or_else(|| freeze.public.local_player.as_ref().and_then(|p| p.side));
        let enemy_side = freeze
            .public
            .enemy_side
            .or_else(|| local_side.map(Side::opposite))
            .unwrap_or(Side::CT);
        let start = self.rules.start_money_for_round(round);
        let bucket = round_bucket(round, start);
        let stat = self.behavior.static_bucket(enemy_side, bucket);
        let (
            pre_mean,
            pre_low,
            pre_high,
            post_mean,
            post_low,
            post_high,
            spent_mean,
            spent_low,
            spent_high,
            equip_mean,
            equip_low,
            equip_high,
            tag_probs,
        ) = match stat {
            Some(s) => (
                s.pre_mean,
                s.pre_p10,
                s.pre_p90,
                s.post_mean,
                s.post_p10,
                s.post_p90,
                s.spent_mean,
                s.spent_p10,
                s.spent_p90,
                s.equip_mean,
                s.equip_p10,
                s.equip_p90,
                s.buy_tag,
            ),
            None => (
                20000.0,
                8000.0,
                32000.0,
                8000.0,
                1000.0,
                18000.0,
                12000.0,
                4000.0,
                22000.0,
                18000.0,
                4000.0,
                30000.0,
                [0.55, 0.18, 0.12, 0.15],
            ),
        };
        let pre = if let Some(start) = start {
            MoneyEstimate::rules(start * TEAM_SIZE as i32)
                .with_assumption("half-start reset makes pre-buy cash exact")
        } else {
            let spread = (pre_high - pre_low).max(0.0);
            let low = (pre_low - spread * 0.25).max(0.0);
            let high = pre_high + spread * 0.25;
            MoneyEstimate::new(
                Some(round_i32(pre_mean)),
                Some(round_i32(low)),
                Some(round_i32(high)),
                Source::Inferred,
                Confidence::Low,
            )
            .with_assumption("static context prior (side/round bucket); no temporal state")
        };
        let post = MoneyEstimate::new(
            Some(round_i32(post_mean)),
            Some(round_i32(post_low.max(0.0))),
            Some(round_i32(post_high)),
            Source::Inferred,
            Confidence::Low,
        );
        let spent = MoneyEstimate::new(
            Some(round_i32(spent_mean)),
            Some(round_i32(spent_low.max(0.0))),
            Some(round_i32(spent_high)),
            Source::Inferred,
            Confidence::Low,
        );
        let equip = MoneyEstimate::new(
            Some(round_i32(equip_mean)),
            Some(round_i32(equip_low.max(0.0))),
            Some(round_i32(equip_high)),
            Source::Inferred,
            Confidence::Low,
        );
        let dist = TagDistribution {
            full: tag_probs[0],
            half: tag_probs[1],
            force: tag_probs[2],
            eco: tag_probs[3],
        };
        let team_tag = TagEstimate::from_distribution(dist, Source::Inferred, Confidence::Low);
        EnemyTeamEstimate {
            round,
            enemy_side,
            phase: "freeze_end".to_string(),
            team_pre_buy_money: pre,
            team_post_buy_money: post,
            team_spent: spent,
            team_equip_value: equip,
            team_next_pre_buy_money: None,
            team_buy_tag: team_tag,
            players: Vec::new(),
            evidence: self.evidence.clone(),
            assumptions: vec![
                "static context-only baseline; ignores prior rounds and observations".to_string(),
            ],
            unknowns: vec![EstimateUnknown {
                path: "enemyTeam".to_string(),
                reason: "static prior baseline is context-only and does not track hidden purchases"
                    .to_string(),
                hint: None,
            }],
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
            ruleset_version: self.rules.ruleset_version.clone(),
            method: "static_prior".to_string(),
            interval_nominal_coverage: 0.8,
            confidence: Confidence::Low,
        }
    }

    fn unknown_estimate(&self, round: u32, side: Side, reason: &str) -> EnemyTeamEstimate {
        let unknown_money =
            || MoneyEstimate::unknown().with_assumption(format!("estimate unavailable: {reason}"));
        let mut unknowns = vec![EstimateUnknown {
            path: "enemyTeam".to_string(),
            reason: reason.to_string(),
            hint: Some("ensure local side and round context are observed".to_string()),
        }];
        if let Some(start) = self.rules.start_money_for_round(round) {
            let pre = start * TEAM_SIZE as i32;
            return EnemyTeamEstimate {
                round,
                enemy_side: side,
                phase: "freeze_end".to_string(),
                team_pre_buy_money: MoneyEstimate::rules(pre),
                team_post_buy_money: unknown_money(),
                team_spent: unknown_money(),
                team_equip_value: unknown_money(),
                team_next_pre_buy_money: None,
                team_buy_tag: TagEstimate::unknown(),
                players: Vec::new(),
                evidence: self.evidence.clone(),
                assumptions: vec![reason.to_string()],
                unknowns,
                estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
                calibration_version: self.behavior.version.clone(),
                ruleset_version: self.rules.ruleset_version.clone(),
                method: method_label(self.config.method).to_string(),
                interval_nominal_coverage: (self.config.interval_high_quantile
                    - self.config.interval_low_quantile)
                    .clamp(0.0, 1.0),
                confidence: Confidence::Low,
            };
        }
        unknowns.push(EstimateUnknown {
            path: "enemyTeam.teamPreBuyMoney".to_string(),
            reason: "enemy side/round context unknown".to_string(),
            hint: None,
        });
        EnemyTeamEstimate {
            round,
            enemy_side: side,
            phase: "freeze_end".to_string(),
            team_pre_buy_money: unknown_money(),
            team_post_buy_money: unknown_money(),
            team_spent: unknown_money(),
            team_equip_value: unknown_money(),
            team_next_pre_buy_money: None,
            team_buy_tag: TagEstimate::unknown(),
            players: Vec::new(),
            evidence: self.evidence.clone(),
            assumptions: vec![reason.to_string()],
            unknowns,
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
            ruleset_version: self.rules.ruleset_version.clone(),
            method: method_label(self.config.method).to_string(),
            interval_nominal_coverage: 0.8,
            confidence: Confidence::Unknown,
        }
    }

    fn resolve_roster(&self, freeze: &FreezeObservation, enemy_side: Side) -> Vec<RosterEntry> {
        let mut entries: Vec<RosterEntry> = Vec::new();
        let mut push = |entry: RosterEntry| {
            if entry.side.is_some() && entry.side != Some(enemy_side) {
                return;
            }
            if entry.player_id.is_none() && entry.name.is_none() {
                return;
            }
            let exists = entries.iter().any(|existing| {
                (existing.player_id.is_some() && existing.player_id == entry.player_id)
                    || (existing.name.is_some() && existing.name == entry.name)
            });
            if !exists {
                entries.push(entry);
            }
        };
        for entry in &freeze.roster {
            push(entry.clone());
        }
        for row in freeze
            .scoreboard_kda
            .iter()
            .chain(freeze.scoreboard_money.iter())
        {
            push(RosterEntry {
                player_id: row.player_id.clone(),
                name: row.name.clone(),
                side: row.side,
                observer_slot: None,
            });
        }
        if let Some(spectated) = &freeze.spectated_enemy {
            if spectated.side.is_none() || spectated.side == Some(enemy_side) {
                push(RosterEntry {
                    player_id: spectated.player_id.clone(),
                    name: spectated.name.clone(),
                    side: Some(enemy_side),
                    observer_slot: None,
                });
            }
        }
        entries.retain(|entry| entry.side.is_none() || entry.side == Some(enemy_side));
        entries.sort_by(|a, b| {
            let ka =
                normalize_key(a.player_id.as_deref().or(a.name.as_deref())).unwrap_or_default();
            let kb =
                normalize_key(b.player_id.as_deref().or(b.name.as_deref())).unwrap_or_default();
            ka.cmp(&kb)
        });
        entries.truncate(TEAM_SIZE);
        entries
    }

    fn update_kda_snapshot(&mut self, round: u32, rows: &[ScoreboardRowObservation]) -> KdaDeltas {
        let mut current: BTreeMap<String, KdaCounters> = BTreeMap::new();
        for row in rows {
            let Some(key) = normalize_key(row.player_id.as_deref().or(row.name.as_deref())) else {
                continue;
            };
            current.insert(
                key,
                KdaCounters {
                    kills: row.kills,
                    deaths: row.deaths,
                    side: row.side,
                },
            );
        }
        let mut deltas = KdaDeltas::default();
        if let Some((prev_round, previous)) = &self.last_kda {
            if *prev_round + 1 == round {
                deltas.available = true;
                for (key, cur) in &current {
                    let Some(prev) = previous.get(key) else {
                        continue;
                    };
                    let side = cur.side.or(prev.side);
                    if let (Some(deaths), Some(prev_deaths)) = (cur.deaths, prev.deaths) {
                        if deaths >= prev_deaths {
                            let died = deaths - prev_deaths >= 1;
                            deltas.total_rows_known += 1;
                            if died {
                                deltas.death_keys.insert(key.clone());
                            }
                            if let Some(side) = side {
                                if side == Side::T && died {
                                    deltas.t_death_keys.insert(key.clone());
                                }
                                if side == self.last_enemy_side.unwrap_or(side).opposite() {
                                    if died {
                                        deltas.local_death_keys.insert(key.clone());
                                    }
                                    deltas.local_rows_known += 1;
                                } else if side == self.last_enemy_side.unwrap_or(side) {
                                    deltas.enemy_death_by_key.insert(key.clone(), died);
                                }
                            }
                        }
                    }
                    if let (Some(kills), Some(prev_kills)) = (cur.kills, prev.kills) {
                        if kills >= prev_kills && side == self.last_enemy_side {
                            deltas
                                .enemy_kills_by_key
                                .insert(key.clone(), kills - prev_kills);
                        }
                    }
                }
                // Derive per-local-side deaths count if all local rows known.
                if let Some(enemy_side) = self.last_enemy_side {
                    let local_side = enemy_side.opposite();
                    let local_deaths_known = current
                        .values()
                        .filter(|v| v.side == Some(local_side))
                        .all(|v| v.deaths.is_some());
                    let local_row_count = current
                        .values()
                        .filter(|v| v.side == Some(local_side))
                        .count();
                    if !local_deaths_known || local_row_count == 0 {
                        deltas.local_rows_known = 0;
                        deltas.local_death_keys.clear();
                    }
                }
            }
        }
        self.last_kda = Some((round, current));
        deltas
    }

    fn consume_local_match_stats(&mut self, local: Option<&LocalPlayerObservation>) -> (i32, i32) {
        let Some(stats) = local.and_then(|l| l.match_stats.as_ref()) else {
            return (0, 0);
        };
        let kills_delta = (stats.kills - self.last_local_kills).max(0);
        let deaths_delta = (stats.deaths - self.last_local_deaths).max(0);
        self.last_local_kills = stats.kills.max(self.last_local_kills);
        self.last_local_deaths = stats.deaths.max(self.last_local_deaths);
        self.local_kills_accum = kills_delta;
        self.local_deaths_accum = deaths_delta;
        self.last_local_stats = Some(stats.clone());
        (kills_delta, deaths_delta)
    }

    fn reset_particles_for_half_start(&mut self, start_money: i32, roster: &[RosterEntry]) {
        let n = self.particle_count();
        if roster.is_empty() {
            self.particles = (0..n).map(|_| Particle::new(start_money as f64)).collect();
        } else {
            let template_slots: Vec<SlotState> = (0..TEAM_SIZE)
                .map(|index| {
                    let entry = roster.get(index);
                    let mut slot = SlotState::anonymous(start_money as f64);
                    slot.key = entry
                        .and_then(|e| normalize_key(e.player_id.as_deref().or(e.name.as_deref())));
                    slot.name = entry.and_then(|e| e.name.clone());
                    slot.alive_prev = true;
                    slot
                })
                .collect();
            self.particles = (0..n)
                .map(|_| Particle {
                    slots: template_slots.clone(),
                    weight: 1.0,
                    team_tag: BuyTag::Eco,
                })
                .collect();
        }
    }

    fn seed_from_static_prior(
        &mut self,
        round: u32,
        enemy_side: Side,
        bucket: &str,
        roster: &[RosterEntry],
    ) {
        let n = self.particle_count();
        let mut rng = Rng::new(self.round_seed(round, 0x5EED));
        let bucket_stats = self.behavior.static_bucket(enemy_side, bucket);
        let (pre_mean, pre_p10, pre_p90, equip_mean) = match bucket_stats {
            Some(stats) => (
                stats.pre_mean,
                stats.pre_p10,
                stats.pre_p90,
                stats.equip_mean,
            ),
            None => {
                let base = self
                    .rules
                    .start_money_for_round(round)
                    .map(|v| v as f64 * TEAM_SIZE as f64)
                    .unwrap_or(18000.0);
                (base, (base * 0.7).max(0.0), base * 1.3, base * 0.8)
            }
        };
        self.particles = (0..n)
            .map(|_| {
                let team_pre = if pre_p90 > pre_p10 {
                    // Approximate triangular/quantile sample around pre range.
                    let u = rng.next_f64();
                    if u < 0.5 {
                        pre_p10 + (pre_mean - pre_p10) * (u / 0.5)
                    } else {
                        pre_mean + (pre_p90 - pre_mean) * ((u - 0.5) / 0.5)
                    }
                } else {
                    pre_mean
                };
                let per_player = (team_pre / TEAM_SIZE as f64).max(0.0);
                let per_equip = (equip_mean / TEAM_SIZE as f64).max(0.0);
                let slots: Vec<SlotState> = (0..TEAM_SIZE)
                    .map(|index| {
                        let entry = roster.get(index);
                        let mut slot = SlotState::anonymous(
                            (per_player * (0.75 + rng.next_f64() * 0.5)).clamp(0.0, 16000.0),
                        );
                        slot.key = entry.and_then(|e| {
                            normalize_key(e.player_id.as_deref().or(e.name.as_deref()))
                        });
                        slot.name = entry.and_then(|e| e.name.clone());
                        slot.prev_equip =
                            (per_equip * (0.6 + rng.next_f64() * 0.8)).clamp(0.0, 8000.0);
                        slot.alive_prev = true;
                        slot
                    })
                    .collect();
                Particle {
                    slots,
                    weight: 1.0,
                    team_tag: BuyTag::Eco,
                }
            })
            .collect();
        let assumption = format!(
            "no complete round history available; state seeded from static prior bucket {bucket}"
        );
        if !self
            .evidence
            .notes
            .iter()
            .any(|n| n.contains("seeded from static prior"))
        {
            self.evidence.notes.push(assumption);
        }
    }

    fn align_roster_before_commit(&mut self, roster: &[RosterEntry]) {
        if roster.is_empty() {
            return;
        }
        for particle in &mut self.particles {
            align_slots_to_roster(&mut particle.slots, roster);
        }
    }

    fn align_roster_for_buy(&mut self, roster: &[RosterEntry]) {
        for particle in &mut self.particles {
            align_slots_to_roster(&mut particle.slots, roster);
        }
        // Keep estimator roster synced.
        self.roster = roster.to_vec();
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_round(
        &mut self,
        pending: &PendingRound,
        enemy_side: Side,
        kda: &KdaDeltas,
        local_kills_delta: i32,
        local_deaths_delta: i32,
        is_forecast: bool,
        rng_override: Option<&mut Rng>,
    ) {
        if !pending.outcome.kills.is_empty() {
            self.record_source("killfeed");
            self.evidence.kills_observed += pending.outcome.kills.len() as u32;
            if pending
                .outcome
                .kills
                .iter()
                .any(|kill| kill.confidence.unwrap_or(1.0) < 0.999)
            {
                self.killfeed_noisy = true;
            }
        }
        if kda.available {
            self.record_source("scoreboard_kda");
        }
        let seed = self.round_seed(
            pending.outcome.round,
            if is_forecast { 0xF0C5 } else { 0xC0A1 },
        );
        let mut rng = Rng::new(seed);
        let rng: &mut Rng = match rng_override {
            Some(r) => r,
            None => &mut rng,
        };
        commit_particles(
            &mut self.particles,
            &self.behavior,
            &self.rules,
            pending,
            enemy_side,
            kda,
            local_kills_delta,
            local_deaths_delta,
            is_forecast,
            Some(rng),
        );
    }

    fn simulate_buy_round(&mut self, ctx: &SideContext) {
        let n = self.particles.len().max(1);
        let seed = self.round_seed(ctx.round, 0xB0A7);
        let mut rng = Rng::new(seed);
        let policy_features = PolicyFeatures::from_context(ctx);
        for particle in &mut self.particles {
            let features = policy_features.vector(particle);
            let probs = self.behavior.team_policy_tree.predict(&features);
            let sampled_tag = if ctx.start_money == Some(800) {
                BuyTag::Eco
            } else {
                let idx = rng.weighted_index(&probs);
                TAG_CLASSES.get(idx).copied().unwrap_or(BuyTag::Eco)
            };
            particle.team_tag = sampled_tag;
            for slot in &mut particle.slots {
                let spent_mean =
                    self.behavior
                        .spend_model
                        .predict(&spend_features(slot, sampled_tag, ctx));
                let alive_key = if slot.alive_prev { "a" } else { "d" };
                let side_key = if ctx.enemy_side == Side::CT { "c" } else { "t" };
                let tag_key = match sampled_tag {
                    BuyTag::Full => "full",
                    BuyTag::Half => "half",
                    BuyTag::Force => "force",
                    BuyTag::Eco => "eco",
                    BuyTag::Unknown => "eco",
                };
                let spend_keys = vec![
                    format!(
                        "{side_key}_{alive_key}_{}_pb{}",
                        ctx.bucket,
                        pre_bin(slot.pre_buy)
                    ),
                    format!("{side_key}_{alive_key}_{}", ctx.bucket),
                    format!("{side_key}_{alive_key}"),
                    alive_key.to_string(),
                ];
                let residual = self
                    .behavior
                    .spend_model
                    .sample_residual_keys(&mut rng, &spend_keys);
                let mut spend = (spent_mean + residual).clamp(0.0, slot.pre_buy.max(0.0));
                if !spend.is_finite() {
                    spend = 0.0;
                }
                let post = (slot.pre_buy.max(0.0) - spend).max(0.0);
                let equip_mean = self.behavior.equip_model.predict(&equip_features(
                    slot,
                    spend,
                    sampled_tag,
                    ctx,
                ));
                let equip_keys = vec![
                    format!("{side_key}_{alive_key}_{tag_key}_{}", ctx.bucket),
                    format!("{side_key}_{alive_key}_{tag_key}"),
                    format!("{side_key}_{alive_key}_{}", ctx.bucket),
                    format!("{side_key}_{alive_key}"),
                    alive_key.to_string(),
                ];
                let equip_residual = self
                    .behavior
                    .equip_model
                    .sample_residual_keys(&mut rng, &equip_keys);
                let equip = clamp_equip(equip_mean + equip_residual);
                let tag = self.behavior.player_tag_for_equip(equip);
                slot.spent = spend;
                slot.post_buy = post;
                slot.equip = equip;
                slot.tag = tag;
            }
            let _ = n;
        }
    }

    fn assimilate_scoreboard_money(
        &mut self,
        freeze: &FreezeObservation,
        enemy_side: Side,
        flags: &mut ObservationFlags,
    ) {
        if !self.config.use_scoreboard_money || freeze.scoreboard_money.is_empty() {
            return;
        }
        self.record_source("scoreboard_money");
        let n = self.particles.len();
        if n == 0 {
            return;
        }
        let weights: Vec<f64> = self.particles.iter().map(|p| p.weight).collect();
        let base_money_sigma = self.money_sigma();
        let base_equip_sigma = self.equip_sigma();

        // Iterate over enemy rows; match by slot identity or fallback order.
        let enemy_rows: Vec<&ScoreboardRowObservation> = freeze
            .scoreboard_money
            .iter()
            .filter(|row| row.side.is_none() || row.side == Some(enemy_side))
            .collect();
        if enemy_rows.is_empty() {
            return;
        }
        // Collect available slot keys for matching.
        let slot_count = self.particles.first().map(|p| p.slots.len()).unwrap_or(0);
        let mut matched_slots: Vec<Option<usize>> = Vec::new();
        for row in &enemy_rows {
            let key = normalize_key(row.player_id.as_deref().or(row.name.as_deref()));
            let mut found: Option<usize> = None;
            if let Some(key) = key.as_deref() {
                for slot_idx in 0..slot_count {
                    let matches = self.particles.iter().any(|p| {
                        p.slots
                            .get(slot_idx)
                            .is_some_and(|s| slot_matches_key(s, key))
                    });
                    if matches {
                        found = Some(slot_idx);
                        break;
                    }
                }
            }
            if found.is_none() && matched_slots.len() < slot_count {
                // Roster unknown/partial: assign by unclaimed order.
                let claimed: Vec<usize> = matched_slots.iter().flatten().copied().collect();
                if let Some(idx) = (0..slot_count).find(|i| !claimed.contains(i)) {
                    found = Some(idx);
                }
            }
            matched_slots.push(found);
        }

        for (row_idx, row) in enemy_rows.iter().enumerate() {
            let Some(slot_idx) = matched_slots.get(row_idx).copied().flatten() else {
                continue;
            };
            let confidence = row.confidence.unwrap_or(0.85).clamp(0.2, 1.0) as f64;
            if let Some(obs_money) = row.money {
                let prior_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.post_buy))
                    .collect();
                if prior_vals.len() == n && n > 0 {
                    let mean = weighted_mean(&prior_vals, &weights);
                    let var = weighted_variance(&prior_vals, &weights, mean) + 150.0 * 150.0;
                    let sigma = base_money_sigma / confidence;
                    let obs_var = sigma * sigma;
                    let gain = if obs_var <= 1e-9 {
                        1.0
                    } else {
                        var / (var + obs_var)
                    };
                    let gain = gain.clamp(0.0, 1.0);
                    let posterior_mean = mean + gain * (obs_money as f64 - mean);
                    let scale = (1.0 - gain).max(0.0).sqrt();
                    for particle in &mut self.particles {
                        if let Some(slot) = particle.slots.get_mut(slot_idx) {
                            slot.post_buy = (posterior_mean + scale * (slot.post_buy - mean))
                                .clamp(0.0, crate::rules::MONEY_CAP as f64);
                            // Reconcile pre/spend consistency when the observation
                            // exceeds the prior pre-buy envelope.
                            if slot.post_buy > slot.pre_buy {
                                slot.pre_buy = slot.post_buy;
                            }
                            slot.spent = (slot.pre_buy - slot.post_buy).max(0.0);
                        }
                    }
                    flags.enemy_money_observed[slot_idx.min(TEAM_SIZE - 1)] = true;
                    flags.enemy_money_precise[slot_idx.min(TEAM_SIZE - 1)] = confidence >= 0.999;
                    flags.enemy_source[slot_idx.min(TEAM_SIZE - 1)] = Some(Source::Vision);
                    flags.any_money_row = true;
                    flags.rows_assimilated += 1;
                }
            }
            if let Some(obs_equip) = row.equipment_value {
                let prior_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.equip))
                    .collect();
                if prior_vals.len() == n && n > 0 {
                    let mean = weighted_mean(&prior_vals, &weights);
                    let var = weighted_variance(&prior_vals, &weights, mean) + 200.0 * 200.0;
                    let sigma = base_equip_sigma / confidence;
                    let obs_var = sigma * sigma;
                    let gain = if obs_var <= 1e-9 {
                        1.0
                    } else {
                        var / (var + obs_var)
                    };
                    let gain = gain.clamp(0.0, 1.0);
                    let posterior_mean = mean + gain * (obs_equip as f64 - mean);
                    let scale = (1.0 - gain).max(0.0).sqrt();
                    for particle in &mut self.particles {
                        if let Some(slot) = particle.slots.get_mut(slot_idx) {
                            slot.equip = clamp_equip(posterior_mean + scale * (slot.equip - mean));
                            slot.tag = self.behavior.player_tag_for_equip(slot.equip);
                        }
                    }
                    flags.enemy_equip_observed[slot_idx.min(TEAM_SIZE - 1)] = true;
                    flags.enemy_equip_precise[slot_idx.min(TEAM_SIZE - 1)] = confidence >= 0.999;
                    flags.enemy_source[slot_idx.min(TEAM_SIZE - 1)] = Some(Source::Vision);
                    flags.any_equip_row = true;
                }
            }
        }
        let _ = enemy_side;
    }

    fn assimilate_spectated(
        &mut self,
        freeze: &FreezeObservation,
        enemy_side: Side,
        flags: &mut ObservationFlags,
    ) {
        if !self.config.use_spectated_enemy {
            return;
        }
        let Some(direct) = &freeze.spectated_enemy else {
            return;
        };
        if direct.side.is_some() && direct.side != Some(enemy_side) {
            return;
        }
        self.record_source("spectated_enemy");
        flags.any_spectated = true;
        let key = normalize_key(direct.player_id.as_deref().or(direct.name.as_deref()));
        let slot_idx = if let Some(key) = key.as_deref() {
            self.particles
                .first()
                .and_then(|p| p.slots.iter().position(|s| slot_matches_key(s, key)))
        } else {
            None
        };
        let slot_idx = match slot_idx {
            Some(idx) => idx,
            None => return,
        };
        let source = if direct.source == Source::Manual {
            Source::Manual
        } else {
            Source::Gsi
        };
        for particle in &mut self.particles {
            if let Some(slot) = particle.slots.get_mut(slot_idx) {
                if let Some(money) = direct.money {
                    slot.post_buy = clamp_money(money as f64);
                    if slot.post_buy > slot.pre_buy {
                        slot.pre_buy = slot.post_buy;
                    }
                    slot.spent = (slot.pre_buy - slot.post_buy).max(0.0);
                    flags.enemy_money_observed[slot_idx] = true;
                    flags.enemy_money_precise[slot_idx] = true;
                    flags.enemy_source[slot_idx] = Some(source);
                    flags.any_money_row = true;
                    flags.direct_rows_assimilated += 1;
                }
                if let Some(equip) = direct.equipment_value {
                    slot.equip = clamp_equip(equip as f64);
                    slot.tag = self.behavior.player_tag_for_equip(slot.equip);
                    flags.enemy_equip_observed[slot_idx] = true;
                    flags.enemy_equip_precise[slot_idx] = true;
                    flags.enemy_source[slot_idx] = Some(source);
                    flags.any_equip_row = true;
                }
            }
        }
    }

    fn build_estimate(
        &self,
        ctx: &SideContext,
        _bucket: &str,
        flags: &ObservationFlags,
    ) -> EnemyTeamEstimate {
        let weights: Vec<f64> = self.particles.iter().map(|p| p.weight).collect();
        let inflation_money = self.interval_inflation_money();
        let inflation_equip = self.interval_inflation_equip();
        let low_q = self.config.interval_low_quantile;
        let high_q = self.config.interval_high_quantile;

        let team_pre_vals: Vec<f64> = self.particles.iter().map(|p| p.sum_pre()).collect();
        let team_post_vals: Vec<f64> = self.particles.iter().map(|p| p.sum_post()).collect();
        let team_spent_vals: Vec<f64> = self.particles.iter().map(|p| p.sum_spent()).collect();
        let team_equip_vals: Vec<f64> = self.particles.iter().map(|p| p.sum_equip()).collect();

        let all_observed_money = flags.enemy_money_observed.iter().all(|v| *v);
        let all_observed_equip = flags.enemy_equip_observed.iter().all(|v| *v);
        let all_precise_money = all_observed_money && flags.enemy_money_precise.iter().all(|v| *v);
        let all_precise_equip = all_observed_equip && flags.enemy_equip_precise.iter().all(|v| *v);
        let any_observed_money = flags.enemy_money_observed.iter().any(|v| *v);
        let any_observed_equip = flags.enemy_equip_observed.iter().any(|v| *v);

        let make_money =
            |vals: &[f64], source: Source, confidence: Confidence, exact: bool, inflation: f64| {
                if exact {
                    let value = vals.first().copied().unwrap_or(0.0);
                    return MoneyEstimate::new(
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        source,
                        confidence,
                    );
                }
                let point = weighted_mean(vals, &weights);
                let q_low = weighted_quantile(vals, &weights, low_q);
                let q_high = weighted_quantile(vals, &weights, high_q);
                let low = (point - inflation * (point - q_low)).max(0.0);
                let high = (point + inflation * (q_high - point)).max(low);
                MoneyEstimate::new(
                    Some(round_i32(point)),
                    Some(round_i32(low.min(point))),
                    Some(round_i32(high.max(point))),
                    source,
                    confidence,
                )
            };

        let mut assumptions = Vec::new();
        let mut unknowns = Vec::new();

        // Team pre-buy.
        let team_pre = if ctx.is_half_start {
            let start = ctx.start_money.unwrap_or(800);
            let total = start * TEAM_SIZE as i32;
            MoneyEstimate::rules(total)
                .with_assumption("half-start reset makes pre-buy team cash exact")
        } else {
            let confidence = if self.evidence.money_rows_assimilated as usize >= TEAM_SIZE
                || self.last_manual.is_some()
            {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            let source = Source::Inferred;
            make_money(&team_pre_vals, source, confidence, false, inflation_money)
        };
        if !self
            .evidence
            .sources
            .iter()
            .any(|s| s == "scoreboard_money")
            && !flags.any_spectated
            && !ctx.is_half_start
        {
            assumptions.push(
                "enemy cash is not exposed by live GSI; pre-buy is propagated from rules + calibrated behavioral prior".to_string(),
            );
            unknowns.push(EstimateUnknown {
                path: "enemyTeam.teamPreBuyMoney".to_string(),
                reason: "enemy cash/savings are hidden; interval reflects cumulative hidden spend"
                    .to_string(),
                hint: Some(
                    "Capture a scoreboard money row (if visible) or enter a manual enemy estimate"
                        .to_string(),
                ),
            });
        }

        // Team post-buy: prefer directly observed sum when all rows observed
        // and precise; noisy vision observations remain fused with the prior
        // so the reported interval reflects OCR/measurement uncertainty.
        let team_post = if all_precise_money {
            let observed_sum = weighted_mean(&team_post_vals, &weights);
            let source = flags
                .enemy_source
                .iter()
                .flatten()
                .next()
                .copied()
                .unwrap_or(Source::Vision);
            MoneyEstimate::new(
                Some(round_i32(observed_sum)),
                Some(round_i32(observed_sum)),
                Some(round_i32(observed_sum)),
                source,
                if source == Source::Gsi {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
            )
            .with_assumption("team post-buy cash is the sum of observed player money rows")
        } else {
            let confidence = if any_observed_money {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            let source = if any_observed_money {
                Source::Vision
            } else {
                Source::Inferred
            };
            let estimate = make_money(&team_post_vals, source, confidence, false, inflation_money);
            if all_observed_money && !all_precise_money {
                estimate.with_assumption(
                    "noisy scoreboard money rows fused with calibrated prior; interval retains measurement/spread uncertainty",
                )
            } else {
                estimate
            }
        };
        if any_observed_money && !all_observed_money {
            unknowns.push(EstimateUnknown {
                path: "enemyTeam.teamPostBuyMoney".to_string(),
                reason: format!(
                    "only {}/{} enemy money rows observed; remaining players inferred",
                    flags.enemy_money_observed.iter().filter(|v| **v).count(),
                    TEAM_SIZE
                ),
                hint: Some(
                    "Improve scoreboard capture coverage or add manual player entries".to_string(),
                ),
            });
        }

        // Team spent: when snapshot exact, use pre - post for particles naturally.
        let team_spent = make_money(
            &team_spent_vals,
            Source::Inferred,
            if all_observed_money {
                Confidence::Medium
            } else {
                Confidence::Low
            },
            false,
            inflation_money,
        );

        // Team equipment value: exact only for precise observations; noisy
        // vision rows keep posterior spread.
        let team_equip = if all_precise_equip {
            let observed_sum = weighted_mean(&team_equip_vals, &weights);
            let source = flags
                .enemy_source
                .iter()
                .flatten()
                .next()
                .copied()
                .unwrap_or(Source::Vision);
            MoneyEstimate::new(
                Some(round_i32(observed_sum)),
                Some(round_i32(observed_sum)),
                Some(round_i32(observed_sum)),
                source,
                if source == Source::Gsi {
                    Confidence::High
                } else {
                    Confidence::Medium
                },
            )
            .with_assumption("team equipment value is the sum of observed player equipment rows")
        } else {
            let confidence = if any_observed_equip {
                Confidence::Medium
            } else {
                Confidence::Low
            };
            let source = if any_observed_equip {
                Source::Vision
            } else {
                Source::Inferred
            };
            let estimate = make_money(&team_equip_vals, source, confidence, false, inflation_equip);
            if all_observed_equip && !all_precise_equip {
                estimate.with_assumption(
                    "noisy scoreboard equipment rows fused with calibrated prior; interval retains measurement/spread uncertainty",
                )
            } else {
                estimate
            }
        };

        if !self
            .evidence
            .sources
            .iter()
            .any(|s| s == "scoreboard_money")
            && !flags.any_spectated
        {
            assumptions.push(
                "equipment value is inferred from calibrated gear-carry/buy model; naive item price sums are not treated as truth".to_string(),
            );
            unknowns.push(EstimateUnknown {
                path: "enemyTeam.teamEquipValue".to_string(),
                reason: "enemy loadout/equipment value is not exposed by live GSI; behavior model estimate carries wide uncertainty".to_string(),
                hint: Some("Capture scoreboard equipment values (if visible) or enter manual enemy estimates".to_string()),
            });
        }
        if self
            .evidence
            .sources
            .iter()
            .any(|s| s == "scoreboard_money")
        {
            assumptions.push(
                "scoreboard money/equipment visibility in live CS2 is unvalidated; observed rows are treated as vision observations with calibrated noise".to_string(),
            );
        }

        // Team tag distribution via calibrated tree on per-particle final state.
        let mut tag_dist = TagDistribution::default();
        let total_weight: f64 = weights.iter().filter(|w| w.is_finite() && **w > 0.0).sum();
        if total_weight > 0.0 {
            for (particle, weight) in self.particles.iter().zip(weights.iter()) {
                if *weight <= 0.0 {
                    continue;
                }
                let features = tag_features(particle, ctx);
                let probs = self.behavior.team_tag_tree.predict(&features);
                tag_dist.full += probs[0] * weight / total_weight;
                tag_dist.half += probs[1] * weight / total_weight;
                tag_dist.force += probs[2] * weight / total_weight;
                tag_dist.eco += probs[3] * weight / total_weight;
            }
        }
        let tag_confidence = if all_observed_equip || all_observed_money {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        let team_tag = TagEstimate::from_distribution(
            tag_dist,
            if flags.any_money_row || flags.any_equip_row || flags.any_spectated {
                Source::Vision
            } else {
                Source::Inferred
            },
            tag_confidence,
        );

        // Per-player estimates when roster known.
        let mut players = Vec::new();
        let roster_known = !self.roster.is_empty()
            || self
                .particles
                .first()
                .map(|p| p.slots.iter().any(|s| s.key.is_some()))
                .unwrap_or(false);
        if roster_known {
            let slot_count = self.particles.first().map(|p| p.slots.len()).unwrap_or(0);
            for slot_idx in 0..slot_count {
                let key = self
                    .particles
                    .first()
                    .and_then(|p| p.slots.get(slot_idx))
                    .and_then(|s| s.key.clone());
                let name = self
                    .particles
                    .first()
                    .and_then(|p| p.slots.get(slot_idx))
                    .and_then(|s| s.name.clone());
                if key.is_none() && name.is_none() {
                    continue;
                }
                let pre_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.pre_buy))
                    .collect();
                let post_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.post_buy))
                    .collect();
                let spent_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.spent))
                    .collect();
                let equip_vals: Vec<f64> = self
                    .particles
                    .iter()
                    .filter_map(|p| p.slots.get(slot_idx).map(|s| s.equip))
                    .collect();
                let observed_money = flags
                    .enemy_money_observed
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(false);
                let observed_equip = flags
                    .enemy_equip_observed
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(false);
                let source = flags
                    .enemy_source
                    .get(slot_idx)
                    .copied()
                    .flatten()
                    .unwrap_or(Source::Inferred);
                let pre = if ctx.is_half_start {
                    MoneyEstimate::rules(ctx.start_money.unwrap_or(800))
                        .with_assumption("half-start reset makes player pre-buy exact")
                } else {
                    make_money(
                        &pre_vals,
                        Source::Inferred,
                        Confidence::Low,
                        false,
                        inflation_money,
                    )
                };
                let observed_precise = flags
                    .enemy_money_precise
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(false);
                let observed_equip_precise = flags
                    .enemy_equip_precise
                    .get(slot_idx)
                    .copied()
                    .unwrap_or(false);
                let post = if observed_money && observed_precise {
                    let value = weighted_mean(&post_vals, &weights);
                    MoneyEstimate::new(
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        source,
                        if source == Source::Gsi {
                            Confidence::High
                        } else {
                            Confidence::Medium
                        },
                    )
                } else if observed_money {
                    make_money(
                        &post_vals,
                        source,
                        Confidence::Medium,
                        false,
                        inflation_money,
                    )
                } else {
                    make_money(
                        &post_vals,
                        Source::Inferred,
                        Confidence::Low,
                        false,
                        inflation_money,
                    )
                };
                let spent = make_money(
                    &spent_vals,
                    Source::Inferred,
                    if observed_money {
                        Confidence::Medium
                    } else {
                        Confidence::Low
                    },
                    false,
                    inflation_money,
                );
                let equip = if observed_equip && observed_equip_precise {
                    let value = weighted_mean(&equip_vals, &weights);
                    MoneyEstimate::new(
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        Some(round_i32(value)),
                        source,
                        if source == Source::Gsi {
                            Confidence::High
                        } else {
                            Confidence::Medium
                        },
                    )
                } else if observed_equip {
                    make_money(
                        &equip_vals,
                        source,
                        Confidence::Medium,
                        false,
                        inflation_equip,
                    )
                } else {
                    make_money(
                        &equip_vals,
                        Source::Inferred,
                        Confidence::Low,
                        false,
                        inflation_equip,
                    )
                };
                // Per-player tag distribution from equip posterior.
                let mut player_tag_dist = TagDistribution::default();
                if total_weight > 0.0 {
                    for (particle, weight) in self.particles.iter().zip(weights.iter()) {
                        if *weight <= 0.0 {
                            continue;
                        }
                        if let Some(slot) = particle.slots.get(slot_idx) {
                            match slot.tag {
                                BuyTag::Full => player_tag_dist.full += weight / total_weight,
                                BuyTag::Half => player_tag_dist.half += weight / total_weight,
                                BuyTag::Force => player_tag_dist.force += weight / total_weight,
                                BuyTag::Eco => player_tag_dist.eco += weight / total_weight,
                                BuyTag::Unknown => {}
                            }
                        }
                    }
                }
                let player_tag = TagEstimate::from_distribution(
                    player_tag_dist,
                    if observed_equip {
                        source
                    } else {
                        Source::Inferred
                    },
                    if observed_equip {
                        Confidence::Medium
                    } else {
                        Confidence::Low
                    },
                );
                let mut player_assumptions = Vec::new();
                if observed_money || observed_equip {
                    player_assumptions.push(
                        "observed row assimilated with calibrated OCR noise model".to_string(),
                    );
                }
                players.push(EnemyPlayerEstimate {
                    player_id: key,
                    name,
                    side: ctx.enemy_side,
                    identified: true,
                    pre_buy_money: pre,
                    post_buy_money: post,
                    spent,
                    equip_value: equip,
                    buy_tag: player_tag,
                    assumptions: player_assumptions,
                });
            }
        }

        // Unknowns for common hidden evidence.
        if self.roster.is_empty() && !roster_known {
            unknowns.push(EstimateUnknown {
                path: "enemyTeam.players".to_string(),
                reason: "enemy roster identities are not resolved (no scoreboard/killfeed roster)"
                    .to_string(),
                hint: Some("Capture scoreboard roster/KDA or resolve killfeed names".to_string()),
            });
        }
        assumptions.push(
            "unknown planter/defuser individual identity and late purchases are modeled as bounded noise".to_string(),
        );
        assumptions.push(
            "per-player 16k cap, start-money half/OT resets and loss-bonus ladder follow cs2-2025.12 rules".to_string(),
        );
        let overall_confidence = if all_observed_money && all_observed_equip {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        let evidence = self.evidence.clone();
        let method = method_label(self.config.method);

        // Apply manual overrides are applied by caller (needs &mut estimate);
        // defaults here remain inferred.
        EnemyTeamEstimate {
            round: ctx.round,
            enemy_side: ctx.enemy_side,
            phase: "freeze_end".to_string(),
            team_pre_buy_money: team_pre,
            team_post_buy_money: team_post,
            team_spent,
            team_equip_value: team_equip,
            team_next_pre_buy_money: None,
            team_buy_tag: team_tag,
            players,
            evidence,
            assumptions,
            unknowns,
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
            ruleset_version: self.rules.ruleset_version.clone(),
            method: method.to_string(),
            interval_nominal_coverage: (high_q - low_q).clamp(0.0, 1.0),
            confidence: overall_confidence,
        }
    }
}

#[allow(clippy::too_many_arguments, unused_assignments)]
fn commit_particles(
    particles: &mut [Particle],
    behavior: &EnemyBehaviorCalibration,
    rules: &RuleTable,
    pending: &PendingRound,
    enemy_side: Side,
    kda: &KdaDeltas,
    local_kills_delta: i32,
    local_deaths_delta: i32,
    _is_forecast: bool,
    mut rng: Option<&mut Rng>,
) {
    let outcome = &pending.outcome;
    let Some(winner) = outcome.winner else {
        // Cannot apply income without a winner; leave state unchanged.
        return;
    };
    let enemy_won = winner == enemy_side;
    let local_side = enemy_side.opposite();
    let planted = outcome.planted.unwrap_or(false);
    let defused = outcome.defused.unwrap_or(false);
    let exploded = outcome.exploded.unwrap_or(false);
    let objective = defused || exploded;
    let bomb_category = if exploded {
        "exploded"
    } else if defused {
        "defused"
    } else if planted {
        "planted"
    } else {
        "none"
    };
    let _ = pending.local_loss_paid;
    let enemy_loss_paid = pending.enemy_loss_paid.unwrap_or(0);
    let _ = local_side;

    // Pre-compute killfeed facts when available.
    let has_killfeed = !outcome.kills.is_empty();
    let mut killfeed_enemy_deaths: BTreeSet<String> = BTreeSet::new();
    let mut killfeed_t_deaths: BTreeSet<String> = BTreeSet::new();
    let mut killfeed_local_deaths: BTreeSet<String> = BTreeSet::new();
    let mut killfeed_kills_by_slot: BTreeMap<String, (i32, f64)> = BTreeMap::new();
    let mut killfeed_awards_by_key_or_side: BTreeMap<String, f64> = BTreeMap::new();
    let mut killfeed_gear_floor: BTreeMap<String, f64> = BTreeMap::new();
    let mut unknown_weapon_awards: f64 = 0.0;
    if has_killfeed {
        let mut seen_pairs: BTreeSet<(String, String)> = BTreeSet::new();
        for kill in &outcome.kills {
            let pair = (
                normalize_key(
                    kill.attacker_id
                        .as_deref()
                        .or(kill.attacker_name.as_deref()),
                )
                .unwrap_or_default(),
                normalize_key(kill.victim_id.as_deref().or(kill.victim_name.as_deref()))
                    .unwrap_or_default(),
            );
            if !pair.0.is_empty() && !pair.1.is_empty() && !seen_pairs.insert(pair) {
                continue;
            }
            let is_teamkill = kill.teamkill.unwrap_or(false)
                || (kill.attacker_side.is_some()
                    && kill.victim_side.is_some()
                    && kill.attacker_side == kill.victim_side);
            let is_suicide = kill.suicide.unwrap_or(false);
            let victim_key =
                normalize_key(kill.victim_id.as_deref().or(kill.victim_name.as_deref()));
            let victim_side = kill.victim_side;
            if let Some(key) = &victim_key {
                if victim_side == Some(Side::T) {
                    killfeed_t_deaths.insert(key.clone());
                }
                if victim_side == Some(enemy_side) {
                    killfeed_enemy_deaths.insert(key.clone());
                }
                if victim_side == Some(local_side) {
                    killfeed_local_deaths.insert(key.clone());
                }
            }
            if is_suicide {
                continue;
            }
            let attacker_key = normalize_key(
                kill.attacker_id
                    .as_deref()
                    .or(kill.attacker_name.as_deref()),
            );
            let attacker_is_enemy = kill.attacker_side == Some(enemy_side)
                || attacker_key
                    .as_deref()
                    .map(|k| {
                        // Resolve by matching known roster slot in any particle.
                        particles
                            .first()
                            .is_some_and(|p| p.slots.iter().any(|s| slot_matches_key(s, k)))
                    })
                    .unwrap_or(false);
            if attacker_is_enemy {
                let award = if is_teamkill {
                    rules.teamkill_penalty as f64
                } else {
                    match kill.weapon.as_deref() {
                        Some(weapon) if !weapon.trim().is_empty() => {
                            let a = kill_award(weapon, false);
                            if a == 0 && !is_world_weapon(weapon) {
                                unknown_weapon_awards += behavior.unknown_weapon_award_mean;
                                behavior.unknown_weapon_award_mean
                            } else {
                                a as f64
                            }
                        }
                        _ => {
                            unknown_weapon_awards += behavior.unknown_weapon_award_mean;
                            behavior.unknown_weapon_award_mean
                        }
                    }
                };
                if let Some(attacker_key) = attacker_key {
                    if let Some(weapon) = kill.weapon.as_deref() {
                        if let Some(floor) = weapon_equip_floor(weapon) {
                            let entry = killfeed_gear_floor
                                .entry(attacker_key.clone())
                                .or_insert(0.0);
                            if floor > *entry {
                                *entry = floor;
                            }
                        }
                    }
                    *killfeed_awards_by_key_or_side
                        .entry(attacker_key.clone())
                        .or_insert(0.0) += award;
                    let entry = killfeed_kills_by_slot
                        .entry(attacker_key)
                        .or_insert((0, 0.0));
                    entry.0 += 1;
                    entry.1 += award;
                } else {
                    unknown_weapon_awards += award;
                }
            }
        }
    }
    let _ = unknown_weapon_awards;

    // KDA-only facts.
    let kda_enemy_complete = kda.available
        && !kda.enemy_death_by_key.is_empty()
        && particles
            .first()
            .map(|p| {
                p.slots.iter().all(|s| {
                    normalize_key(s.key.as_deref().or(s.name.as_deref()))
                        .map(|k| kda.enemy_death_by_key.contains_key(&k))
                        .unwrap_or(false)
                })
            })
            .unwrap_or(false);
    let kda_local_complete =
        kda.available && kda.local_rows_known >= TEAM_SIZE && kda.local_rows_known > 0;

    for particle in particles.iter_mut() {
        let mut local_rng = match rng.as_deref_mut() {
            Some(r) => Rng::new(r.next_u64()),
            None => Rng::new(0),
        };

        // Determine enemy deaths mask and local deaths / T deaths counts.
        let mut enemy_dead = [false; TEAM_SIZE];
        let mut local_deaths_count: Option<usize> = None;
        let mut t_deaths_count: Option<usize> = None;

        if has_killfeed {
            for (idx, slot) in particle.slots.iter().enumerate() {
                if let Some(key) = normalize_key(slot.key.as_deref().or(slot.name.as_deref())) {
                    if killfeed_enemy_deaths.contains(&key) {
                        enemy_dead[idx] = true;
                    }
                }
            }
            let t_deaths = killfeed_t_deaths.len();
            t_deaths_count = Some(t_deaths);
            local_deaths_count = Some(if enemy_side == Side::CT {
                t_deaths
            } else {
                killfeed_local_deaths.len()
            });
        } else if kda.available {
            // Partial KDA deaths: use known per-enemy-slot death flags; fill
            // unknown slots from calibrated pattern to reach sampled total.
            for (idx, slot) in particle.slots.iter().enumerate() {
                if let Some(key) = normalize_key(slot.key.as_deref().or(slot.name.as_deref())) {
                    if let Some(dead) = kda.enemy_death_by_key.get(&key) {
                        enemy_dead[idx] = *dead;
                    }
                }
            }
            let forced_dead = enemy_dead.iter().filter(|d| **d).count();
            let mut patterns = behavior
                .death_patterns(enemy_side, enemy_won, bomb_category)
                .map(|p| p.to_vec())
                .unwrap_or_else(|| behavior.death_patterns_fallback(enemy_side, enemy_won));
            // Constrain patterns by forced known enemy deaths and local
            // lower bounds from KDA/local stats.
            patterns.retain(|p| {
                (p.enemy_deaths as usize) >= forced_dead
                    && (p.local_deaths as usize) >= kda.local_death_keys.len()
                    && (p.local_deaths as usize) >= local_deaths_delta.max(0) as usize
            });
            if patterns.is_empty() {
                patterns = behavior.death_patterns_fallback(enemy_side, enemy_won);
            }
            let weights: Vec<f64> = patterns.iter().map(|p| p.weight).collect();
            let idx = local_rng.weighted_index(&weights);
            let pattern = patterns
                .get(idx)
                .cloned()
                .unwrap_or(super::behavior::DeathPattern {
                    enemy_deaths: forced_dead as u8,
                    local_deaths: forced_dead as u8,
                    weight: 1.0,
                });
            // Distribute remaining enemy deaths among unknown slots.
            let mut target_enemy_deaths = (pattern.enemy_deaths as usize).max(forced_dead);
            if kda_enemy_complete {
                target_enemy_deaths = forced_dead;
            }
            let unknown_indices: Vec<usize> = particle
                .slots
                .iter()
                .enumerate()
                .filter_map(|(idx, slot)| {
                    let key = normalize_key(slot.key.as_deref().or(slot.name.as_deref()));
                    match key.as_ref().and_then(|k| kda.enemy_death_by_key.get(k)) {
                        Some(_) => None,
                        None => Some(idx),
                    }
                })
                .collect();
            let mut remaining = target_enemy_deaths.saturating_sub(forced_dead);
            let mut pool = unknown_indices;
            while remaining > 0 && !pool.is_empty() {
                let pick = local_rng.below(pool.len());
                let slot_idx = pool.remove(pick);
                enemy_dead[slot_idx] = true;
                remaining -= 1;
            }
            // Counts of local and T deaths.
            let local_known_deaths = kda.local_death_keys.len();
            let local_total = if kda_local_complete {
                local_known_deaths
            } else {
                (pattern.local_deaths as usize)
                    .max(local_known_deaths)
                    .max(local_deaths_delta.max(0) as usize)
                    .min(TEAM_SIZE)
            };
            local_deaths_count = Some(local_total);
            let t_deaths = if enemy_side == Side::T {
                enemy_dead.iter().filter(|d| **d).count()
            } else {
                local_total
            };
            t_deaths_count = Some(t_deaths);
        } else {
            // Public-only latent death patterns constrained by local stats.
            let mut patterns = behavior
                .death_patterns(enemy_side, enemy_won, bomb_category)
                .map(|p| p.to_vec())
                .unwrap_or_else(|| behavior.death_patterns_fallback(enemy_side, enemy_won));
            let enemy_lower = if enemy_side == Side::T {
                local_kills_delta.max(0) as usize
            } else {
                // Local kills hit T (local side) when enemy is CT; not
                // directly constraining enemy CT deaths.
                0
            };
            let local_lower = local_deaths_delta.max(0) as usize;
            let filtered: Vec<_> = patterns
                .iter()
                .filter(|p| {
                    (p.enemy_deaths as usize) >= enemy_lower
                        && (p.local_deaths as usize) >= local_lower
                })
                .cloned()
                .collect();
            if !filtered.is_empty() {
                patterns = filtered;
            }
            let weights: Vec<f64> = patterns.iter().map(|p| p.weight).collect();
            let pick = local_rng.weighted_index(&weights);
            let pattern = patterns
                .get(pick)
                .cloned()
                .unwrap_or(super::behavior::DeathPattern {
                    enemy_deaths: 0,
                    local_deaths: 0,
                    weight: 1.0,
                });
            let target_enemy_deaths = (pattern.enemy_deaths as usize)
                .max(enemy_lower)
                .min(TEAM_SIZE);
            let mut indices: Vec<usize> = (0..TEAM_SIZE).collect();
            for _ in 0..target_enemy_deaths {
                if indices.is_empty() {
                    break;
                }
                let pick = local_rng.below(indices.len());
                let slot_idx = indices.remove(pick);
                enemy_dead[slot_idx] = true;
            }
            let local_total = (pattern.local_deaths as usize)
                .max(local_lower)
                .min(TEAM_SIZE);
            local_deaths_count = Some(local_total);
            let t_deaths = if enemy_side == Side::T {
                enemy_dead.iter().filter(|d| **d).count()
            } else {
                local_total
            };
            t_deaths_count = Some(t_deaths);
        }

        let t_deaths = t_deaths_count.unwrap_or(0).min(TEAM_SIZE);
        let local_deaths = local_deaths_count.unwrap_or(0).min(TEAM_SIZE);
        let enemy_kills = local_deaths;

        // Enemy kill awards per slot.
        let mut kill_awards: Vec<f64> = vec![0.0; TEAM_SIZE];
        if has_killfeed {
            for (idx, slot) in particle.slots.iter().enumerate() {
                if let Some(key) = normalize_key(slot.key.as_deref().or(slot.name.as_deref())) {
                    if let Some(award) = killfeed_awards_by_key_or_side.get(&key) {
                        kill_awards[idx] = *award;
                    }
                }
            }
        } else if !kda.enemy_kills_by_key.is_empty() {
            // KDA kill counts: known kills per slot, remaining kills
            // distributed randomly; awards sampled from award distribution.
            let mut known_kills = [0i32; TEAM_SIZE];
            for (idx, slot) in particle.slots.iter().enumerate() {
                if let Some(key) = normalize_key(slot.key.as_deref().or(slot.name.as_deref())) {
                    if let Some(k) = kda.enemy_kills_by_key.get(&key) {
                        known_kills[idx] = (*k).max(0);
                    }
                }
            }
            let known_sum: i32 = known_kills.iter().sum();
            let mut remaining = (enemy_kills as i32 - known_sum).max(0);
            let mut idx = 0usize;
            while idx < TEAM_SIZE {
                let mut count = known_kills[idx];
                if remaining > 0 {
                    let assign = local_rng.below((remaining + 1) as usize) as i32;
                    count += assign.min(remaining);
                    remaining = (remaining - assign).max(0);
                }
                for _ in 0..count.max(0) {
                    let award = if behavior.kda_kill_award_mean > 0.0 {
                        // Sample around calibrated mean using award distribution
                        // when available.
                        behavior.sample_kill_award(&mut local_rng)
                    } else {
                        0.0
                    };
                    kill_awards[idx] += award;
                }
                idx += 1;
            }
        } else {
            // Fully latent enemy kills: distribute enemy_kills among slots.
            for _ in 0..enemy_kills {
                let slot_idx = local_rng.below(TEAM_SIZE);
                kill_awards[slot_idx] += behavior.sample_kill_award(&mut local_rng);
            }
        }

        // Planter/defuser bonuses.
        let planter_bonus_slot: Option<usize> = if enemy_side == Side::T && planted {
            if let Some(planter_id) = normalize_key(outcome.planter_id.as_deref()) {
                particle
                    .slots
                    .iter()
                    .position(|s| slot_matches_key(s, &planter_id))
            } else {
                Some(local_rng.below(TEAM_SIZE))
            }
        } else {
            None
        };
        let defuser_bonus_slot: Option<usize> = if enemy_side == Side::CT && defused {
            if let Some(defuser_id) = normalize_key(outcome.defuser_id.as_deref()) {
                particle
                    .slots
                    .iter()
                    .position(|s| slot_matches_key(s, &defuser_id))
            } else {
                Some(local_rng.below(TEAM_SIZE))
            }
        } else {
            None
        };

        for idx in 0..TEAM_SIZE {
            let slot = &particle.slots[idx];
            let alive_at_end = !enemy_dead[idx];
            let mut round_end_income: f64 = 0.0;
            if enemy_won {
                round_end_income += if objective {
                    rules.win_reward_objective as f64
                } else {
                    rules.win_reward_elimination as f64
                };
                if enemy_side == Side::CT && defuser_bonus_slot == Some(idx) {
                    // Defuser bonus is handled below as its own line.
                }
            } else if enemy_side == Side::T && !planted && alive_at_end && winner == Side::CT {
                // Alive T timeout with no plant: $0 round-end income.
            } else {
                round_end_income += enemy_loss_paid as f64;
                if enemy_side == Side::T && planted && defused {
                    round_end_income += rules.t_defused_bonus as f64;
                }
            }
            if enemy_side == Side::CT && t_deaths > 0 {
                round_end_income += (rules.ct_team_kill_bonus_per_death * t_deaths as i32) as f64;
            }
            if enemy_side == Side::CT && enemy_won && defuser_bonus_slot == Some(idx) {
                round_end_income += rules.defuser_bonus as f64;
            }
            let mut plant_bonus = 0.0;
            if planter_bonus_slot == Some(idx) {
                plant_bonus += rules.planter_bonus as f64;
            }
            let late_spend = behavior.sample_late_spend(&mut local_rng);
            let mut total_income = kill_awards[idx] + plant_bonus + round_end_income;
            if total_income < 0.0 {
                total_income = total_income.max(-particle.slots[idx].post_buy);
            }
            let end_cash = clamp_money(particle.slots[idx].post_buy - late_spend + total_income);
            let next_alive = alive_at_end;
            let mut next_prev_equip = if next_alive { slot.equip } else { 0.0 };
            if next_alive && has_killfeed {
                if let Some(key) = normalize_key(slot.key.as_deref().or(slot.name.as_deref())) {
                    if let Some(floor) = killfeed_gear_floor.get(&key) {
                        if *floor > next_prev_equip {
                            next_prev_equip = *floor;
                        }
                    }
                }
            }
            let slot_mut = &mut particle.slots[idx];
            slot_mut.pre_buy = end_cash;
            slot_mut.post_buy = 0.0;
            slot_mut.spent = 0.0;
            slot_mut.equip = 0.0;
            slot_mut.prev_equip = next_prev_equip;
            slot_mut.alive_prev = next_alive;
            slot_mut.tag = BuyTag::Eco;
        }
    }
}

/// Conservative equipment-value floor implied by a killer carrying a primary
/// weapon observed in the killfeed (used only as a survivor gear lower bound
/// for the next round).
fn weapon_equip_floor(weapon: &str) -> Option<f64> {
    let key = crate::rules::canonical_weapon_key(weapon);
    match weapon_class(weapon) {
        WeaponClass::Rifle => Some(3_000.0),
        WeaponClass::Sniper => {
            if key == "awp" {
                Some(4_800.0)
            } else {
                Some(2_000.0)
            }
        }
        WeaponClass::Smg => Some(1_400.0),
        WeaponClass::Shotgun => Some(1_100.0),
        WeaponClass::Lmg => Some(1_800.0),
        _ => None,
    }
}

fn is_world_weapon(weapon: &str) -> bool {
    let key = crate::rules::canonical_weapon_key(weapon);
    matches!(key.as_str(), "world" | "planted_c4" | "c4")
}

fn method_label(method: EnemyEstimatorMethod) -> &'static str {
    match method {
        EnemyEstimatorMethod::StaticPrior => "static_prior",
        EnemyEstimatorMethod::RuleIntervals => "rule_intervals",
        EnemyEstimatorMethod::ParticleFilter => "particle_filter",
    }
}

fn align_slots_to_roster(slots: &mut [SlotState], roster: &[RosterEntry]) {
    if roster.is_empty() || slots.is_empty() {
        return;
    }
    let old = slots.to_vec();
    let mut used = vec![false; old.len()];
    let mut new_slots = old.clone();
    let entries = roster.len().min(slots.len());
    for (idx, entry) in roster.iter().take(entries).enumerate() {
        let key = normalize_key(entry.player_id.as_deref().or(entry.name.as_deref()));
        let name_norm = normalize_key(entry.name.as_deref());
        let found = old.iter().enumerate().position(|(i, s)| {
            !used[i]
                && ((key.is_some() && normalize_key(s.key.as_deref()) == key)
                    || (name_norm.is_some() && normalize_key(s.name.as_deref()) == name_norm))
        });
        let src_idx = found
            .or_else(|| (0..old.len()).find(|i| !used[*i]))
            .unwrap_or(idx);
        used[src_idx] = true;
        let mut slot = old[src_idx].clone();
        slot.key = key;
        slot.name = entry.name.clone();
        new_slots[idx] = slot;
    }
    for idx in entries..new_slots.len() {
        let key = normalize_key(new_slots[idx].key.as_deref());
        let duplicate = key.as_ref().is_some_and(|k| {
            new_slots[..entries]
                .iter()
                .any(|s| normalize_key(s.key.as_deref()).as_ref() == Some(k))
        });
        if duplicate {
            new_slots[idx].key = None;
            new_slots[idx].name = None;
        }
    }
    slots.clone_from_slice(&new_slots);
}

#[derive(Clone, Debug)]
struct SideContext {
    enemy_side: Side,
    round: u32,
    bucket: String,
    is_half_start: bool,
    start_money: Option<i32>,
    score_enemy: Option<u32>,
    score_local: Option<u32>,
    enemy_loss_streak: Option<u32>,
}

#[derive(Clone, Debug)]
struct PolicyFeatures {
    side_t: f64,
    is_pistol: f64,
    is_early: f64,
    is_late: f64,
    is_ot: f64,
    loss_streak: f64,
    score_diff: f64,
    round: f64,
}

impl PolicyFeatures {
    fn from_context(ctx: &SideContext) -> Self {
        Self {
            side_t: if ctx.enemy_side == Side::T { 1.0 } else { 0.0 },
            is_pistol: if ctx.bucket == "pistol" { 1.0 } else { 0.0 },
            is_early: if ctx.bucket == "early" { 1.0 } else { 0.0 },
            is_late: if ctx.bucket == "late" { 1.0 } else { 0.0 },
            is_ot: if ctx.bucket == "ot" { 1.0 } else { 0.0 },
            loss_streak: ctx.enemy_loss_streak.unwrap_or(0) as f64,
            score_diff: ctx
                .score_enemy
                .zip(ctx.score_local)
                .map(|(e, l)| e as f64 - l as f64)
                .unwrap_or(0.0),
            round: ctx.round as f64,
        }
    }

    fn vector(&self, particle: &Particle) -> Vec<f64> {
        let pre_sum = particle.sum_pre();
        let alive_prev = particle.slots.iter().filter(|s| s.alive_prev).count() as f64;
        let prev_equip_sum: f64 = particle.slots.iter().map(|s| s.prev_equip).sum();
        let prev_n35 = particle
            .slots
            .iter()
            .filter(|s| s.alive_prev && s.prev_equip >= 3500.0)
            .count() as f64;
        vec![
            self.side_t,
            self.is_pistol,
            self.is_early,
            self.is_late,
            self.is_ot,
            pre_sum,
            alive_prev,
            prev_equip_sum,
            prev_n35,
            self.loss_streak,
            self.score_diff,
            self.round,
        ]
    }
}

/// Spend linear feature vector (must stay aligned with calibration JSON and
/// the Node calibration script).
fn spend_features(slot: &SlotState, tag: BuyTag, ctx: &SideContext) -> Vec<f64> {
    let pre = slot.pre_buy.max(0.0);
    let alive = if slot.alive_prev { 1.0 } else { 0.0 };
    let tag_half = if tag == BuyTag::Half { 1.0 } else { 0.0 };
    let tag_force = if tag == BuyTag::Force { 1.0 } else { 0.0 };
    let tag_eco = if tag == BuyTag::Eco { 1.0 } else { 0.0 };
    vec![
        1.0,
        if ctx.enemy_side == Side::T { 1.0 } else { 0.0 },
        alive,
        if slot.alive_prev {
            slot.prev_equip / 1000.0
        } else {
            0.0
        },
        pre / 1000.0,
        (pre - 5200.0).max(0.0) / 1000.0,
        if ctx.bucket == "pistol" { 1.0 } else { 0.0 },
        if ctx.bucket == "early" { 1.0 } else { 0.0 },
        if ctx.bucket == "late" { 1.0 } else { 0.0 },
        if ctx.bucket == "ot" { 1.0 } else { 0.0 },
        tag_half,
        tag_half * alive,
        tag_force,
        tag_force * alive,
        tag_eco,
        tag_eco * alive,
    ]
}

/// Equip linear feature vector (must stay aligned with calibration JSON and
/// the Node calibration script).
fn equip_features(slot: &SlotState, spent: f64, tag: BuyTag, ctx: &SideContext) -> Vec<f64> {
    let alive = if slot.alive_prev { 1.0 } else { 0.0 };
    let spent_k = spent.max(0.0) / 1000.0;
    let prev_k = if slot.alive_prev {
        slot.prev_equip / 1000.0
    } else {
        0.0
    };
    let tag_half = if tag == BuyTag::Half { 1.0 } else { 0.0 };
    let tag_force = if tag == BuyTag::Force { 1.0 } else { 0.0 };
    let tag_eco = if tag == BuyTag::Eco { 1.0 } else { 0.0 };
    vec![
        1.0,
        if ctx.enemy_side == Side::T { 1.0 } else { 0.0 },
        alive,
        prev_k,
        spent_k,
        if ctx.bucket == "pistol" { 1.0 } else { 0.0 },
        if ctx.bucket == "early" { 1.0 } else { 0.0 },
        if ctx.bucket == "late" { 1.0 } else { 0.0 },
        if ctx.bucket == "ot" { 1.0 } else { 0.0 },
        alive * spent_k,
        alive * prev_k,
        tag_half,
        tag_force,
        tag_eco,
    ]
}

/// Team structural tag tree feature vector.
fn tag_features(particle: &Particle, ctx: &SideContext) -> Vec<f64> {
    let equips: Vec<f64> = particle.slots.iter().map(|s| s.equip).collect();
    let n = equips.len().max(1) as f64;
    let eq_mean = equips.iter().sum::<f64>() / n;
    let eq_min = equips.iter().cloned().fold(f64::INFINITY, f64::min);
    let eq_max = equips.iter().cloned().fold(f64::NEG_INFINITY, f64::max);
    let count_ge = |threshold: f64| equips.iter().filter(|e| **e >= threshold).count() as f64;
    let votes = |tag: BuyTag| particle.slots.iter().filter(|s| s.tag == tag).count() as f64;
    let alive_prev = particle.slots.iter().filter(|s| s.alive_prev).count() as f64;
    let prev_equip_sum: f64 = particle.slots.iter().map(|s| s.prev_equip).sum();
    vec![
        if ctx.enemy_side == Side::T { 1.0 } else { 0.0 },
        if ctx.bucket == "pistol" { 1.0 } else { 0.0 },
        if ctx.bucket == "early" { 1.0 } else { 0.0 },
        if ctx.bucket == "late" { 1.0 } else { 0.0 },
        if ctx.bucket == "ot" { 1.0 } else { 0.0 },
        particle.sum_pre(),
        particle.sum_post(),
        particle.sum_spent(),
        eq_mean,
        eq_min,
        eq_max,
        count_ge(3500.0),
        count_ge(2500.0),
        count_ge(2000.0),
        count_ge(1500.0),
        count_ge(1000.0),
        votes(BuyTag::Full),
        votes(BuyTag::Half),
        votes(BuyTag::Force),
        votes(BuyTag::Eco),
        alive_prev,
        prev_equip_sum,
    ]
}

/// Apply manual enemy overrides with precedence GSI > manual > vision >
/// inferred/rules.
pub fn apply_manual_overrides(
    estimate: &mut EnemyTeamEstimate,
    manual: &EnemyTeamOverride,
    enemy_side: Side,
    behavior: &EnemyBehaviorCalibration,
) {
    let mut assumptions = Vec::new();
    let aggregate = &manual.aggregate;
    let manual_team_money = aggregate.average_money;
    let manual_team_equip = aggregate.equipment_value;
    let manual_tag = aggregate.buy_tag.as_deref().and_then(|raw| {
        BuyTag::parse(raw).or_else(|| {
            let lower = raw.trim().to_ascii_lowercase();
            if lower == "pistol" {
                Some(BuyTag::Eco)
            } else {
                None
            }
        })
    });

    let player_count = estimate.players.len().max(TEAM_SIZE) as i32;
    if let Some(avg_money) = manual_team_money {
        let post_value = avg_money * player_count;
        let existing_is_gsi = estimate.team_post_buy_money.source == Source::Gsi;
        if existing_is_gsi && estimate.team_post_buy_money.point != Some(post_value) {
            assumptions.push(
                "manual enemy averageMoney conflicts with direct GSI spectated observation; GSI takes precedence".to_string(),
            );
        } else {
            let prior_spent = estimate.team_spent.point.unwrap_or(0).max(0);
            let post = MoneyEstimate::new(
                Some(post_value),
                Some(post_value),
                Some(post_value),
                Source::Manual,
                Confidence::High,
            )
            .with_assumption(
                "manual enemy average money override (average per player × team size)",
            );
            estimate.team_post_buy_money = post;
            let pre_value = post_value + prior_spent;
            let pre = MoneyEstimate::new(
                Some(pre_value),
                Some(pre_value),
                Some(pre_value),
                Source::Manual,
                Confidence::High,
            )
            .with_assumption("manual pre-buy derived from manual post-buy + inferred team spend");
            if estimate.team_pre_buy_money.source != Source::Gsi {
                estimate.team_pre_buy_money = pre;
            }
            let spent = MoneyEstimate::new(
                Some(prior_spent),
                Some(prior_spent),
                Some(prior_spent),
                Source::Inferred,
                Confidence::Low,
            )
            .with_assumption(
                "team spend kept from inferred estimate alongside manual post-buy money",
            );
            estimate.team_spent = spent;
        }
    }
    if let Some(avg_equip) = manual_team_equip {
        let equip_value = avg_equip * player_count;
        let existing_is_gsi = estimate.team_equip_value.source == Source::Gsi;
        if existing_is_gsi && estimate.team_equip_value.point != Some(equip_value) {
            assumptions.push(
                "manual enemy equipmentValue conflicts with direct GSI spectated observation; GSI takes precedence".to_string(),
            );
        } else {
            estimate.team_equip_value = MoneyEstimate::new(
                Some(equip_value),
                Some(equip_value),
                Some(equip_value),
                Source::Manual,
                Confidence::High,
            )
            .with_assumption(
                "manual enemy equipment value override (average per player × team size)",
            );
        }
    }
    if let Some(tag) = manual_tag {
        if tag != BuyTag::Unknown {
            let mut dist = TagDistribution {
                full: 0.05,
                half: 0.05,
                force: 0.05,
                eco: 0.05,
            };
            match tag {
                BuyTag::Full => dist.full = 0.85,
                BuyTag::Half => dist.half = 0.85,
                BuyTag::Force => dist.force = 0.85,
                BuyTag::Eco => dist.eco = 0.85,
                BuyTag::Unknown => {}
            }
            estimate.team_buy_tag =
                TagEstimate::from_distribution(dist, Source::Manual, Confidence::High);
            estimate
                .team_buy_tag
                .assumptions
                .push("manual enemy buy tag override".to_string());
        }
    }

    if let Some(manual_players) = manual.players.as_ref() {
        for (key, override_row) in manual_players {
            apply_manual_player(
                estimate,
                key,
                override_row,
                enemy_side,
                behavior,
                &mut assumptions,
            );
        }
        estimate.team_pre_buy_money.assumptions.push(
            "manual enemy player rows included; team totals may not equal player sum".to_string(),
        );
    }
    if !assumptions.is_empty() {
        estimate.assumptions.extend(assumptions);
    }
    estimate.evidence.sources.retain(|s| s != "manual");
    estimate.evidence.sources.push("manual".to_string());
}

fn apply_manual_player(
    estimate: &mut EnemyTeamEstimate,
    key: &str,
    row: &PlayerOverride,
    enemy_side: Side,
    behavior: &EnemyBehaviorCalibration,
    assumptions: &mut Vec<String>,
) {
    let normalized_key = normalize_key(Some(key)).unwrap_or_default();
    let normalized_name = normalize_key(row.name.as_deref());
    let existing_idx = estimate.players.iter().position(|p| {
        normalize_key(p.player_id.as_deref()).as_deref() == Some(normalized_key.as_str())
            || (normalized_name.is_some() && normalize_key(p.name.as_deref()) == normalized_name)
            || normalize_key(p.player_id.as_deref()) == normalized_name
    });
    let idx = match existing_idx {
        Some(idx) => idx,
        None => {
            let player = EnemyPlayerEstimate {
                player_id: if normalized_key.chars().all(|c| c.is_ascii_digit()) {
                    Some(normalized_key.clone())
                } else {
                    Some(key.to_string())
                },
                name: row.name.clone().or_else(|| Some(key.to_string())),
                side: enemy_side,
                identified: true,
                pre_buy_money: MoneyEstimate::unknown(),
                post_buy_money: MoneyEstimate::unknown(),
                spent: MoneyEstimate::unknown(),
                equip_value: MoneyEstimate::unknown(),
                buy_tag: TagEstimate::unknown(),
                assumptions: vec!["created from manual enemy player override".to_string()],
            };
            estimate.players.push(player);
            estimate.players.len() - 1
        }
    };
    let player = &mut estimate.players[idx];
    if let Some(name) = &row.name {
        player.name = Some(name.clone());
    }
    if let Some(money) = row.money {
        if player.post_buy_money.source == Source::Gsi && player.post_buy_money.point != Some(money)
        {
            assumptions.push(format!(
                "manual player {key} money conflicts with direct GSI observation; GSI takes precedence"
            ));
        } else {
            let prior_spent = player.spent.point.unwrap_or(0).max(0);
            player.post_buy_money =
                MoneyEstimate::manual(money, "manual enemy player money override");
            let pre = money + prior_spent;
            player.pre_buy_money = MoneyEstimate::new(
                Some(pre),
                Some(pre),
                Some(pre),
                Source::Manual,
                Confidence::High,
            )
            .with_assumption("manual player pre-buy derived from manual money + inferred spend");
            let spent = MoneyEstimate::new(
                Some(prior_spent),
                Some(prior_spent),
                Some(prior_spent),
                Source::Inferred,
                Confidence::Low,
            );
            player.spent = spent;
        }
    }
    if let Some(equip) = row.equipment_value {
        if player.equip_value.source == Source::Gsi && player.equip_value.point != Some(equip) {
            assumptions.push(format!(
                "manual player {key} equipmentValue conflicts with direct GSI observation; GSI takes precedence"
            ));
        } else {
            player.equip_value =
                MoneyEstimate::manual(equip, "manual enemy player equipment value override");
            if row.buy_tag.is_none() {
                let tag = behavior.player_tag_for_equip(equip as f64);
                let mut dist = TagDistribution::default();
                match tag {
                    BuyTag::Full => dist.full = 1.0,
                    BuyTag::Half => dist.half = 1.0,
                    BuyTag::Force => dist.force = 1.0,
                    BuyTag::Eco => dist.eco = 1.0,
                    BuyTag::Unknown => dist.eco = 1.0,
                }
                player.buy_tag =
                    TagEstimate::from_distribution(dist, Source::Inferred, Confidence::Low);
                player
                    .buy_tag
                    .assumptions
                    .push("derived from manual equipment value".to_string());
            }
        }
    }
    if let Some(tag_raw) = row.buy_tag.as_deref() {
        let tag = BuyTag::parse(tag_raw)
            .or_else(|| (tag_raw.trim().eq_ignore_ascii_case("pistol")).then_some(BuyTag::Eco));
        if let Some(tag) = tag {
            if tag != BuyTag::Unknown {
                let mut dist = TagDistribution {
                    full: 0.05,
                    half: 0.05,
                    force: 0.05,
                    eco: 0.05,
                };
                match tag {
                    BuyTag::Full => dist.full = 0.85,
                    BuyTag::Half => dist.half = 0.85,
                    BuyTag::Force => dist.force = 0.85,
                    BuyTag::Eco => dist.eco = 0.85,
                    BuyTag::Unknown => {}
                }
                player.buy_tag =
                    TagEstimate::from_distribution(dist, Source::Manual, Confidence::High);
                player
                    .buy_tag
                    .assumptions
                    .push("manual enemy player buy tag override".to_string());
            }
        }
    }
}

/// Return behavior calibration from an economy model when available, else the
/// embedded built-in calibration.
pub fn enemy_behavior_from_model(
    model: &crate::calibration::EconomyModel,
) -> EnemyBehaviorCalibration {
    model
        .enemy_behavior
        .clone()
        .unwrap_or_else(EnemyBehaviorCalibration::builtin)
}

/// Convenience hash helper for external harness seeding.
pub fn seed_for_session(demo: &str, pov: &str, mode: &str) -> u64 {
    mix_seed(hash_seed(demo), mix_seed(hash_seed(pov), hash_seed(mode)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::enemy_economy::types::{
        KillEventObservation, MatchStatsObservation, PublicRoundContext,
    };

    fn behavior() -> EnemyBehaviorCalibration {
        EnemyBehaviorCalibration::builtin()
    }

    fn public_ctx(round: u32, enemy_side: Side) -> PublicRoundContext {
        PublicRoundContext {
            round,
            enemy_side: Some(enemy_side),
            local_side: Some(enemy_side.opposite()),
            half_start: Some(round == 1 || round == 13),
            overtime: Some(round >= 25),
            start_money: crate::rules::start_money_for_round(round),
            score_enemy: Some(0),
            score_local: Some(0),
            enemy_loss_streak: Some(0),
            local_loss_streak: Some(0),
            map: Some("de_dust2".to_string()),
            local_player: Some(LocalPlayerObservation {
                steam_id: Some("local".to_string()),
                name: Some("local".to_string()),
                side: Some(enemy_side.opposite()),
                post_buy_money: Some(800),
                equip_value: Some(200),
                armor: Some(0),
                helmet: Some(false),
                defuse_kit: Some(false),
                weapons: vec!["weapon_glock".to_string()],
                match_stats: Some(MatchStatsObservation::default()),
            }),
        }
    }

    #[test]
    fn half_start_pre_buy_is_exact_rules_and_pistol_team_tag_eco_like() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 64,
                ..Default::default()
            },
            behavior(),
        );
        let freeze = FreezeObservation {
            public: public_ctx(1, Side::T),
            ..Default::default()
        };
        let estimate = estimator.predict_round(&freeze);
        assert_eq!(estimate.round, 1);
        assert_eq!(estimate.team_pre_buy_money.point, Some(4000));
        assert_eq!(estimate.team_pre_buy_money.source, Source::Rules);
        assert_eq!(estimate.team_pre_buy_money.low, Some(4000));
        assert_eq!(estimate.team_pre_buy_money.high, Some(4000));
        assert!(estimate.team_post_buy_money.point.unwrap() >= 0);
        assert!(estimate.team_post_buy_money.point.unwrap() <= 4000);
        assert_eq!(estimate.estimator_version, ENEMY_ESTIMATOR_VERSION);
        assert!(!estimate.assumptions.is_empty());
    }

    #[test]
    fn deterministic_seeded_replay_same_estimate() {
        let run = || {
            let mut estimator = EnemyEconomyEstimator::new(
                EnemyEstimatorConfig {
                    particles: 128,
                    seed: 42,
                    ..Default::default()
                },
                behavior(),
            );
            let mut out = Vec::new();
            for round in 1..=5 {
                let freeze = FreezeObservation {
                    public: public_ctx(round, Side::T),
                    ..Default::default()
                };
                let estimate = estimator.predict_round(&freeze);
                out.push((
                    estimate.team_post_buy_money.point,
                    estimate.team_equip_value.point,
                    estimate.team_buy_tag.point,
                ));
                let winner = if round % 2 == 1 { Side::CT } else { Side::T };
                let outcome = RoundOutcomeObservation {
                    round,
                    winner: Some(winner),
                    planted: Some(false),
                    defused: Some(false),
                    exploded: Some(false),
                    ..Default::default()
                };
                estimator.on_round_end(&outcome);
            }
            out
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn killfeed_income_rules_are_applied_to_next_round_pre_buy_bounds() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 64,
                ..Default::default()
            },
            behavior(),
        );
        let roster = vec![
            RosterEntry {
                player_id: Some("e1".into()),
                name: Some("e1".into()),
                side: Some(Side::T),
                observer_slot: None,
            },
            RosterEntry {
                player_id: Some("e2".into()),
                name: Some("e2".into()),
                side: Some(Side::T),
                observer_slot: None,
            },
            RosterEntry {
                player_id: Some("e3".into()),
                name: Some("e3".into()),
                side: Some(Side::T),
                observer_slot: None,
            },
            RosterEntry {
                player_id: Some("e4".into()),
                name: Some("e4".into()),
                side: Some(Side::T),
                observer_slot: None,
            },
            RosterEntry {
                player_id: Some("e5".into()),
                name: Some("e5".into()),
                side: Some(Side::T),
                observer_slot: None,
            },
        ];
        let mut freeze = FreezeObservation {
            public: public_ctx(1, Side::T),
            roster: roster.clone(),
            ..Default::default()
        };
        let estimate = estimator.predict_round(&freeze);
        assert_eq!(estimate.players.len(), 5);
        estimator.on_round_end(&RoundOutcomeObservation {
            round: 1,
            winner: Some(Side::CT),
            planted: Some(false),
            defused: Some(false),
            exploded: Some(false),
            kills: vec![KillEventObservation {
                attacker_id: Some("local".into()),
                attacker_name: Some("local".into()),
                attacker_side: Some(Side::CT),
                victim_id: Some("e1".into()),
                victim_name: Some("e1".into()),
                victim_side: Some(Side::T),
                weapon: Some("m4a1_silencer".into()),
                ..Default::default()
            }],
            ..Default::default()
        });
        freeze.public = public_ctx(2, Side::T);
        let estimate2 = estimator.predict_round(&freeze);
        // CT won round 1; T loss bonus is 1900 each; killfeed says one T death.
        assert_eq!(estimate2.evidence.rounds_committed, 1);
        assert!(
            estimate2.team_pre_buy_money.low.unwrap() <= estimate2.team_pre_buy_money.high.unwrap()
        );
    }

    #[test]
    fn scoreboard_money_oracle_assimilation_makes_post_buy_exact() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 128,
                scoreboard_money_sigma: Some(1.0),
                scoreboard_equip_sigma: Some(1.0),
                ..Default::default()
            },
            behavior(),
        );
        let roster = (1..=5)
            .map(|i| RosterEntry {
                player_id: Some(format!("e{i}")),
                name: Some(format!("e{i}")),
                side: Some(Side::T),
                observer_slot: None,
            })
            .collect::<Vec<_>>();
        let money_rows: Vec<ScoreboardRowObservation> = (1..=5)
            .map(|i| ScoreboardRowObservation {
                player_id: Some(format!("e{i}")),
                name: Some(format!("e{i}")),
                side: Some(Side::T),
                money: Some(100 * i),
                equipment_value: Some(3500),
                confidence: Some(1.0),
                ..Default::default()
            })
            .collect();
        let freeze = FreezeObservation {
            public: public_ctx(1, Side::T),
            roster,
            scoreboard_money: money_rows,
            ..Default::default()
        };
        let estimate = estimator.predict_round(&freeze);
        assert_eq!(estimate.team_post_buy_money.point, Some(1500));
        assert_eq!(estimate.team_equip_value.point, Some(17500));
        assert_eq!(estimate.team_post_buy_money.source, Source::Vision);
        assert_eq!(estimate.team_equip_value.source, Source::Vision);
    }

    #[test]
    fn noisy_vision_money_rows_keep_interval_spread() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 128,
                use_interval_calibration: false,
                scoreboard_money_sigma: Some(150.0),
                scoreboard_equip_sigma: Some(200.0),
                ..Default::default()
            },
            behavior(),
        );
        let roster = (1..=5)
            .map(|i| RosterEntry {
                player_id: Some(format!("e{i}")),
                name: Some(format!("e{i}")),
                side: Some(Side::T),
                observer_slot: None,
            })
            .collect::<Vec<_>>();
        let money_rows: Vec<ScoreboardRowObservation> = (1..=5)
            .map(|i| ScoreboardRowObservation {
                player_id: Some(format!("e{i}")),
                name: Some(format!("e{i}")),
                side: Some(Side::T),
                money: Some(100 * i),
                equipment_value: Some(3500),
                confidence: Some(0.85),
                ..Default::default()
            })
            .collect();
        let freeze = FreezeObservation {
            public: public_ctx(1, Side::T),
            roster,
            scoreboard_money: money_rows,
            ..Default::default()
        };
        let estimate = estimator.predict_round(&freeze);
        assert_eq!(estimate.team_post_buy_money.source, Source::Vision);
        let point = estimate.team_post_buy_money.point.unwrap();
        let (low, high) = (
            estimate.team_post_buy_money.low.unwrap(),
            estimate.team_post_buy_money.high.unwrap(),
        );
        assert!(
            low < point && point < high,
            "noisy vision rows must not collapse team post interval to exact: {low}..{point}..{high}"
        );
        assert_eq!(estimate.team_equip_value.source, Source::Vision);
        let (eq_low, eq_high) = (
            estimate.team_equip_value.low.unwrap(),
            estimate.team_equip_value.high.unwrap(),
        );
        assert!(
            eq_low < eq_high,
            "noisy vision equipment rows must keep nonzero interval width"
        );
        assert!(!estimate.players.is_empty());
        for player in &estimate.players {
            let scoreboard_post = &player.post_buy_money;
            if scoreboard_post.source == Source::Vision {
                let (pl, ph) = (scoreboard_post.low.unwrap(), scoreboard_post.high.unwrap());
                assert!(
                    pl < ph,
                    "noisy per-player vision money should retain interval spread"
                );
            }
        }
    }

    #[test]
    fn manual_overrides_precedence_and_unknowns() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 32,
                ..Default::default()
            },
            behavior(),
        );
        let manual = EnemyTeamOverride {
            aggregate: crate::overrides::TeamAggregateOverride {
                average_money: Some(3000),
                equipment_value: Some(4000),
                buy_tag: Some("full".into()),
                ..Default::default()
            },
            players: Some(BTreeMap::from([(
                "e1".to_string(),
                PlayerOverride {
                    money: Some(500),
                    equipment_value: Some(5200),
                    buy_tag: Some("full".into()),
                    ..Default::default()
                },
            )])),
        };
        let freeze = FreezeObservation {
            public: public_ctx(1, Side::T),
            roster: vec![RosterEntry {
                player_id: Some("e1".into()),
                name: Some("e1".into()),
                side: Some(Side::T),
                observer_slot: None,
            }],
            manual: Some(manual),
            ..Default::default()
        };
        let estimate = estimator.predict_round(&freeze);
        assert_eq!(estimate.team_post_buy_money.point, Some(15000));
        assert_eq!(estimate.team_post_buy_money.source, Source::Manual);
        assert_eq!(estimate.team_equip_value.point, Some(20000));
        assert_eq!(estimate.team_buy_tag.point, BuyTag::Full);
        assert_eq!(estimate.team_buy_tag.source, Source::Manual);
        let player = estimate
            .players
            .iter()
            .find(|p| p.player_id.as_deref() == Some("e1"))
            .unwrap();
        assert_eq!(player.post_buy_money.point, Some(500));
        assert_eq!(player.equip_value.point, Some(5200));
        assert_eq!(player.buy_tag.point, BuyTag::Full);
    }

    #[test]
    fn forecast_half_start_is_exact_rules() {
        let mut estimator = EnemyEconomyEstimator::new(
            EnemyEstimatorConfig {
                particles: 32,
                ..Default::default()
            },
            behavior(),
        );
        let freeze = FreezeObservation {
            public: public_ctx(12, Side::T),
            ..Default::default()
        };
        let _ = estimator.predict_round(&freeze);
        estimator.on_round_end(&RoundOutcomeObservation {
            round: 12,
            winner: Some(Side::CT),
            planted: Some(false),
            defused: Some(false),
            exploded: Some(false),
            ..Default::default()
        });
        let forecast = estimator.forecast_next_pre_buy().unwrap();
        assert_eq!(forecast.next_round, 13);
        assert_eq!(forecast.team_next_pre_buy_money.point, Some(4000));
        assert_eq!(forecast.team_next_pre_buy_money.source, Source::Rules);
    }
}
