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
            println!("smoothing-eval [--observables file] [--out-dir dir] [--grid-step 250] [--noise-seed n] [--smoothing-interval-calibration true|false] [--causal-public file] [--causal-killfeed file] [--prior-variants ratio,pre,post,ratio_pre,ratio_post,pre_post,ratio_pre_post] [--causal-sigma-scale 1.0]");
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
    }
    let mut scenario_specs: Vec<ScenarioSpec> = Vec::new();
    for snapshot_mode in snapshot_modes {
        scenario_specs.push(ScenarioSpec {
            name: snapshot_mode.to_string(),
            snapshot_mode,
            source: None,
            variant: None,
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
                });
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
        ..Default::default()
    };
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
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
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
            });
            snapshot_truths.push(team_snapshot_truth(record, target_side));
        }
        for spec in &scenario_specs {
            let mut inputs = base_inputs.clone();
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
                        apply_prior_variant(input, prior, variant, sigma_scale, pre_sigma_floor);
                    }
                }
            }
            if spec.snapshot_mode != "prior_only" {
                for (idx, input) in inputs.iter_mut().enumerate() {
                    let round = input.round;
                    let observe = match spec.snapshot_mode {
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
                                    records[0].demo,
                                    records[0].pov.steamid,
                                    round,
                                    spec.snapshot_mode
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
                    "evidence": [format!("postmatch_smoothing_{}", spec.name)],
                    "pov": records[0].pov.steamid,
                    "method": row.method,
                    "version": row.version,
                    "postMatch": true,
                    "causal": false,
                    "evidenceClass": row.evidence_class,
                    "statePrior": row.state_prior,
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
