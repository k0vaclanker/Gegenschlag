//! Offline evaluation harness for post-match team-economy smoothing.
//!
//! Replays demo observables causally for round income (public outcomes +
//! perfect simulated killfeed) and constructs team smoothing inputs; then
//! evaluates prior-only, sparse-noisy-snapshot and dense-noisy-snapshot
//! post-match smoother variants against demo ground truth via `evaluate.mjs`.
//! No causal/live claim is made for the smoother outputs (they are explicitly
//! marked post_match/non-causal). Real demo-derived outputs stay gitignored.

use gegenschlag_core::economy_estimation::smoothing::{
    smooth_team_rounds, SmoothingRoundInput, TeamSmoothingConfig,
};
use gegenschlag_core::enemy_economy::behavior::{
    hash_seed, mix_seed, round_bucket, EnemyBehaviorCalibration, Rng,
};
use gegenschlag_core::rules::{canonical_weapon_key, LossBonusTracker, RuleTable, Side};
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
    planted: Option<bool>,
    defused: Option<bool>,
    exploded: Option<bool>,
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

fn noisy_snapshot(truth: f64, sigma: f64, outlier_prob: f64, seed: u64) -> f64 {
    let mut rng = Rng::new(seed);
    let gross = rng.next_f64() < outlier_prob;
    let noise = rng.normal() * sigma
        + if gross {
            if rng.next_f64() < 0.5 {
                -1500.0
            } else {
                1500.0
            }
        } else {
            0.0
        };
    (truth + noise).max(0.0)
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
            println!("smoothing-eval [--observables file] [--out-dir dir] [--grid-step 250] [--noise-seed n]");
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

    let rules = RuleTable::default();
    let behavior = EnemyBehaviorCalibration::builtin();
    let scenarios = ["prior_only", "sparse_noisy", "dense_noisy"];
    let mut writers: BTreeMap<&str, BufWriter<File>> = BTreeMap::new();
    for scenario in scenarios {
        let path = out_dir.join(format!("{scenario}.jsonl"));
        let file = File::create(&path).unwrap_or_else(|err| {
            eprintln!("create {}: {err}", path.display());
            std::process::exit(1);
        });
        writers.insert(scenario, BufWriter::new(file));
    }

    let config = TeamSmoothingConfig {
        grid_step,
        ..Default::default()
    };
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for ((_demo, _pov), records) in &groups {
        let mut tracker = LossBonusTracker::new();
        let mut base_inputs: Vec<SmoothingRoundInput> = Vec::new();
        let mut snapshot_truths: Vec<Option<f64>> = Vec::new();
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
            let pre_reset = rules
                .start_money_for_round(record.round)
                .map(|start| start as f64 * 5.0);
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
            });
            snapshot_truths.push(team_snapshot_truth(record, target_side));
        }
        for scenario in scenarios {
            let mut inputs = base_inputs.clone();
            if scenario != "prior_only" {
                for (idx, input) in inputs.iter_mut().enumerate() {
                    let round = input.round;
                    let observe = match scenario {
                        "dense_noisy" => true,
                        "sparse_noisy" => round % 3 == 0,
                        _ => false,
                    };
                    if observe {
                        if let Some(truth) = snapshot_truths[idx] {
                            let seed = mix_seed(
                                noise_seed,
                                hash_seed(&format!(
                                    "{}|{}|{}|{}",
                                    records[0].demo, records[0].pov.steamid, round, scenario
                                )),
                            );
                            input.observed_post_buy =
                                Some(noisy_snapshot(truth, 450.0, 0.04, seed));
                            input.observation_sigma = 450.0;
                        }
                    }
                }
            }
            let smoothed = match smooth_team_rounds(&inputs, &config) {
                Ok(rows) => rows,
                Err(err) => {
                    eprintln!("smoothing error for {}: {err}", records[0].demo);
                    std::process::exit(1);
                }
            };
            let writer = writers.get_mut(scenario).unwrap();
            for (idx, row) in smoothed.into_iter().enumerate() {
                let target_side = records
                    .get(idx)
                    .map(|r| r.enemy_side)
                    .unwrap_or(records[0].enemy_side);
                let line = json!({
                    "demo": records[0].demo,
                    "round": row.round,
                    "side": side_key(target_side),
                    "phase": "post_match",
                    "targets": {
                        "team_pre_buy_money": band_json(&row.pre_buy_money),
                        "team_post_buy_money": band_json(&row.post_buy_money),
                        "team_spent": band_json(&row.spent),
                    },
                    "evidence": [format!("postmatch_smoothing_{scenario}")],
                    "pov": records[0].pov.steamid,
                    "method": row.method,
                    "version": row.version,
                    "postMatch": true,
                    "causal": false,
                });
                let _ = writeln!(writer, "{}", line);
                *counts.entry(scenario).or_insert(0) += 1;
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
