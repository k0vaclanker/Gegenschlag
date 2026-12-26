//! Engine adapter for the generic economy estimation/forecasting foundation:
//! builds normalized causal observation frames from live tracker + ingested
//! observation ledger, runs adaptive strategy selection/estimation/forecast,
//! and scores trusted observation feedback into the online contextual bandit.

use crate::derive::{LiveTracker, PlayerObservation, RecordedRound};
use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::economy_estimation::adaptive::AdaptiveContext;
use gegenschlag_core::economy_estimation::estimates::{
    EconomyEstimate, EstimateResponse, EvidenceSummary, METRIC_EQUIP_VALUE, METRIC_POST_BUY_MONEY,
};
use gegenschlag_core::economy_estimation::forecast::ForecastResponse;
use gegenschlag_core::economy_estimation::forecast::{
    ForecastOptions, ForecastRequest, RuleScenarioForecaster,
};
use gegenschlag_core::economy_estimation::observations::{
    BombObservation, EconomyObservation, EconomyObservationBatch, ObservationLedger,
    ObservationSummary, PlayerMatchStats, PlayerStateObservation, PublicContextObservation,
    RosterObservation, RoundObservationSnapshot, RoundOutcomeObservation,
};
use gegenschlag_core::economy_estimation::strategies::{
    EstimateOptions, EstimateRequest, StrategyContext, StrategyRegistry,
};
use gegenschlag_core::economy_estimation::subjects::{
    normalize_identity_key, EconomyPerspective, EconomySubject,
};
use gegenschlag_core::enemy_economy::behavior::{hash_seed, mix_seed};
use gegenschlag_core::enemy_economy::EnemyBehaviorCalibration;
use gegenschlag_core::ledger::reason_label;
use gegenschlag_core::overrides::ManualOverrides;
use gegenschlag_core::provenance::Source;
use gegenschlag_core::rules::{RoundEndReason, RuleTable, Side};
use gegenschlag_core::vision::BombEventKind;
use std::collections::BTreeSet;

/// Particle count used for legacy particle arms in engine foundation estimates.
pub const FOUNDATION_PARTICLES: usize = 128;
/// Deterministic base seed for foundation strategy selection/estimation.
pub const FOUNDATION_SEED: u64 = 0x4745_4745_4e53_4348;

/// One pending prediction for online bandit feedback.
#[derive(Clone, Debug)]
pub struct FoundationPending {
    /// Round predicted.
    pub round: u32,
    /// Adaptive context used.
    pub context: AdaptiveContext,
    /// Selected strategy/arm id.
    pub arm: String,
    /// Predicted estimate.
    pub estimate: EconomyEstimate,
}

/// Cached foundation result for a session snapshot fingerprint.
#[derive(Clone, Debug, Default)]
pub struct FoundationCache {
    /// Fingerprint this cache was built for.
    pub fingerprint: u64,
    /// Generic estimates for own/enemy teams (subjects `OwnTeam`/`EnemyTeam`).
    pub estimates: Vec<EconomyEstimate>,
    /// Causal scenario forecasts for own/enemy teams.
    pub forecasts: Vec<gegenschlag_core::economy_estimation::forecast::EconomyForecast>,
    /// Pending predictions for online feedback.
    pub pending: Vec<FoundationPending>,
    /// Observation ledger summary (when observations were ingested).
    pub observation_summary: Option<ObservationSummary>,
    /// Adaptive policy summary.
    pub adaptive_summary:
        Option<gegenschlag_core::economy_estimation::adaptive::AdaptivePolicySummary>,
    /// Online behavior overlay summary (when active).
    pub behavior_overlay_summary:
        Option<gegenschlag_core::economy_estimation::adaptive::OnlineBehaviorOverlaySummary>,
    /// Selected arm per subject label (diagnostics).
    pub selected_arms: std::collections::BTreeMap<String, String>,
}

/// Replay frames built from tracker + ledger for a current round.
#[derive(Clone, Debug)]
pub struct ReplayFrames {
    /// Observer perspective.
    pub perspective: EconomyPerspective,
    /// Completed prior frames within the current half (ordered ascending).
    pub history: Vec<RoundObservationSnapshot>,
    /// Current round frame (freeze + observed events/outcome if over/ledger).
    pub current: RoundObservationSnapshot,
}

fn half_start_round(round: u32) -> u32 {
    if round >= 25 {
        25 + ((round - 25) / 3) * 3
    } else if round >= 13 {
        13
    } else {
        1
    }
}

fn side_identity(side: Side) -> &'static str {
    match side {
        Side::CT => "CT",
        Side::T => "T",
    }
}

fn match_stats(stats: &crate::derive::MatchStatsSnapshot) -> PlayerMatchStats {
    PlayerMatchStats {
        kills: stats.kills,
        assists: stats.assists,
        deaths: stats.deaths,
        headshots: 0,
        damage: 0,
        mvps: Some(stats.mvps),
        score: Some(stats.score),
    }
}

fn player_state_from_observation(obs: &PlayerObservation, moment: &str) -> PlayerStateObservation {
    PlayerStateObservation {
        moment: Some(moment.to_string()),
        player_id: obs.steam_id.clone(),
        name: obs.name.clone(),
        side: obs.side,
        observer_slot: obs.observer_slot,
        alive: obs.alive,
        health: obs.health,
        armor: obs.armor,
        helmet: obs.helmet,
        defuse_kit: obs.defuse_kit,
        money: obs.money,
        equipment_value: obs.equipment_value,
        round_kills: obs.round_kills,
        round_headshot_kills: obs.round_headshot_kills,
        weapons: obs.weapons.clone(),
        match_stats: obs.match_stats.as_ref().map(match_stats),
        pre_buy_money: None,
        spent: None,
        source: Source::Gsi,
        confidence: 1.0,
    }
}

