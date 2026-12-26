//! Offline evaluator for the generic economy estimation/forecasting
//! foundation: replays demo-derived observables causally for BOTH teams across
//! several evidence regimes and candidate strategy arms, writing prediction
//! JSONL compatible with `scripts/enemy-economy/evaluate.mjs`.
//! Real demo-derived outputs stay under gitignored `eval/`.

use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::economy_estimation::estimates::{
    EconomyEstimate, EstimateBasis, NumericEstimate, METRIC_EQUIP_VALUE,
    METRIC_NEXT_ROUND_EQUIP_VALUE, METRIC_NEXT_ROUND_POST_BUY_MONEY,
    METRIC_NEXT_ROUND_PRE_BUY_MONEY, METRIC_NEXT_ROUND_SPENT, METRIC_POST_BUY_MONEY,
    METRIC_PRE_BUY_MONEY, METRIC_SPENT, TAG_PLAYER_BUY, TAG_TEAM_BUY,
};
use gegenschlag_core::economy_estimation::forecast::{
    EconomyForecast, ForecastBranch, ForecastOptions, ForecastRequest, ForecastScenario,
    RuleScenarioForecaster, MAX_FORECAST_HORIZON,
};
use gegenschlag_core::economy_estimation::interval_calibration::IntervalRegime;
use gegenschlag_core::economy_estimation::observations::{
    BombObservation, KillObservation, PlayerMatchStats, PlayerStateObservation,
    PublicContextObservation, RosterObservation, RoundObservationSnapshot, RoundOutcomeObservation,
    ScoreboardRowObservation, MOMENT_FREEZE_END,
};
use gegenschlag_core::economy_estimation::strategies::{
    EstimateOptions, EstimateRequest, StrategyContext, StrategyRegistry,
};
use gegenschlag_core::economy_estimation::subjects::{
    EconomyPerspective, EconomySubject, ResolvedSubject,
};
use gegenschlag_core::loadout::BuyTag;
use gegenschlag_core::overrides::ManualOverrides;
use gegenschlag_core::provenance::Source;
use gegenschlag_core::rules::Side;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;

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
    #[serde(default)]
    half_start: bool,
    #[serde(default)]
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
    #[serde(default)]
    teamkill: bool,
    #[serde(default)]
    suicide: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OutcomeRow {
    winner: Option<Side>,
    reason: Option<String>,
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

fn side_key(side: Side) -> &'static str {
    match side {
        Side::CT => "CT",
        Side::T => "T",
    }
}

fn public_for(record: &ObsRecord, local_side: Side) -> PublicContextObservation {
    let local_player = record.public_before.local_player.as_ref();
    PublicContextObservation {
        map_name: record.public_before.map.clone(),
        mode: Some("competitive".to_string()),
        phase: Some("freezetime".to_string()),
        local_side: Some(local_side),
        enemy_side: Some(record.enemy_side),
        score_ct: Some(record.public_before.score_before.get(Side::CT) as u32),
        score_t: Some(record.public_before.score_before.get(Side::T) as u32),
        loss_streak_ct: Some(record.public_before.loss_streak_before.get(Side::CT) as u32),
        loss_streak_t: Some(record.public_before.loss_streak_before.get(Side::T) as u32),
        half_start: Some(record.public_before.half_start),
        overtime: Some(record.public_before.overtime),
        start_money: record.public_before.expected_start_money,
        bomb_state: None,
        round_winner: None,
        local_player_id: local_player.and_then(|p| p.steamid.clone()),
        local_player_name: local_player.and_then(|p| p.name.clone()),
        source: Source::Gsi,
        confidence: 1.0,
    }
}

fn local_player_state(record: &ObsRecord, local_side: Side) -> Option<PlayerStateObservation> {
    let player = record.public_before.local_player.as_ref()?;
    Some(PlayerStateObservation {
        moment: Some(MOMENT_FREEZE_END.to_string()),
        player_id: player
            .steamid
            .clone()
            .or_else(|| Some(record.pov.steamid.clone())),
        name: player.name.clone(),
        side: player.side.or(Some(local_side)),
        observer_slot: None,
        alive: Some(true),
        health: None,
        armor: player.armor_value,
        helmet: player.has_helmet,
        defuse_kit: player.has_defuser,
        money: player.post_buy_money,
        equipment_value: player.equip_value,
        round_kills: None,
        round_headshot_kills: None,
        weapons: player.inventory.clone(),
        match_stats: player
            .match_stats_before
            .as_ref()
            .map(|stats| PlayerMatchStats {
                kills: stats.kills,
                assists: stats.assists,
                deaths: stats.deaths,
                headshots: stats.headshots,
                damage: stats.damage,
                mvps: None,
                score: None,
            }),
        pre_buy_money: None,
        spent: None,
        source: Source::Gsi,
        confidence: 1.0,
    })
}

