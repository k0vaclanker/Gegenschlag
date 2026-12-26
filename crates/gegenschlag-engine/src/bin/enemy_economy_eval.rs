//! Offline enemy-economy estimator evaluation harness.
//!
//! Replays `eval/enemy-economy/observables.jsonl` causally per (demo, POV),
//! emits prediction JSONL compatible with `scripts/enemy-economy/evaluate.mjs`
//! for several methods/evidence regimes and deterministic OCR noise models.
//! Real demo-derived artifacts stay under gitignored `eval/`.

use gegenschlag_core::economy_estimation::interval_calibration::IntervalRegime;
use gegenschlag_core::enemy_economy::behavior::{hash_seed, mix_seed, Rng};
use gegenschlag_core::enemy_economy::{
    seed_for_session, EnemyBehaviorCalibration, EnemyEconomyEstimator, EnemyEstimatorConfig,
    EnemyEstimatorMethod, EnemyTeamEstimate, FreezeObservation, KillEventObservation,
    LocalPlayerObservation, MatchStatsObservation, PublicRoundContext, RosterEntry,
    RoundOutcomeObservation, ScoreboardRowObservation,
};
use gegenschlag_core::rules::Side;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
struct Pov {
    steamid: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CtTInt {
    #[serde(rename = "CT", default)]
    ct: i32,
    #[serde(rename = "T", default)]
    t: i32,
}

impl CtTInt {
    fn get(&self, side: Side) -> i32 {
        match side {
            Side::CT => self.ct,
            Side::T => self.t,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MatchStatsRow {
    #[serde(default)]
    kills: i32,
    #[serde(default)]
    assists: i32,
    #[serde(default)]
    deaths: i32,
    #[serde(default)]
    headshots: i32,
    #[serde(default)]
    damage: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocalPlayerRow {
    steamid: Option<String>,
    name: Option<String>,
    side: Option<Side>,
    post_buy_money: Option<i32>,
    equip_value: Option<i32>,
    armor_value: Option<i32>,
    has_helmet: Option<bool>,
    has_defuser: Option<bool>,
    #[serde(default)]
    inventory: Vec<String>,
    #[serde(default)]
    match_stats_before: Option<MatchStatsRow>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PublicBefore {
    map: Option<String>,
    half_start: bool,
    overtime: bool,
    expected_start_money: Option<i32>,
    score_before: CtTInt,
    loss_streak_before: CtTInt,
    local_player: Option<LocalPlayerRow>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreboardKdaRow {
    steamid: Option<String>,
    name: Option<String>,
    side: Option<Side>,
    kills: Option<i32>,
    deaths: Option<i32>,
    assists: Option<i32>,
    headshots: Option<i32>,
    damage: Option<i32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ScoreboardMoneyRow {
    steamid: Option<String>,
    name: Option<String>,
    side: Option<Side>,
    money_post_buy: Option<i32>,
    equipment_value: Option<i32>,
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
    assister: Option<String>,
    assister_name: Option<String>,
    weapon: Option<String>,
    headshot: Option<bool>,
    teamkill: bool,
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
    local_side: Option<Side>,
    public_before: PublicBefore,
    #[serde(default)]
    scoreboard_kda_freeze: Vec<ScoreboardKdaRow>,
    #[serde(default)]
    scoreboard_money_freeze: Vec<ScoreboardMoneyRow>,
    round_events: RoundEvents,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MoneyMode {
    None,
    Oracle,
    Noisy,
    PartialNoisy,
}

#[derive(Clone, Debug)]
struct ModeConfig {
    name: &'static str,
    method: EnemyEstimatorMethod,
    roster: bool,
    kda: bool,
    kda_noise: bool,
    killfeed: bool,
    killfeed_noise: bool,
    money: MoneyMode,
    noise_multiplier: f64,
    equip_only: bool,
    sparse_money: bool,
    evidence: Vec<&'static str>,
}

impl ModeConfig {
    fn base(name: &'static str, method: EnemyEstimatorMethod) -> ModeConfig {
        ModeConfig {
            name,
            method,
            roster: false,
            kda: false,
            kda_noise: false,
            killfeed: false,
            killfeed_noise: false,
            money: MoneyMode::None,
            noise_multiplier: 1.0,
            equip_only: false,
            sparse_money: false,
            evidence: Vec::new(),
        }
    }

    fn particle(name: &'static str, evidence: Vec<&'static str>) -> ModeConfig {
        let mut mode = ModeConfig::base(name, EnemyEstimatorMethod::ParticleFilter);
        mode.evidence = evidence;
        mode
    }

    fn all() -> Vec<ModeConfig> {
        let mut killfeed = ModeConfig::particle("killfeed", vec!["public", "roster", "killfeed"]);
        killfeed.roster = true;
        killfeed.killfeed = true;

        let mut killfeed_noisy = killfeed.clone();
        killfeed_noisy.name = "killfeed_noisy";
        killfeed_noisy.killfeed_noise = true;
        killfeed_noisy.evidence = vec!["public", "roster", "killfeed_noisy"];

        let mut killfeed_heavy = killfeed_noisy.clone();
        killfeed_heavy.name = "killfeed_heavy_noise";
        killfeed_heavy.noise_multiplier = 2.5;
        killfeed_heavy.evidence = vec!["public", "roster", "killfeed_heavy_noise"];

        let mut scoreboard_kda =
            ModeConfig::particle("scoreboard_kda", vec!["public", "roster", "scoreboard_kda"]);
        scoreboard_kda.roster = true;
        scoreboard_kda.kda = true;

        let mut scoreboard_kda_noisy = scoreboard_kda.clone();
        scoreboard_kda_noisy.name = "scoreboard_kda_noisy";
        scoreboard_kda_noisy.kda_noise = true;
        scoreboard_kda_noisy.evidence = vec!["public", "roster", "scoreboard_kda_noisy"];

        let mut killfeed_scoreboard_kda = scoreboard_kda.clone();
        killfeed_scoreboard_kda.name = "killfeed_scoreboard_kda";
        killfeed_scoreboard_kda.killfeed = true;
        killfeed_scoreboard_kda.evidence = vec!["public", "roster", "killfeed", "scoreboard_kda"];

        let mut money_oracle = ModeConfig::particle(
            "scoreboard_money_oracle",
            vec!["public", "roster", "scoreboard_money_oracle"],
        );
        money_oracle.roster = true;
        money_oracle.money = MoneyMode::Oracle;

        let mut money_noisy = money_oracle.clone();
        money_noisy.name = "scoreboard_money_noisy";
        money_noisy.money = MoneyMode::Noisy;
        money_noisy.evidence = vec!["public", "roster", "scoreboard_money_noisy"];

        let mut money_heavy = money_noisy.clone();
        money_heavy.name = "scoreboard_money_heavy_noisy";
        money_heavy.noise_multiplier = 2.5;
        money_heavy.evidence = vec!["public", "roster", "scoreboard_money_heavy_noisy"];

        let mut money_partial = money_noisy.clone();
        money_partial.name = "scoreboard_money_partial_noisy";
        money_partial.money = MoneyMode::PartialNoisy;
        money_partial.evidence = vec!["public", "roster", "scoreboard_money_partial_noisy"];

        let mut money_sparse = money_noisy.clone();
        money_sparse.name = "scoreboard_money_sparse_noisy";
        money_sparse.sparse_money = true;
        money_sparse.evidence = vec!["public", "roster", "scoreboard_money_sparse_noisy"];

        let mut money_equip_only = money_noisy.clone();
        money_equip_only.name = "scoreboard_equip_only_noisy";
        money_equip_only.equip_only = true;
        money_equip_only.evidence = vec!["public", "roster", "scoreboard_equip_only_noisy"];

        let mut kf_money_oracle = money_oracle.clone();
        kf_money_oracle.name = "killfeed_scoreboard_money_oracle";
        kf_money_oracle.killfeed = true;
        kf_money_oracle.evidence = vec!["public", "roster", "killfeed", "scoreboard_money_oracle"];

        let mut kf_money_noisy = money_noisy.clone();
        kf_money_noisy.name = "killfeed_scoreboard_money_noisy";
        kf_money_noisy.killfeed = true;
        kf_money_noisy.evidence = vec!["public", "roster", "killfeed", "scoreboard_money_noisy"];

        let mut kf_noisy_money_noisy = killfeed_noisy.clone();
        kf_noisy_money_noisy.name = "killfeed_noisy_scoreboard_money_noisy";
        kf_noisy_money_noisy.money = MoneyMode::Noisy;
        kf_noisy_money_noisy.evidence = vec![
            "public",
            "roster",
            "killfeed_noisy",
            "scoreboard_money_noisy",
        ];

        let mut kda_money_noisy = scoreboard_kda.clone();
        kda_money_noisy.name = "scoreboard_kda_money_noisy";
        kda_money_noisy.money = MoneyMode::Noisy;
        kda_money_noisy.evidence = vec![
            "public",
            "roster",
            "scoreboard_kda",
            "scoreboard_money_noisy",
        ];

        let mut kf_kda_money_noisy = scoreboard_kda.clone();
        kf_kda_money_noisy.name = "killfeed_scoreboard_kda_money_noisy";
        kf_kda_money_noisy.killfeed = true;
        kf_kda_money_noisy.money = MoneyMode::Noisy;
        kf_kda_money_noisy.evidence = vec![
            "public",
            "roster",
            "killfeed",
            "scoreboard_kda",
            "scoreboard_money_noisy",
        ];

        vec![
            {
                let mut mode = ModeConfig::base("static_prior", EnemyEstimatorMethod::StaticPrior);
                mode.evidence = vec!["static_prior"];
                mode
            },
            {
                let mut mode =
                    ModeConfig::base("rule_intervals", EnemyEstimatorMethod::RuleIntervals);
                mode.evidence = vec!["public", "rule_intervals"];
                mode
            },
            ModeConfig::particle("public", vec!["public"]),
            killfeed,
            killfeed_noisy,
            killfeed_heavy,
            scoreboard_kda,
            scoreboard_kda_noisy,
            killfeed_scoreboard_kda,
            money_oracle,
            money_noisy,
            money_heavy,
            money_partial,
            money_sparse,
            money_equip_only,
            kf_money_oracle,
            kf_money_noisy,
            kf_noisy_money_noisy,
            kda_money_noisy,
            kf_kda_money_noisy,
        ]
    }

    fn find(name: &str) -> Option<ModeConfig> {
        ModeConfig::all().into_iter().find(|m| m.name == name)
    }
}

fn parse_args() -> BTreeMap<String, Vec<String>> {
    let mut args: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut iter = std::env::args().skip(1).peekable();
    while let Some(arg) = iter.next() {
        if arg == "--list-modes" {
            args.entry("list-modes".to_string())
                .or_default()
                .push("1".to_string());
            continue;
        }
        if let Some(key) = arg.strip_prefix("--") {
            if let Some(next) = iter.peek() {
                if !next.starts_with("--") {
                    let value = iter.next().unwrap();
                    args.entry(key.to_string()).or_default().push(value);
                    continue;
                }
            }
            args.entry(key.to_string())
                .or_default()
                .push("1".to_string());
        }
    }
    args
}

fn arg_one<'a>(args: &'a BTreeMap<String, Vec<String>>, key: &str) -> Option<&'a str> {
    args.get(key).and_then(|v| v.first()).map(|s| s.as_str())
}

fn side_key(side: Side) -> &'static str {
    match side {
        Side::CT => "CT",
        Side::T => "T",
    }
}

fn local_side_from(record: &ObsRecord) -> Side {
    record
        .local_side
        .or_else(|| {
            record
                .public_before
                .local_player
                .as_ref()
                .and_then(|p| p.side)
        })
        .unwrap_or(record.enemy_side.opposite())
}

fn build_roster(record: &ObsRecord, enemy_side: Side) -> Vec<RosterEntry> {
    let mut out: Vec<RosterEntry> = Vec::new();
    for row in record
        .scoreboard_kda_freeze
        .iter()
        .map(|r| RosterEntry {
            player_id: r.steamid.clone(),
            name: r.name.clone(),
            side: r.side,
            observer_slot: None,
        })
        .chain(record.scoreboard_money_freeze.iter().map(|r| RosterEntry {
            player_id: r.steamid.clone(),
            name: r.name.clone(),
            side: r.side,
            observer_slot: None,
        }))
    {
        if row.side.is_some() && row.side != Some(enemy_side) {
            continue;
        }
        if row.player_id.is_none() && row.name.is_none() {
            continue;
        }
        out.push(row);
    }
    out.sort_by(|a, b| {
        a.player_id
            .clone()
            .unwrap_or_default()
            .cmp(&b.player_id.clone().unwrap_or_default())
    });
    out.dedup_by(|a, b| a.player_id == b.player_id && a.name == b.name);
    out.truncate(5);
    out
}

fn build_public(record: &ObsRecord, enemy_side: Side, local_side: Side) -> PublicRoundContext {
    let pb = &record.public_before;
    let local_player = pb.local_player.as_ref().map(|lp| LocalPlayerObservation {
        steam_id: lp.steamid.clone(),
        name: lp.name.clone(),
        side: lp.side,
        post_buy_money: lp.post_buy_money,
        equip_value: lp.equip_value,
        armor: lp.armor_value,
        helmet: lp.has_helmet,
        defuse_kit: lp.has_defuser,
        weapons: lp.inventory.clone(),
        match_stats: lp
            .match_stats_before
            .as_ref()
            .map(|m| MatchStatsObservation {
                kills: m.kills,
                assists: m.assists,
                deaths: m.deaths,
                headshots: m.headshots,
                damage: m.damage,
            }),
    });
    PublicRoundContext {
        round: record.round,
        enemy_side: Some(enemy_side),
        local_side: Some(local_side),
        half_start: Some(pb.half_start),
        overtime: Some(pb.overtime),
        start_money: pb.expected_start_money,
        score_enemy: Some(pb.score_before.get(enemy_side).max(0) as u32),
        score_local: Some(pb.score_before.get(local_side).max(0) as u32),
        enemy_loss_streak: Some(pb.loss_streak_before.get(enemy_side).max(0) as u32),
        local_loss_streak: Some(pb.loss_streak_before.get(local_side).max(0) as u32),
        map: pb.map.clone(),
        local_player,
    }
}

fn noisy_kda_rows(
    record: &ObsRecord,
    mode: &ModeConfig,
    seed: u64,
    noise_scale: f64,
) -> Vec<ScoreboardRowObservation> {
    if record.scoreboard_kda_freeze.is_empty() {
        return Vec::new();
    }
    let mut rng = Rng::new(mix_seed(
        seed,
        hash_seed(&format!(
            "kda|{}|{}|{}",
            record.demo, record.pov.steamid, record.round
        )),
    ));
    let scale = (mode.noise_multiplier * noise_scale).max(0.0);
    let prob = |p: f64| (p * scale).clamp(0.0, 0.95);
    let mut rows = Vec::new();
    for row in &record.scoreboard_kda_freeze {
        if mode.kda_noise && rng.next_f64() < prob(0.05) {
            continue; // row occluded/dropped
        }
        let mut kills = row.kills;
        let mut deaths = row.deaths;
        if mode.kda_noise {
            if rng.next_f64() < prob(0.04) {
                kills = Some(kills.unwrap_or(0) + if rng.next_f64() < 0.5 { -1 } else { 1 });
            }
            if rng.next_f64() < prob(0.03) {
                deaths =
                    Some((deaths.unwrap_or(0) + if rng.next_f64() < 0.5 { -1 } else { 1 }).max(0));
            }
        }
        rows.push(ScoreboardRowObservation {
            player_id: row.steamid.clone(),
            name: row.name.clone(),
            side: row.side,
            kills,
            deaths,
            assists: row.assists,
            headshots: row.headshots,
            damage: row.damage,
            money: None,
            equipment_value: None,
            alive: None,
            confidence: Some(if mode.kda_noise { 0.85 } else { 1.0 }),
        });
    }
    rows
}

fn noisy_money_rows(
    record: &ObsRecord,
    enemy_side: Side,
    mode: &ModeConfig,
    seed: u64,
    noise_scale: f64,
) -> Vec<ScoreboardRowObservation> {
    if mode.money == MoneyMode::None || record.scoreboard_money_freeze.is_empty() {
        return Vec::new();
    }
    if mode.sparse_money && !record.round.is_multiple_of(3) {
        return Vec::new();
    }
    let mut rng = Rng::new(mix_seed(
        seed,
        hash_seed(&format!(
            "money|{}|{}|{}",
            record.demo, record.pov.steamid, record.round
        )),
    ));
    let scale = (mode.noise_multiplier * noise_scale).max(0.0);
    let prob = |p: f64| (p * scale).clamp(0.0, 0.95);
    let enemy_rows: Vec<&ScoreboardMoneyRow> = record
        .scoreboard_money_freeze
        .iter()
        .filter(|r| r.side.is_none() || r.side == Some(enemy_side))
        .collect();
    let mut selected: Vec<usize> = (0..enemy_rows.len()).collect();
    if mode.money == MoneyMode::PartialNoisy {
        // Keep a partial subset of 2-3 enemy rows.
        let keep = (2 + rng.below(2)).min(selected.len());
        for i in (1..selected.len()).rev() {
            let j = rng.below(i + 1);
            selected.swap(i, j);
        }
        selected.truncate(keep);
        selected.sort_unstable();
    }
    let mut out = Vec::new();
    for index in selected {
        let row = enemy_rows[index];
        if mode.money == MoneyMode::Noisy && rng.next_f64() < prob(0.20) {
            continue; // row occluded
        }
        if mode.money == MoneyMode::PartialNoisy && rng.next_f64() < prob(0.10) {
            continue;
        }
        let mut confidence = 0.9f32;
        let money = if mode.money == MoneyMode::Oracle {
            row.money_post_buy
        } else if !mode.equip_only && rng.next_f64() < (1.0 - prob(0.20)).max(0.05) {
            row.money_post_buy.map(|base| {
                let gross = rng.next_f64() < prob(0.04);
                if gross {
                    confidence = 0.3;
                }
                let noise = rng.normal() * 150.0
                    + if gross {
                        if rng.next_f64() < 0.5 {
                            -1200.0
                        } else {
                            1200.0
                        }
                    } else {
                        0.0
                    };
                (base as f64 + noise).max(0.0).round() as i32
            })
        } else {
            None
        };
        let equip = if mode.money == MoneyMode::Oracle {
            row.equipment_value
        } else if rng.next_f64() < (1.0 - prob(0.15)).max(0.05) {
            row.equipment_value.map(|base| {
                let gross = rng.next_f64() < prob(0.04);
                if gross {
                    confidence = 0.3;
                }
                let noise = rng.normal() * 200.0
                    + if gross {
                        if rng.next_f64() < 0.5 {
                            -1500.0
                        } else {
                            1500.0
                        }
                    } else {
                        0.0
                    };
                (base as f64 + noise).max(0.0).round() as i32
            })
        } else {
            None
        };
        out.push(ScoreboardRowObservation {
            player_id: row.steamid.clone(),
            name: row.name.clone(),
            side: row.side,
            kills: None,
            deaths: None,
            assists: None,
            headshots: None,
            damage: None,
            money,
            equipment_value: equip,
            alive: None,
            confidence: Some(if mode.money == MoneyMode::Oracle {
                1.0
            } else {
                confidence
            }),
        });
    }
    out
}

fn noisy_kills(
    record: &ObsRecord,
    mode: &ModeConfig,
    seed: u64,
    noise_scale: f64,
) -> Vec<KillEventObservation> {
    let scale = (mode.noise_multiplier * noise_scale).max(0.0);
    let prob = |p: f64| (p * scale).clamp(0.0, 0.95);
    let mut rng = Rng::new(mix_seed(
        seed,
        hash_seed(&format!(
            "kills|{}|{}|{}",
            record.demo, record.pov.steamid, record.round
        )),
    ));
    let all_players: Vec<(String, String, Option<Side>)> = record
        .scoreboard_kda_freeze
        .iter()
        .filter_map(|row| {
            Some((
                row.steamid.clone()?,
                row.name.clone().unwrap_or_default(),
                row.side,
            ))
        })
        .collect();
    let weapon_pool = [
        "ak47",
        "m4a1_silencer",
        "mp9",
        "mac10",
        "awp",
        "deagle",
        "nova",
        "knife",
        "hegrenade",
    ];
    let mut out = Vec::new();
    for kill in &record.round_events.kills {
        if mode.killfeed_noise && rng.next_f64() < prob(0.04) {
            continue;
        }
        let mut attacker_id = kill.attacker.clone();
        let mut attacker_name = kill.attacker_name.clone();
        let mut attacker_side = kill.attacker_team;
        let mut victim_id = kill.victim.clone();
        let mut victim_name = kill.victim_name.clone();
        let mut victim_side = kill.victim_team;
        let mut weapon = kill.weapon.clone();
        let mut headshot = kill.headshot;
        let mut teamkill = kill.teamkill;
        if mode.killfeed_noise {
            if !all_players.is_empty() && rng.next_f64() < prob(0.02) {
                let pick = &all_players[rng.below(all_players.len())];
                attacker_id = Some(pick.0.clone());
                attacker_name = Some(pick.1.clone());
                attacker_side = pick.2;
            }
            if !all_players.is_empty() && rng.next_f64() < prob(0.02) {
                let pick = &all_players[rng.below(all_players.len())];
                victim_id = Some(pick.0.clone());
                victim_name = Some(pick.1.clone());
                victim_side = pick.2;
            }
            if rng.next_f64() < prob(0.08) {
                weapon = Some(weapon_pool[rng.below(weapon_pool.len())].to_string());
            } else if rng.next_f64() < prob(0.03) {
                weapon = None;
            }
            if rng.next_f64() < prob(0.05) {
                headshot = Some(!headshot.unwrap_or(false));
            }
            teamkill = teamkill
                || (attacker_side.is_some()
                    && victim_side.is_some()
                    && attacker_side == victim_side
                    && attacker_id != victim_id);
        } else {
            teamkill = teamkill
                || (attacker_side.is_some()
                    && victim_side.is_some()
                    && attacker_side == victim_side
                    && attacker_id != victim_id);
        }
        let emit = |out: &mut Vec<KillEventObservation>| {
            out.push(KillEventObservation {
                attacker_id: attacker_id.clone(),
                attacker_name: attacker_name.clone(),
                attacker_side,
                victim_id: victim_id.clone(),
                victim_name: victim_name.clone(),
                victim_side,
                assister_id: kill.assister.clone(),
                assister_name: kill.assister_name.clone(),
                weapon: weapon.clone(),
                headshot,
                teamkill: Some(teamkill),
                suicide: Some(kill.suicide),
                confidence: Some(if mode.killfeed_noise { 0.85 } else { 1.0 }),
            });
        };
        emit(&mut out);
        if mode.killfeed_noise && rng.next_f64() < prob(0.03) {
            emit(&mut out); // duplicate row
        }
    }
    // If local match stats are available we leave them to the estimator.
    out
}

fn money_json(estimate: &gegenschlag_core::enemy_economy::MoneyEstimate) -> Value {
    serde_json::to_value(estimate).unwrap_or_else(|_| json!({}))
}

fn estimate_to_targets(
    estimate: &EnemyTeamEstimate,
    forecast: Option<&gegenschlag_core::enemy_economy::EnemyNextRoundForecast>,
) -> Value {
    let mut targets = serde_json::Map::new();
    targets.insert(
        "team_pre_buy_money".to_string(),
        money_json(&estimate.team_pre_buy_money),
    );
    targets.insert(
        "team_post_buy_money".to_string(),
        money_json(&estimate.team_post_buy_money),
    );
    targets.insert("team_spent".to_string(), money_json(&estimate.team_spent));
    targets.insert(
        "team_equip_value".to_string(),
        money_json(&estimate.team_equip_value),
    );
    if let Some(forecast) = forecast {
        targets.insert(
            "team_next_pre_buy_money".to_string(),
            money_json(&forecast.team_next_pre_buy_money),
        );
    }
    targets.insert(
        "team_buy_tag".to_string(),
        serde_json::to_value(&estimate.team_buy_tag).unwrap_or_else(|_| json!({})),
    );
    if !estimate.players.is_empty() {
        let mut players = serde_json::Map::new();
        for player in &estimate.players {
            let key = player
                .player_id
                .clone()
                .or_else(|| player.name.clone())
                .unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            players.insert(
                key,
                json!({
                    "pre_buy_money": money_json(&player.pre_buy_money),
                    "post_buy_money": money_json(&player.post_buy_money),
                    "spent": money_json(&player.spent),
                    "equip_value": money_json(&player.equip_value),
                    "buy_tag": serde_json::to_value(&player.buy_tag).unwrap_or_else(|_| json!({})),
                }),
            );
        }
        targets.insert("players".to_string(), Value::Object(players));
    }
    Value::Object(targets)
}

fn load_calibration(
    lodo_dir: Option<&Path>,
    calibration_path: Option<&Path>,
) -> Result<BTreeMap<String, EnemyBehaviorCalibration>, String> {
    let mut map = BTreeMap::new();
    if let Some(dir) = lodo_dir {
        for entry in std::fs::read_dir(dir).map_err(|e| format!("read lodo dir: {e}"))? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(slug) = name
                .strip_prefix("fold-")
                .and_then(|s| s.strip_suffix(".json"))
            {
                let text = std::fs::read_to_string(entry.path()).map_err(|e| e.to_string())?;
                let behavior = EnemyBehaviorCalibration::from_json_str(&text)?;
                map.insert(slug.to_string(), behavior);
            }
        }
        return Ok(map);
    }
    if let Some(path) = calibration_path {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        let behavior = EnemyBehaviorCalibration::from_json_str(&text)?;
        map.insert("*".to_string(), behavior);
    }
    Ok(map)
}

fn main() {
    let args = parse_args();
    if args.contains_key("list-modes") || args.contains_key("help") {
        println!("modes:");
        for mode in ModeConfig::all() {
            println!("  {}", mode.name);
        }
        return;
    }
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let observables_path = arg_one(&args, "observables")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("eval/enemy-economy/observables.jsonl"));
    let out_dir = arg_one(&args, "out-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| repo_root.join("eval/enemy-economy/predictions_rust"));
    let modes_arg = arg_one(&args, "modes").unwrap_or("static_prior,public,killfeed,scoreboard_kda,scoreboard_money_oracle,killfeed_scoreboard_money_oracle");
    let mode_names: Vec<String> = if modes_arg == "all" {
        ModeConfig::all()
            .into_iter()
            .map(|m| m.name.to_string())
            .collect()
    } else {
        modes_arg
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    };
    let particles: usize = arg_one(&args, "particles")
        .and_then(|s| s.parse().ok())
        .unwrap_or(512);
    let seed: u64 = arg_one(&args, "seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x4745_4745_4e53_4348);
    let inflation: Option<f64> = arg_one(&args, "inflation").and_then(|s| s.parse().ok());
    let noise_seed: u64 = arg_one(&args, "noise-seed")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0xC0FF_EE12);
    let noise_scale: f64 = arg_one(&args, "noise-scale")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1.0);
    let lodo_dir = arg_one(&args, "lodo-calibration-dir").map(PathBuf::from);
    let calibration_path = arg_one(&args, "calibration").map(PathBuf::from);
    let no_interval_calibration = args.contains_key("no-interval-calibration");
    let calibrations = match load_calibration(lodo_dir.as_deref(), calibration_path.as_deref()) {
        Ok(map) => map,
        Err(err) => {
            eprintln!("calibration error: {err}");
            std::process::exit(2);
        }
    };

    let file = File::open(&observables_path).unwrap_or_else(|e| {
        eprintln!("open {}: {e}", observables_path.display());
        std::process::exit(1);
    });
    let reader = BufReader::new(file);
    let mut groups: BTreeMap<(String, String), Vec<ObsRecord>> = BTreeMap::new();
    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(err) => {
                eprintln!("read error: {err}");
                break;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<ObsRecord>(trimmed) {
            Ok(record) => {
                let key = (record.demo.clone(), record.pov.steamid.clone());
                groups.entry(key).or_default().push(record);
            }
            Err(err) => eprintln!("skipping invalid observables line: {err}"),
        }
    }
    for records in groups.values_mut() {
        records.sort_by_key(|r| r.round);
    }
    if let Err(err) = std::fs::create_dir_all(&out_dir) {
        eprintln!("create {}: {err}", out_dir.display());
        std::process::exit(1);
    }

    for mode_name in &mode_names {
        let Some(mode) = ModeConfig::find(mode_name) else {
            eprintln!("unknown mode: {mode_name}");
            std::process::exit(2);
        };
        let out_path = out_dir.join(format!("{}.jsonl", mode.name));
        let out_file = File::create(&out_path).unwrap_or_else(|e| {
            eprintln!("create {}: {e}", out_path.display());
            std::process::exit(1);
        });
        let mut writer = BufWriter::new(out_file);
        let mut written = 0usize;
        for ((demo, pov), records) in &groups {
            let behavior = calibrations
                .get(demo)
                .or_else(|| calibrations.get("*"))
                .cloned()
                .unwrap_or_else(EnemyBehaviorCalibration::builtin);
            let mut estimator = match mode.method {
                EnemyEstimatorMethod::StaticPrior | EnemyEstimatorMethod::RuleIntervals => {
                    EnemyEconomyEstimator::new(
                        EnemyEstimatorConfig {
                            method: mode.method,
                            particles,
                            seed: mix_seed(seed, seed_for_session(demo, pov, mode.name)),
                            interval_inflation: inflation,
                            use_scoreboard_money: false,
                            use_spectated_enemy: false,
                            use_interval_calibration: !no_interval_calibration,
                            ..Default::default()
                        },
                        behavior.clone(),
                    )
                }
                EnemyEstimatorMethod::ParticleFilter => {
                    let (money_sigma, equip_sigma) = match mode.money {
                        MoneyMode::Oracle => (Some(0.0), Some(0.0)),
                        _ => (None, None),
                    };
                    EnemyEconomyEstimator::new(
                        EnemyEstimatorConfig {
                            method: EnemyEstimatorMethod::ParticleFilter,
                            particles,
                            seed: mix_seed(seed, seed_for_session(demo, pov, mode.name)),
                            interval_inflation: inflation,
                            scoreboard_money_sigma: money_sigma,
                            scoreboard_equip_sigma: equip_sigma,
                            use_scoreboard_money: mode.money != MoneyMode::None,
                            use_spectated_enemy: false,
                            use_interval_calibration: !no_interval_calibration,
                            ..Default::default()
                        },
                        behavior.clone(),
                    )
                }
            };
            let mut rule_interval = if mode.method == EnemyEstimatorMethod::RuleIntervals {
                Some(gegenschlag_core::enemy_economy::RuleIntervalEstimator::new(
                    behavior.clone(),
                    gegenschlag_core::rules::RuleTable::default(),
                ))
            } else {
                None
            };
            for record in records {
                let local_side = local_side_from(record);
                let enemy_side = record.enemy_side;
                let roster = if mode.roster {
                    build_roster(record, enemy_side)
                } else {
                    Vec::new()
                };
                let freeze = FreezeObservation {
                    public: build_public(record, enemy_side, local_side),
                    roster,
                    scoreboard_kda: if mode.kda {
                        noisy_kda_rows(record, &mode, noise_seed, noise_scale)
                    } else {
                        Vec::new()
                    },
                    scoreboard_money: noisy_money_rows(
                        record,
                        enemy_side,
                        &mode,
                        noise_seed,
                        noise_scale,
                    ),
                    spectated_enemy: None,
                    manual: None,
                };
                let (estimate, forecast) = match mode.method {
                    EnemyEstimatorMethod::StaticPrior => {
                        (estimator.predict_static_prior(&freeze), None)
                    }
                    EnemyEstimatorMethod::RuleIntervals => {
                        let estimator_ref = rule_interval.as_mut().unwrap();
                        let est = estimator_ref.predict_round(&freeze);
                        let outcome = RoundOutcomeObservation {
                            round: record.round,
                            winner: record.round_events.outcome.winner,
                            planted: record.round_events.outcome.planted,
                            defused: record.round_events.outcome.defused,
                            exploded: record.round_events.outcome.exploded,
                            kills: Vec::new(),
                            planter_id: None,
                            defuser_id: None,
                            end_scoreboard_kda: Vec::new(),
                        };
                        estimator_ref.on_round_end(&outcome);
                        let forecast = estimator_ref.forecast_next_pre_buy();
                        (est, forecast)
                    }
                    EnemyEstimatorMethod::ParticleFilter => {
                        let est = estimator.predict_round(&freeze);
                        let outcome = RoundOutcomeObservation {
                            round: record.round,
                            winner: record.round_events.outcome.winner,
                            planted: record.round_events.outcome.planted,
                            defused: record.round_events.outcome.defused,
                            exploded: record.round_events.outcome.exploded,
                            kills: if mode.killfeed {
                                noisy_kills(record, &mode, noise_seed, noise_scale)
                            } else {
                                Vec::new()
                            },
                            planter_id: None,
                            defuser_id: None,
                            end_scoreboard_kda: Vec::new(),
                        };
                        estimator.on_round_end(&outcome);
                        let forecast = estimator.forecast_next_pre_buy();
                        (est, forecast)
                    }
                };
                let regime = if mode.method == EnemyEstimatorMethod::ParticleFilter {
                    estimator.last_interval_regime()
                } else {
                    IntervalRegime::from_enemy_observation(&freeze, &estimate.evidence.sources)
                };
                let line = json!({
                    "demo": record.demo,
                    "round": record.round,
                    "side": side_key(enemy_side),
                    "phase": "freeze_end",
                    "targets": estimate_to_targets(&estimate, forecast.as_ref()),
                    "evidence": mode.evidence,
                    "intervalRegime": regime.as_str(),
                    "pov": record.pov.steamid,
                });
                if writeln!(writer, "{}", line).is_err() {
                    eprintln!("write error");
                    std::process::exit(1);
                }
                written += 1;
            }
        }
        let _ = writer.flush();
        println!(
            "{}",
            json!({ "mode": mode.name, "out": out_path.display().to_string(), "predictions": written })
        );
    }
}
