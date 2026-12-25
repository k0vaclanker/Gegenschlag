//! Engine-side adapter that replays tracker-observed public round history into
//! the pure `gegenschlag-core::enemy_economy` estimator, optionally
//! assimilating a spectated enemy GSI block and manual enemy overrides.
//!
//! No live enemy money/loadout is invented: only public round outcomes/bomb
//! flags, the local/spectated GSI blocks, and manual overrides are consumed.
//! The estimator output is marked inferred/rules/vision/manual with explicit
//! intervals and unknowns.

use crate::derive::{LiveTracker, PlayerObservation, RecordedRound};
use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::enemy_economy::behavior::hash_seed;
use gegenschlag_core::enemy_economy::{
    EnemyBehaviorCalibration, EnemyEconomyEstimator, EnemyEstimatorConfig, EnemyEstimatorMethod,
    EnemyTeamEstimate, FreezeObservation, LocalPlayerObservation, PlayerDirectObservation,
    PublicRoundContext, RosterEntry, RoundOutcomeObservation,
};
use gegenschlag_core::overrides::ManualOverrides;
use gegenschlag_core::provenance::Source;
use gegenschlag_core::rules::{RoundEndReason, Side};
use std::fmt::Write as _;

/// Particle count used for live engine snapshot estimates (cached per round
/// transition so the cost is amortized across payloads).
pub const ENGINE_ENEMY_PARTICLES: usize = 256;

/// Deterministic seed used by the live engine estimator.
const ENGINE_ENEMY_SEED: u64 = 0x4745_4745_4E53_4348;

