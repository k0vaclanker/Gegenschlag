//! Deterministic rule propagation + interval-constraint enemy economy estimator.
//!
//! This method is a transparent, Monte-Carlo-free baseline:
//! - exact validated rules (`cs2-2025.12`) for half/OT resets, loss-bonus
//!   ladder, round rewards, caps and timeout/T-defused rules;
//! - calibrated linear behavior point predictions for spend/equipment;
//! - deterministic min/max interval propagation using calibrated residual
//!   quantiles (p01..p99) and outcome-conditioned latent death patterns for
//!   public-only kill awards / CT bonuses when killfeed/KDA is unavailable.
//!
//! Intervals are deliberately conservative (honest bounds with the stated
//! assumptions), not probabilistic posterior quantiles like the particle
//! filter. It is a team-level interval propagator (per-player output is left
//! empty when roster evidence is absent).

use super::behavior::{round_bucket, EnemyBehaviorCalibration};
use super::types::{
    EnemyNextRoundForecast, EnemyTeamEstimate, EstimateUnknown, EvidenceUsed, FreezeObservation,
    MoneyEstimate, RoundOutcomeObservation, TagDistribution, TagEstimate, ENEMY_ESTIMATOR_VERSION,
};
use crate::loadout::BuyTag;
use crate::provenance::{Confidence, Source};
use crate::rules::{LossBonusTracker, RuleTable, Side};
use std::collections::BTreeSet;

const MAX_TEAM_CASH: f64 = 80_000.0;

#[derive(Clone, Debug)]
struct IntervalState {
    /// Committed pre-buy team cash (before current round buy simulation).
    cash_lo: f64,
    cash_hi: f64,
    cash_pt: f64,
    /// Carried equipment entering the current round (team total, 0 for dead).
    carried_lo: f64,
    carried_hi: f64,
    carried_pt: f64,
    /// Expected alive players entering the current round.
    alive_pt: f64,
    /// Post-buy cash/equipment for the current round (set by predict_round).
    post_lo: f64,
    post_hi: f64,
    post_pt: f64,
    equip_lo: f64,
    equip_hi: f64,
    equip_pt: f64,
}

#[derive(Clone, Debug)]
struct PendingRound {
    outcome: RoundOutcomeObservation,
    enemy_loss_paid: Option<i32>,
}

/// Deterministic rule/interval estimator.
#[derive(Clone, Debug)]
pub struct RuleIntervalEstimator {
    behavior: EnemyBehaviorCalibration,
    rules: RuleTable,
    evidence: EvidenceUsed,
    loss_tracker: LossBonusTracker,
    state: Option<IntervalState>,
    pending: Option<PendingRound>,
    last_round: Option<u32>,
    last_enemy_side: Option<Side>,
    last_current_state: Option<IntervalState>,
}

impl RuleIntervalEstimator {
    /// Create a rule-interval estimator with a behavior calibration (used for
    /// calibrated residual quantile bounds and spend/equip point predictions)
    /// and rules.
    pub fn new(behavior: EnemyBehaviorCalibration, rules: RuleTable) -> Self {
        let mut evidence = EvidenceUsed::default();
        evidence.sources.push("public".to_string());
        Self {
            behavior,
            rules,
            evidence,
            loss_tracker: LossBonusTracker::new(),
            state: None,
            pending: None,
            last_round: None,
            last_enemy_side: None,
            last_current_state: None,
        }
    }