fn roster_from_observation(obs: &PlayerObservation) -> Option<RosterObservation> {
    if obs.steam_id.is_none() && obs.name.is_none() {
        return None;
    }
    Some(RosterObservation {
        player_id: obs.steam_id.clone(),
        name: obs.name.clone(),
        side: obs.side,
        observer_slot: obs.observer_slot,
        source: Source::Gsi,
        confidence: 1.0,
    })
}

fn recorded_round_outcome(rec: &RecordedRound) -> RoundOutcomeObservation {
    let bomb = rec.bomb_state.as_deref().unwrap_or("");
    let exploded = rec.reason == Some(RoundEndReason::BombExploded) || bomb == "exploded";
    let defused = rec.reason == Some(RoundEndReason::BombDefused) || bomb == "defused";
    let planted = rec.planted.or(match bomb {
        "planted" | "defused" | "exploded" => Some(true),
        _ => None,
    });
    RoundOutcomeObservation {
        winner: Some(rec.winner),
        reason: rec.reason.map(|reason| reason_label(reason).to_string()),
        planted,
        defused: Some(defused),
        exploded: Some(exploded),
        planter_id: None,
        planter_name: None,
        defuser_id: None,
        defuser_name: None,
        source: Source::Gsi,
        confidence: 1.0,
    }
}

fn outcome_for_round(tracker: &LiveTracker, round: u32) -> Option<RoundOutcomeObservation> {
    if let Some(rec) = tracker.recorded_rounds.get(&round) {
        return Some(recorded_round_outcome(rec));
    }
    tracker
        .map_round_wins
        .get(&round)
        .map(|winner| RoundOutcomeObservation {
            winner: Some(*winner),
            reason: None,
            planted: None,
            defused: None,
            exploded: None,
            planter_id: None,
            planter_name: None,
            defuser_id: None,
            defuser_name: None,
            source: Source::Gsi,
            confidence: 1.0,
        })
}

fn current_outcome(tracker: &LiveTracker, _round: u32) -> Option<RoundOutcomeObservation> {
    let winner = tracker.round_winner?;
    let bomb = tracker.bomb_state.as_deref().unwrap_or("");
    let exploded = bomb == "exploded";
    let defused = bomb == "defused";
    let planted = tracker.current_round_planted.or(match bomb {
        "planted" | "defused" | "exploded" => Some(true),
        _ => None,
    });
    Some(RoundOutcomeObservation {
        winner: Some(winner),
        reason: None,
        planted,
        defused: Some(defused),
        exploded: Some(exploded),
        planter_id: None,
        planter_name: None,
        defuser_id: None,
        defuser_name: None,
        source: Source::Gsi,
        confidence: 1.0,
    })
}

fn tracker_bomb_events(tracker: &LiveTracker) -> Vec<BombObservation> {
    let state = tracker.bomb_state.as_deref().unwrap_or("");
    let mut events = Vec::new();
    let push = |events: &mut Vec<BombObservation>, kind: BombEventKind| {
        events.push(BombObservation {
            kind,
            player_id: None,
            player_name: None,
            side: None,
            site: None,
            source: Source::Gsi,
            confidence: 1.0,
        });
    };
    match state {
        "planted" => push(&mut events, BombEventKind::Planted),
        "defused" => {
            push(&mut events, BombEventKind::Planted);
            push(&mut events, BombEventKind::Defused);
        }
        "exploded" => {
            push(&mut events, BombEventKind::Planted);
            push(&mut events, BombEventKind::Exploded);
        }
        _ => {}
    }
    events
}

fn tracker_bomb_state_str(tracker: &LiveTracker) -> Option<String> {
    tracker
        .bomb_state
        .clone()
        .filter(|value| !value.trim().is_empty())
}

