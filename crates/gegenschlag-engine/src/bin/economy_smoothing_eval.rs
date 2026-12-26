//! Offline evaluation harness for post-match team-economy smoothing.
//!
//! Replays demo observables causally for round income (public outcomes +
//! perfect simulated killfeed) and constructs team smoothing inputs; then
//! evaluates prior-only, sparse-noisy-snapshot and dense-noisy-snapshot
//! post-match smoother variants against demo ground truth via `evaluate.mjs`.
//! No causal/live claim is made for the smoother outputs (they are explicitly
//! marked post_match/non-causal). Real demo-derived outputs stay gitignored.

use gegenschlag_core::economy_estimation::smoothing::{
    smooth_team_rounds, PlayerSmoothingRoundInput, SmoothingRoundInput, TeamSmoothingConfig,
};
use gegenschlag_core::enemy_economy::behavior::{
    hash_seed, mix_seed, round_bucket, EnemyBehaviorCalibration, Rng,
};
use gegenschlag_core::rules::{
    canonical_weapon_key, compute_round_income_with, LossBonusTracker, RoundEndReason,
    RoundIncomeInput, RuleTable, Side,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;

#[derive(Debug, Clone, Deserialize)]
struct Pov {
    steamid: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreboardMoneyRow {
    #[serde(default)]
    steamid: Option<String>,
    #[serde(default)]
    name: Option<String>,
    side: Option<Side>,
    money_post_buy: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KillRow {
    attacker: Option<String>,
    attacker_name: Option<String>,
    attacker_team: Option<Side>,
    victim: Option<String>,
    victim_name: Option<String>,
    victim_team: Option<Side>,
    weapon: Option<String>,
    #[serde(default)]
    teamkill: bool,
    #[serde(default)]
    suicide: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeRow {
    winner: Option<Side>,
    #[serde(default)]
    reason: Option<String>,
    planted: Option<bool>,
    defused: Option<bool>,
    exploded: Option<bool>,
    #[serde(default)]
    planter: Option<String>,
    #[serde(default)]
    defuser: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreboardKdaPlayer {
    steamid: Option<String>,
    name: Option<String>,
    side: Option<Side>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RoundEvents {
    #[serde(default)]
    kills: Vec<KillRow>,
    outcome: OutcomeRow,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObsRecord {
    demo: String,
    pov: Pov,
    round: u32,
    enemy_side: Side,
    #[serde(default)]
    scoreboard_kda_freeze: Vec<ScoreboardKdaPlayer>,
    #[serde(default)]
    scoreboard_money_freeze: Vec<ScoreboardMoneyRow>,
    round_events: RoundEvents,
}

fn side_key(side: Side) -> &'static str {
    match side {
        Side::CT => "CT",
        Side::T => "T",
    }
}

fn team_income_for_round(
    record: &ObsRecord,
    target_side: Side,
    tracker: &mut LossBonusTracker,
    rules: &RuleTable,
    behavior: &EnemyBehaviorCalibration,
) -> f64 {
    let outcome = &record.round_events.outcome;
    let Some(winner) = outcome.winner else {
        return 0.0;
    };
    let update = tracker.record_round_with(rules, record.round, winner);
    let planted = outcome.planted.unwrap_or(false);
    let defused = outcome.defused.unwrap_or(false);
    let exploded = outcome.exploded.unwrap_or(false);
    let objective = defused || exploded;
    let target_won = winner == target_side;

    let mut t_death_keys: BTreeSet<String> = BTreeSet::new();
    let mut kill_awards = 0.0;
    for (idx, kill) in record.round_events.kills.iter().enumerate() {
        let victim_key = kill
            .victim
            .clone()
            .or_else(|| kill.victim_name.clone())
            .unwrap_or_else(|| format!("unknown-victim-{idx}"));
        if kill.victim_team == Some(Side::T) {
            t_death_keys.insert(victim_key);
        }
        if kill.suicide {
            continue;
        }
        let attacker_present = kill.attacker.is_some() || kill.attacker_name.is_some();
        if !attacker_present || kill.attacker_team != Some(target_side) {
            continue;
        }
        let is_teamkill = kill.teamkill
            || (kill.attacker_team.is_some()
                && kill.victim_team.is_some()
                && kill.attacker_team == kill.victim_team);
        let award = if is_teamkill {
            rules.teamkill_penalty as f64
        } else if let Some(weapon) = kill.weapon.as_deref() {
            let value = rules.kill_award(weapon, false);
            if value == 0
                && !matches!(
                    canonical_weapon_key(weapon).as_str(),
                    "world" | "planted_c4" | "c4" | ""
                )
            {
                behavior.unknown_weapon_award_mean
            } else {
                value as f64
            }
        } else {
            behavior.unknown_weapon_award_mean
        };
        kill_awards += award;
    }
    let t_deaths = t_death_keys.len() as f64;
    let mut income = kill_awards;

    if target_won {
        income += if objective {
            rules.win_reward_objective as f64
        } else {
            rules.win_reward_elimination as f64
        } * 5.0;
    } else {
        let loss_paid = if target_side == Side::CT {
            update.ct_loss_paid
        } else {
            update.t_loss_paid
        }
        .unwrap_or_else(|| {
            if target_side == Side::CT {
                tracker.preview_loss_paid_with(rules, Side::CT, record.round)
            } else {
                tracker.preview_loss_paid_with(rules, Side::T, record.round)
            }
        });
        let timeout_zero = target_side == Side::T && winner == Side::CT && !planted && !objective;
        if timeout_zero {
            // Alive T players receive $0 round-end income; dead T players keep loss bonus.
            income += loss_paid as f64 * t_deaths;
        } else {
            income += loss_paid as f64 * 5.0;
            if target_side == Side::T && planted && defused {
                income += rules.t_defused_bonus as f64 * 5.0;
            }
        }
    }
    if target_side == Side::T && planted {
        income += rules.planter_bonus as f64;
    }
    if target_side == Side::CT {
        if target_won && defused {
            income += rules.defuser_bonus as f64;
        }
        income += rules.ct_team_kill_bonus_per_death as f64 * t_deaths * 5.0;
    }
    income
}

fn normalize_key(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

#[derive(Clone, Debug, PartialEq)]
struct PlayerRosterEntry {
    player_id: String,
    name: String,
}

fn target_player_roster(record: &ObsRecord, target_side: Side) -> Vec<PlayerRosterEntry> {
    let mut entries: BTreeMap<String, PlayerRosterEntry> = BTreeMap::new();
    for row in &record.scoreboard_kda_freeze {
        if row.side.is_some() && row.side != Some(target_side) {
            continue;
        }
        let id = row
            .steamid
            .clone()
            .or_else(|| row.name.clone())
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        entries
            .entry(normalize_key(&id))
            .or_insert(PlayerRosterEntry {
                player_id: row.steamid.clone().unwrap_or_default(),
                name: row.name.clone().unwrap_or_default(),
            });
    }
    for row in &record.scoreboard_money_freeze {
        if row.side.is_some() && row.side != Some(target_side) {
            continue;
        }
        let id = row
            .steamid
            .clone()
            .or_else(|| row.name.clone())
            .unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        entries
            .entry(normalize_key(&id))
            .or_insert(PlayerRosterEntry {
                player_id: row.steamid.clone().unwrap_or_default(),
                name: row.name.clone().unwrap_or_default(),
            });
    }
    let mut roster: Vec<PlayerRosterEntry> = entries.into_values().collect();
    roster.truncate(5);
    while roster.len() < 5 {
        let idx = roster.len();
        roster.push(PlayerRosterEntry {
            player_id: format!("anon-{idx}"),
            name: format!("Anonymous {idx}"),
        });
    }
    roster
}

fn player_incomes_for_round(
    record: &ObsRecord,
    target_side: Side,
    roster: &[PlayerRosterEntry],
    tracker: &mut LossBonusTracker,
    rules: &RuleTable,
    behavior: &EnemyBehaviorCalibration,
    anonymous_attribution: bool,
) -> (Vec<f64>, f64) {
    let outcome = &record.round_events.outcome;
    let Some(winner) = outcome.winner else {
        return (vec![0.0; roster.len()], 0.0);
    };
    let update = tracker.record_round_with(rules, record.round, winner);
    let planted = outcome.planted.unwrap_or(false);
    let defused = outcome.defused.unwrap_or(false);
    let exploded = outcome.exploded.unwrap_or(false);
    let reason = match outcome.reason.as_deref() {
        Some("bomb_exploded") => RoundEndReason::BombExploded,
        Some("bomb_defused") => RoundEndReason::BombDefused,
        Some("ct_killed") => RoundEndReason::CtKilled,
        Some("t_killed") => RoundEndReason::TKilled,
        Some("time_ran_out") => RoundEndReason::TimeRanOut,
        _ => {
            if defused {
                RoundEndReason::BombDefused
            } else if exploded {
                RoundEndReason::BombExploded
            } else {
                RoundEndReason::Unknown
            }
        }
    };
    let target_won = winner == target_side;

    let mut side_by_key: BTreeMap<String, Side> = BTreeMap::new();
    for row in &record.scoreboard_kda_freeze {
        if let Some(side) = row.side {
            if let Some(id) = &row.steamid {
                side_by_key.insert(normalize_key(id), side);
            }
            if let Some(name) = &row.name {
                side_by_key.insert(normalize_key(name), side);
            }
        }
    }
    for entry in roster {
        side_by_key.insert(normalize_key(&entry.player_id), target_side);
        if !entry.name.is_empty() {
            side_by_key.insert(normalize_key(&entry.name), target_side);
        }
    }

    let mut t_deaths: BTreeSet<String> = BTreeSet::new();
    let mut target_deaths: BTreeSet<String> = BTreeSet::new();
    let mut awards_by_key: BTreeMap<String, f64> = BTreeMap::new();
    for (idx, kill) in record.round_events.kills.iter().enumerate() {
        let victim_key = kill
            .victim
            .as_deref()
            .or(kill.victim_name.as_deref())
            .map(normalize_key)
            .unwrap_or_else(|| format!("unknown-victim-{idx}"));
        let victim_side = kill
            .victim_team
            .or_else(|| side_by_key.get(&victim_key).copied());
        if victim_side == Some(Side::T) {
            t_deaths.insert(victim_key.clone());
        }
        if victim_side == Some(target_side) {
            target_deaths.insert(victim_key.clone());
        }
        if kill.suicide {
            continue;
        }
        let attacker_present = kill.attacker.is_some() || kill.attacker_name.is_some();
        if !attacker_present {
            continue;
        }
        let attacker_key = kill
            .attacker
            .as_deref()
            .or(kill.attacker_name.as_deref())
            .map(normalize_key)
            .unwrap_or_default();
        let attacker_side = kill
            .attacker_team
            .or_else(|| side_by_key.get(&attacker_key).copied());
        if attacker_side != Some(target_side) {
            continue;
        }
        let is_teamkill = kill.teamkill
            || (kill.attacker_team.is_some()
                && kill.victim_team.is_some()
                && kill.attacker_team == kill.victim_team);
        let award = if is_teamkill {
            rules.teamkill_penalty as f64
        } else if let Some(weapon) = kill.weapon.as_deref() {
            let value = rules.kill_award(weapon, false);
            if value == 0
                && !matches!(
                    canonical_weapon_key(weapon).as_str(),
                    "world" | "planted_c4" | "c4" | ""
                )
            {
                behavior.unknown_weapon_award_mean
            } else {
                value as f64
            }
        } else {
            behavior.unknown_weapon_award_mean
        };
        *awards_by_key.entry(attacker_key).or_insert(0.0) += award;
    }

    let loss_paid = if target_won {
        0
    } else if target_side == Side::CT {
        update
            .ct_loss_paid
            .unwrap_or_else(|| tracker.preview_loss_paid_with(rules, Side::CT, record.round))
    } else {
        update
            .t_loss_paid
            .unwrap_or_else(|| tracker.preview_loss_paid_with(rules, Side::T, record.round))
    };
    let t_deaths_count = t_deaths.len() as u32;
    let planter_norm = outcome.planter.as_deref().map(normalize_key);
    let defuser_norm = outcome.defuser.as_deref().map(normalize_key);
    let mut planter_matched = false;
    let mut defuser_matched = false;
    let mut incomes: Vec<f64> = Vec::with_capacity(roster.len());
    for entry in roster {
        let id_norm = normalize_key(&entry.player_id);
        let name_norm = normalize_key(&entry.name);
        let key_matches = |candidate: &Option<String>| {
            candidate.as_ref().is_some_and(|candidate| {
                candidate == &id_norm || (!name_norm.is_empty() && candidate == &name_norm)
            })
        };
        let is_planter = target_side == Side::T && planted && key_matches(&planter_norm);
        let is_defuser =
            target_side == Side::CT && target_won && defused && key_matches(&defuser_norm);
        if is_planter {
            planter_matched = true;
        }
        if is_defuser {
            defuser_matched = true;
        }
        let dead = target_deaths.contains(&id_norm)
            || (!name_norm.is_empty() && target_deaths.contains(&name_norm));
        let kill_awards = awards_by_key
            .get(&id_norm)
            .or_else(|| {
                if name_norm.is_empty() {
                    None
                } else {
                    awards_by_key.get(&name_norm)
                }
            })
            .copied()
            .unwrap_or(0.0)
            .round() as i32;
        let input = RoundIncomeInput {
            side: target_side,
            alive: !dead,
            won: target_won,
            reason,
            planted,
            defused,
            is_defuser,
            is_planter,
            t_deaths: t_deaths_count,
            loss_bonus: loss_paid,
            kill_awards,
        };
        incomes.push(compute_round_income_with(&input, rules).total as f64);
    }
    // Missing attribution fallback: share the bonus equally across the team
    // only when the observed planter/defuser id is absent or unmatched.
    if target_side == Side::T && planted && !planter_matched {
        let share = rules.planter_bonus as f64 / roster.len().max(1) as f64;
        for income in &mut incomes {
            *income += share;
        }
    }
    if target_side == Side::CT && target_won && defused && !defuser_matched {
        let share = rules.defuser_bonus as f64 / roster.len().max(1) as f64;
        for income in &mut incomes {
            *income += share;
        }
    }
    let total: f64 = incomes.iter().sum();
    if anonymous_attribution {
        let each = total / roster.len().max(1) as f64;
        incomes.fill(each);
    }
    (incomes, total)
}

fn player_snapshot_truths(
    record: &ObsRecord,
    target_side: Side,
    roster: &[PlayerRosterEntry],
) -> Option<Vec<f64>> {
    if record.scoreboard_money_freeze.is_empty() {
        return None;
    }
    let mut by_key: BTreeMap<String, f64> = BTreeMap::new();
    for row in &record.scoreboard_money_freeze {
        if row.side.is_some() && row.side != Some(target_side) {
            continue;
        }
        let Some(money) = row.money_post_buy else {
            continue;
        };
        if let Some(id) = &row.steamid {
            by_key.insert(normalize_key(id), money as f64);
        }
        if let Some(name) = &row.name {
            by_key.insert(normalize_key(name), money as f64);
        }
    }
    let mut out = Vec::with_capacity(roster.len());
    for entry in roster {
        let id_norm = normalize_key(&entry.player_id);
        let name_norm = normalize_key(&entry.name);
        let value = by_key
            .get(&id_norm)
            .or_else(|| {
                if name_norm.is_empty() {
                    None
                } else {
                    by_key.get(&name_norm)
                }
            })
            .copied();
        out.push(value?);
    }
    Some(out)
}

fn team_snapshot_truth(record: &ObsRecord, target_side: Side) -> Option<f64> {
    let rows: Vec<i32> = record
        .scoreboard_money_freeze
        .iter()
        .filter(|row| row.side.is_none() || row.side == Some(target_side))
        .filter_map(|row| row.money_post_buy)
        .collect();
    if rows.is_empty() {
        return None;
    }
    Some(rows.iter().sum::<i32>() as f64)
}

fn noisy_snapshot_custom(
    truth: f64,
    sigma: f64,
    outlier_prob: f64,
    outlier_amount: f64,
    seed: u64,
) -> f64 {
    let mut rng = Rng::new(seed);
    let gross = rng.next_f64() < outlier_prob;
    let noise = rng.normal() * sigma
        + if gross {
            if rng.next_f64() < 0.5 {
                -outlier_amount
            } else {
                outlier_amount
            }
        } else {
            0.0
        };
    (truth + noise).max(0.0)
}

fn noisy_snapshot(truth: f64, sigma: f64, outlier_prob: f64, seed: u64) -> f64 {
    noisy_snapshot_custom(truth, sigma, outlier_prob, 1500.0, seed)
}

type CausalKey = (String, u32, String);
type CausalMap = BTreeMap<CausalKey, CausalPrior>;

#[derive(Clone, Debug)]
struct CausalPrior {
    pre_point: f64,
    pre_sigma: f64,
    post_point: f64,
    post_sigma: f64,
    spent_point: f64,
    spent_sigma: f64,
}

fn band_triplet(targets: &Value, key: &str) -> Option<(f64, f64, f64)> {
    let band = targets.get(key)?;
    let point = band.get("point")?.as_f64()?;
    let low = band.get("low").and_then(Value::as_f64).unwrap_or(point);
    let high = band.get("high").and_then(Value::as_f64).unwrap_or(point);
    if !point.is_finite() || !low.is_finite() || !high.is_finite() {
        return None;
    }
    Some((point, low.min(point), high.max(point)))
}

fn load_causal_predictions(
    path: &PathBuf,
) -> Result<BTreeMap<(String, u32, String), CausalPrior>, String> {
    const Z80: f64 = 1.2815515655446004;
    let file = File::open(path).map_err(|err| format!("open {}: {err}", path.display()))?;
    let mut map = BTreeMap::new();
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|err| format!("read {}: {err}", path.display()))?;
        if line.trim().is_empty() {
            continue;
        }
        let record: Value = serde_json::from_str(&line)
            .map_err(|err| format!("parse {}: {err}", path.display()))?;
        let demo = record
            .get("demo")
            .and_then(Value::as_str)
            .ok_or_else(|| "causal prediction missing demo".to_string())?;
        let round = record
            .get("round")
            .and_then(Value::as_u64)
            .ok_or_else(|| "causal prediction missing round".to_string())?
            as u32;
        let side = record
            .get("side")
            .and_then(Value::as_str)
            .ok_or_else(|| "causal prediction missing side".to_string())?
            .to_string();
        let targets = record
            .get("targets")
            .ok_or_else(|| "causal prediction missing targets".to_string())?;
        let Some((pre_point, pre_low, pre_high)) = band_triplet(targets, "team_pre_buy_money")
        else {
            continue;
        };
        let Some((post_point, post_low, post_high)) = band_triplet(targets, "team_post_buy_money")
        else {
            continue;
        };
        let Some((spent_point, spent_low, spent_high)) = band_triplet(targets, "team_spent") else {
            continue;
        };
        let prior = CausalPrior {
            pre_point,
            pre_sigma: (pre_high - pre_low) / (2.0 * Z80),
            post_point,
            post_sigma: (post_high - post_low) / (2.0 * Z80),
            spent_point,
            spent_sigma: (spent_high - spent_low) / (2.0 * Z80),
        };
        map.entry((demo.to_string(), round, side)).or_insert(prior);
    }
    Ok(map)
}

fn apply_prior_variant(
    input: &mut SmoothingRoundInput,
    prior: &CausalPrior,
    variant: &str,
    sigma_scale: f64,
    pre_sigma_floor: f64,
) {
    let scale = if sigma_scale.is_finite() && sigma_scale > 0.0 {
        sigma_scale
    } else {
        1.0
    };
    if variant.contains("ratio") {
        let pre_den = prior.pre_point.max(1.0);
        input.spend_ratio_mean = (prior.spent_point / pre_den).clamp(0.0, 1.0);
        input.spend_ratio_sigma = ((prior.spent_sigma * scale) / pre_den).clamp(0.05, 0.55);
    }
    if variant.contains("pre") {
        input.pre_buy_prior = Some(prior.pre_point.max(0.0));
        input.pre_buy_prior_sigma = (prior.pre_sigma * scale).max(pre_sigma_floor).max(1.0);
    }
    if variant.contains("post") {
        input.post_buy_prior = Some(prior.post_point.max(0.0));
        input.post_buy_prior_sigma = (prior.post_sigma * scale).max(pre_sigma_floor).max(1.0);
    }
}

fn apply_player_prior_variant(
    input: &mut SmoothingRoundInput,
    prior: &CausalPrior,
    variant: &str,
    sigma_scale: f64,
    pre_sigma_floor: f64,
) {
    apply_prior_variant(input, prior, variant, sigma_scale, pre_sigma_floor);
    if variant.contains("ratio") {
        let mean = input.spend_ratio_mean;
        let sigma = input.spend_ratio_sigma;
        for player in &mut input.players {
            player.spend_ratio_mean = mean;
            player.spend_ratio_sigma = sigma;
        }
    }
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    let mut map = BTreeMap::new();
    let mut i = 0;
    while i < raw_args.len() {
        let arg = &raw_args[i];
        if !arg.starts_with("--") {
            eprintln!("unexpected argument: {arg}");
            std::process::exit(2);
        }
        if arg == "--help" {
            println!("smoothing-eval [--observables file] [--out-dir dir] [--grid-step 250] [--noise-seed n] [--smoothing-interval-calibration true|false] [--causal-public file] [--causal-killfeed file] [--prior-variants ratio,pre,post,ratio_pre,ratio_post,pre_post,ratio_pre_post] [--causal-sigma-scale 1.0] [--team-scenarios true|false] [--player-scenarios true|false] [--player-particles 256] [--player-trajectories 256] [--player-observation-modes team,player] [--player-attribution observed|anonymous]");
            return;
        }
        let key = arg.trim_start_matches("--").to_string();
        let value = raw_args.get(i + 1).cloned().unwrap_or_default();
        map.insert(key, value);
        i += 2;
    }
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let observables_path = map
        .get("observables")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("eval/enemy-economy/observables.jsonl"));
    let out_dir = map
        .get("out-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("eval/economy-foundation/smoothing_predictions"));
    let grid_step: f64 = map
        .get("grid-step")
        .and_then(|v| v.parse().ok())
        .unwrap_or(250.0);
    let noise_seed: u64 = map
        .get("noise-seed")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0xC0FF_EE22);
    let sigma_scale: f64 = map
        .get("causal-sigma-scale")
        .and_then(|v| v.parse().ok())
        .unwrap_or(1.0);
    let pre_sigma_floor: f64 = map
        .get("causal-sigma-floor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(400.0);
    let team_scenarios = map
        .get("team-scenarios")
        .map(|value| value != "false")
        .unwrap_or(true);
    let player_scenarios = map
        .get("player-scenarios")
        .map(|value| value != "false")
        .unwrap_or(true);
    let player_particles: usize = map
        .get("player-particles")
        .and_then(|v| v.parse().ok())
        .unwrap_or(gegenschlag_core::economy_estimation::smoothing::DEFAULT_PLAYER_PARTICLES);
    let player_trajectories: usize = map
        .get("player-trajectories")
        .and_then(|v| v.parse().ok())
        .unwrap_or(gegenschlag_core::economy_estimation::smoothing::DEFAULT_PLAYER_TRAJECTORIES);
    let player_observation_modes: Vec<String> = map
        .get("player-observation-modes")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["team".to_string(), "player".to_string()]);
    for mode in &player_observation_modes {
        if mode != "team" && mode != "player" {
            eprintln!("unknown player observation mode '{mode}' (expected team or player)");
            std::process::exit(2);
        }
    }
    let player_attribution: String = map
        .get("player-attribution")
        .cloned()
        .unwrap_or_else(|| "observed".to_string());
    if player_attribution != "observed" && player_attribution != "anonymous" {
        eprintln!(
            "unknown player attribution '{player_attribution}' (expected observed or anonymous)"
        );
        std::process::exit(2);
    }
    let anonymous_player_attribution = player_attribution == "anonymous";
    let variants: Vec<String> = map
        .get("prior-variants")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["ratio_pre".to_string()]);
    for variant in &variants {
        let tokens: Vec<&str> = variant.split('_').collect();
        let allowed = ["ratio", "pre", "post"];
        if variant.is_empty()
            || !tokens.iter().all(|token| allowed.contains(token))
            || tokens.len() != tokens.iter().collect::<BTreeSet<_>>().len()
        {
            eprintln!(
                "unknown prior variant '{variant}' (tokens from ratio,pre,post combined with _)"
            );
            std::process::exit(2);
        }
    }
    let causal_sources: Vec<(&str, CausalMap)> = {
        let mut out = Vec::new();
        for (key, label) in [
            ("causal-public", "causal_public"),
            ("causal-killfeed", "causal_killfeed"),
        ] {
            if let Some(path) = map.get(key) {
                match load_causal_predictions(&PathBuf::from(path)) {
                    Ok(priors) => out.push((label, priors)),
                    Err(err) => {
                        eprintln!("causal prior error: {err}");
                        std::process::exit(2);
                    }
                }
            }
        }
        out
    };

    let file = File::open(&observables_path).unwrap_or_else(|err| {
        eprintln!("open {}: {err}", observables_path.display());
        std::process::exit(1);
    });
    let mut groups: BTreeMap<(String, String), Vec<ObsRecord>> = BTreeMap::new();
    for line in BufReader::new(file).lines() {
        let line = match line {
            Ok(line) => line,
            Err(err) => {
                eprintln!("read observables: {err}");
                std::process::exit(1);
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let record: ObsRecord = serde_json::from_str(&line).unwrap_or_else(|err| {
            eprintln!("parse observables line: {err}");
            std::process::exit(2);
        });
        groups
            .entry((record.demo.clone(), record.pov.steamid.clone()))
            .or_default()
            .push(record);
    }
    for records in groups.values_mut() {
        records.sort_by_key(|record| record.round);
    }
    if let Err(err) = std::fs::create_dir_all(&out_dir) {
        eprintln!("create {}: {err}", out_dir.display());
        std::process::exit(1);
    }

    let snapshot_modes = ["prior_only", "sparse_noisy", "dense_noisy"];
    #[derive(Clone)]
    struct ScenarioSpec {
        name: String,
        snapshot_mode: &'static str,
        source: Option<(String, usize)>,
        variant: Option<String>,
        player: bool,
        observation_mode: &'static str,
    }
    let mut scenario_specs: Vec<ScenarioSpec> = Vec::new();
    if team_scenarios {
        for snapshot_mode in snapshot_modes {
            scenario_specs.push(ScenarioSpec {
                name: snapshot_mode.to_string(),
                snapshot_mode,
                source: None,
                variant: None,
                player: false,
                observation_mode: "team",
            });
        }
        for (source_idx, (label, _)) in causal_sources.iter().enumerate() {
            for variant in &variants {
                for snapshot_mode in snapshot_modes {
                    scenario_specs.push(ScenarioSpec {
                        name: format!("{snapshot_mode}_{label}_{variant}"),
                        snapshot_mode,
                        source: Some((label.to_string(), source_idx)),
                        variant: Some(variant.clone()),
                        player: false,
                        observation_mode: "team",
                    });
                }
            }
        }
    }
    if player_scenarios {
        scenario_specs.push(ScenarioSpec {
            name: "player_prior_only".to_string(),
            snapshot_mode: "prior_only",
            source: None,
            variant: None,
            player: true,
            observation_mode: "none",
        });
        for obs_mode in &player_observation_modes {
            for snapshot_mode in ["sparse_noisy", "dense_noisy"] {
                scenario_specs.push(ScenarioSpec {
                    name: format!("player_{snapshot_mode}_{obs_mode}obs"),
                    snapshot_mode,
                    source: None,
                    variant: None,
                    player: true,
                    observation_mode: if obs_mode == "team" { "team" } else { "player" },
                });
            }
        }
        for (source_idx, (label, _)) in causal_sources.iter().enumerate() {
            for variant in &variants {
                scenario_specs.push(ScenarioSpec {
                    name: format!("player_prior_only_{label}_{variant}"),
                    snapshot_mode: "prior_only",
                    source: Some((label.to_string(), source_idx)),
                    variant: Some(variant.clone()),
                    player: true,
                    observation_mode: "none",
                });
                for snapshot_mode in ["sparse_noisy", "dense_noisy"] {
                    scenario_specs.push(ScenarioSpec {
                        name: format!("player_{snapshot_mode}_teamobs_{label}_{variant}"),
                        snapshot_mode,
                        source: Some((label.to_string(), source_idx)),
                        variant: Some(variant.clone()),
                        player: true,
                        observation_mode: "team",
                    });
                }
            }
        }
    }

    let rules = RuleTable::default();
    let behavior = EnemyBehaviorCalibration::builtin();
    let mut writers: BTreeMap<String, BufWriter<File>> = BTreeMap::new();
    for spec in &scenario_specs {
        let path = out_dir.join(format!("{}.jsonl", spec.name));
        let file = File::create(&path).unwrap_or_else(|err| {
            eprintln!("create {}: {err}", path.display());
            std::process::exit(1);
        });
        writers.insert(spec.name.clone(), BufWriter::new(file));
    }

    let use_interval_calibration = map
        .get("smoothing-interval-calibration")
        .map(|value| value != "false")
        .unwrap_or(true);
    let config = TeamSmoothingConfig {
        grid_step,
        use_interval_calibration,
        player_particles,
        player_trajectories,
        ..Default::default()
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    for ((_demo, _pov), records) in &groups {
        let mut tracker = LossBonusTracker::new();
        let mut player_tracker = LossBonusTracker::new();
        let mut base_inputs: Vec<SmoothingRoundInput> = Vec::new();
        let mut base_player_inputs: Vec<SmoothingRoundInput> = Vec::new();
        let mut snapshot_truths: Vec<Option<f64>> = Vec::new();
        let mut player_snapshot_truth_rows: Vec<Option<Vec<f64>>> = Vec::new();
        let mut roster_ref: Option<Vec<PlayerRosterEntry>> = None;
        for record in records {
            let target_side = record.enemy_side;
            let income =
                team_income_for_round(record, target_side, &mut tracker, &rules, &behavior);
            let bucket = round_bucket(record.round, rules.start_money_for_round(record.round));
            let stats = behavior.static_bucket(target_side, bucket);
            let (ratio_mean, ratio_sigma) = match stats {
                Some(stats) => {
                    let pre_mean = stats.pre_mean.max(1.0);
                    let mean = (stats.spent_mean / pre_mean).clamp(0.0, 1.0);
                    let sigma = (((stats.spent_p90 - stats.spent_p10).max(0.0) / 2.5632)
                        / pre_mean)
                        .clamp(0.08, 0.55);
                    (mean, sigma)
                }
                None => (0.65, 0.25),
            };
            let start_money = rules.start_money_for_round(record.round);
            let pre_reset = start_money.map(|start| start as f64 * 5.0);
            base_inputs.push(SmoothingRoundInput {
                round: record.round,
                team_income: income,
                income_sigma: 0.0,
                pre_reset,
                observed_post_buy: None,
                observation_sigma: 0.0,
                spend_ratio_mean: ratio_mean,
                spend_ratio_sigma: ratio_sigma,
                spend_sigma_floor: 250.0,
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
                players: Vec::new(),
            });
            snapshot_truths.push(team_snapshot_truth(record, target_side));

            let roster = target_player_roster(record, target_side);
            if let Some(previous) = &roster_ref {
                if previous.len() != roster.len()
                    || previous
                        .iter()
                        .zip(roster.iter())
                        .any(|(a, b)| a.player_id != b.player_id)
                {
                    eprintln!(
                        "player roster changed within group {} {} round {}",
                        record.demo, record.pov.steamid, record.round
                    );
                    std::process::exit(1);
                }
            } else {
                roster_ref = Some(roster.clone());
            }
            let (player_incomes, player_total_income) = player_incomes_for_round(
                record,
                target_side,
                &roster,
                &mut player_tracker,
                &rules,
                &behavior,
                anonymous_player_attribution,
            );
            let player_truths = player_snapshot_truths(record, target_side, &roster);
            player_snapshot_truth_rows.push(player_truths);
            let players: Vec<PlayerSmoothingRoundInput> = roster
                .iter()
                .zip(player_incomes)
                .map(|(entry, player_income)| PlayerSmoothingRoundInput {
                    player_id: if entry.player_id.is_empty() {
                        None
                    } else {
                        Some(entry.player_id.clone())
                    },
                    name: if entry.name.is_empty() {
                        None
                    } else {
                        Some(entry.name.clone())
                    },
                    income: player_income,
                    income_sigma: 0.0,
                    pre_reset: start_money.map(|start| start as f64),
                    observed_post_buy: None,
                    observation_sigma: 0.0,
                    spend_ratio_mean: ratio_mean,
                    spend_ratio_sigma: ratio_sigma,
                    spend_sigma_floor: 100.0,
                    pre_buy_prior: None,
                    pre_buy_prior_sigma: 0.0,
                    post_buy_prior: None,
                    post_buy_prior_sigma: 0.0,
                })
                .collect();
            base_player_inputs.push(SmoothingRoundInput {
                round: record.round,
                team_income: player_total_income,
                income_sigma: 0.0,
                pre_reset,
                observed_post_buy: None,
                observation_sigma: 0.0,
                spend_ratio_mean: ratio_mean,
                spend_ratio_sigma: ratio_sigma,
                spend_sigma_floor: 250.0,
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
                players,
            });
        }
        for spec in &scenario_specs {
            let mut inputs = if spec.player {
                base_player_inputs.clone()
            } else {
                base_inputs.clone()
            };
            if let Some((_, source_idx)) = &spec.source {
                let priors = &causal_sources[*source_idx].1;
                let variant = spec.variant.as_deref().unwrap_or("ratio_pre");
                for (idx, input) in inputs.iter_mut().enumerate() {
                    let record = &records[idx];
                    let key = (
                        record.demo.clone(),
                        record.round,
                        side_key(record.enemy_side).to_string(),
                    );
                    if let Some(prior) = priors.get(&key) {
                        if spec.player {
                            apply_player_prior_variant(
                                input,
                                prior,
                                variant,
                                sigma_scale,
                                pre_sigma_floor,
                            );
                        } else {
                            apply_prior_variant(
                                input,
                                prior,
                                variant,
                                sigma_scale,
                                pre_sigma_floor,
                            );
                        }
                    }
                }
            }
            if spec.snapshot_mode != "prior_only" && spec.observation_mode != "none" {
                for (idx, input) in inputs.iter_mut().enumerate() {
                    let round = input.round;
                    let observe = match spec.snapshot_mode {
                        "dense_noisy" => true,
                        "sparse_noisy" => round % 3 == 0,
                        _ => false,
                    };
                    if !observe {
                        continue;
                    }
                    if spec.player && spec.observation_mode == "player" {
                        if let Some(truths) = &player_snapshot_truth_rows[idx] {
                            for (player_index, player) in input.players.iter_mut().enumerate() {
                                let truth = truths.get(player_index).copied().unwrap_or(0.0);
                                let seed = mix_seed(
                                    noise_seed,
                                    hash_seed(&format!(
                                        "playerobs|{}|{}|{}|{}|{}",
                                        records[0].demo,
                                        records[0].pov.steamid,
                                        round,
                                        spec.snapshot_mode,
                                        player_index
                                    )),
                                );
                                player.observed_post_buy =
                                    Some(noisy_snapshot_custom(truth, 250.0, 0.04, 600.0, seed));
                                player.observation_sigma = 250.0;
                            }
                        }
                    } else if let Some(truth) = snapshot_truths[idx] {
                        let seed = mix_seed(
                            noise_seed,
                            hash_seed(&format!(
                                "{}|{}|{}|{}|{}",
                                records[0].demo,
                                records[0].pov.steamid,
                                round,
                                spec.snapshot_mode,
                                if spec.player {
                                    "player_teamobs"
                                } else {
                                    "team"
                                }
                            )),
                        );
                        input.observed_post_buy = Some(noisy_snapshot(truth, 450.0, 0.04, seed));
                        input.observation_sigma = 450.0;
                    }
                }
            }
            let smoothed = match smooth_team_rounds(&inputs, &config) {
                Ok(rows) => rows,
                Err(err) => {
                    eprintln!(
                        "smoothing error for {} scenario {}: {err}",
                        records[0].demo, spec.name
                    );
                    std::process::exit(1);
                }
            };
            let writer = writers.get_mut(&spec.name).unwrap();
            for (idx, row) in smoothed.into_iter().enumerate() {
                let target_side = records
                    .get(idx)
                    .map(|r| r.enemy_side)
                    .unwrap_or(records[0].enemy_side);
                let mut targets = serde_json::Map::new();
                targets.insert("team_pre_buy_money".into(), band_json(&row.pre_buy_money));
                targets.insert("team_post_buy_money".into(), band_json(&row.post_buy_money));
                targets.insert("team_spent".into(), band_json(&row.spent));
                targets.insert("team_end_cash".into(), band_json(&row.end_cash));
                if !row.players.is_empty() {
                    let mut players = serde_json::Map::new();
                    for (player_index, player) in row.players.iter().enumerate() {
                        let key = player
                            .player_id
                            .clone()
                            .or_else(|| player.name.clone())
                            .unwrap_or_else(|| format!("player-{player_index}"));
                        players.insert(
                            key,
                            json!({
                                "pre_buy_money": band_json(&player.pre_buy_money),
                                "post_buy_money": band_json(&player.post_buy_money),
                                "spent": band_json(&player.spent),
                                "end_cash": band_json(&player.end_cash),
                            }),
                        );
                    }
                    targets.insert("players".into(), Value::Object(players));
                }
                let line = json!({
                    "demo": records[0].demo,
                    "round": row.round,
                    "side": side_key(target_side),
                    "phase": "post_match",
                    "targets": Value::Object(targets),
                    "evidence": [format!("postmatch_smoothing_{}", spec.name)],
                    "pov": records[0].pov.steamid,
                    "method": row.method,
                    "version": row.version,
                    "postMatch": true,
                    "causal": false,
                    "evidenceClass": row.evidence_class,
                    "statePrior": row.state_prior,
                    "exactPlayerCaps": row.exact_player_caps,
                    "teamIncome": row.team_income,
                    "playerMode": spec.player,
                    "playerAttribution": if spec.player { Some(player_attribution.clone()) } else { None },
                    "observationMode": spec.observation_mode,
                    "priorSource": spec.source.as_ref().map(|(label, _)| label.clone()).unwrap_or_else(|| "static_bucket".to_string()),
                    "priorVariant": spec.variant.clone(),
                });
                let _ = writeln!(writer, "{}", line);
                *counts.entry(spec.name.clone()).or_insert(0) += 1;
            }
        }
    }
    for writer in writers.values_mut() {
        let _ = writer.flush();
    }
    println!(
        "{}",
        json!({
            "outDir": out_dir.display().to_string(),
            "gridStep": grid_step,
            "scenarios": counts,
        })
    );
}

fn band_json(band: &gegenschlag_core::economy_estimation::smoothing::SmoothingBand) -> Value {
    json!({
        "point": band.point.round() as i64,
        "low": band.low.round() as i64,
        "high": band.high.round() as i64,
        "source": "inferred",
        "confidence": "low",
    })
}