fn local_observation_to_core(obs: &PlayerObservation) -> LocalPlayerObservation {
    // Historical match_stats are not replayed by the engine adapter; omitting
    // them avoids mis-attributing cumulative stats as a single-round delta.
    LocalPlayerObservation {
        steam_id: obs.steam_id.clone(),
        name: obs.name.clone(),
        side: obs.side,
        post_buy_money: obs.money,
        equip_value: obs.equipment_value,
        armor: obs.armor,
        helmet: obs.helmet,
        defuse_kit: obs.defuse_kit,
        weapons: obs.weapons.clone(),
        match_stats: None,
    }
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

fn outcome_for_round(tracker: &LiveTracker, round: u32) -> Option<RoundOutcomeObservation> {
    if let Some(rec) = tracker.recorded_rounds.get(&round) {
        return Some(recorded_round_to_outcome(rec));
    }
    tracker
        .map_round_wins
        .get(&round)
        .map(|winner| RoundOutcomeObservation {
            round,
            winner: Some(*winner),
            planted: None,
            defused: None,
            exploded: None,
            kills: Vec::new(),
            planter_id: None,
            defuser_id: None,
            end_scoreboard_kda: Vec::new(),
        })
}

fn recorded_round_to_outcome(rec: &RecordedRound) -> RoundOutcomeObservation {
    let bomb = rec.bomb_state.as_deref().unwrap_or("");
    let exploded = rec.reason == Some(RoundEndReason::BombExploded) || bomb == "exploded";
    let defused = rec.reason == Some(RoundEndReason::BombDefused) || bomb == "defused";
    let planted = rec.planted.or(match bomb {
        "planted" | "defused" | "exploded" => Some(true),
        _ => None,
    });
    RoundOutcomeObservation {
        round: rec.round,
        winner: Some(rec.winner),
        planted,
        defused: Some(defused),
        exploded: Some(exploded),
        kills: Vec::new(),
        planter_id: None,
        defuser_id: None,
        end_scoreboard_kda: Vec::new(),
    }
}

fn current_outcome(tracker: &LiveTracker, round: u32) -> Option<RoundOutcomeObservation> {
    let winner = tracker.round_winner?;
    let bomb = tracker.bomb_state.as_deref().unwrap_or("");
    let exploded = bomb == "exploded";
    let defused = bomb == "defused";
    let planted = tracker.current_round_planted.or(match bomb {
        "planted" | "defused" | "exploded" => Some(true),
        _ => None,
    });
    Some(RoundOutcomeObservation {
        round,
        winner: Some(winner),
        planted,
        defused: Some(defused),
        exploded: Some(exploded),
        kills: Vec::new(),
        planter_id: None,
        defuser_id: None,
        end_scoreboard_kda: Vec::new(),
    })
}

fn current_local_side(tracker: &LiveTracker) -> Option<Side> {
    tracker.local_observation.as_ref().and_then(|o| o.side)
}

/// Compute an enemy-team estimate from tracker state. Returns `None` when the
/// current round or side cannot be determined (e.g. before match/first payload).
pub fn estimate_enemy_economy(
    tracker: &LiveTracker,
    model: &EconomyModel,
    overrides: &ManualOverrides,
) -> Option<EnemyTeamEstimate> {
    let round = tracker.round_number?;
    let manual = overrides.enemy_team.as_ref();
    let local_side = current_local_side(tracker);
    let enemy_side = match (local_side, manual.and_then(|m| m.side())) {
        (Some(local), _) => local.opposite(),
        (None, Some(manual_side)) => manual_side,
        (None, None) => return None,
    };
    let local_side = local_side.unwrap_or(enemy_side.opposite());
    let behavior = model
        .enemy_behavior
        .clone()
        .unwrap_or_else(EnemyBehaviorCalibration::builtin);
    let mut estimator = EnemyEconomyEstimator::with_rules(
        EnemyEstimatorConfig {
            method: EnemyEstimatorMethod::ParticleFilter,
            particles: ENGINE_ENEMY_PARTICLES,
            seed: ENGINE_ENEMY_SEED,
            use_scoreboard_money: true,
            use_spectated_enemy: true,
            ..Default::default()
        },
        behavior,
        model.rules.clone(),
    );

    // Replay the current half from its reset round so cash/loadout rules stay
    // exact even when earlier snapshots are re-derived from raw payloads.
    let first_round = half_start_round(round).min(round);
    let mut ct_wins_in_half: u32 = 0;
    let mut t_wins_in_half: u32 = 0;
    let mut ct_loss_streak: u32 = 0;
    let mut t_loss_streak: u32 = 0;
    let mut last_estimate: Option<EnemyTeamEstimate> = None;

    for replay_round in first_round..=round {
        let is_current = replay_round == round;
        let local_side_round = local_side;
        let enemy_side_round = enemy_side;
        let score_enemy = Some(if enemy_side_round == Side::CT {
            ct_wins_in_half
        } else {
            t_wins_in_half
        });
        let score_local = Some(if enemy_side_round == Side::CT {
            t_wins_in_half
        } else {
            ct_wins_in_half
        });
        let enemy_loss_streak = Some(if enemy_side_round == Side::CT {
            ct_loss_streak
        } else {
            t_loss_streak
        });
        let local_loss_streak = Some(if enemy_side_round == Side::CT {
            t_loss_streak
        } else {
            ct_loss_streak
        });

        let mut roster: Vec<RosterEntry> = Vec::new();
        let mut spectated_enemy: Option<PlayerDirectObservation> = None;
        let local_player = if is_current {
            tracker
                .local_observation
                .as_ref()
                .map(local_observation_to_core)
        } else {
            None
        };
        if is_current {
            // Observer-mode allplayers identities/state (when available).
            for (sid, obs) in &tracker.allplayers {
                if obs.side == Some(enemy_side_round) {
                    roster.push(RosterEntry {
                        player_id: Some(sid.clone()),
                        name: obs.name.clone(),
                        side: Some(enemy_side_round),
                        observer_slot: obs.observer_slot,
                    });
                }
            }
            // Spectated GSI block may be an enemy depending on camera/team.
            if let Some(obs) = tracker.spectated_observation.as_ref() {
                if obs.side == Some(enemy_side_round) {
                    let key = obs.steam_id.clone().or_else(|| obs.name.clone());
                    if let Some(key) = key {
                        roster.push(RosterEntry {
                            player_id: Some(key.clone()),
                            name: obs.name.clone(),
                            side: Some(enemy_side_round),
                            observer_slot: obs.observer_slot,
                        });
                    }
                    spectated_enemy = Some(PlayerDirectObservation {
                        player_id: obs.steam_id.clone(),
                        name: obs.name.clone(),
                        side: Some(enemy_side_round),
                        money: obs.money,
                        equipment_value: obs.equipment_value,
                        weapons: obs.weapons.clone(),
                        alive: obs.alive,
                        source: Source::Gsi,
                    });
                }
            }
            // Manual enemy player keys serve as roster identities too.
            if let Some(manual) = manual {
                if let Some(players) = manual.players.as_ref() {
                    for (key, row) in players {
                        roster.push(RosterEntry {
                            player_id: Some(key.clone()),
                            name: row.name.clone().or_else(|| Some(key.clone())),
                            side: Some(enemy_side_round),
                            observer_slot: None,
                        });
                    }
                }
            }
            roster.sort_by(|a, b| {
                a.player_id
                    .clone()
                    .unwrap_or_default()
                    .cmp(&b.player_id.clone().unwrap_or_default())
            });
            roster.dedup_by(|a, b| a.player_id == b.player_id);
            roster.truncate(5);
        }

        let freeze = FreezeObservation {
            public: PublicRoundContext {
                round: replay_round,
                enemy_side: Some(enemy_side_round),
                local_side: Some(local_side_round),
                half_start: Some(model.rules.is_half_start(replay_round)),
                overtime: Some(replay_round >= 25),
                start_money: model.rules.start_money_for_round(replay_round),
                score_enemy,
                score_local,
                enemy_loss_streak,
                local_loss_streak,
                map: tracker.map_name.clone(),
                local_player,
            },
            roster,
            scoreboard_kda: Vec::new(),
            scoreboard_money: Vec::new(),
            spectated_enemy,
            manual: if is_current { manual.cloned() } else { None },
        };
        let estimate = estimator.predict_round(&freeze);
        if is_current {
            let mut estimate = estimate;
            if tracker.round_phase.as_deref() == Some("over") {
                if let Some(outcome) = current_outcome(tracker, round) {
                    let mut forecast_estimator = estimator.clone();
                    forecast_estimator.on_round_end(&outcome);
                    if let Some(forecast) = forecast_estimator.forecast_next_pre_buy() {
                        estimate.team_next_pre_buy_money = Some(forecast.team_next_pre_buy_money);
                    }
                }
            }
            last_estimate = Some(estimate);
        } else if let Some(outcome) = outcome_for_round(tracker, replay_round) {
            if let Some(winner) = outcome.winner {
                if winner == Side::CT {
                    ct_wins_in_half += 1;
                    ct_loss_streak = 0;
                    t_loss_streak = t_loss_streak.saturating_add(1);
                } else {
                    t_wins_in_half += 1;
                    t_loss_streak = 0;
                    ct_loss_streak = ct_loss_streak.saturating_add(1);
                }
            }
            estimator.on_round_end(&outcome);
        }
    }
    if let Some(estimate) = last_estimate.as_mut() {
        estimate
            .assumptions
            .push("engine adapter replays public outcomes from the current half reset; killfeed/scoreboard observations are not ingested in live GSI-only mode".to_string());
    }
    last_estimate
}

/// Fingerprint of tracker/model/override state relevant to the enemy estimate
/// (used for snapshot caching within a round).
pub fn enemy_estimate_fingerprint(
    tracker: &LiveTracker,
    overrides_raw: &serde_json::Value,
    model: &EconomyModel,
) -> u64 {
    let mut text = String::new();
    let _ = write!(
        text,
        "r={:?};ph={:?};w={:?};b={:?};p={:?};d={:?};sc={:?}/{:?};ls={:?}/{:?};map={:?};",
        tracker.round_number,
        tracker.round_phase,
        tracker.round_winner,
        tracker.bomb_state,
        tracker.current_round_planted,
        tracker.current_round_defused,
        tracker.score_ct,
        tracker.score_t,
        tracker.loss_streak_ct,
        tracker.loss_streak_t,
        tracker.map_name
    );
    if let Some(obs) = tracker.local_observation.as_ref() {
        let _ = write!(text, "loc={:?}:{:?};", obs.steam_id, obs.side);
    }
    if let Some(obs) = tracker.spectated_observation.as_ref() {
        let _ = write!(
            text,
            "spec={:?}:{:?}:{:?}:{:?}:{:?}:{};",
            obs.steam_id,
            obs.side,
            obs.money,
            obs.equipment_value,
            obs.alive,
            obs.weapons.join(",")
        );
    }
    for (sid, obs) in &tracker.allplayers {
        let _ = write!(
            text,
            "ap={sid}:{:?}:{:?}:{:?}:{:?}:{};",
            obs.side,
            obs.money,
            obs.equipment_value,
            obs.alive,
            obs.weapons.join(",")
        );
    }
    for (round, rec) in &tracker.recorded_rounds {
        let _ = write!(
            text,
            "rr={round}:{:?}:{:?}:{:?}:{:?};",
            rec.winner, rec.bomb_state, rec.planted, rec.defused
        );
    }
    for (round, winner) in &tracker.map_round_wins {
        let _ = write!(text, "mw={round}:{};", winner.as_str());
    }
    if let Ok(overrides) = serde_json::to_string(overrides_raw) {
        text.push_str(&overrides);
    }
    let _ = write!(
        text,
        "model={}:{:?}",
        model.source,
        model
            .enemy_behavior
            .as_ref()
            .map(|b| b.version.as_str())
            .unwrap_or("builtin")
    );
    hash_seed(&text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::LiveTracker;
    use gegenschlag_core::overrides::parse_overrides;
    use gegenschlag_core::provenance::Confidence;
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
    fn public_engine_estimate_is_honest_deterministic_and_unknown() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let estimate = estimate_enemy_economy(&tracker, &model, &overrides).expect("estimate");
        assert_eq!(estimate.round, 5);
        assert_eq!(estimate.enemy_side, Side::T);
        assert_eq!(estimate.ruleset_version, "cs2-2025.12");
        assert!(!estimate.estimator_version.is_empty());
        assert!(!estimate.calibration_version.is_empty());
        let pre = &estimate.team_pre_buy_money;
        assert!(pre.point.unwrap() >= 0);
        assert!(pre.low.unwrap() <= pre.point.unwrap());
        assert!(pre.point.unwrap() <= pre.high.unwrap());
        assert_eq!(pre.source, Source::Inferred);
        assert_eq!(estimate.team_buy_tag.source, Source::Inferred);
        assert!(estimate.evidence.sources.iter().any(|s| s == "public"));
        assert!(!estimate.unknowns.is_empty());
        assert!(estimate
            .assumptions
            .iter()
            .any(|a| a.contains("engine adapter replays public outcomes")));
        let again = estimate_enemy_economy(&tracker, &model, &overrides).unwrap();
        assert_eq!(estimate, again);
    }

    #[test]
    fn manual_enemy_overrides_win_with_provenance() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let raw = serde_json::json!({
            "enemyTeam": {
                "averageMoney": 4000,
                "equipmentValue": 3000,
                "buyTag": "force",
                "players": {"enemy-1": {"money": 500, "equipmentValue": 5100, "buyTag": "full"}}
            }
        });
        let overrides = parse_overrides(&raw).unwrap();
        let estimate = estimate_enemy_economy(&tracker, &model, &overrides).unwrap();
        assert_eq!(estimate.team_post_buy_money.point, Some(20_000));
        assert_eq!(estimate.team_post_buy_money.source, Source::Manual);
        assert_eq!(estimate.team_post_buy_money.confidence, Confidence::High);
        assert_eq!(estimate.team_equip_value.point, Some(15_000));
        assert_eq!(estimate.team_equip_value.source, Source::Manual);
        assert_eq!(
            estimate.team_buy_tag.point,
            gegenschlag_core::loadout::BuyTag::Force
        );
        assert_eq!(estimate.team_buy_tag.source, Source::Manual);
        let player = estimate
            .players
            .iter()
            .find(|p| p.player_id.as_deref() == Some("enemy-1"))
            .expect("manual player");
        assert_eq!(player.post_buy_money.point, Some(500));
        assert_eq!(player.equip_value.point, Some(5100));
        assert_eq!(
            player.buy_tag.point,
            gegenschlag_core::loadout::BuyTag::Full
        );
        assert!(estimate.evidence.sources.iter().any(|s| s == "manual"));
    }

    #[test]
    fn spectated_enemy_gsi_block_is_assimilated_as_direct_player_observation() {
        let mut tracker = fixture_tracker("live_player");
        tracker.spectated_observation = Some(PlayerObservation {
            steam_id: Some("76561198000000002".to_string()),
            name: Some("spectated_enemy".to_string()),
            side: Some(Side::T),
            alive: Some(true),
            money: Some(1234),
            equipment_value: Some(4321),
            weapons: vec!["weapon_ak47".to_string()],
            ..Default::default()
        });
        let model = EconomyModel::builtin();
        let overrides = parse_overrides(&serde_json::json!({})).unwrap();
        let estimate = estimate_enemy_economy(&tracker, &model, &overrides).unwrap();
        let player = estimate
            .players
            .iter()
            .find(|p| p.player_id.as_deref() == Some("76561198000000002"))
            .expect("spectated player estimate");
        assert_eq!(player.post_buy_money.point, Some(1234));
        assert_eq!(player.post_buy_money.source, Source::Gsi);
        assert_eq!(player.equip_value.point, Some(4321));
        assert_eq!(player.equip_value.source, Source::Gsi);
        assert!(estimate
            .evidence
            .sources
            .iter()
            .any(|s| s == "spectated_enemy"));
    }

    #[test]
    fn fingerprint_changes_with_round_and_overrides() {
        let tracker = fixture_tracker("live_player");
        let model = EconomyModel::builtin();
        let empty = serde_json::json!({});
        let base = enemy_estimate_fingerprint(&tracker, &empty, &model);
        assert_eq!(base, enemy_estimate_fingerprint(&tracker, &empty, &model));
        let manual = serde_json::json!({"enemyTeam": {"averageMoney": 3500}});
        assert_ne!(base, enemy_estimate_fingerprint(&tracker, &manual, &model));
        let mut other = tracker.clone();
        other.round_number = Some(6);
        assert_ne!(base, enemy_estimate_fingerprint(&other, &empty, &model));
    }
}