/// Build causal replay frames from live tracker state + observation ledger.
pub fn build_replay_frames(
    tracker: &LiveTracker,
    rules: &RuleTable,
    ledger: &ObservationLedger,
    overrides: &ManualOverrides,
) -> Option<ReplayFrames> {
    let current_round = tracker.round_number?;
    let local_obs = tracker.local_observation.as_ref();
    let local_side = tracker.local_side();
    let local_player_id = tracker
        .local_steam_id
        .clone()
        .or_else(|| local_obs.and_then(|obs| obs.steam_id.clone()));
    let local_player_name = local_obs.and_then(|obs| obs.name.clone());
    let manual_enemy_side = overrides
        .enemy_team
        .as_ref()
        .and_then(|enemy| enemy.side())
        .or_else(|| {
            overrides
                .team
                .as_ref()
                .and_then(|team| team.side())
                .map(Side::opposite)
        });
    let local_side = local_side.or_else(|| manual_enemy_side.map(Side::opposite));
    let enemy_side = manual_enemy_side.or_else(|| local_side.map(Side::opposite));
    let perspective = EconomyPerspective {
        local_side,
        local_player_id: local_player_id.clone(),
        local_player_name: local_player_name.clone(),
        enemy_side,
    };

    let first_round = half_start_round(current_round).min(current_round);
    let mut ct_wins = 0u32;
    let mut t_wins = 0u32;
    let mut ct_loss = 0u32;
    let mut t_loss = 0u32;
    let mut history = Vec::new();
    let mut current: Option<RoundObservationSnapshot> = None;

    for replay_round in first_round..=current_round {
        let is_current = replay_round == current_round;
        let (score_ct, score_t, loss_ct, loss_t) = if is_current
            && tracker.score_ct.is_some()
            && tracker.score_t.is_some()
            && first_round == current_round
        {
            (
                tracker.score_ct,
                tracker.score_t,
                tracker.loss_streak_ct.or(Some(ct_loss)),
                tracker.loss_streak_t.or(Some(t_loss)),
            )
        } else {
            (Some(ct_wins), Some(t_wins), Some(ct_loss), Some(t_loss))
        };
        let phase = if is_current {
            tracker.round_phase.clone()
        } else {
            Some("over".to_string())
        };
        let public = PublicContextObservation {
            map_name: tracker.map_name.clone(),
            mode: tracker.mode.clone(),
            phase,
            local_side,
            enemy_side,
            score_ct,
            score_t,
            loss_streak_ct: loss_ct,
            loss_streak_t: loss_t,
            half_start: Some(rules.is_half_start(replay_round)),
            overtime: Some(replay_round >= 25),
            start_money: rules.start_money_for_round(replay_round),
            bomb_state: if is_current {
                tracker_bomb_state_str(tracker)
            } else {
                None
            },
            round_winner: if is_current {
                tracker.round_winner
            } else {
                None
            },
            local_player_id: local_player_id.clone(),
            local_player_name: local_player_name.clone(),
            source: Source::Gsi,
            confidence: 1.0,
        };
        let outcome = if is_current {
            if tracker.round_phase.as_deref() == Some("over") || tracker.round_winner.is_some() {
                current_outcome(tracker, replay_round)
            } else {
                None
            }
        } else {
            outcome_for_round(tracker, replay_round)
        };
        let mut frame = RoundObservationSnapshot {
            round: replay_round,
            public: Some(public),
            outcome,
            ..Default::default()
        };
        if is_current {
            frame.bomb_events = tracker_bomb_events(tracker);
            let mut add_player = |obs: &PlayerObservation, moment: &str| {
                if let Some(roster) = roster_from_observation(obs) {
                    let dup = frame.roster.iter().any(|existing| {
                        (roster.player_id.is_some() && existing.player_id == roster.player_id)
                            || (roster.name.is_some() && existing.name == roster.name)
                    });
                    if !dup {
                        frame.roster.push(roster);
                    }
                }
                frame
                    .players
                    .push(player_state_from_observation(obs, moment));
            };
            if let Some(obs) = tracker.local_observation.as_ref() {
                add_player(obs, "freeze_end");
            }
            if let Some(obs) = tracker.spectated_observation.as_ref() {
                let same_as_local = obs.steam_id.is_some()
                    && obs.steam_id == local_player_id
                    && obs.side == local_side;
                if !same_as_local {
                    add_player(obs, "freeze_end");
                }
            }
            for obs in tracker.allplayers.values() {
                add_player(obs, "freeze_end");
            }
        } else if let Some(rec) = tracker.recorded_rounds.get(&replay_round) {
            for obs in rec.observed_players.values() {
                if let Some(roster) = roster_from_observation(obs) {
                    let dup = frame.roster.iter().any(|existing| {
                        (roster.player_id.is_some() && existing.player_id == roster.player_id)
                            || (roster.name.is_some() && existing.name == roster.name)
                    });
                    if !dup {
                        frame.roster.push(roster);
                    }
                }
            }
        }
        if let Some(ledger_round) = ledger.round(replay_round) {
            frame.merge_from(ledger_round);
        }
        if is_current {
            current = Some(frame);
        } else {
            history.push(frame);
        }
        if !is_current {
            if let Some(winner) = outcome_for_round(tracker, replay_round).and_then(|o| o.winner) {
                match winner {
                    Side::CT => {
                        ct_wins += 1;
                        ct_loss = 0;
                        t_loss = t_loss.saturating_add(1);
                    }
                    Side::T => {
                        t_wins += 1;
                        t_loss = 0;
                        ct_loss = ct_loss.saturating_add(1);
                    }
                }
            }
        }
    }
    let current = current?;
    Some(ReplayFrames {
        perspective,
        history,
        current,
    })
}

/// Vision observation ingestion request wrapper (for `economy.observe`).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VisionObserveParams {
    /// Round number.
    pub round: u32,
    /// Optional moment label (defaults to `freeze_end`).
    #[serde(default)]
    pub moment: Option<String>,
    /// Raw vision/OCR observation batch.
    pub batch: gegenschlag_core::vision::ObservationBatch,
}

fn strategy_context_for(
    model: &EconomyModel,
    overlay: Option<gegenschlag_core::economy_estimation::OnlineBehaviorOverlay>,
) -> StrategyContext {
    let behavior = model
        .enemy_behavior
        .clone()
        .unwrap_or_else(EnemyBehaviorCalibration::builtin);
    StrategyContext {
        rules: model.rules.clone(),
        behavior,
        calibration_version: model.calibration.version.clone(),
        ruleset_version: model.rules.ruleset_version.clone(),
        model_source: model.source.clone(),
        overlay,
        future_outcome_model: model.future_outcome_model.clone(),
        forecast_interval_calibration: model.forecast_interval_calibration.clone(),
    }
}

fn overlay_from_frames(
    frames: &ReplayFrames,
) -> Option<gegenschlag_core::economy_estimation::OnlineBehaviorOverlay> {
    let mut all = frames.history.clone();
    all.push(frames.current.clone());
    let overlay =
        gegenschlag_core::economy_estimation::OnlineBehaviorOverlay::from_snapshots(all.iter());
    if overlay.evidence.observations_accepted > 0 {
        Some(overlay)
    } else {
        None
    }
}