fn outcome_for(record: &ObsRecord) -> RoundOutcomeObservation {
    let outcome = &record.round_events.outcome;
    RoundOutcomeObservation {
        winner: outcome.winner,
        reason: outcome.reason.clone(),
        planted: outcome.planted,
        defused: outcome.defused,
        exploded: outcome.exploded,
        planter_id: None,
        planter_name: None,
        defuser_id: None,
        defuser_name: None,
        source: Source::Gsi,
        confidence: 1.0,
    }
}

fn kills_for(record: &ObsRecord) -> Vec<KillObservation> {
    record
        .round_events
        .kills
        .iter()
        .map(|kill| KillObservation {
            attacker_id: kill.attacker.clone(),
            attacker_name: kill.attacker_name.clone(),
            attacker_side: kill.attacker_team,
            victim_id: kill.victim.clone(),
            victim_name: kill.victim_name.clone(),
            victim_side: kill.victim_team,
            assister_id: kill.assister.clone(),
            assister_name: kill.assister_name.clone(),
            weapon: kill.weapon.clone(),
            headshot: kill.headshot,
            teamkill: Some(kill.teamkill),
            suicide: Some(kill.suicide),
            source: Source::Vision,
            confidence: 1.0,
        })
        .collect()
}

fn build_frame(record: &ObsRecord, mode: &str) -> RoundObservationSnapshot {
    let local_side = record
        .local_side
        .unwrap_or_else(|| record.enemy_side.opposite());
    let mut frame = RoundObservationSnapshot {
        round: record.round,
        public: Some(public_for(record, local_side)),
        outcome: Some(outcome_for(record)),
        ..Default::default()
    };
    let include_killfeed = matches!(mode, "killfeed" | "all");
    let include_money = matches!(mode, "scoreboard_money_oracle" | "all");
    let include_kda = matches!(mode, "scoreboard_kda" | "all");
    let include_roster = include_killfeed || include_money || include_kda;
    if let Some(local) = local_player_state(record, local_side) {
        if let Some(side) = local.side {
            frame.roster.push(RosterObservation {
                player_id: local.player_id.clone(),
                name: local.name.clone(),
                side: Some(side),
                observer_slot: None,
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
        frame.players.push(local);
    }
    if include_roster {
        for row in &record.scoreboard_kda_freeze {
            frame.roster.push(RosterObservation {
                player_id: row.steamid.clone(),
                name: row.name.clone(),
                side: row.side,
                observer_slot: None,
                source: Source::Vision,
                confidence: 0.95,
            });
        }
    }
    if include_kda {
        for row in &record.scoreboard_kda_freeze {
            frame.scoreboard.push(ScoreboardRowObservation {
                moment: Some(MOMENT_FREEZE_END.to_string()),
                player_id: row.steamid.clone(),
                name: row.name.clone(),
                side: row.side,
                kills: row.kills,
                deaths: row.deaths,
                assists: row.assists,
                headshots: row.headshots,
                damage: row.damage,
                money: None,
                equipment_value: None,
                alive: None,
                weapons: Vec::new(),
                pre_buy_money: None,
                spent: None,
                source: Source::Vision,
                confidence: 0.95,
            });
        }
    }
    if include_killfeed {
        frame.kills = kills_for(record);
    }
    if include_money {
        for row in &record.scoreboard_money_freeze {
            frame.roster.push(RosterObservation {
                player_id: row.steamid.clone(),
                name: row.name.clone(),
                side: row.side,
                observer_slot: None,
                source: Source::Vision,
                confidence: 1.0,
            });
            frame.scoreboard.push(ScoreboardRowObservation {
                moment: Some(MOMENT_FREEZE_END.to_string()),
                player_id: row.steamid.clone(),
                name: row.name.clone(),
                side: row.side,
                kills: None,
                deaths: None,
                assists: None,
                headshots: None,
                damage: None,
                money: row.money_post_buy,
                equipment_value: row.equipment_value,
                alive: None,
                weapons: Vec::new(),
                pre_buy_money: None,
                spent: None,
                source: Source::Vision,
                confidence: 1.0,
            });
        }
    }
    // Public bomb outcome flags also provide bomb events for forecast/outcome.
    if let Some(outcome) = frame.outcome.as_ref() {
        if outcome.planted == Some(true) {
            frame.bomb_events.push(BombObservation {
                kind: gegenschlag_core::vision::BombEventKind::Planted,
                player_id: None,
                player_name: None,
                side: None,
                site: record_public_bomb_site(record),
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
        if outcome.defused == Some(true) {
            frame.bomb_events.push(BombObservation {
                kind: gegenschlag_core::vision::BombEventKind::Defused,
                player_id: None,
                player_name: None,
                side: None,
                site: record_public_bomb_site(record),
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
        if outcome.exploded == Some(true) {
            frame.bomb_events.push(BombObservation {
                kind: gegenschlag_core::vision::BombEventKind::Exploded,
                player_id: None,
                player_name: None,
                side: None,
                site: record_public_bomb_site(record),
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
    }
    frame
}

fn record_public_bomb_site(_record: &ObsRecord) -> Option<String> {
    None
}

fn money_json(estimate: Option<&gegenschlag_core::economy_estimation::NumericEstimate>) -> Value {
    match estimate {
        Some(metric) => serde_json::to_value(metric.to_money_estimate()).unwrap_or(Value::Null),
        None => Value::Null,
    }
}

fn forecast_next_metric(
    forecast: &EconomyForecast,
) -> Option<gegenschlag_core::economy_estimation::NumericEstimate> {
    forecast
        .expected
        .as_ref()
        .and_then(|branch| {
            branch
                .metrics
                .get(gegenschlag_core::economy_estimation::METRIC_NEXT_ROUND_PRE_BUY_MONEY)
        })
        .or_else(|| {
            forecast.branches.first().and_then(|branch| {
                branch
                    .metrics
                    .get(gegenschlag_core::economy_estimation::METRIC_NEXT_ROUND_PRE_BUY_MONEY)
            })
        })
        .cloned()
}

fn targets_json(estimate: &EconomyEstimate, forecast: Option<&EconomyForecast>) -> Value {
    let mut targets = serde_json::Map::new();
    targets.insert(
        "team_pre_buy_money".into(),
        money_json(estimate.metric(METRIC_PRE_BUY_MONEY)),
    );
    targets.insert(
        "team_post_buy_money".into(),
        money_json(estimate.metric(METRIC_POST_BUY_MONEY)),
    );
    targets.insert(
        "team_spent".into(),
        money_json(estimate.metric(METRIC_SPENT)),
    );
    targets.insert(
        "team_equip_value".into(),
        money_json(estimate.metric(METRIC_EQUIP_VALUE)),
    );
    if let Some(metric) = forecast.and_then(forecast_next_metric) {
        targets.insert(
            "team_next_pre_buy_money".into(),
            serde_json::to_value(metric.to_money_estimate()).unwrap_or(Value::Null),
        );
    }
    if let Some(tag) = estimate.tag(TAG_TEAM_BUY) {
        targets.insert(
            "team_buy_tag".into(),
            serde_json::to_value(tag.to_tag_estimate()).unwrap_or(Value::Null),
        );
    }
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
            let mut row = serde_json::Map::new();
            row.insert(
                "pre_buy_money".into(),
                money_json(player.metric(METRIC_PRE_BUY_MONEY)),
            );
            row.insert(
                "post_buy_money".into(),
                money_json(player.metric(METRIC_POST_BUY_MONEY)),
            );
            row.insert("spent".into(), money_json(player.metric(METRIC_SPENT)));
            row.insert(
                "equip_value".into(),
                money_json(player.metric(METRIC_EQUIP_VALUE)),
            );
            if let Some(tag) = player.tag(TAG_PLAYER_BUY) {
                row.insert(
                    "buy_tag".into(),
                    serde_json::to_value(tag.to_tag_estimate()).unwrap_or(Value::Null),
                );
            }
            players.insert(key, Value::Object(row));
        }
        targets.insert("players".into(), Value::Object(players));
    }
    Value::Object(targets)
}

fn forecast_targets_json(forecast: &EconomyForecast) -> Option<Value> {
    let branch = forecast.expected.as_ref().or_else(|| {
        if forecast.branches.len() == 1 {
            forecast.branches.first()
        } else {
            None
        }
    })?;
    Some(branch_targets_json(branch))
}

fn branch_targets_json(branch: &ForecastBranch) -> Value {
    let mut targets = serde_json::Map::new();
    let metric = |key: &str| -> Option<&NumericEstimate> { branch.metrics.get(key) };
    targets.insert(
        "team_pre_buy_money".into(),
        money_json(metric(METRIC_NEXT_ROUND_PRE_BUY_MONEY)),
    );
    targets.insert(
        "team_post_buy_money".into(),
        money_json(metric(METRIC_NEXT_ROUND_POST_BUY_MONEY)),
    );
    targets.insert(
        "team_spent".into(),
        money_json(metric(METRIC_NEXT_ROUND_SPENT)),
    );
    targets.insert(
        "team_equip_value".into(),
        money_json(metric(METRIC_NEXT_ROUND_EQUIP_VALUE)),
    );
    if let Some(tag) = branch.tags.get(TAG_TEAM_BUY) {
        targets.insert(
            "team_buy_tag".into(),
            serde_json::to_value(tag.to_tag_estimate()).unwrap_or(Value::Null),
        );
    }
    if !branch.players.is_empty() {
        let mut players = serde_json::Map::new();
        for player in &branch.players {
            let key = player
                .player_id
                .clone()
                .or_else(|| player.name.clone())
                .unwrap_or_default();
            if key.is_empty() {
                continue;
            }
            let mut row = serde_json::Map::new();
            row.insert(
                "pre_buy_money".into(),
                money_json(player.metrics.get(METRIC_NEXT_ROUND_PRE_BUY_MONEY)),
            );
            row.insert(
                "post_buy_money".into(),
                money_json(player.metrics.get(METRIC_NEXT_ROUND_POST_BUY_MONEY)),
            );
            row.insert(
                "spent".into(),
                money_json(player.metrics.get(METRIC_NEXT_ROUND_SPENT)),
            );
            row.insert(
                "equip_value".into(),
                money_json(player.metrics.get(METRIC_NEXT_ROUND_EQUIP_VALUE)),
            );
            if let Some(tag) = player.tags.get(TAG_PLAYER_BUY) {
                row.insert(
                    "buy_tag".into(),
                    serde_json::to_value(tag.to_tag_estimate()).unwrap_or(Value::Null),
                );
            }
            players.insert(key, Value::Object(row));
        }
        targets.insert("players".into(), Value::Object(players));
    }
    Value::Object(targets)
}

/// Build an evaluation-only oracle future-round scenario from a frame's
/// observed outcome (must not be used for causal/live prediction claims).
fn oracle_future_scenario(
    frame: &RoundObservationSnapshot,
    future_round: u32,
) -> Option<ForecastScenario> {
    let outcome = frame.outcome.as_ref()?;
    let winner = outcome
        .winner
        .or_else(|| frame.public.as_ref().and_then(|p| p.round_winner))?;
    let mut planted = outcome.planted;
    let mut defused = outcome.defused;
    let mut exploded = outcome.exploded;
    for event in &frame.bomb_events {
        match event.kind {
            gegenschlag_core::vision::BombEventKind::Planted => planted = Some(true),
            gegenschlag_core::vision::BombEventKind::Defused => {
                planted = planted.or(Some(true));
                defused = Some(true);
            }
            gegenschlag_core::vision::BombEventKind::Exploded => {
                planted = planted.or(Some(true));
                exploded = Some(true);
            }
            gegenschlag_core::vision::BombEventKind::Dropped
            | gegenschlag_core::vision::BombEventKind::PickedUp => {}
        }
    }
    Some(ForecastScenario {
        label: format!("observed_outcome_r{future_round}"),
        probability: Some(1.0),
        winner: Some(winner),
        planted,
        defused,
        exploded,
        basis: EstimateBasis::DirectObservation,
        assumptions: vec![
            "evaluation-only oracle future round outcome (not causal/live)".to_string(),
        ],
    })
}

fn forecast_outcome_probabilities_json(
    forecast: &EconomyForecast,
    target_side: Side,
) -> Option<Value> {
    let mut sum = 0.0;
    let mut win = 0.0;
    let mut objective = 0.0;
    let mut planted = 0.0;
    let mut win_objective = 0.0;
    let mut win_elimination = 0.0;
    let mut win_elimination_planted = 0.0;
    let mut win_elimination_no_plant = 0.0;
    let mut loss_objective = 0.0;
    let mut loss_elimination = 0.0;
    let mut loss_elimination_planted = 0.0;
    let mut loss_elimination_no_plant = 0.0;
    for branch in &forecast.branches {
        let probability = branch.scenario.probability.unwrap_or(0.0);
        if !probability.is_finite() || probability <= 0.0 {
            continue;
        }
        let target_won = branch.scenario.winner == Some(target_side);
        let is_objective =
            branch.scenario.defused.unwrap_or(false) || branch.scenario.exploded.unwrap_or(false);
        let is_planted = branch.scenario.planted.unwrap_or(false)
            || branch.scenario.defused.unwrap_or(false)
            || branch.scenario.exploded.unwrap_or(false);
        sum += probability;
        if is_objective {
            objective += probability;
        }
        if is_planted {
            planted += probability;
        }
        if target_won {
            win += probability;
            if is_objective {
                win_objective += probability;
            } else {
                win_elimination += probability;
                if is_planted {
                    win_elimination_planted += probability;
                } else {
                    win_elimination_no_plant += probability;
                }
            }
        } else if is_objective {
            loss_objective += probability;
        } else {
            loss_elimination += probability;
            if is_planted {
                loss_elimination_planted += probability;
            } else {
                loss_elimination_no_plant += probability;
            }
        }
    }
    if sum <= 0.0 || !sum.is_finite() {
        return None;
    }
    let norm = |value: f64| value / sum;
    Some(json!({
        "targetWin": norm(win),
        "objective": norm(objective),
        "planted": norm(planted),
        "targetWinObjective": norm(win_objective),
        "targetWinElimination": norm(win_elimination),
        "targetWinEliminationPlanted": norm(win_elimination_planted),
        "targetWinEliminationNoPlant": norm(win_elimination_no_plant),
        "targetLossObjective": norm(loss_objective),
        "targetLossElimination": norm(loss_elimination),
        "targetLossEliminationPlanted": norm(loss_elimination_planted),
        "targetLossEliminationNoPlant": norm(loss_elimination_no_plant),
        "outcomeRound": forecast.target_round.saturating_sub(1),
        "modelVersion": forecast.outcome_model_version,
    }))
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
        if arg == "--list-arms" || arg == "--help" {
            println!("arms: generic-rules, enemy-economy-particle, enemy-economy-intervals, static-prior");
            println!("modes: public, killfeed, scoreboard_money_oracle, all");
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
        .unwrap_or_else(|| repo_root.join("eval/economy-foundation/predictions"));
    let modes: Vec<String> = map
        .get("modes")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["public".to_string(), "killfeed".to_string()]);
    let arms: Vec<String> = map
        .get("arms")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| {
            vec![
                "generic-rules".to_string(),
                "enemy-economy-particle".to_string(),
                "enemy-economy-intervals".to_string(),
                "static-prior".to_string(),
            ]
        });
    let particles: usize = map
        .get("particles")
        .and_then(|value| value.parse().ok())
        .unwrap_or(64);
    let forecast_horizons: Vec<u32> = map
        .get("forecast-horizons")
        .map(|value| {
            value
                .split(',')
                .filter_map(|s| s.trim().parse::<u32>().ok())
                .collect()
        })
        .unwrap_or_default();
    for horizon in &forecast_horizons {
        if *horizon == 0 || *horizon > MAX_FORECAST_HORIZON {
            eprintln!("forecast horizon {horizon} outside supported 1..={MAX_FORECAST_HORIZON}");
            std::process::exit(2);
        }
    }
    let forecast_policies: Vec<String> = map
        .get("forecast-policies")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| vec!["speculative".to_string(), "oracle".to_string()]);
    for policy in &forecast_policies {
        if policy != "speculative" && policy != "calibrated" && policy != "oracle" {
            eprintln!(
                "unknown forecast policy '{policy}' (expected calibrated, speculative or oracle)"
            );
            std::process::exit(2);
        }
    }
    let forecast_arms: Vec<String> = map
        .get("forecast-arms")
        .map(|value| {
            value
                .split(',')
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_else(|| arms.clone());
    let forecast_interval_mode: String = map
        .get("forecast-interval-mode")
        .cloned()
        .unwrap_or_else(|| "quantile_mixture".to_string());
    let forecast_interval_mode = match forecast_interval_mode.as_str() {
        "quantile_mixture" => {
            gegenschlag_core::economy_estimation::ExpectedIntervalMode::QuantileMixture
        }
        "envelope" => gegenschlag_core::economy_estimation::ExpectedIntervalMode::Envelope,
        other => {
            eprintln!(
                "unknown forecast interval mode '{other}' (expected quantile_mixture or envelope)"
            );
            std::process::exit(2);
        }
    };
    let use_forecast_interval_calibration: bool = map
        .get("forecast-interval-calibration")
        .map(|value| value != "false")
        .unwrap_or(true);
    let model = EconomyModel::builtin();
    let behavior = model
        .enemy_behavior
        .clone()
        .unwrap_or_else(gegenschlag_core::enemy_economy::EnemyBehaviorCalibration::builtin);
    let strategy_context = StrategyContext {
        rules: model.rules.clone(),
        behavior: behavior.clone(),
        calibration_version: model.calibration.version.clone(),
        ruleset_version: model.rules.ruleset_version.clone(),
        model_source: model.source.clone(),
        overlay: None,
        future_outcome_model: model.future_outcome_model.clone(),
        forecast_interval_calibration: model.forecast_interval_calibration.clone(),
    };
    let registry = StrategyRegistry::builtin();

    // Load and group observables by (demo, pov) preserving input order.
    let file = File::open(&observables_path).unwrap_or_else(|err| {
        eprintln!("open {}: {err}", observables_path.display());
        std::process::exit(1);
    });
    let reader = BufReader::new(file);
    let mut groups: BTreeMap<(String, String), Vec<ObsRecord>> = BTreeMap::new();
    for line in reader.lines() {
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
    let outcome_model = model
        .future_outcome_model
        .clone()
        .or_else(|| Some(gegenschlag_core::economy_estimation::FutureOutcomeModel::builtin()));
    let interval_calibration = model.forecast_interval_calibration.clone().or_else(|| {
        Some(gegenschlag_core::economy_estimation::ForecastIntervalCalibration::builtin())
    });
    let forecaster = RuleScenarioForecaster::new(
        model.rules.clone(),
        behavior.clone(),
        gegenschlag_core::economy_estimation::ModelVersions {
            strategy_id: "scenario-rules".into(),
            estimator_version: gegenschlag_core::economy_estimation::SCENARIO_FORECAST_VERSION
                .into(),
            calibration_version: model.calibration.version.clone(),
            ruleset_version: model.rules.ruleset_version.clone(),
        },
        None,
    )
    .with_outcome_model(outcome_model)
    .with_forecast_interval_calibration(interval_calibration);
    for mode in &modes {
        let mode_dir = out_dir.join(mode);
        if let Err(err) = std::fs::create_dir_all(&mode_dir) {
            eprintln!("create {}: {err}", mode_dir.display());
            std::process::exit(1);
        }
        let mut writers: BTreeMap<String, (BufWriter<File>, BufWriter<File>)> = BTreeMap::new();
        for arm in &arms {
            let enemy_file = File::create(mode_dir.join(format!("{arm}.jsonl"))).unwrap();
            let own_file = File::create(mode_dir.join(format!("{arm}_own.jsonl"))).unwrap();
            writers.insert(
                arm.clone(),
                (BufWriter::new(enemy_file), BufWriter::new(own_file)),
            );
        }
        let mut counts: BTreeMap<String, (usize, usize)> = BTreeMap::new();
        type ForecastWriterKey = (String, u32, String);
        let mut forecast_writers: BTreeMap<ForecastWriterKey, (BufWriter<File>, BufWriter<File>)> =
            BTreeMap::new();
        for policy in &forecast_policies {
            for horizon in &forecast_horizons {
                for arm in &forecast_arms {
                    let dir = out_dir
                        .join("forecast")
                        .join(policy)
                        .join(format!("h{horizon}"))
                        .join(mode);
                    if let Err(err) = std::fs::create_dir_all(&dir) {
                        eprintln!("create {}: {err}", dir.display());
                        std::process::exit(1);
                    }
                    let enemy_file = File::create(dir.join(format!("{arm}.jsonl"))).unwrap();
                    let own_file = File::create(dir.join(format!("{arm}_own.jsonl"))).unwrap();
                    forecast_writers.insert(
                        (policy.clone(), *horizon, arm.clone()),
                        (BufWriter::new(enemy_file), BufWriter::new(own_file)),
                    );
                }
            }
        }
        let mut forecast_counts: BTreeMap<ForecastWriterKey, (usize, usize)> = BTreeMap::new();
        for ((_demo, _pov), records) in &groups {
            let frames_by_round: BTreeMap<u32, RoundObservationSnapshot> = records
                .iter()
                .map(|record| (record.round, build_frame(record, mode)))
                .collect();
            let max_round = records.iter().map(|record| record.round).max().unwrap_or(0);
            let mut history: Vec<RoundObservationSnapshot> = Vec::new();
            for record in records {
                let local_side = record
                    .local_side
                    .unwrap_or_else(|| record.enemy_side.opposite());
                let perspective = EconomyPerspective {
                    local_side: Some(local_side),
                    local_player_id: record
                        .public_before
                        .local_player
                        .as_ref()
                        .and_then(|p| p.steamid.clone())
                        .or_else(|| Some(record.pov.steamid.clone())),
                    local_player_name: record
                        .public_before
                        .local_player
                        .as_ref()
                        .and_then(|p| p.name.clone()),
                    enemy_side: Some(record.enemy_side),
                };
                let frame = frames_by_round
                    .get(&record.round)
                    .cloned()
                    .unwrap_or_else(|| build_frame(record, mode));
                for arm in &arms {
                    let mut estimator = registry
                        .create_estimator(Some(arm), &strategy_context)
                        .unwrap_or_else(|err| {
                            eprintln!("create arm {arm}: {err}");
                            std::process::exit(1);
                        });
                    let request = EstimateRequest {
                        round: record.round,
                        perspective: perspective.clone(),
                        subjects: vec![
                            EconomySubject::EnemyTeam,
                            EconomySubject::OwnTeam,
                            EconomySubject::LocalPlayer,
                        ],
                        history: history.clone(),
                        observations: frame.clone(),
                        manual: ManualOverrides::default(),
                        options: EstimateOptions {
                            strategy: Some(arm.clone()),
                            particles,
                            seed: gegenschlag_core::enemy_economy::seed_for_session(
                                &record.demo,
                                &record.pov.steamid,
                                arm,
                            ),
                            ..Default::default()
                        },
                    };
                    let response = match estimator.estimate(&request) {
                        Ok(response) => response,
                        Err(err) => {
                            eprintln!("estimate arm {arm} round {}: {err}", record.round);
                            std::process::exit(1);
                        }
                    };
                    let enemy_estimate = response
                        .estimates
                        .iter()
                        .find(|estimate| estimate.subject == EconomySubject::EnemyTeam)
                        .or_else(|| {
                            response.estimates.iter().find(|estimate| {
                                estimate.resolved
                                    == ResolvedSubject::Team {
                                        side: record.enemy_side,
                                    }
                            })
                        });
                    let own_estimate = response
                        .estimates
                        .iter()
                        .find(|estimate| estimate.subject == EconomySubject::OwnTeam)
                        .or_else(|| {
                            response.estimates.iter().find(|estimate| {
                                estimate.resolved == ResolvedSubject::Team { side: local_side }
                            })
                        });
                    let forecast_request = ForecastRequest {
                        from_round: record.round,
                        perspective: perspective.clone(),
                        subjects: response
                            .estimates
                            .iter()
                            .filter(|estimate| estimate.resolved.is_team())
                            .map(|estimate| estimate.subject.clone())
                            .collect(),
                        history: history.clone(),
                        current_observations: frame.clone(),
                        estimates: response.estimates.clone(),
                        options: ForecastOptions {
                            expected_interval_mode: forecast_interval_mode,
                            use_forecast_interval_calibration,
                            ..Default::default()
                        },
                        evidence: response.evidence.clone(),
                    };
                    let forecast_response = forecaster.forecast(&forecast_request).ok();
                    let enemy_forecast = forecast_response.as_ref().and_then(|response| {
                        response
                            .forecasts
                            .iter()
                            .find(|forecast| forecast.subject == EconomySubject::EnemyTeam)
                            .or_else(|| {
                                response.forecasts.iter().find(|forecast| {
                                    forecast.resolved
                                        == ResolvedSubject::Team {
                                            side: record.enemy_side,
                                        }
                                })
                            })
                    });
                    let own_forecast = forecast_response.as_ref().and_then(|response| {
                        response
                            .forecasts
                            .iter()
                            .find(|forecast| forecast.subject == EconomySubject::OwnTeam)
                            .or_else(|| {
                                response.forecasts.iter().find(|forecast| {
                                    forecast.resolved == ResolvedSubject::Team { side: local_side }
                                })
                            })
                    });
                    if let (Some(estimate), Some((enemy_writer, _own_writer))) =
                        (enemy_estimate, writers.get_mut(arm))
                    {
                        let line = json!({
                            "demo": record.demo,
                            "round": record.round,
                            "side": side_key(record.enemy_side),
                            "phase": "freeze_end",
                            "targets": targets_json(estimate, enemy_forecast),
                            "evidence": [mode],
                            "intervalRegime": IntervalRegime::from_frame(&frame).as_str(),
                            "pov": record.pov.steamid,
                            "method": estimate.method,
                            "versions": estimate.versions,
                        });
                        let _ = writeln!(enemy_writer, "{}", line);
                        counts.entry(arm.clone()).or_default().0 += 1;
                    }
                    if let (Some(estimate), Some((_enemy_writer, own_writer))) =
                        (own_estimate, writers.get_mut(arm))
                    {
                        let line = json!({
                            "demo": record.demo,
                            "round": record.round,
                            "side": side_key(local_side),
                            "phase": "freeze_end",
                            "targets": targets_json(estimate, own_forecast),
                            "evidence": [mode],
                            "intervalRegime": IntervalRegime::from_frame(&frame).as_str(),
                            "pov": record.pov.steamid,
                            "method": estimate.method,
                            "versions": estimate.versions,
                        });
                        let _ = writeln!(own_writer, "{}", line);
                        counts.entry(arm.clone()).or_default().1 += 1;
                    }
                    if forecast_horizons.is_empty() || !forecast_arms.iter().any(|a| a == arm) {
                        continue;
                    }
                    for policy in &forecast_policies {
                        for horizon in &forecast_horizons {
                            let target_round = record.round + *horizon;
                            if target_round > max_round {
                                continue;
                            }
                            let mut options = ForecastOptions {
                                horizon: *horizon,
                                expected_interval_mode: forecast_interval_mode,
                                use_forecast_interval_calibration,
                                ..Default::default()
                            };
                            match policy.as_str() {
                                "oracle" => {
                                    let mut future = Vec::new();
                                    for step in 2..=*horizon {
                                        let future_round = record.round + step - 1;
                                        let scenario = frames_by_round
                                            .get(&future_round)
                                            .and_then(|f| oracle_future_scenario(f, future_round));
                                        future.push(scenario.into_iter().collect::<Vec<_>>());
                                    }
                                    options.future_step_scenarios = future;
                                }
                                "speculative" => {
                                    options.future_outcome_model = gegenschlag_core::economy_estimation::FutureOutcomeProbabilitySource::Speculative;
                                }
                                _ => {}
                            }
                            let horizon_request = ForecastRequest {
                                options,
                                ..forecast_request.clone()
                            };
                            let horizon_response = forecaster.forecast(&horizon_request).ok();
                            let horizon_enemy = horizon_response.as_ref().and_then(|response| {
                                response
                                    .forecasts
                                    .iter()
                                    .find(|forecast| forecast.subject == EconomySubject::EnemyTeam)
                                    .or_else(|| {
                                        response.forecasts.iter().find(|forecast| {
                                            forecast.resolved
                                                == ResolvedSubject::Team {
                                                    side: record.enemy_side,
                                                }
                                        })
                                    })
                            });
                            let horizon_own = horizon_response.as_ref().and_then(|response| {
                                response
                                    .forecasts
                                    .iter()
                                    .find(|forecast| forecast.subject == EconomySubject::OwnTeam)
                                    .or_else(|| {
                                        response.forecasts.iter().find(|forecast| {
                                            forecast.resolved
                                                == ResolvedSubject::Team { side: local_side }
                                        })
                                    })
                            });
                            let writer_key = (policy.clone(), *horizon, arm.clone());
                            if let (Some(forecast), Some((enemy_writer, own_writer))) =
                                (horizon_enemy, forecast_writers.get_mut(&writer_key))
                            {
                                if let Some(targets) = forecast_targets_json(forecast) {
                                    let line = json!({
                                        "demo": record.demo,
                                        "round": target_round,
                                        "side": side_key(record.enemy_side),
                                        "phase": "freeze_end",
                                        "targets": targets,
                                        "evidence": [mode],
                                        "pov": record.pov.steamid,
                                        "method": forecast.method,
                                        "versions": forecast.versions,
                                        "forecastPolicy": policy,
                                        "forecastHorizon": horizon,
                                        "forecastFromRound": record.round,
                                        "forecastBasis": forecast.basis.as_str(),
                                        "forecastOutcomeModelVersion": forecast.outcome_model_version,
                                        "forecastOutcomeProbabilities": forecast_outcome_probabilities_json(forecast, record.enemy_side),
                                    });
                                    let _ = writeln!(enemy_writer, "{}", line);
                                    forecast_counts.entry(writer_key.clone()).or_default().0 += 1;
                                }
                                if let Some(own_horizon_forecast) = horizon_own {
                                    if let Some(targets) =
                                        forecast_targets_json(own_horizon_forecast)
                                    {
                                        let line = json!({
                                            "demo": record.demo,
                                            "round": target_round,
                                            "side": side_key(local_side),
                                            "phase": "freeze_end",
                                            "targets": targets,
                                            "evidence": [mode],
                                            "pov": record.pov.steamid,
                                            "method": own_horizon_forecast.method,
                                            "versions": own_horizon_forecast.versions,
                                            "forecastPolicy": policy,
                                            "forecastHorizon": horizon,
                                            "forecastFromRound": record.round,
                                            "forecastBasis": own_horizon_forecast.basis.as_str(),
                                            "forecastOutcomeModelVersion": own_horizon_forecast.outcome_model_version,
                                            "forecastOutcomeProbabilities": forecast_outcome_probabilities_json(own_horizon_forecast, local_side),
                                        });
                                        let _ = writeln!(own_writer, "{}", line);
                                        forecast_counts.entry(writer_key).or_default().1 += 1;
                                    }
                                }
                            }
                        }
                    }
                }
                history.push(frame);
            }
        }
        for writer in writers.values_mut() {
            let _ = writer.0.flush();
            let _ = writer.1.flush();
        }
        for writer in forecast_writers.values_mut() {
            let _ = writer.0.flush();
            let _ = writer.1.flush();
        }
        let summary: BTreeMap<String, Value> = counts
            .iter()
            .map(|(arm, (enemy, own))| {
                (
                    arm.clone(),
                    json!({"enemy": enemy, "own": own, "dir": mode_dir.display().to_string()}),
                )
            })
            .collect();
        let forecast_summary: BTreeMap<String, Value> = forecast_counts
            .iter()
            .map(|((policy, horizon, arm), (enemy, own))| {
                (
                    format!("{policy}|h{horizon}|{arm}"),
                    json!({"enemy": enemy, "own": own}),
                )
            })
            .collect();
        println!(
            "{}",
            json!({"mode": mode, "outDir": mode_dir.display().to_string(), "arms": summary, "forecastHorizons": forecast_summary})
        );
    }
    let _ = BuyTag::Unknown;
}