    /// Predict freeze-end team values for a round.
    pub fn predict_round(&mut self, freeze: &FreezeObservation) -> EnemyTeamEstimate {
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
        let local_side = local_side.unwrap_or(enemy_side.opposite());
        let start_money = self.rules.start_money_for_round(round);
        let is_half_start = start_money.is_some();
        let bucket = round_bucket(round, start_money).to_string();
        self.last_enemy_side = Some(enemy_side);
        self.last_round = Some(round);

        // Finalize previous round state if pending.
        if is_half_start {
            let start = start_money.unwrap_or(800) as f64 * 5.0;
            self.state = Some(IntervalState {
                cash_lo: start,
                cash_hi: start,
                cash_pt: start,
                carried_lo: 0.0,
                carried_hi: 0.0,
                carried_pt: 0.0,
                alive_pt: 5.0,
                post_lo: start,
                post_hi: start,
                post_pt: start,
                equip_lo: 0.0,
                equip_hi: 0.0,
                equip_pt: 0.0,
            });
            if self.pending.as_ref().map(|p| p.outcome.round) == Some(round.saturating_sub(1)) {
                self.evidence.rounds_committed += 1;
            }
            self.pending = None;
        } else if let Some(pending) = self.pending.take() {
            if let Some(state) = self.state.as_ref() {
                let next = self.advance(state, &pending, enemy_side);
                self.state = Some(next);
                self.evidence.rounds_committed += 1;
            } else {
                self.state = Some(self.seed_from_static_prior(round, enemy_side, &bucket));
            }
        } else if self.state.is_none() {
            self.state = Some(self.seed_from_static_prior(round, enemy_side, &bucket));
        }

        let mut state = self
            .state
            .clone()
            .unwrap_or_else(|| self.seed_from_static_prior(round, enemy_side, &bucket));

        // Simulate current round buy interval propagation.
        let score_diff = freeze
            .public
            .score_enemy
            .zip(freeze.public.score_local)
            .map(|(e, l)| e as f64 - l as f64)
            .unwrap_or(0.0);
        let loss_streak = freeze.public.enemy_loss_streak.unwrap_or(0) as f64;
        let policy_features = vec![
            if enemy_side == Side::T { 1.0 } else { 0.0 },
            if bucket == "pistol" { 1.0 } else { 0.0 },
            if bucket == "early" { 1.0 } else { 0.0 },
            if bucket == "late" { 1.0 } else { 0.0 },
            if bucket == "ot" { 1.0 } else { 0.0 },
            state.cash_pt,
            state.alive_pt,
            state.carried_pt,
            if state.carried_pt > 0.0 {
                (state.carried_pt / 3500.0).min(state.alive_pt.max(1.0))
            } else {
                0.0
            },
            loss_streak,
            score_diff,
            round as f64,
        ];
        let tag_probs = self.behavior.team_policy_tree.predict(&policy_features);
        let tags: Vec<(BuyTag, f64)> = [
            (BuyTag::Full, tag_probs[0]),
            (BuyTag::Half, tag_probs[1]),
            (BuyTag::Force, tag_probs[2]),
            (BuyTag::Eco, tag_probs[3]),
        ]
        .into_iter()
        .filter(|(_, p)| *p > 1e-4)
        .collect();
        let tags: Vec<(BuyTag, f64)> = if tags.is_empty() {
            vec![(BuyTag::Eco, 1.0)]
        } else {
            tags
        };
        let forced_eco = start_money == Some(800);
        let tags: Vec<(BuyTag, f64)> = if forced_eco {
            vec![(BuyTag::Eco, 1.0)]
        } else {
            let sum: f64 = tags.iter().map(|(_, p)| *p).sum();
            tags.into_iter().map(|(t, p)| (t, p / sum)).collect()
        };

        // Spend point + bounds (team totals).
        let side_t = enemy_side == Side::T;
        let mut spend_lo = f64::INFINITY;
        let mut spend_hi = f64::NEG_INFINITY;
        for (tag, _) in &tags {
            for alive in [true, false] {
                for pre_team in [state.cash_lo, state.cash_hi] {
                    for carried_team in [state.carried_lo, state.carried_hi] {
                        let pre_player = (pre_team / 5.0).max(0.0);
                        let prev_player = if alive {
                            (carried_team / 5.0).max(0.0)
                        } else {
                            0.0
                        };
                        let pred = self.spend_predict(
                            pre_player,
                            alive,
                            prev_player,
                            *tag,
                            &bucket,
                            side_t,
                        );
                        let keys = self.spend_residual_keys(alive, &bucket, pre_player, side_t);
                        let (rmin, rmax) = self.residual_range(&self.behavior.spend_model, &keys);
                        let lo = (pred + rmin).clamp(0.0, pre_player);
                        let hi = (pred + rmax).clamp(0.0, pre_player);
                        spend_lo = spend_lo.min(lo.min(hi) * 5.0);
                        spend_hi = spend_hi.max(lo.max(hi) * 5.0);
                    }
                }
            }
        }
        if !spend_lo.is_finite() {
            spend_lo = 0.0;
        }
        if !spend_hi.is_finite() {
            spend_hi = state.cash_hi;
        }
        spend_lo = spend_lo.clamp(0.0, state.cash_hi.max(0.0));
        spend_hi = spend_hi.clamp(spend_lo, state.cash_hi.max(spend_lo));
        let mut spend_pt = 0.0;
        let pre_player_pt = (state.cash_pt / 5.0).max(0.0);
        let alive_frac = (state.alive_pt / 5.0).clamp(0.0, 1.0);
        let prev_eq_alive = if state.alive_pt > 0.0 {
            (state.carried_pt / state.alive_pt).max(0.0)
        } else {
            0.0
        };
        for (tag, prob) in &tags {
            let keys_alive = self.spend_residual_keys(true, &bucket, pre_player_pt, side_t);
            let rmed_alive = self.residual_quantile(&self.behavior.spend_model, &keys_alive, 0.5);
            let pred_alive =
                self.spend_predict(pre_player_pt, true, prev_eq_alive, *tag, &bucket, side_t);
            let spent_alive = (pred_alive + rmed_alive).clamp(0.0, pre_player_pt);
            let keys_dead = self.spend_residual_keys(false, &bucket, pre_player_pt, side_t);
            let rmed_dead = self.residual_quantile(&self.behavior.spend_model, &keys_dead, 0.5);
            let pred_dead = self.spend_predict(pre_player_pt, false, 0.0, *tag, &bucket, side_t);
            let spent_dead = (pred_dead + rmed_dead).clamp(0.0, pre_player_pt);
            let per_player_expected = alive_frac * spent_alive + (1.0 - alive_frac) * spent_dead;
            spend_pt += prob * per_player_expected * 5.0;
        }
        spend_pt = spend_pt.clamp(spend_lo, spend_hi);

        state.post_lo = (state.cash_lo - spend_hi).max(0.0);
        state.post_hi = (state.cash_hi - spend_lo).max(state.post_lo);
        state.post_pt = (state.cash_pt - spend_pt).clamp(state.post_lo, state.post_hi);

        // Equip point + bounds.
        let mut equip_lo = f64::INFINITY;
        let mut equip_hi = f64::NEG_INFINITY;
        for (tag, _) in &tags {
            for alive in [true, false] {
                for spent_team in [spend_lo, spend_hi] {
                    for carried_team in [state.carried_lo, state.carried_hi] {
                        let sp = (spent_team / 5.0).max(0.0);
                        let prev = if alive {
                            (carried_team / 5.0).max(0.0)
                        } else {
                            0.0
                        };
                        let pred = self.equip_predict(sp, alive, prev, *tag, &bucket, side_t);
                        let keys = self.equip_residual_keys(alive, &bucket, *tag, side_t);
                        let (rmin, rmax) = self.residual_range(&self.behavior.equip_model, &keys);
                        let lo = (pred + rmin).clamp(0.0, 8500.0);
                        let hi = (pred + rmax).clamp(0.0, 8500.0);
                        equip_lo = equip_lo.min(lo.min(hi) * 5.0);
                        equip_hi = equip_hi.max(lo.max(hi) * 5.0);
                    }
                }
            }
        }
        if !equip_lo.is_finite() {
            equip_lo = 0.0;
        }
        if !equip_hi.is_finite() {
            equip_hi = 42_500.0;
        }
        let mut equip_pt = 0.0;
        let sp = (spend_pt / 5.0).max(0.0);
        for (tag, prob) in &tags {
            let keys_alive = self.equip_residual_keys(true, &bucket, *tag, side_t);
            let rmed_alive = self.residual_quantile(&self.behavior.equip_model, &keys_alive, 0.5);
            let pred_alive = self.equip_predict(sp, true, prev_eq_alive, *tag, &bucket, side_t);
            let eq_alive = (pred_alive + rmed_alive).clamp(0.0, 8500.0);
            let keys_dead = self.equip_residual_keys(false, &bucket, *tag, side_t);
            let rmed_dead = self.residual_quantile(&self.behavior.equip_model, &keys_dead, 0.5);
            let pred_dead = self.equip_predict(sp, false, 0.0, *tag, &bucket, side_t);
            let eq_dead = (pred_dead + rmed_dead).clamp(0.0, 8500.0);
            let per_player_expected = alive_frac * eq_alive + (1.0 - alive_frac) * eq_dead;
            equip_pt += prob * per_player_expected * 5.0;
        }
        equip_pt = equip_pt.clamp(equip_lo, equip_hi);
        state.equip_lo = equip_lo;
        state.equip_hi = equip_hi;
        state.equip_pt = equip_pt;

        // Team tag classifier using average-equipment synthetic features.
        let eq_per = equip_pt / 5.0;
        let tag_votes = |tag: BuyTag| {
            if self.behavior.player_tag_for_equip(eq_per) == tag {
                5.0
            } else {
                0.0
            }
        };
        let count_ge = |threshold: f64| if eq_per >= threshold { 5.0 } else { 0.0 };
        let tag_features = vec![
            if enemy_side == Side::T { 1.0 } else { 0.0 },
            if bucket == "pistol" { 1.0 } else { 0.0 },
            if bucket == "early" { 1.0 } else { 0.0 },
            if bucket == "late" { 1.0 } else { 0.0 },
            if bucket == "ot" { 1.0 } else { 0.0 },
            state.cash_pt,
            state.post_pt,
            spend_pt,
            eq_per,
            eq_per,
            eq_per,
            count_ge(3500.0),
            count_ge(2500.0),
            count_ge(2000.0),
            count_ge(1500.0),
            count_ge(1000.0),
            tag_votes(BuyTag::Full),
            tag_votes(BuyTag::Half),
            tag_votes(BuyTag::Force),
            tag_votes(BuyTag::Eco),
            state.alive_pt,
            state.carried_pt,
        ];
        let tag_distribution_probs = self.behavior.team_tag_tree.predict(&tag_features);
        let tag_dist = TagDistribution {
            full: tag_distribution_probs[0],
            half: tag_distribution_probs[1],
            force: tag_distribution_probs[2],
            eco: tag_distribution_probs[3],
        };
        let team_tag = TagEstimate::from_distribution(tag_dist, Source::Inferred, Confidence::Low);

        let pre = if is_half_start {
            MoneyEstimate::rules(start_money.unwrap_or(800) * 5)
                .with_assumption("half-start reset gives exact team pre-buy money")
        } else {
            MoneyEstimate::new(
                Some(round_i32(state.cash_pt)),
                Some(round_i32(state.cash_lo)),
                Some(round_i32(state.cash_hi)),
                Source::Inferred,
                Confidence::Low,
            )
            .with_assumption(
                "deterministic interval propagation from rules + calibrated spend bounds",
            )
        };
        let post = MoneyEstimate::new(
            Some(round_i32(state.post_pt)),
            Some(round_i32(state.post_lo)),
            Some(round_i32(state.post_hi)),
            Source::Inferred,
            Confidence::Low,
        )
        .with_assumption("post-buy bounds propagate pre-buy bounds minus calibrated spend bounds");
        let spent = MoneyEstimate::new(
            Some(round_i32(spend_pt)),
            Some(round_i32(spend_lo)),
            Some(round_i32(spend_hi)),
            Source::Inferred,
            Confidence::Low,
        );
        let equip = MoneyEstimate::new(
            Some(round_i32(state.equip_pt)),
            Some(round_i32(state.equip_lo)),
            Some(round_i32(state.equip_hi)),
            Source::Inferred,
            Confidence::Low,
        );
        self.state = Some(state.clone());
        self.last_current_state = Some(state);
        let mut assumptions = vec![
            "rule/interval method: exact cs2-2025.12 resets/loss ladder/rewards with deterministic calibrated spend/equip bounds".to_string(),
            "public-only run: kill awards and deaths in rounds without observation use outcome-conditioned calibrated latent bounds".to_string(),
            "team-level interval propagation; individual $16k caps approximated at team aggregate envelope".to_string(),
        ];
        if !is_half_start {
            assumptions.push(
                "intervals are conservative constraint envelopes, not probabilistic quantiles"
                    .to_string(),
            );
        }
        let mut unknowns = vec![EstimateUnknown {
            path: "enemyTeam.teamPreBuyMoney".to_string(),
            reason: "hidden spend accumulates into wide deterministic interval bounds without scoreboard money".to_string(),
            hint: Some("Capture scoreboard money/equipment rows or enter manual enemy estimates".to_string()),
        }];
        if freeze.roster.is_empty() {
            unknowns.push(EstimateUnknown {
                path: "enemyTeam.players".to_string(),
                reason: "rule-interval method is team-level and did not receive roster identity"
                    .to_string(),
                hint: None,
            });
        }
        let _ = local_side;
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
            assumptions,
            unknowns,
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
            ruleset_version: self.rules.ruleset_version.clone(),
            method: "rule_intervals".to_string(),
            interval_nominal_coverage: 1.0,
            confidence: Confidence::Low,
        }
    }

    /// Record the completed round outcome.
    pub fn on_round_end(&mut self, outcome: &RoundOutcomeObservation) {
        let round = outcome.round;
        let enemy_side = self.last_enemy_side;
        let enemy_loss_paid = if let Some(winner) = outcome.winner {
            let update = self
                .loss_tracker
                .record_round_with(&self.rules, round, winner);
            enemy_side.and_then(|enemy_side| {
                if winner == enemy_side {
                    None
                } else if enemy_side == Side::CT {
                    update.ct_loss_paid
                } else {
                    update.t_loss_paid
                }
            })
        } else {
            None
        };
        self.pending = Some(PendingRound {
            outcome: outcome.clone(),
            enemy_loss_paid,
        });
    }

    /// Deterministic next-round pre-buy forecast after `on_round_end`.
    pub fn forecast_next_pre_buy(&self) -> Option<EnemyNextRoundForecast> {
        let last_round = self.last_round?;
        let enemy_side = self.last_enemy_side?;
        let next_round = last_round + 1;
        if let Some(start) = self.rules.start_money_for_round(next_round) {
            return Some(EnemyNextRoundForecast {
                from_round: last_round,
                next_round,
                enemy_side,
                team_next_pre_buy_money: MoneyEstimate::rules(start * 5).with_assumption(
                    "next round is a half start; all players reset to start money",
                ),
                evidence: self.evidence.clone(),
                assumptions: vec!["half-start reset overrides round income".to_string()],
                estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
                calibration_version: self.behavior.version.clone(),
            });
        }
        let state = self.last_current_state.as_ref()?;
        let pending = self.pending.as_ref()?;
        let next = self.advance(state, pending, enemy_side);
        let mut estimate = MoneyEstimate::new(
            Some(round_i32(next.cash_pt)),
            Some(round_i32(next.cash_lo)),
            Some(round_i32(next.cash_hi)),
            Source::Inferred,
            Confidence::Low,
        );
        estimate.assumptions.push(
            "deterministic interval forecast after round outcome; hidden spend/late purchases grow bounds"
                .to_string(),
        );
        Some(EnemyNextRoundForecast {
            from_round: last_round,
            next_round,
            enemy_side,
            team_next_pre_buy_money: estimate,
            evidence: self.evidence.clone(),
            assumptions: vec![
                "public-only round-end forecast; latent kill awards/deaths use outcome-conditioned bounds"
                    .to_string(),
            ],
            estimator_version: ENEMY_ESTIMATOR_VERSION.to_string(),
            calibration_version: self.behavior.version.clone(),
        })
    }

    fn seed_from_static_prior(&self, round: u32, side: Side, bucket: &str) -> IntervalState {
        let stat = self.behavior.static_bucket(side, bucket);
        let (pre_mean, pre_lo, pre_hi, eq_mean, eq_lo, eq_hi) = match stat {
            Some(s) => (
                s.pre_mean,
                s.pre_p10,
                s.pre_p90,
                s.equip_mean,
                s.equip_p10,
                s.equip_p90,
            ),
            None => {
                let start = self
                    .rules
                    .start_money_for_round(round)
                    .map(|v| v as f64 * 5.0)
                    .unwrap_or(20_000.0);
                (
                    start,
                    start * 0.7,
                    start * 1.3,
                    start * 0.8,
                    0.0,
                    start * 1.3,
                )
            }
        };
        IntervalState {
            cash_lo: pre_lo,
            cash_hi: pre_hi,
            cash_pt: pre_mean,
            carried_lo: 0.0,
            carried_hi: eq_hi,
            carried_pt: eq_mean,
            alive_pt: 3.5,
            post_lo: pre_lo,
            post_hi: pre_hi,
            post_pt: pre_mean,
            equip_lo: eq_lo,
            equip_hi: eq_hi,
            equip_pt: eq_mean,
        }
    }

    fn advance(
        &self,
        state: &IntervalState,
        pending: &PendingRound,
        enemy_side: Side,
    ) -> IntervalState {
        let outcome = &pending.outcome;
        let Some(winner) = outcome.winner else {
            return state.clone();
        };
        let enemy_won = winner == enemy_side;
        let planted = outcome.planted.unwrap_or(false);
        let defused = outcome.defused.unwrap_or(false);
        let exploded = outcome.exploded.unwrap_or(false);
        let objective = defused || exploded;
        let bomb = if exploded {
            "exploded"
        } else if defused {
            "defused"
        } else if planted {
            "planted"
        } else {
            "none"
        };
        let loss_paid = pending.enemy_loss_paid.unwrap_or(0) as f64;
        let patterns = self
            .behavior
            .death_patterns(enemy_side, enemy_won, bomb)
            .map(|p| p.to_vec())
            .unwrap_or_else(|| self.behavior.death_patterns_fallback(enemy_side, enemy_won));
        let total_weight: f64 = patterns.iter().map(|p| p.weight.max(0.0)).sum();
        let normalized: Vec<(f64, f64, f64)> = if total_weight > 0.0 {
            patterns
                .iter()
                .map(|p| {
                    (
                        p.enemy_deaths as f64,
                        p.local_deaths as f64,
                        p.weight.max(0.0) / total_weight,
                    )
                })
                .collect()
        } else {
            vec![(0.0, 0.0, 1.0), (5.0, 5.0, 1.0)]
        };
        let expected = |idx: usize| -> f64 {
            normalized
                .iter()
                .map(|(e, l, w)| if idx == 0 { *e } else { *l } * w)
                .sum()
        };
        let min_of = |idx: usize| -> f64 {
            normalized
                .iter()
                .map(|(e, l, _)| if idx == 0 { *e } else { *l })
                .fold(f64::INFINITY, f64::min)
        };
        let max_of = |idx: usize| -> f64 {
            normalized
                .iter()
                .map(|(e, l, _)| if idx == 0 { *e } else { *l })
                .fold(f64::NEG_INFINITY, f64::max)
        };
        let e_enemy_deaths = expected(0);
        let e_local_deaths = expected(1);
        let min_enemy_deaths = min_of(0).clamp(0.0, 5.0);
        let max_enemy_deaths = max_of(0).clamp(0.0, 5.0);
        let min_local_deaths = min_of(1).clamp(0.0, 5.0);
        let max_local_deaths = max_of(1).clamp(0.0, 5.0);

        let mut income_lo = 0.0;
        let mut income_hi = 0.0;
        let mut income_pt = 0.0;
        if enemy_won {
            let win_reward = if objective {
                self.rules.win_reward_objective as f64
            } else {
                self.rules.win_reward_elimination as f64
            };
            let total = win_reward * 5.0;
            income_lo += total;
            income_hi += total;
            income_pt += total;
        } else if enemy_side == Side::T && !planted && winner == Side::CT {
            // Timeout-zero for alive T; dead T receive normal loss bonus.
            income_lo += min_enemy_deaths * loss_paid;
            income_hi += max_enemy_deaths * loss_paid;
            income_pt += e_enemy_deaths * loss_paid;
        } else {
            let total = loss_paid * 5.0;
            income_lo += total;
            income_hi += total;
            income_pt += total;
            if enemy_side == Side::T && planted && defused {
                let bonus = self.rules.t_defused_bonus as f64 * 5.0;
                income_lo += bonus;
                income_hi += bonus;
                income_pt += bonus;
            }
        }
        if enemy_side == Side::CT {
            let bonus_per_death = self.rules.ct_team_kill_bonus_per_death as f64 * 5.0;
            let t_deaths_expected = e_local_deaths;
            income_lo += min_local_deaths * bonus_per_death;
            income_hi += max_local_deaths * bonus_per_death;
            income_pt += t_deaths_expected * bonus_per_death;
        }
        if enemy_side == Side::T && planted {
            let bonus = self.rules.planter_bonus as f64;
            income_lo += bonus;
            income_hi += bonus;
            income_pt += bonus;
        }
        if enemy_side == Side::CT && enemy_won && defused {
            let bonus = self.rules.defuser_bonus as f64;
            income_lo += bonus;
            income_hi += bonus;
            income_pt += bonus;
        }
        // Enemy kill awards (enemy kills ≈ local-side deaths).
        let mean_award = if self.behavior.kda_kill_award_mean > 0.0 {
            self.behavior.kda_kill_award_mean
        } else {
            self.behavior.unknown_weapon_award_mean
        };
        let max_award = self
            .behavior
            .kill_award_distribution
            .iter()
            .map(|v| v.value)
            .fold(mean_award, f64::max)
            .max(1500.0);
        let min_award = self
            .behavior
            .kill_award_distribution
            .iter()
            .map(|v| v.value.abs())
            .fold(f64::INFINITY, f64::min);
        let min_award = if min_award.is_finite() {
            min_award
        } else {
            100.0
        };
        income_lo += min_local_deaths * min_award;
        income_hi += max_local_deaths * max_award;
        income_pt += e_local_deaths * mean_award;

        // Late purchases (bounded).
        let late_max = self
            .behavior
            .late_spend_quantiles
            .last()
            .copied()
            .unwrap_or(1000.0)
            .max(0.0)
            * 5.0;
        let late_mean = if self.behavior.late_spend_quantiles.is_empty() {
            0.0
        } else {
            let avg = self.behavior.late_spend_quantiles.iter().sum::<f64>()
                / self.behavior.late_spend_quantiles.len() as f64;
            avg * self.behavior.late_spend_probability * 5.0
        };

        let cash_lo = (state.post_lo - late_max + income_lo).max(0.0);
        let cash_hi = (state.post_hi + income_hi).clamp(cash_lo, MAX_TEAM_CASH);
        let cash_pt = (state.post_pt - late_mean + income_pt).clamp(cash_lo, cash_hi);

        // Next-round carried equipment/survivors (conservative: 0..current equip).
        let expected_survivors = (5.0 - e_enemy_deaths).clamp(0.0, 5.0);
        let alive_pt = expected_survivors.clamp(0.0, 5.0);
        let carried_lo = 0.0;
        let carried_hi = state.equip_hi.max(0.0);
        let carried_pt =
            (state.equip_pt * (expected_survivors / 5.0)).clamp(carried_lo, carried_hi);

        IntervalState {
            cash_lo,
            cash_hi,
            cash_pt,
            carried_lo,
            carried_hi,
            carried_pt,
            alive_pt,
            post_lo: cash_lo,
            post_hi: cash_hi,
            post_pt: cash_pt,
            equip_lo: 0.0,
            equip_hi: carried_hi,
            equip_pt: carried_pt,
        }
    }

    fn spend_predict(
        &self,
        pre: f64,
        alive: bool,
        prev_equip: f64,
        tag: BuyTag,
        bucket: &str,
        side_t: bool,
    ) -> f64 {
        self.behavior.spend_model.predict(&spend_features_interval(
            pre,
            if alive { 1.0 } else { 0.0 },
            prev_equip,
            tag,
            bucket,
            side_t,
        ))
    }

    fn equip_predict(
        &self,
        spent: f64,
        alive: bool,
        prev_equip: f64,
        tag: BuyTag,
        bucket: &str,
        side_t: bool,
    ) -> f64 {
        self.behavior.equip_model.predict(&equip_features_interval(
            spent,
            if alive { 1.0 } else { 0.0 },
            prev_equip,
            tag,
            bucket,
            side_t,
        ))
    }

    fn spend_residual_keys(
        &self,
        alive: bool,
        bucket: &str,
        pre: f64,
        side_t: bool,
    ) -> Vec<String> {
        let ak = if alive { "a" } else { "d" };
        let sk = if side_t { "t" } else { "c" };
        vec![
            format!("{sk}_{ak}_{bucket}_pb{}", super::behavior::pre_bin(pre)),
            format!("{sk}_{ak}_{bucket}"),
            format!("{sk}_{ak}"),
            ak.to_string(),
        ]
    }

    fn equip_residual_keys(
        &self,
        alive: bool,
        bucket: &str,
        tag: BuyTag,
        side_t: bool,
    ) -> Vec<String> {
        let ak = if alive { "a" } else { "d" };
        let sk = if side_t { "t" } else { "c" };
        let tk = tag_key(tag);
        vec![
            format!("{sk}_{ak}_{tk}_{bucket}"),
            format!("{sk}_{ak}_{tk}"),
            format!("{sk}_{ak}_{bucket}"),
            format!("{sk}_{ak}"),
            ak.to_string(),
        ]
    }

    fn residual_table_for<'a>(
        &self,
        model: &'a super::behavior::LinearModel,
        keys: &[String],
    ) -> Option<&'a super::behavior::ResidualTable> {
        let mut seen = BTreeSet::new();
        for key in keys {
            if !seen.insert(key.as_str()) {
                continue;
            }
            if let Some(table) = model.residual_quantiles_by_group.get(key) {
                if !table.quantiles.is_empty() {
                    return Some(table);
                }
            }
        }
        None
    }

    fn residual_range(&self, model: &super::behavior::LinearModel, keys: &[String]) -> (f64, f64) {
        if let Some(table) = self.residual_table_for(model, keys) {
            let first = table.quantiles.first().copied().unwrap_or(0.0);
            let last = table.quantiles.last().copied().unwrap_or(0.0);
            (first.min(last), first.max(last))
        } else if !model.residual_quantiles.is_empty() {
            let first = model.residual_quantiles.first().copied().unwrap_or(0.0);
            let last = model.residual_quantiles.last().copied().unwrap_or(0.0);
            (first.min(last), first.max(last))
        } else {
            (0.0, 0.0)
        }
    }

    fn residual_quantile(
        &self,
        model: &super::behavior::LinearModel,
        keys: &[String],
        u: f64,
    ) -> f64 {
        let table = if let Some(table) = self.residual_table_for(model, keys) {
            (table.probabilities.as_slice(), table.quantiles.as_slice())
        } else {
            (
                model.residual_probabilities.as_slice(),
                model.residual_quantiles.as_slice(),
            )
        };
        let (probs, qs) = table;
        if qs.is_empty() {
            return 0.0;
        }
        if qs.len() == 1 || probs.len() != qs.len() {
            if qs.len() == 1 {
                return qs[0];
            }
            let idx = ((qs.len() - 1) as f64 * u.clamp(0.0, 1.0)).round() as usize;
            return qs[idx.min(qs.len() - 1)];
        }
        if u <= probs[0] {
            return qs[0];
        }
        if u >= probs[qs.len() - 1] {
            return qs[qs.len() - 1];
        }
        for i in 0..qs.len() - 1 {
            if u <= probs[i + 1] {
                let span = (probs[i + 1] - probs[i]).max(1e-12);
                let t = ((u - probs[i]) / span).clamp(0.0, 1.0);
                return qs[i] + t * (qs[i + 1] - qs[i]);
            }
        }
        qs[qs.len() - 1]
    }
}