/// Estimate arbitrary subjects through the registry/adaptive policy.
#[allow(clippy::too_many_arguments)]
pub fn estimate_subjects(
    tracker: &LiveTracker,
    model: &EconomyModel,
    overrides: &ManualOverrides,
    ledger: &ObservationLedger,
    policy: &gegenschlag_core::economy_estimation::AdaptivePolicy,
    subjects: Vec<EconomySubject>,
    explicit_strategy: Option<&str>,
    mut options: EstimateOptions,
) -> Result<EstimateResponse, gegenschlag_core::economy_estimation::StrategyError> {
    let frames =
        build_replay_frames(tracker, &model.rules, ledger, overrides).ok_or_else(|| {
            gegenschlag_core::economy_estimation::StrategyError::Failed(
                "no active round/tracker state available".to_string(),
            )
        })?;
    let overlay = overlay_from_frames(&frames);
    let overlay_active = overlay.is_some();
    let strategy_context = strategy_context_for(model, overlay);
    let registry = StrategyRegistry::builtin();
    let manual_active = !overrides.is_empty();
    let mut response = EstimateResponse {
        versions: gegenschlag_core::economy_estimation::ModelVersions {
            strategy_id: explicit_strategy.unwrap_or("adaptive").to_string(),
            estimator_version: "economy-foundation-2025.12.1".to_string(),
            calibration_version: model.calibration.version.clone(),
            ruleset_version: model.rules.ruleset_version.clone(),
        },
        ..Default::default()
    };
    for subject in subjects {
        let Some(resolved) = subject.resolve(&frames.perspective) else {
            response.assumptions.push(format!(
                "subject could not resolve in current perspective: {subject:?}"
            ));
            continue;
        };
        let arm = if let Some(strategy) = explicit_strategy {
            strategy.to_string()
        } else if let Some(strategy) = options.strategy.clone() {
            strategy
        } else {
            let context = AdaptiveContext::from_snapshot(
                &frames.current,
                manual_active,
                resolved.side(),
                if resolved.is_team() { "team" } else { "player" },
                frames
                    .perspective
                    .local_side
                    .map(|local| local == resolved.side()),
            );
            let seed = context_seed(
                frames.current.round,
                resolved.side(),
                "request",
                FOUNDATION_SEED,
            );
            policy
                .select_seeded(&context, seed)
                .map(|selection| selection.arm)
                .unwrap_or_else(|| "generic-rules".to_string())
        };
        let arm = if strategy_context_has_estimator(&registry, &arm) {
            arm
        } else {
            response.assumptions.push(format!(
                "unknown strategy '{arm}' requested; falling back to generic-rules"
            ));
            "generic-rules".to_string()
        };
        options.strategy = Some(arm.clone());
        let request = EstimateRequest {
            round: frames.current.round,
            perspective: frames.perspective.clone(),
            subjects: vec![subject.clone()],
            history: frames.history.clone(),
            observations: frames.current.clone(),
            manual: overrides.clone(),
            options: options.clone(),
        };
        let estimator = registry.create_estimator(Some(&arm), &strategy_context)?;
        let mut estimator = estimator;
        let result = estimator.estimate(&request)?;
        response.evidence.merge_from(&result.evidence);
        for assumption in result.assumptions {
            if !response
                .assumptions
                .iter()
                .any(|existing| existing == &assumption)
            {
                response.assumptions.push(assumption);
            }
        }
        for unknown in result.unknowns {
            if !response
                .unknowns
                .iter()
                .any(|existing| existing.path == unknown.path && existing.reason == unknown.reason)
            {
                response.unknowns.push(unknown);
            }
        }
        response.estimates.extend(result.estimates);
        if let Some(estimate) = response.estimates.last() {
            response.versions = estimate.versions.clone();
        }
    }
    let _ = overlay_active;
    Ok(response)
}

/// Forecast arbitrary subjects from the current foundation estimate state.
#[allow(clippy::too_many_arguments)]
pub fn forecast_subjects(
    tracker: &LiveTracker,
    model: &EconomyModel,
    overrides: &ManualOverrides,
    ledger: &ObservationLedger,
    policy: &gegenschlag_core::economy_estimation::AdaptivePolicy,
    subjects: Vec<EconomySubject>,
    explicit_strategy: Option<&str>,
    estimate_options: EstimateOptions,
    forecast_options: ForecastOptions,
) -> Result<ForecastResponse, gegenschlag_core::economy_estimation::StrategyError> {
    let frames =
        build_replay_frames(tracker, &model.rules, ledger, overrides).ok_or_else(|| {
            gegenschlag_core::economy_estimation::StrategyError::Failed(
                "no active round/tracker state available".to_string(),
            )
        })?;
    let estimate_response = estimate_subjects(
        tracker,
        model,
        overrides,
        ledger,
        policy,
        subjects.clone(),
        explicit_strategy,
        estimate_options,
    )?;
    let mut evidence = estimate_response.evidence.clone();
    for estimate in &estimate_response.estimates {
        evidence.merge_from(&estimate.evidence);
    }
    let overlay = overlay_from_frames(&frames);
    let strategy_context = strategy_context_for(model, overlay);
    let registry = StrategyRegistry::builtin();
    let request = ForecastRequest {
        from_round: frames.current.round,
        perspective: frames.perspective.clone(),
        subjects: subjects
            .into_iter()
            .filter(|subject| subject.resolve(&frames.perspective).is_some())
            .collect(),
        history: frames.history.clone(),
        current_observations: frames.current.clone(),
        estimates: estimate_response.estimates,
        options: forecast_options,
        evidence,
    };
    let forecaster = registry.create_forecaster(Some("scenario-rules"), &strategy_context)?;
    forecaster.forecast(&request)
}

/// Resolve the active adaptive policy (overlay profile or embedded builtin).
pub fn resolved_adaptive_policy(
    model: &EconomyModel,
) -> gegenschlag_core::economy_estimation::AdaptivePolicy {
    model
        .adaptive_policy
        .clone()
        .unwrap_or_else(gegenschlag_core::economy_estimation::AdaptivePolicy::builtin)
}

/// Compute a deterministic fingerprint for the foundation snapshot cache.
pub fn foundation_fingerprint(
    tracker: &LiveTracker,
    overrides_raw: &serde_json::Value,
    model: &EconomyModel,
    ledger_revision: u64,
    policy_updates: u64,
) -> u64 {
    let base = crate::enemy_runtime::enemy_estimate_fingerprint(tracker, overrides_raw, model);
    mix_seed(
        base,
        mix_seed(
            ledger_revision,
            mix_seed(
                policy_updates,
                hash_seed(&format!(
                    "{}:{}:{}",
                    model.source, model.calibration.version, model.rules.ruleset_version
                )),
            ),
        ),
    )
}

fn context_seed(round: u32, side: Side, subject_kind: &str, base_seed: u64) -> u64 {
    mix_seed(
        base_seed,
        mix_seed(round as u64, mix_seed(side as u64, hash_seed(subject_kind))),
    )
}

/// Compute foundation estimates/forecasts for the current tracker + ledger.
pub fn compute_foundation(
    tracker: &LiveTracker,
    model: &EconomyModel,
    overrides: &ManualOverrides,
    ledger: &ObservationLedger,
    policy: &gegenschlag_core::economy_estimation::AdaptivePolicy,
) -> Option<FoundationCache> {
    let frames = build_replay_frames(tracker, &model.rules, ledger, overrides)?;
    let round = frames.current.round;
    let perspective = frames.perspective.clone();
    let behavior = model
        .enemy_behavior
        .clone()
        .unwrap_or_else(EnemyBehaviorCalibration::builtin);
    let mut all_snapshots = frames.history.clone();
    all_snapshots.push(frames.current.clone());
    let overlay = gegenschlag_core::economy_estimation::OnlineBehaviorOverlay::from_snapshots(
        all_snapshots.iter(),
    );
    let overlay_active = overlay.evidence.observations_accepted > 0;
    let overlay_opt = if overlay_active { Some(overlay) } else { None };
    let behavior_overlay_summary = overlay_opt.as_ref().map(|overlay| overlay.summary());
    let strategy_context = StrategyContext {
        rules: model.rules.clone(),
        behavior: behavior.clone(),
        calibration_version: model.calibration.version.clone(),
        ruleset_version: model.rules.ruleset_version.clone(),
        model_source: model.source.clone(),
        overlay: overlay_opt,
        future_outcome_model: model.future_outcome_model.clone(),
        forecast_interval_calibration: model.forecast_interval_calibration.clone(),
    };
    let registry = StrategyRegistry::builtin();
    let manual_active = !overrides.is_empty();
    let mut estimates = Vec::new();
    let mut pending = Vec::new();
    let mut selected_arms = std::collections::BTreeMap::new();
    for subject in [EconomySubject::OwnTeam, EconomySubject::EnemyTeam] {
        let Some(resolved) = subject.resolve(&perspective) else {
            continue;
        };
        let side = resolved.side();
        let own_side = perspective.local_side.map(|local| local == side);
        let adaptive_context =
            AdaptiveContext::from_snapshot(&frames.current, manual_active, side, "team", own_side);
        let seed = context_seed(round, side, "team", FOUNDATION_SEED);
        let selection = policy.select_seeded(&adaptive_context, seed);
        let requested_arm = selection
            .as_ref()
            .map(|selection| selection.arm.clone())
            .unwrap_or_else(|| "generic-rules".to_string());
        let arm = if strategy_context_has_estimator(&registry, &requested_arm) {
            requested_arm
        } else {
            "generic-rules".to_string()
        };
        let options = EstimateOptions {
            strategy: Some(arm.clone()),
            seed: mix_seed(seed, 0x4553_5449_4d41_5445),
            particles: FOUNDATION_PARTICLES,
            ..Default::default()
        };
        let request = EstimateRequest {
            round,
            perspective: perspective.clone(),
            subjects: vec![subject.clone()],
            history: frames.history.clone(),
            observations: frames.current.clone(),
            manual: overrides.clone(),
            options,
        };
        let estimate = registry
            .create_estimator(Some(&arm), &strategy_context)
            .ok()
            .and_then(|mut estimator| estimator.estimate(&request).ok())
            .and_then(|response| response.estimates.into_iter().next())
            .or_else(|| {
                registry
                    .create_estimator(None, &strategy_context)
                    .ok()
                    .and_then(|mut estimator| estimator.estimate(&request).ok())
                    .and_then(|response| response.estimates.into_iter().next())
            });
        if let Some(estimate) = estimate {
            let label = format!("{}:{}", subject_kind_label(&subject), side_identity(side));
            selected_arms.insert(label, arm.clone());
            pending.push(FoundationPending {
                round,
                context: adaptive_context,
                arm,
                estimate: estimate.clone(),
            });
            estimates.push(estimate);
        }
    }
    let mut forecasts = Vec::new();
    if !estimates.is_empty() {
        let forecast_estimates: Vec<EconomyEstimate> = estimates.clone();
        let subjects: Vec<EconomySubject> = forecast_estimates
            .iter()
            .map(|estimate| estimate.subject.clone())
            .collect();
        let mut evidence = EvidenceSummary::default();
        for estimate in &forecast_estimates {
            evidence.merge_from(&estimate.evidence);
        }
        let request = ForecastRequest {
            from_round: round,
            perspective: perspective.clone(),
            subjects,
            history: frames.history.clone(),
            current_observations: frames.current.clone(),
            estimates: forecast_estimates,
            options: ForecastOptions::default(),
            evidence,
        };
        if let Ok(forecaster) =
            registry.create_forecaster(Some("scenario-rules"), &strategy_context)
        {
            if let Ok(response) = forecaster.forecast(&request) {
                forecasts = response.forecasts;
            }
        } else {
            // Fallback direct construction if registry somehow lacks forecaster.
            let outcome_model = model.future_outcome_model.clone().or_else(|| {
                Some(gegenschlag_core::economy_estimation::FutureOutcomeModel::builtin())
            });
            let interval_calibration = model.forecast_interval_calibration.clone().or_else(|| {
                Some(gegenschlag_core::economy_estimation::ForecastIntervalCalibration::builtin())
            });
            let forecaster = RuleScenarioForecaster::new(
                model.rules.clone(),
                behavior,
                gegenschlag_core::economy_estimation::ModelVersions {
                    strategy_id: "scenario-rules".into(),
                    estimator_version: "economy-scenario-forecast-2025.12.1".into(),
                    calibration_version: model.calibration.version.clone(),
                    ruleset_version: model.rules.ruleset_version.clone(),
                },
                strategy_context.overlay.clone(),
            )
            .with_outcome_model(outcome_model)
            .with_forecast_interval_calibration(interval_calibration);
            if let Ok(response) = forecaster.forecast(&request) {
                forecasts = response.forecasts;
            }
        }
    }
    let summary = ledger.summary();
    let observation_summary = if summary.rounds > 0
        || summary.batches > 0
        || summary.conflicts > 0
        || summary.rejections > 0
        || summary.manual_active
    {
        Some(summary)
    } else {
        None
    };
    Some(FoundationCache {
        fingerprint: 0,
        estimates,
        forecasts,
        pending,
        observation_summary,
        adaptive_summary: Some(policy.summary()),
        behavior_overlay_summary,
        selected_arms,
    })
}