fn tag_key(tag: BuyTag) -> &'static str {
    match tag {
        BuyTag::Full => "full",
        BuyTag::Half => "half",
        BuyTag::Force => "force",
        BuyTag::Eco => "eco",
        BuyTag::Unknown => "eco",
    }
}

fn spend_features_interval(
    pre: f64,
    alive: f64,
    prev_equip: f64,
    tag: BuyTag,
    bucket: &str,
    side_t: bool,
) -> Vec<f64> {
    let pre = pre.max(0.0);
    let half = if tag == BuyTag::Half { 1.0 } else { 0.0 };
    let force = if tag == BuyTag::Force { 1.0 } else { 0.0 };
    let eco = if tag == BuyTag::Eco { 1.0 } else { 0.0 };
    vec![
        1.0,
        if side_t { 1.0 } else { 0.0 },
        alive,
        if alive > 0.0 {
            prev_equip.max(0.0) / 1000.0
        } else {
            0.0
        },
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

fn equip_features_interval(
    spent: f64,
    alive: f64,
    prev_equip: f64,
    tag: BuyTag,
    bucket: &str,
    side_t: bool,
) -> Vec<f64> {
    let spent_k = spent.max(0.0) / 1000.0;
    let prev_k = if alive > 0.0 {
        prev_equip.max(0.0) / 1000.0
    } else {
        0.0
    };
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
        if tag == BuyTag::Half { 1.0 } else { 0.0 },
        if tag == BuyTag::Force { 1.0 } else { 0.0 },
        if tag == BuyTag::Eco { 1.0 } else { 0.0 },
    ]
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
    use crate::enemy_economy::behavior::EnemyBehaviorCalibration;
    use crate::enemy_economy::types::PublicRoundContext;

    fn ctx(round: u32, enemy_side: Side) -> PublicRoundContext {
        PublicRoundContext {
            round,
            enemy_side: Some(enemy_side),
            local_side: Some(enemy_side.opposite()),
            half_start: Some(round == 1 || round == 13),
            overtime: Some(round >= 25),
            start_money: start_money_for_test(round),
            score_enemy: Some(0),
            score_local: Some(0),
            enemy_loss_streak: Some(0),
            local_loss_streak: Some(0),
            map: None,
            local_player: None,
        }
    }

    fn start_money_for_test(round: u32) -> Option<i32> {
        crate::rules::start_money_for_round(round)
    }

    #[test]
    fn half_start_exact_and_bounds_ordered() {
        let mut estimator =
            RuleIntervalEstimator::new(EnemyBehaviorCalibration::builtin(), RuleTable::default());
        let estimate = estimator.predict_round(&FreezeObservation {
            public: ctx(1, Side::T),
            ..Default::default()
        });
        assert_eq!(estimate.team_pre_buy_money.point, Some(4000));
        assert_eq!(estimate.team_pre_buy_money.low, Some(4000));
        assert_eq!(estimate.team_pre_buy_money.high, Some(4000));
        let post = &estimate.team_post_buy_money;
        assert!(post.low.unwrap() <= post.point.unwrap());
        assert!(post.point.unwrap() <= post.high.unwrap());
        assert_eq!(estimate.method, "rule_intervals");
    }

    #[test]
    fn income_bounds_widen_after_round() {
        let mut estimator =
            RuleIntervalEstimator::new(EnemyBehaviorCalibration::builtin(), RuleTable::default());
        let _ = estimator.predict_round(&FreezeObservation {
            public: ctx(1, Side::T),
            ..Default::default()
        });
        estimator.on_round_end(&RoundOutcomeObservation {
            round: 1,
            winner: Some(Side::CT),
            planted: Some(false),
            defused: Some(false),
            exploded: Some(false),
            ..Default::default()
        });
        let estimate = estimator.predict_round(&FreezeObservation {
            public: ctx(2, Side::T),
            ..Default::default()
        });
        let pre = &estimate.team_pre_buy_money;
        assert!(pre.low.unwrap() >= 0);
        assert!(pre.high.unwrap() > pre.low.unwrap());
        assert!(pre.low.unwrap() <= pre.point.unwrap());
        assert!(pre.point.unwrap() <= pre.high.unwrap());
    }
}