fn strategy_context_has_estimator(registry: &StrategyRegistry, id: &str) -> bool {
    registry
        .estimator_descriptors()
        .iter()
        .any(|descriptor| descriptor.id == id)
}

fn subject_kind_label(subject: &EconomySubject) -> &'static str {
    match subject {
        EconomySubject::OwnTeam => "own",
        EconomySubject::EnemyTeam => "enemy",
        EconomySubject::Team { .. } => "team",
        EconomySubject::Player { .. } => "player",
        EconomySubject::LocalPlayer => "local",
    }
}

/// Score trusted observation batches against pending predictions and update
/// the adaptive policy. Returns number of feedback updates applied.
type TeamRowsMap = std::collections::BTreeMap<
    (u32, Side),
    std::collections::BTreeMap<String, (Option<i32>, Option<i32>)>,
>;

#[allow(clippy::type_complexity)]
pub fn score_feedback_from_batches(
    policy: &mut gegenschlag_core::economy_estimation::AdaptivePolicy,
    pending: &[FoundationPending],
    batches: &[EconomyObservationBatch],
    seen: &mut BTreeSet<String>,
) -> usize {
    if pending.is_empty() {
        return 0;
    }
    let mut updates = 0usize;
    for batch in batches {
        let mut team_rows: TeamRowsMap = std::collections::BTreeMap::new();
        for observation in &batch.observations {
            let (round, side, key, name, money, equip, source, confidence) = match observation {
                EconomyObservation::PlayerState(row) => (
                    batch.round,
                    row.side,
                    row.player_id.clone(),
                    row.name.clone(),
                    row.money,
                    row.equipment_value,
                    if row.source == Source::Unknown {
                        batch.source
                    } else {
                        row.source
                    },
                    if row.confidence.is_finite() && row.confidence > 0.0 {
                        row.confidence
                    } else {
                        batch.confidence
                    },
                ),
                EconomyObservation::ScoreboardRow(row) => (
                    batch.round,
                    row.side,
                    row.player_id.clone(),
                    row.name.clone(),
                    row.money,
                    row.equipment_value,
                    if row.source == Source::Unknown {
                        batch.source
                    } else {
                        row.source
                    },
                    if row.confidence.is_finite() && row.confidence > 0.0 {
                        row.confidence
                    } else {
                        batch.confidence
                    },
                ),
                _ => continue,
            };
            if source != Source::Gsi && source != Source::Vision {
                continue;
            }
            if confidence < 0.6 {
                continue;
            }
            if money.is_none() && equip.is_none() {
                continue;
            }
            let Some(side) = side else {
                continue;
            };
            let key_norm = normalize_identity_key(key.as_deref().or(name.as_deref()));
            if let Some(key_norm) = key_norm.clone() {
                team_rows
                    .entry((round, side))
                    .or_default()
                    .insert(key_norm, (money, equip));
            }
            for pending_item in pending {
                if pending_item.round != round {
                    continue;
                }
                if pending_item.estimate.resolved.side() != side {
                    continue;
                }
                let Some(player) = pending_item.estimate.players.iter().find(|player| {
                    let player_norm = normalize_identity_key(
                        player.player_id.as_deref().or(player.name.as_deref()),
                    );
                    (key_norm.is_some() && player_norm == key_norm)
                        || (name.is_some() && player.name == name)
                }) else {
                    continue;
                };
                for (metric_key, observed) in
                    [(METRIC_POST_BUY_MONEY, money), (METRIC_EQUIP_VALUE, equip)]
                {
                    let Some(observed) = observed else {
                        continue;
                    };
                    let Some(metric) = player.metrics.get(metric_key) else {
                        continue;
                    };
                    let Some(point) = metric.point.filter(|value| value.is_finite()) else {
                        continue;
                    };
                    let feedback_key = format!(
                        "{}|{}|{}|{}|{}|{}",
                        round,
                        pending_item.arm,
                        side_identity(side),
                        key_norm.clone().unwrap_or_default(),
                        metric_key,
                        observed
                    );
                    if !seen.insert(feedback_key) {
                        continue;
                    }
                    let error = (point - observed as f64).abs();
                    let covered = metric
                        .low
                        .zip(metric.high)
                        .map(|(low, high)| observed as f64 >= low && observed as f64 <= high);
                    policy.observe_error(
                        &pending_item.context,
                        &pending_item.arm,
                        error,
                        covered,
                        Some(round),
                    );
                    updates += 1;
                }
            }
        }
        // Team-level fallback when a batch covers all 5 players of a side with
        // trusted money/equipment rows (updates team-arm predictions regardless
        // of whether the chosen arm emitted a player breakdown).
        for ((round, side), rows) in team_rows {
            if rows.len() < 5 {
                continue;
            }
            let observed_money = rows
                .values()
                .map(|(money, _)| money.map(i64::from))
                .collect::<Option<Vec<_>>>();
            let observed_equip = rows
                .values()
                .map(|(_, equip)| equip.map(i64::from))
                .collect::<Option<Vec<_>>>();
            for pending_item in pending {
                if pending_item.round != round || pending_item.estimate.resolved.side() != side {
                    continue;
                }
                for (metric_key, observed) in [
                    (
                        METRIC_POST_BUY_MONEY,
                        observed_money
                            .as_ref()
                            .map(|vals| vals.iter().sum::<i64>() as f64),
                    ),
                    (
                        METRIC_EQUIP_VALUE,
                        observed_equip
                            .as_ref()
                            .map(|vals| vals.iter().sum::<i64>() as f64),
                    ),
                ] {
                    let Some(observed) = observed else {
                        continue;
                    };
                    let Some(metric) = pending_item.estimate.metrics.get(metric_key) else {
                        continue;
                    };
                    let Some(point) = metric.point.filter(|value| value.is_finite()) else {
                        continue;
                    };
                    let feedback_key = format!(
                        "{}|{}|{}|team|{}|{}",
                        round,
                        pending_item.arm,
                        side_identity(side),
                        metric_key,
                        observed.round() as i64
                    );
                    if !seen.insert(feedback_key) {
                        continue;
                    }
                    let error = (point - observed).abs();
                    let covered = metric
                        .low
                        .zip(metric.high)
                        .map(|(low, high)| observed >= low && observed <= high);
                    policy.observe_error(
                        &pending_item.context,
                        &pending_item.arm,
                        error,
                        covered,
                        Some(round),
                    );
                    updates += 1;
                }
            }
        }
    }
    updates
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::LiveTracker;
    use gegenschlag_core::economy_estimation::observations::{
        ObservationIngestConfig, ScoreboardRowObservation,
    };
    use gegenschlag_core::overrides::parse_overrides;
    use gegenschlag_gsi::model::GameState;

    fn fixture_tracker(name: &str) -> LiveTracker {
        let path = format!(
            "{}/../../fixtures/gsi/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let state: GameState = serde_json::from_str(&text).unwrap();
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &value);
        tracker
    }

    #[test]
    fn replay_frames_build_public_and_current_local_observation() {
        let tracker = fixture_tracker("live_player");
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let ledger = ObservationLedger::with_config(ObservationIngestConfig::default());
        let frames = build_replay_frames(&tracker, &RuleTable::default(), &ledger, &overrides)
            .expect("frames");
        assert_eq!(frames.current.round, tracker.round_number.unwrap());
        assert!(frames.current.public.is_some());
        assert!(!frames.current.players.is_empty());
        assert!(!frames.current.roster.is_empty());
        assert!(frames.history.len() >= 4);
        assert_eq!(frames.perspective.local_side, Some(Side::CT));
        assert_eq!(frames.perspective.enemy_side, Some(Side::T));
    }

    #[test]
    fn compute_foundation_produces_own_enemy_estimates_and_forecasts() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let ledger = ObservationLedger::new();
        let mut policy = resolved_adaptive_policy(&model);
        policy.arms = vec!["generic-rules".to_string()];
        let cache = compute_foundation(&tracker, &model, &overrides, &ledger, &policy)
            .expect("foundation cache");
        assert!(!cache.estimates.is_empty());
        let subjects: Vec<&EconomySubject> = cache
            .estimates
            .iter()
            .map(|estimate| &estimate.subject)
            .collect();
        assert!(subjects.iter().any(|s| **s == EconomySubject::OwnTeam));
        assert!(subjects.iter().any(|s| **s == EconomySubject::EnemyTeam));
        assert!(!cache.forecasts.is_empty());
        assert_eq!(cache.forecasts.len(), cache.estimates.len());
        for estimate in &cache.estimates {
            assert!(estimate.metric(METRIC_POST_BUY_MONEY).is_some());
            assert!(estimate.metric(METRIC_EQUIP_VALUE).is_some());
        }
        // Own team has direct local GSI observation; source should be Gsi for local player.
        let own = cache
            .estimates
            .iter()
            .find(|e| e.subject == EconomySubject::OwnTeam)
            .unwrap();
        assert!(own.players.iter().any(|p| p.source == Source::Gsi));
        // Forecast branches exist with expected for over observed outcome.
        let forecast = cache
            .forecasts
            .iter()
            .find(|f| f.subject == EconomySubject::EnemyTeam)
            .unwrap();
        assert!(!forecast.branches.is_empty());
        assert!(forecast.branches[0]
            .metrics
            .contains_key(gegenschlag_core::economy_estimation::METRIC_NEXT_ROUND_PRE_BUY_MONEY));
        // Determinism.
        let again = compute_foundation(&tracker, &model, &overrides, &ledger, &policy).unwrap();
        assert_eq!(cache.estimates, again.estimates);
        assert_eq!(cache.forecasts, again.forecasts);
    }

    #[test]
    fn feedback_scoring_updates_policy_from_trusted_observation_batch() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let ledger = ObservationLedger::new();
        let policy = resolved_adaptive_policy(&model);
        let cache = compute_foundation(&tracker, &model, &overrides, &ledger, &policy).unwrap();
        let pending = cache.pending;
        assert!(!pending.is_empty());
        let first = &pending[0];
        let Some(player) = first.estimate.players.first() else {
            return;
        };
        let player_id = player
            .player_id
            .clone()
            .or_else(|| player.name.clone())
            .unwrap();
        let observed_money = player
            .metric(METRIC_POST_BUY_MONEY)
            .and_then(|metric| metric.point)
            .unwrap_or(1000.0);
        let batch = EconomyObservationBatch {
            batch_id: "feedback-1".into(),
            round: first.round,
            moment: "freeze_end".into(),
            observed_at_ms: 123,
            source: Source::Vision,
            channel: "vision_ocr".into(),
            confidence: 0.95,
            observations: vec![EconomyObservation::ScoreboardRow(
                ScoreboardRowObservation {
                    moment: Some("freeze_end".into()),
                    player_id: Some(player_id),
                    name: player.name.clone(),
                    side: Some(first.estimate.resolved.side()),
                    money: Some(observed_money as i32 + 250),
                    equipment_value: Some(3200),
                    confidence: 0.95,
                    source: Source::Vision,
                    ..Default::default()
                },
            )],
        };
        let mut policy = policy;
        let mut seen = BTreeSet::new();
        let updates = score_feedback_from_batches(&mut policy, &pending, &[batch], &mut seen);
        assert!(updates > 0);
        assert!(policy.updates > 0);
        // Same observation is not scored twice.
        let no_more = score_feedback_from_batches(
            &mut policy,
            &pending,
            &[EconomyObservationBatch {
                batch_id: "feedback-1b".into(),
                round: first.round,
                moment: "freeze_end".into(),
                observed_at_ms: 124,
                source: Source::Vision,
                channel: "vision_ocr".into(),
                confidence: 0.95,
                observations: vec![EconomyObservation::ScoreboardRow(
                    ScoreboardRowObservation {
                        moment: Some("freeze_end".into()),
                        player_id: first
                            .estimate
                            .players
                            .first()
                            .and_then(|p| p.player_id.clone().or_else(|| p.name.clone())),
                        name: first.estimate.players.first().and_then(|p| p.name.clone()),
                        side: Some(first.estimate.resolved.side()),
                        money: Some(
                            first
                                .estimate
                                .players
                                .first()
                                .and_then(|p| p.metric(METRIC_POST_BUY_MONEY))
                                .and_then(|m| m.point)
                                .unwrap_or(1000.0) as i32
                                + 250,
                        ),
                        equipment_value: Some(3200),
                        confidence: 0.95,
                        source: Source::Vision,
                        ..Default::default()
                    },
                )],
            }],
            &mut seen,
        );
        assert_eq!(no_more, 0);
    }

    #[test]
    fn observation_ledger_with_pre_spend_fields_activates_behavior_overlay() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let mut ledger = ObservationLedger::new();
        let batch = EconomyObservationBatch {
            batch_id: "obs-pre-1".into(),
            round: 5,
            moment: "freeze_end".into(),
            observed_at_ms: 200,
            source: Source::Gsi,
            channel: "gsi_scoreboard".into(),
            confidence: 1.0,
            observations: vec![
                EconomyObservation::PlayerState(PlayerStateObservation {
                    moment: Some("freeze_end".into()),
                    player_id: Some("local".into()),
                    name: Some("local".into()),
                    side: Some(Side::CT),
                    money: Some(500),
                    equipment_value: Some(3800),
                    pre_buy_money: Some(4000),
                    spent: Some(3500),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                EconomyObservation::ScoreboardRow(ScoreboardRowObservation {
                    moment: Some("freeze_end".into()),
                    player_id: Some("t1".into()),
                    name: Some("t1".into()),
                    side: Some(Side::T),
                    money: Some(3000),
                    equipment_value: Some(1200),
                    pre_buy_money: Some(4000),
                    spent: Some(1000),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
            ],
        };
        let report = ledger.ingest_batch(&batch);
        assert_eq!(report.accepted, 2);
        assert_eq!(ledger.summary().rounds, 1);
        let mut policy = resolved_adaptive_policy(&model);
        policy.arms = vec!["generic-rules".to_string()];
        let cache = compute_foundation(&tracker, &model, &overrides, &ledger, &policy).unwrap();
        assert!(cache.observation_summary.is_some());
        let overlay = cache
            .behavior_overlay_summary
            .expect("overlay active from pre/spend observations");
        assert!(overlay.observations >= 2);
        assert!(overlay.buckets.contains_key("*"));
    }

    #[test]
    fn estimate_and_forecast_subject_helpers_work_for_both_teams() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let ledger = ObservationLedger::new();
        let policy = resolved_adaptive_policy(&model);
        let response = estimate_subjects(
            &tracker,
            &model,
            &overrides,
            &ledger,
            &policy,
            vec![
                EconomySubject::OwnTeam,
                EconomySubject::EnemyTeam,
                EconomySubject::LocalPlayer,
            ],
            Some("generic-rules"),
            EstimateOptions::default(),
        )
        .unwrap();
        assert_eq!(response.estimates.len(), 3);
        assert!(response
            .estimates
            .iter()
            .any(|estimate| estimate.subject == EconomySubject::LocalPlayer));
        let forecast = forecast_subjects(
            &tracker,
            &model,
            &overrides,
            &ledger,
            &policy,
            vec![EconomySubject::OwnTeam, EconomySubject::EnemyTeam],
            Some("generic-rules"),
            EstimateOptions::default(),
            ForecastOptions::default(),
        )
        .unwrap();
        assert_eq!(forecast.forecasts.len(), 2);
        for item in &forecast.forecasts {
            assert!(!item.branches.is_empty());
        }
        let horizon2 = forecast_subjects(
            &tracker,
            &model,
            &overrides,
            &ledger,
            &policy,
            vec![EconomySubject::EnemyTeam],
            Some("generic-rules"),
            EstimateOptions::default(),
            ForecastOptions {
                horizon: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(horizon2.forecasts.len(), 1);
        let item = &horizon2.forecasts[0];
        assert_eq!(item.horizon, 2);
        assert_eq!(item.horizon_steps.len(), 2);
        assert_eq!(item.horizon_steps[1].step, 2);
        assert_eq!(
            item.horizon_steps[1].target_round,
            item.horizon_steps[0].target_round + 1
        );
        assert!(item.expected.is_some());
        let again = forecast_subjects(
            &tracker,
            &model,
            &overrides,
            &ledger,
            &policy,
            vec![EconomySubject::EnemyTeam],
            Some("generic-rules"),
            EstimateOptions::default(),
            ForecastOptions {
                horizon: 2,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(horizon2, again);
    }
}
