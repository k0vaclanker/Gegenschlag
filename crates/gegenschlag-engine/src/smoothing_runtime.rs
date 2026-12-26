//! Saved-session -> post-match economy smoothing adapter.
//!
//! Reads persisted raw GSI payloads, normalized observation ledger rows,
//! manual overrides and optional caller priors/observations, derives
//! deterministic per-round `SmoothingRoundInput` values (rules-based team and
//! player income, half/OT resets, calibrated spend-ratio priors, observed
//! post-buy snapshots and optional causal prefix priors), then runs the pure
//! post-match smoother from `gegenschlag_core::economy_estimation`.
//!
//! All outputs remain explicitly `postMatch: true, causal: false`; no live
//! session state is mutated and replay is deterministic from stored data.

use crate::derive::LiveTracker;
use crate::economy_runtime;
use crate::protocol::ProtocolError;
use crate::store::PayloadLogEntry;
use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::economy_estimation::estimates::{
    METRIC_POST_BUY_MONEY, METRIC_PRE_BUY_MONEY, METRIC_SPENT,
};
use gegenschlag_core::economy_estimation::observations::{
    EconomyObservationBatch, KillObservation, ObservationLedger, RoundObservationSnapshot,
};
use gegenschlag_core::economy_estimation::smoothing::{
    smooth_team_rounds, PlayerSmoothingRoundInput, SmoothedTeamRound, SmoothingRoundInput,
    TeamSmoothingConfig,
};
use gegenschlag_core::economy_estimation::smoothing_calibration::resolve_smoothing_calibration;
use gegenschlag_core::economy_estimation::subjects::{
    normalize_identity_key, EconomyPerspective, EconomySubject,
};
use gegenschlag_core::economy_estimation::{AdaptivePolicy, EstimateOptions};
use gegenschlag_core::enemy_economy::behavior::{round_bucket, EnemyBehaviorCalibration};
use gegenschlag_core::overrides::{ManualOverrides, PlayerOverride};
use gegenschlag_core::provenance::Source;
use gegenschlag_core::rules::{
    compute_round_income_with, LossBonusTracker, RoundEndReason, RoundIncomeInput, RuleTable, Side,
};
use gegenschlag_gsi::model::{GameState, PlayerTeam};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Default modeled post-buy observation sigma for a team-total snapshot (USD).
pub const DEFAULT_TEAM_OBSERVATION_SIGMA: f64 = 450.0;
/// Default modeled post-buy observation sigma for a player snapshot (USD).
pub const DEFAULT_PLAYER_OBSERVATION_SIGMA: f64 = 250.0;
/// Default modeled sigma for static session-level manual weak observations.
pub const DEFAULT_MANUAL_OBSERVATION_SIGMA: f64 = 1000.0;
/// z-value for an 80% central interval (10th..90th quantile).
const Z80: f64 = 1.281_551_565_544_600_4;

/// Borrowed persisted-session inputs for smoothing (read-only).
pub struct SessionSmoothingParts<'a> {
    /// Persisted session id.
    pub session_id: &'a str,
    /// Derived live tracker from stored payloads.
    pub tracker: &'a LiveTracker,
    /// Persisted raw payload log.
    pub entries: &'a [PayloadLogEntry],
    /// Persisted/parsed manual overrides.
    pub overrides: &'a ManualOverrides,
    /// Persisted normalized observation batches (for causal prefix replay).
    pub batches: &'a [EconomyObservationBatch],
    /// Ingested observation ledger matching `batches`.
    pub ledger: &'a ObservationLedger,
    /// Active economy model/rules/calibration.
    pub model: &'a EconomyModel,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct SmoothOptions {
    #[serde(default)]
    use_ledger_observations: Option<bool>,
    #[serde(default)]
    use_raw_snapshots: Option<bool>,
    #[serde(default)]
    include_manual_observations: Option<bool>,
    #[serde(default)]
    player_mode: Option<String>,
    #[serde(default)]
    player_attribution: Option<String>,
    #[serde(default)]
    causal_prior: Option<String>,
    #[serde(default)]
    team_observation_sigma: Option<f64>,
    #[serde(default)]
    player_observation_sigma: Option<f64>,
    #[serde(default)]
    manual_observation_sigma: Option<f64>,
    #[serde(default)]
    caller_observation_sigma: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct RoundPriorInput {
    round: u32,
    #[serde(alias = "preBuyMoney")]
    pre_buy_prior: Option<f64>,
    #[serde(alias = "preBuySigma", alias = "preBuyPriorSigma")]
    pre_buy_prior_sigma: Option<f64>,
    #[serde(alias = "postBuyMoney")]
    post_buy_prior: Option<f64>,
    #[serde(alias = "postBuySigma", alias = "postBuyPriorSigma")]
    post_buy_prior_sigma: Option<f64>,
    spend_ratio_mean: Option<f64>,
    spend_ratio_sigma: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CallerPlayerObservationInput {
    player_id: Option<String>,
    name: Option<String>,
    #[serde(alias = "postBuyMoney")]
    post_buy: Option<f64>,
    sigma: Option<f64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct CallerObservationInput {
    round: u32,
    team_post_buy: Option<f64>,
    team_sigma: Option<f64>,
    #[serde(default)]
    players: Vec<CallerPlayerObservationInput>,
}

#[derive(Clone, Debug)]
enum RoundSelection {
    All,
    List(Vec<u32>),
    Range { from: Option<u32>, to: Option<u32> },
}

#[derive(Clone, Debug)]
struct ParsedRequest {
    side: Option<Side>,
    subject: Option<Value>,
    rounds: RoundSelection,
    config: TeamSmoothingConfig,
    options: SmoothOptions,
    priors: Vec<RoundPriorInput>,
    observations: Vec<CallerObservationInput>,
}

#[derive(Clone, Debug)]
struct ValidatedOptions {
    use_ledger_observations: bool,
    use_raw_snapshots: bool,
    include_manual_observations: bool,
    player_mode: String,
    player_attribution: String,
    causal_prior: String,
    team_sigma: f64,
    player_sigma: f64,
    manual_sigma: f64,
    caller_sigma: Option<f64>,
}

#[derive(Clone, Debug)]
struct IdentityEntry {
    player_id: Option<String>,
    name: Option<String>,
    id_norm: Option<String>,
    name_norm: Option<String>,
    sources: BTreeSet<String>,
}

#[derive(Clone, Debug)]
struct RawObs {
    steam_id: Option<String>,
    name: Option<String>,
    side: Side,
    money: Option<f64>,
    alive: Option<bool>,
    moment: &'static str,
    source: &'static str,
}

#[derive(Clone, Debug)]
struct RawAlive {
    id: Option<String>,
    name: Option<String>,
    side: Side,
    alive: bool,
}

#[derive(Clone, Debug, Default)]
struct RawScan {
    live_obs: BTreeMap<u32, Vec<RawObs>>,
    last_alive: BTreeMap<(u32, String), RawAlive>,
    prefix_trackers: BTreeMap<u32, LiveTracker>,
}

#[derive(Clone, Debug)]
struct DerivedObs {
    value: f64,
    sigma: f64,
    source: String,
    confidence: Option<f32>,
    moment: Option<String>,
    precedence: u8,
}

#[derive(Clone, Debug)]
struct RoundSchema {
    round: u32,
    winner: Side,
    reason: Option<RoundEndReason>,
    planted: Option<bool>,
    defused: Option<bool>,
    planter_id: Option<String>,
    planter_name: Option<String>,
    defuser_id: Option<String>,
    defuser_name: Option<String>,
    kills: Vec<KillObservation>,
    ledger_round: Option<RoundObservationSnapshot>,
}

#[derive(Clone, Debug, Default)]
struct PrefixPrior {
    pre_point: Option<f64>,
    pre_sigma: Option<f64>,
    post_point: Option<f64>,
    post_sigma: Option<f64>,
    spent_point: Option<f64>,
    spent_sigma: Option<f64>,
}

#[derive(Clone, Debug)]
struct InputSummary {
    round: u32,
    team_income: f64,
    income_sigma: f64,
    income_basis: Vec<String>,
    pre_reset: Option<f64>,
    team_observation: Option<Value>,
    player_observations: Vec<Value>,
    prior: Value,
    spend_ratio_mean: f64,
    spend_ratio_sigma: f64,
    player_mode: bool,
}

fn parse_side_value(value: &Value, context: &str) -> Result<Option<Side>, ProtocolError> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => match text.trim().to_ascii_uppercase().as_str() {
            "CT" => Ok(Some(Side::CT)),
            "T" => Ok(Some(Side::T)),
            other => Err(ProtocolError::invalid_request(format!(
                "{context} must be CT or T (got '{other}')"
            ))),
        },
        _ => Err(ProtocolError::invalid_request(format!(
            "{context} must be a string"
        ))),
    }
}

fn parse_round_selection(value: Option<&Value>) -> Result<RoundSelection, ProtocolError> {
    let Some(value) = value else {
        return Ok(RoundSelection::All);
    };
    if value.is_null() {
        return Ok(RoundSelection::All);
    }
    if let Some(array) = value.as_array() {
        if array.is_empty() {
            return Err(ProtocolError::invalid_request(
                "rounds selection array must not be empty",
            ));
        }
        let mut rounds = Vec::with_capacity(array.len());
        for item in array {
            let round = item.as_u64().ok_or_else(|| {
                ProtocolError::invalid_request("rounds selection entries must be positive integers")
            })?;
            if round == 0 || round > u32::MAX as u64 {
                return Err(ProtocolError::invalid_request(
                    "rounds selection entries must be 1..=4294967295",
                ));
            }
            rounds.push(round as u32);
        }
        rounds.sort_unstable();
        rounds.dedup();
        return Ok(RoundSelection::List(rounds));
    }
    if let Some(object) = value.as_object() {
        let parse_opt = |key: &str| -> Result<Option<u32>, ProtocolError> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(item) => {
                    let value = item.as_u64().ok_or_else(|| {
                        ProtocolError::invalid_request(format!(
                            "rounds.{key} must be a positive integer"
                        ))
                    })?;
                    if value == 0 || value > u32::MAX as u64 {
                        return Err(ProtocolError::invalid_request(format!(
                            "rounds.{key} must be 1..=4294967295"
                        )));
                    }
                    Ok(Some(value as u32))
                }
            }
        };
        let from = parse_opt("from")?;
        let to = parse_opt("to")?;
        if from.is_none() && to.is_none() {
            return Err(ProtocolError::invalid_request(
                "rounds range needs at least one of from/to",
            ));
        }
        if let (Some(from), Some(to)) = (from, to) {
            if from > to {
                return Err(ProtocolError::invalid_request(
                    "rounds.from must be <= rounds.to",
                ));
            }
        }
        for key in object.keys() {
            if key != "from" && key != "to" {
                return Err(ProtocolError::invalid_request(format!(
                    "unknown rounds selection field '{key}' (expected from/to)"
                )));
            }
        }
        return Ok(RoundSelection::Range { from, to });
    }
    Err(ProtocolError::invalid_request(
        "rounds must be an array of round numbers or {from?, to?}",
    ))
}

fn validate_positive(value: f64, name: &str) -> Result<f64, ProtocolError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must be finite and > 0"
        )));
    }
    Ok(value)
}

fn validate_non_negative(value: f64, name: &str) -> Result<f64, ProtocolError> {
    if !value.is_finite() || value < 0.0 {
        return Err(ProtocolError::invalid_request(format!(
            "{name} must be finite and >= 0"
        )));
    }
    Ok(value)
}

fn parse_request(params: &Value) -> Result<ParsedRequest, ProtocolError> {
    let side = match params.get("side") {
        None | Some(Value::Null) => None,
        Some(value) => parse_side_value(value, "side")?,
    };
    let subject = params.get("subject").cloned().filter(|v| !v.is_null());
    let rounds = parse_round_selection(params.get("rounds"))?;
    let config: TeamSmoothingConfig = match params.get("config") {
        None | Some(Value::Null) => TeamSmoothingConfig::default(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid smoothing config: {err}"))
        })?,
    };
    let options: SmoothOptions = match params.get("options") {
        None | Some(Value::Null) => SmoothOptions::default(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid smoothing options: {err}"))
        })?,
    };
    let priors: Vec<RoundPriorInput> = match params.get("priors") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid smoothing priors: {err}"))
        })?,
    };
    let observations: Vec<CallerObservationInput> = match params.get("observations") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid smoothing observations: {err}"))
        })?,
    };
    Ok(ParsedRequest {
        side,
        subject,
        rounds,
        config,
        options,
        priors,
        observations,
    })
}

fn validate_options(options: &SmoothOptions) -> Result<ValidatedOptions, ProtocolError> {
    let use_ledger_observations = options.use_ledger_observations.unwrap_or(true);
    let use_raw_snapshots = options.use_raw_snapshots.unwrap_or(true);
    let include_manual_observations = options.include_manual_observations.unwrap_or(true);
    let player_mode = options
        .player_mode
        .clone()
        .unwrap_or_else(|| "auto".to_string())
        .trim()
        .to_ascii_lowercase();
    if !matches!(player_mode.as_str(), "auto" | "team" | "player") {
        return Err(ProtocolError::invalid_request(
            "options.playerMode must be auto, team or player",
        ));
    }
    let player_attribution = options
        .player_attribution
        .clone()
        .unwrap_or_else(|| "observed".to_string())
        .trim()
        .to_ascii_lowercase();
    if !matches!(player_attribution.as_str(), "observed" | "anonymous") {
        return Err(ProtocolError::invalid_request(
            "options.playerAttribution must be observed or anonymous",
        ));
    }
    let causal_prior = options
        .causal_prior
        .clone()
        .unwrap_or_else(|| "prefix".to_string())
        .trim()
        .to_ascii_lowercase();
    if !matches!(causal_prior.as_str(), "none" | "caller" | "prefix") {
        return Err(ProtocolError::invalid_request(
            "options.causalPrior must be none, caller or prefix",
        ));
    }
    let team_sigma = match options.team_observation_sigma {
        Some(value) => validate_positive(value, "options.teamObservationSigma")?,
        None => DEFAULT_TEAM_OBSERVATION_SIGMA,
    };
    let player_sigma = match options.player_observation_sigma {
        Some(value) => validate_positive(value, "options.playerObservationSigma")?,
        None => DEFAULT_PLAYER_OBSERVATION_SIGMA,
    };
    let manual_sigma = match options.manual_observation_sigma {
        Some(value) => validate_positive(value, "options.manualObservationSigma")?,
        None => DEFAULT_MANUAL_OBSERVATION_SIGMA,
    };
    let caller_sigma = match options.caller_observation_sigma {
        Some(value) => Some(validate_positive(value, "options.callerObservationSigma")?),
        None => None,
    };
    Ok(ValidatedOptions {
        use_ledger_observations,
        use_raw_snapshots,
        include_manual_observations,
        player_mode,
        player_attribution,
        causal_prior,
        team_sigma,
        player_sigma,
        manual_sigma,
        caller_sigma,
    })
}

fn side_from_team(team: PlayerTeam) -> Option<Side> {
    match team {
        PlayerTeam::CT => Some(Side::CT),
        PlayerTeam::T => Some(Side::T),
        PlayerTeam::Unassigned => None,
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn norm_opt(value: Option<&str>) -> Option<String> {
    value.and_then(|raw| normalize_identity_key(Some(raw)))
}

fn raw_visible_players(raw: &Value, state: &GameState) -> Vec<RawObs> {
    let mut out = Vec::new();
    let mut push_player = |raw_block: &Value, player: &gegenschlag_gsi::model::Player| {
        let Some(side) = side_from_team(player.team) else {
            return;
        };
        let raw_state = raw_block.get("state");
        let has_money = raw_state
            .and_then(|s| s.get("money"))
            .map(|v| !v.is_null())
            .unwrap_or(false);
        let has_health = raw_state
            .and_then(|s| s.get("health"))
            .map(|v| !v.is_null())
            .unwrap_or(false);
        let has_equip = raw_state
            .and_then(|s| s.get("equip_value"))
            .map(|v| !v.is_null())
            .unwrap_or(false);
        if !has_money && !has_health && !has_equip {
            return;
        }
        let alive = has_health.then_some(player.state.health > 0);
        out.push(RawObs {
            steam_id: non_empty(&player.steamid),
            name: non_empty(&player.name),
            side,
            money: has_money.then_some(player.state.money as f64),
            alive,
            moment: "first_live",
            source: "raw_gsi",
        });
    };
    if let Some(raw_player) = raw.get("player") {
        if let Some(player) = state.player.as_ref() {
            push_player(raw_player, player);
        }
    }
    if let Some(raw_all) = raw.get("allplayers").and_then(Value::as_object) {
        for (steamid, raw_player) in raw_all {
            if let Some(player) = state.allplayers.get(steamid) {
                push_player(raw_player, player);
            }
        }
    }
    out
}

fn scan_raw_payloads(entries: &[PayloadLogEntry], rules: &RuleTable) -> RawScan {
    let mut scan = RawScan::default();
    let mut tracker = LiveTracker::new();
    let mut seen_live: BTreeSet<(u32, String)> = BTreeSet::new();
    for entry in entries {
        let raw = crate::store::redact_raw_payload(&entry.raw);
        let Ok(state) = serde_json::from_value::<GameState>(raw.clone()) else {
            continue;
        };
        tracker.apply_with_rules(&state, &raw, rules);
        let Some(round) = tracker.round_number else {
            continue;
        };
        let phase = tracker.round_phase.as_deref().unwrap_or("");
        if !scan.prefix_trackers.contains_key(&round) && phase != "over" {
            scan.prefix_trackers.insert(round, tracker.clone());
        }
        for obs in raw_visible_players(&raw, &state) {
            let key = norm_opt(obs.steam_id.as_deref()).or_else(|| norm_opt(obs.name.as_deref()));
            let Some(key) = key else {
                continue;
            };
            if phase == "live" && obs.money.is_some() && seen_live.insert((round, key.clone())) {
                scan.live_obs.entry(round).or_default().push(RawObs {
                    moment: "first_live",
                    ..obs.clone()
                });
            }
            if let Some(alive) = obs.alive {
                scan.last_alive.insert(
                    (round, key),
                    RawAlive {
                        id: obs.steam_id,
                        name: obs.name,
                        side: obs.side,
                        alive,
                    },
                );
            }
        }
    }
    scan
}

fn perspective_for(
    tracker: &LiveTracker,
    ledger: &ObservationLedger,
    overrides: &ManualOverrides,
) -> EconomyPerspective {
    let latest_public = ledger.rounds().last().and_then(|r| r.public.as_ref());
    let local_obs = tracker.local_observation.as_ref();
    let local_player_id = tracker
        .local_steam_id
        .clone()
        .or_else(|| local_obs.and_then(|o| o.steam_id.clone()))
        .or_else(|| latest_public.and_then(|p| p.local_player_id.clone()));
    let local_player_name = local_obs
        .and_then(|o| o.name.clone())
        .or_else(|| latest_public.and_then(|p| p.local_player_name.clone()));
    let manual_enemy_side = overrides
        .enemy_team
        .as_ref()
        .and_then(|e| e.side())
        .or_else(|| {
            overrides
                .team
                .as_ref()
                .and_then(|t| t.side())
                .map(Side::opposite)
        });
    let local_side = tracker
        .local_side()
        .or_else(|| latest_public.and_then(|p| p.local_side))
        .or_else(|| manual_enemy_side.map(Side::opposite));
    let enemy_side = manual_enemy_side.or_else(|| local_side.map(Side::opposite));
    EconomyPerspective {
        local_side,
        local_player_id,
        local_player_name,
        enemy_side,
    }
}

fn resolve_target_side(
    parsed: &ParsedRequest,
    perspective: &EconomyPerspective,
) -> Result<Side, ProtocolError> {
    let subject_side = match &parsed.subject {
        None => None,
        Some(Value::String(text)) => {
            let trimmed = text.trim();
            let subject = match trimmed {
                "ownTeam" | "own_team" | "own" => EconomySubject::OwnTeam,
                "enemyTeam" | "enemy_team" | "enemy" => EconomySubject::EnemyTeam,
                "localPlayer" | "local_player" | "local" => EconomySubject::LocalPlayer,
                "CT" | "ct" => EconomySubject::Team { side: Side::CT },
                "T" | "t" => EconomySubject::Team { side: Side::T },
                other => {
                    return Err(ProtocolError::invalid_request(format!(
                        "invalid subject string: {other}"
                    )))
                }
            };
            let resolved = subject.resolve(perspective).ok_or_else(|| {
                ProtocolError::invalid_request(
                    "subject could not be resolved from persisted session perspective",
                )
            })?;
            Some(resolved.side())
        }
        Some(value) => {
            let subject: EconomySubject = serde_json::from_value(value.clone())
                .map_err(|err| ProtocolError::invalid_request(format!("invalid subject: {err}")))?;
            let resolved = subject.resolve(perspective).ok_or_else(|| {
                ProtocolError::invalid_request(
                    "subject could not be resolved from persisted session perspective",
                )
            })?;
            Some(resolved.side())
        }
    };
    match (parsed.side, subject_side) {
        (Some(side), Some(subject)) if side != subject => Err(ProtocolError::invalid_request(
            "side and subject resolve to different teams",
        )),
        (Some(side), _) => Ok(side),
        (None, Some(side)) => Ok(side),
        (None, None) => EconomySubject::OwnTeam
            .resolve(perspective)
            .map(|resolved| resolved.side())
            .ok_or_else(|| {
                ProtocolError::invalid_request(
                    "side or subject is required when the local team side is unknown",
                )
            }),
    }
}

fn register_identity(
    roster: &mut Vec<IdentityEntry>,
    id: Option<&str>,
    name: Option<&str>,
    source: &str,
) -> Option<usize> {
    let id_clean = id.and_then(non_empty);
    let name_clean = name.and_then(non_empty);
    if id_clean.is_none() && name_clean.is_none() {
        return None;
    }
    let id_norm = norm_opt(id_clean.as_deref());
    let name_norm = norm_opt(name_clean.as_deref());
    let found = roster.iter().position(|entry| {
        (id_norm.is_some() && entry.id_norm == id_norm)
            || (name_norm.is_some() && entry.name_norm == name_norm)
            || (id_norm.is_some() && entry.name_norm == id_norm)
            || (name_norm.is_some() && entry.id_norm == name_norm)
    });
    match found {
        Some(index) => {
            let entry = &mut roster[index];
            if entry.player_id.is_none() {
                entry.player_id = id_clean;
            }
            if entry.name.is_none() {
                entry.name = name_clean;
            }
            entry.id_norm = norm_opt(entry.player_id.as_deref());
            entry.name_norm = norm_opt(entry.name.as_deref());
            entry.sources.insert(source.to_string());
            Some(index)
        }
        None => {
            roster.push(IdentityEntry {
                player_id: id_clean,
                name: name_clean,
                id_norm,
                name_norm,
                sources: BTreeSet::from([source.to_string()]),
            });
            Some(roster.len() - 1)
        }
    }
}

fn find_roster_index(
    roster: &[IdentityEntry],
    id: Option<&str>,
    name: Option<&str>,
) -> Option<usize> {
    let id_norm = norm_opt(id);
    let name_norm = norm_opt(name);
    roster.iter().position(|entry| {
        (id_norm.is_some() && (entry.id_norm == id_norm || entry.name_norm == id_norm))
            || (name_norm.is_some() && (entry.name_norm == name_norm || entry.id_norm == name_norm))
    })
}

fn ledger_obs_from_source(source: Source) -> (&'static str, u8, Option<f32>) {
    match source {
        Source::Gsi => ("ledger_gsi", 4, Some(1.0)),
        Source::Manual => ("ledger_manual", 3, Some(1.0)),
        Source::Vision => ("ledger_vision", 2, Some(0.8)),
        Source::Inferred => ("ledger_inferred", 1, Some(0.5)),
        Source::Rules => ("ledger_rules", 1, Some(0.8)),
        Source::Unknown => ("ledger_unknown", 0, None),
    }
}

fn is_post_buy_moment(moment: Option<&str>) -> bool {
    match moment.map(|value| value.trim().to_ascii_lowercase()) {
        None => true,
        Some(value) => !matches!(
            value.as_str(),
            "round_end" | "round_over" | "over" | "gameover" | "end"
        ),
    }
}

fn money_from_pre_spent(pre: Option<i32>, spent: Option<i32>) -> Option<f64> {
    match (pre, spent) {
        (Some(pre), Some(spent)) => Some((pre - spent).max(0) as f64),
        _ => None,
    }
}

fn collect_manual_players(
    overrides: &ManualOverrides,
    target: Side,
    perspective: &EconomyPerspective,
) -> Vec<(Option<String>, Option<String>, Option<f64>)> {
    let mut out = Vec::new();
    let is_local_target = perspective.local_side == Some(target);
    let is_enemy_target = perspective.enemy_side == Some(target);
    if is_local_target {
        if let Some(local) = overrides.local_player.as_ref() {
            let id = perspective.local_player_id.clone();
            let name = local
                .name
                .clone()
                .or_else(|| perspective.local_player_name.clone());
            out.push((id, name, local.money.map(|v| v as f64)));
        }
        if let Some(teammates) = overrides.teammates.as_ref() {
            for (key, player) in teammates {
                match player.side {
                    Some(side) if side != target => continue,
                    None if perspective.local_side != Some(target) => continue,
                    _ => {}
                }
                let (id, name) = player_identity_parts(key, player);
                out.push((id, name, player.money.map(|v| v as f64)));
            }
        }
    }
    if is_enemy_target {
        if let Some(enemy) = overrides.enemy_team.as_ref() {
            if let Some(players) = enemy.players.as_ref() {
                for (key, player) in players {
                    match player.side.or(enemy.side()) {
                        Some(side) if side != target => continue,
                        None if perspective.enemy_side != Some(target) => continue,
                        _ => {}
                    }
                    let (id, name) = player_identity_parts(key, player);
                    out.push((id, name, player.money.map(|v| v as f64)));
                }
            }
        }
    }
    out
}

fn player_identity_parts(key: &str, player: &PlayerOverride) -> (Option<String>, Option<String>) {
    let key_trim = key.trim();
    let looks_like_id = key_trim.chars().all(|c| c.is_ascii_digit()) && key_trim.len() >= 5;
    let name = player
        .name
        .clone()
        .or_else(|| (!looks_like_id).then(|| key_trim.to_string()));
    let id = looks_like_id.then(|| key_trim.to_string());
    (id, name)
}

fn collect_manual_team_total(
    overrides: &ManualOverrides,
    target: Side,
    perspective: &EconomyPerspective,
) -> Option<f64> {
    if perspective.local_side == Some(target) {
        if let Some(team) = overrides.team.as_ref() {
            let matches = match team.side() {
                Some(side) => side == target,
                None => perspective.local_side == Some(target),
            };
            if matches {
                if let Some(avg) = team.average_money() {
                    return Some(avg as f64 * 5.0);
                }
            }
        }
    }
    if perspective.enemy_side == Some(target) {
        if let Some(enemy) = overrides.enemy_team.as_ref() {
            let matches = match enemy.side() {
                Some(side) => side == target,
                None => perspective.enemy_side == Some(target),
            };
            if matches {
                if let Some(avg) = enemy.average_money() {
                    return Some(avg as f64 * 5.0);
                }
            }
        }
    }
    None
}

fn parse_reason_label(label: &str, winner: Side) -> Option<RoundEndReason> {
    match label.trim().to_ascii_lowercase().as_str() {
        "bomb_exploded" | "exploded" | "bomb_explode" => Some(RoundEndReason::BombExploded),
        "bomb_defused" | "defused" | "defuse" => Some(RoundEndReason::BombDefused),
        "t_killed" => Some(RoundEndReason::TKilled),
        "ct_killed" => Some(RoundEndReason::CtKilled),
        "time_ran_out" | "timeout" | "time" | "time_ran_out_zero" => {
            Some(RoundEndReason::TimeRanOut)
        }
        "elimination" | "eliminated" => Some(match winner {
            Side::CT => RoundEndReason::TKilled,
            Side::T => RoundEndReason::CtKilled,
        }),
        "unknown" | "" => None,
        _ => None,
    }
}

fn kill_identity_keys(kill: &KillObservation) -> (Option<String>, Option<String>) {
    let attacker = norm_opt(
        kill.attacker_id
            .as_deref()
            .or(kill.attacker_name.as_deref()),
    );
    let victim = norm_opt(kill.victim_id.as_deref().or(kill.victim_name.as_deref()));
    (attacker, victim)
}

fn kill_award_for(
    rules: &RuleTable,
    behavior: &EnemyBehaviorCalibration,
    kill: &KillObservation,
) -> f64 {
    if kill.teamkill.unwrap_or(false) {
        return rules.teamkill_penalty as f64;
    }
    match kill.weapon.as_deref() {
        Some(weapon) => {
            let value = rules.kill_award(weapon, false);
            if value == 0
                && !matches!(
                    gegenschlag_core::rules::canonical_weapon_key(weapon).as_str(),
                    "world" | "planted_c4" | "c4" | ""
                )
            {
                behavior.unknown_weapon_award_mean
            } else {
                value as f64
            }
        }
        None => behavior.unknown_weapon_award_mean,
    }
}

fn build_round_schema(
    round: u32,
    tracker: &LiveTracker,
    ledger: &ObservationLedger,
    use_ledger: bool,
) -> Result<RoundSchema, ProtocolError> {
    let recorded = tracker.recorded_rounds.get(&round).ok_or_else(|| {
        ProtocolError::invalid_request(format!("round {round} is not a completed recorded round"))
    })?;
    let ledger_round = if use_ledger {
        ledger.round(round).cloned()
    } else {
        None
    };
    let mut schema = RoundSchema {
        round,
        winner: recorded.winner,
        reason: recorded.reason,
        planted: recorded.planted,
        defused: recorded.defused,
        ledger_round,
        kills: Vec::new(),
        planter_id: None,
        planter_name: None,
        defuser_id: None,
        defuser_name: None,
    };
    if let Some(ledger_round) = schema.ledger_round.as_ref() {
        if let Some(outcome) = ledger_round.outcome.as_ref() {
            if let Some(winner) = outcome.winner {
                schema.winner = winner;
            }
            if let Some(reason_text) = outcome.reason.as_deref() {
                if let Some(reason) = parse_reason_label(reason_text, schema.winner) {
                    schema.reason = Some(reason);
                }
            }
            if outcome.planted == Some(true) {
                schema.planted = Some(true);
            }
            if outcome.defused == Some(true) {
                schema.defused = Some(true);
            }
            if outcome.exploded == Some(true) {
                schema.reason = Some(RoundEndReason::BombExploded);
                schema.planted = Some(true);
            }
            schema.planter_id = outcome.planter_id.clone();
            schema.planter_name = outcome.planter_name.clone();
            schema.defuser_id = outcome.defuser_id.clone();
            schema.defuser_name = outcome.defuser_name.clone();
            if outcome.planter_id.is_some()
                || outcome.planter_name.is_some()
                || outcome.defuser_id.is_some()
                || outcome.defuser_name.is_some()
            {
                schema.planted = Some(true);
            }
            if outcome.defused == Some(true) && schema.reason.is_none() {
                schema.reason = Some(RoundEndReason::BombDefused);
            }
        }
        for bomb in &ledger_round.bomb_events {
            match bomb.kind {
                gegenschlag_core::vision::BombEventKind::Planted => {
                    schema.planted = Some(true);
                    if schema.planter_id.is_none() {
                        schema.planter_id = bomb.player_id.clone();
                    }
                    if schema.planter_name.is_none() {
                        schema.planter_name = bomb.player_name.clone();
                    }
                }
                gegenschlag_core::vision::BombEventKind::Defused => {
                    schema.planted = Some(true);
                    schema.defused = Some(true);
                    if schema.reason.is_none() {
                        schema.reason = Some(RoundEndReason::BombDefused);
                    }
                    if schema.defuser_id.is_none() {
                        schema.defuser_id = bomb.player_id.clone();
                    }
                    if schema.defuser_name.is_none() {
                        schema.defuser_name = bomb.player_name.clone();
                    }
                }
                gegenschlag_core::vision::BombEventKind::Exploded => {
                    schema.planted = Some(true);
                    schema.reason = Some(RoundEndReason::BombExploded);
                }
                _ => {}
            }
        }
        schema.kills = ledger_round.kills.clone();
    }
    if schema.reason.is_none() {
        if let Some(bomb_state) = recorded.bomb_state.as_deref() {
            schema.reason = match bomb_state.trim().to_ascii_lowercase().as_str() {
                "defused" => Some(RoundEndReason::BombDefused),
                "exploded" => Some(RoundEndReason::BombExploded),
                _ => None,
            };
        }
    }
    if schema.planted.is_none() {
        schema.planted = Some(
            schema.defused.unwrap_or(false)
                || matches!(
                    recorded.bomb_state.as_deref(),
                    Some("planted" | "defused" | "exploded")
                ),
        );
    }
    if schema.defused.is_none() {
        schema.defused = Some(schema.reason == Some(RoundEndReason::BombDefused));
    }
    Ok(schema)
}

fn key_matches_identity(
    roster: &[IdentityEntry],
    index: usize,
    id: Option<&str>,
    name: Option<&str>,
) -> bool {
    let Some(entry) = roster.get(index) else {
        return false;
    };
    let id_norm = norm_opt(id);
    let name_norm = norm_opt(name);
    (id_norm.is_some() && (entry.id_norm == id_norm || entry.name_norm == id_norm))
        || (name_norm.is_some() && (entry.name_norm == name_norm || entry.id_norm == name_norm))
}

#[allow(clippy::too_many_arguments)]
fn build_input_observation(
    round: u32,
    side: Side,
    roster: &[IdentityEntry],
    raw_scan: &RawScan,
    ledger: &ObservationLedger,
    manual_players: &[(Option<String>, Option<String>, Option<f64>)],
    caller_round: Option<&CallerObservationInput>,
    options: &ValidatedOptions,
    tracker: &LiveTracker,
    perspective: &EconomyPerspective,
    overrides: &ManualOverrides,
    behavior: &EnemyBehaviorCalibration,
) -> (Option<DerivedObs>, BTreeMap<usize, DerivedObs>) {
    let mut player_obs: BTreeMap<usize, DerivedObs> = BTreeMap::new();
    let mut team_obs: Option<DerivedObs> = None;

    // Raw GSI live snapshots (direct GSI facts).
    if options.use_raw_snapshots {
        if let Some(rows) = raw_scan.live_obs.get(&round) {
            for row in rows {
                if row.side != side {
                    continue;
                }
                let Some(money) = row.money else {
                    continue;
                };
                let Some(index) =
                    find_roster_index(roster, row.steam_id.as_deref(), row.name.as_deref())
                else {
                    continue;
                };
                let candidate = DerivedObs {
                    value: money,
                    sigma: options.player_sigma,
                    source: row.source.to_string(),
                    confidence: Some(1.0),
                    moment: Some(row.moment.to_string()),
                    precedence: 5,
                };
                let replace = player_obs
                    .get(&index)
                    .map(|existing| candidate.precedence > existing.precedence)
                    .unwrap_or(true);
                if replace {
                    player_obs.insert(index, candidate);
                }
            }
        }
    }

    // Normalized observation ledger rows (scoreboard/player state).
    if options.use_ledger_observations {
        if let Some(ledger_round) = ledger.round(round) {
            let mut consider = |id: Option<&str>,
                                name: Option<&str>,
                                row_side: Option<Side>,
                                moment: Option<&str>,
                                money: Option<f64>,
                                source: Source,
                                confidence: f32| {
                let Some(money) = money else {
                    return;
                };
                if !is_post_buy_moment(moment) {
                    return;
                }
                let Some(index) = find_roster_index(roster, id, name) else {
                    return;
                };
                if let Some(row_side) = row_side {
                    if row_side != side {
                        return;
                    }
                }
                let (label, precedence, default_conf) = ledger_obs_from_source(source);
                let candidate = DerivedObs {
                    value: money,
                    sigma: options.player_sigma,
                    source: label.to_string(),
                    confidence: Some(confidence.max(default_conf.unwrap_or(0.0))),
                    moment: moment.map(str::to_string),
                    precedence,
                };
                let replace = player_obs
                    .get(&index)
                    .map(|existing| candidate.precedence > existing.precedence)
                    .unwrap_or(true);
                if replace {
                    player_obs.insert(index, candidate);
                }
            };
            for row in &ledger_round.scoreboard {
                let money = row
                    .money
                    .map(|v| v as f64)
                    .or_else(|| money_from_pre_spent(row.pre_buy_money, row.spent));
                consider(
                    row.player_id.as_deref(),
                    row.name.as_deref(),
                    row.side,
                    row.moment.as_deref(),
                    money,
                    row.source,
                    row.confidence,
                );
            }
            for player in &ledger_round.players {
                let money = player
                    .money
                    .map(|v| v as f64)
                    .or_else(|| money_from_pre_spent(player.pre_buy_money, player.spent));
                consider(
                    player.player_id.as_deref(),
                    player.name.as_deref(),
                    player.side,
                    player.moment.as_deref(),
                    money,
                    player.source,
                    player.confidence,
                );
            }
        }
    }

    // Static session-level manual weak observations (fallback / manual
    // precedence over vision, below direct GSI). Applied only when no direct
    // GSI snapshot exists for that player/round.
    if options.include_manual_observations {
        for (id, name, money) in manual_players {
            let Some(index) = find_roster_index(roster, id.as_deref(), name.as_deref()) else {
                continue;
            };
            let existing = player_obs.get(&index);
            let direct_gsi = existing.map(|o| o.precedence >= 4).unwrap_or(false);
            if direct_gsi {
                continue;
            }
            if let Some(money) = money {
                let candidate = DerivedObs {
                    value: *money,
                    sigma: options.manual_sigma,
                    source: "manual_static".to_string(),
                    confidence: Some(0.5),
                    moment: None,
                    precedence: 3,
                };
                let replace = existing
                    .map(|old| candidate.precedence > old.precedence)
                    .unwrap_or(true);
                if replace {
                    player_obs.insert(index, candidate);
                }
            }
        }
        if let Some(total) = collect_manual_team_total(overrides, side, perspective) {
            team_obs = Some(DerivedObs {
                value: total,
                sigma: options.manual_sigma,
                source: "manual_static".to_string(),
                confidence: Some(0.5),
                moment: None,
                precedence: 3,
            });
        }
    }

    // Caller-supplied observations override derived evidence for the round.
    if let Some(caller) = caller_round {
        if let Some(value) = caller.team_post_buy {
            let sigma = caller
                .team_sigma
                .or(options.caller_sigma)
                .unwrap_or(options.team_sigma);
            team_obs = Some(DerivedObs {
                value,
                sigma,
                source: "caller".to_string(),
                confidence: Some(1.0),
                moment: None,
                precedence: 6,
            });
        }
        for player in &caller.players {
            let Some(value) = player.post_buy else {
                continue;
            };
            let Some(index) =
                find_roster_index(roster, player.player_id.as_deref(), player.name.as_deref())
            else {
                continue;
            };
            let sigma = player
                .sigma
                .or(options.caller_sigma)
                .unwrap_or(options.player_sigma);
            player_obs.insert(
                index,
                DerivedObs {
                    value,
                    sigma,
                    source: "caller".to_string(),
                    confidence: Some(1.0),
                    moment: None,
                    precedence: 6,
                },
            );
        }
    }
    let _ = (tracker, behavior);
    (team_obs, player_obs)
}

fn compute_prefix_priors(
    parts: &SessionSmoothingParts<'_>,
    raw_scan: &RawScan,
    recorded_rounds: &[u32],
    target_side: Side,
    options: &ValidatedOptions,
) -> BTreeMap<u32, PrefixPrior> {
    let mut priors = BTreeMap::new();
    if options.causal_prior != "prefix" {
        return priors;
    }
    let mut batches_by_round: BTreeMap<u32, Vec<&EconomyObservationBatch>> = BTreeMap::new();
    if options.use_ledger_observations {
        for batch in parts.batches {
            batches_by_round.entry(batch.round).or_default().push(batch);
        }
    }
    let mut prefix_ledger = ObservationLedger::new();
    let mut ingested_rounds: BTreeSet<u32> = BTreeSet::new();
    let policy = AdaptivePolicy::builtin();
    let mut all_batch_rounds: Vec<u32> = batches_by_round.keys().copied().collect();
    all_batch_rounds.sort_unstable();
    for &round in recorded_rounds {
        for &batch_round in &all_batch_rounds {
            if batch_round >= round {
                break;
            }
            if ingested_rounds.insert(batch_round) {
                if let Some(batches) = batches_by_round.get(&batch_round) {
                    for batch in batches {
                        let _ = prefix_ledger.ingest_batch(batch);
                    }
                }
            }
        }
        let Some(prefix_tracker) = raw_scan.prefix_trackers.get(&round) else {
            continue;
        };
        let options_estimate = EstimateOptions {
            strategy: Some("generic-rules".to_string()),
            ..Default::default()
        };
        let Ok(response) = economy_runtime::estimate_subjects(
            prefix_tracker,
            parts.model,
            parts.overrides,
            &prefix_ledger,
            &policy,
            vec![EconomySubject::team(target_side)],
            Some("generic-rules"),
            options_estimate,
        ) else {
            continue;
        };
        let Some(estimate) = response.estimates.into_iter().next() else {
            continue;
        };
        let band = |key: &str| -> Option<(f64, f64, f64)> {
            let metric = estimate.metric(key)?;
            let point = metric.point?;
            let low = metric.low.unwrap_or(point);
            let high = metric.high.unwrap_or(point);
            if !point.is_finite() || !low.is_finite() || !high.is_finite() {
                return None;
            }
            Some((point, low.min(point), high.max(point)))
        };
        let pre = band(METRIC_PRE_BUY_MONEY);
        let post = band(METRIC_POST_BUY_MONEY);
        let spent = band(METRIC_SPENT);
        let sigma_from = |(_point, low, high): (f64, f64, f64), floor: f64| -> f64 {
            let width = (high - low).max(0.0);
            (width / (2.0 * Z80)).max(floor)
        };
        let prior = PrefixPrior {
            pre_point: pre.map(|b| b.0.max(0.0)),
            pre_sigma: pre.map(|b| sigma_from(b, 400.0)),
            post_point: post.map(|b| b.0.max(0.0)),
            post_sigma: post.map(|b| sigma_from(b, 400.0)),
            spent_point: spent.map(|b| b.0.max(0.0)),
            spent_sigma: spent.map(|b| sigma_from(b, 400.0)),
        };
        if prior.pre_point.is_some() || prior.post_point.is_some() || prior.spent_point.is_some() {
            priors.insert(round, prior);
        }
    }
    priors
}

#[allow(clippy::too_many_arguments)]
fn derive_income_and_schema(
    schema: &RoundSchema,
    tracker: &LiveTracker,
    raw_scan: &RawScan,
    roster: &[IdentityEntry],
    target_side: Side,
    rules: &RuleTable,
    behavior: &EnemyBehaviorCalibration,
    loss_tracker: &mut LossBonusTracker,
) -> (f64, f64, Vec<String>, Vec<String>, Vec<f64>) {
    let round = schema.round;
    let update = loss_tracker.record_round_with(rules, round, schema.winner);
    let recorded = tracker.recorded_rounds.get(&round);
    let winner = schema.winner;
    let target_won = winner == target_side;
    let reason = schema.reason.unwrap_or(RoundEndReason::Unknown);
    let planted = schema.planted.unwrap_or(false);
    let defused = schema.defused.unwrap_or(false);
    let timeout_zero =
        target_side == Side::T && !target_won && reason == RoundEndReason::TimeRanOut && !planted;

    let mut income_basis = Vec::new();
    let mut unknowns = Vec::new();
    let mut assumptions = Vec::new();

    // T deaths for CT team kill bonus and timeout-zero loss bonuses.
    let mut t_death_keys: BTreeSet<String> = BTreeSet::new();
    let mut attacker_awards: BTreeMap<String, f64> = BTreeMap::new();
    let mut killed_target_keys: BTreeSet<String> = BTreeSet::new();
    let mut total_kill_awards = 0.0;
    let kills_available = !schema.kills.is_empty();
    if kills_available {
        for kill in &schema.kills {
            let (attacker_key, victim_key) = kill_identity_keys(kill);
            if let Some(victim_key) = victim_key.as_ref() {
                let victim_is_t = kill.victim_side == Some(Side::T)
                    || (kill.victim_side.is_none()
                        && target_side == Side::T
                        && find_roster_index(
                            roster,
                            kill.victim_id.as_deref(),
                            kill.victim_name.as_deref(),
                        )
                        .is_some());
                if victim_is_t {
                    t_death_keys.insert(victim_key.clone());
                }
                if target_side == Side::T
                    && (kill.victim_side == Some(Side::T)
                        || find_roster_index(
                            roster,
                            kill.victim_id.as_deref(),
                            kill.victim_name.as_deref(),
                        )
                        .is_some())
                {
                    killed_target_keys.insert(victim_key.clone());
                }
            }
            if kill.suicide.unwrap_or(false) {
                continue;
            }
            let attacker_is_target = match kill.attacker_side {
                Some(side) => side == target_side,
                None => find_roster_index(
                    roster,
                    kill.attacker_id.as_deref(),
                    kill.attacker_name.as_deref(),
                )
                .is_some(),
            };
            if !attacker_is_target {
                continue;
            }
            let award = kill_award_for(rules, behavior, kill);
            total_kill_awards += award;
            if let Some(key) = attacker_key {
                *attacker_awards.entry(key).or_insert(0.0) += award;
            }
        }
    }
    let t_deaths_known: Option<u32> = if kills_available {
        Some(t_death_keys.len() as u32)
    } else {
        let alive_rows: Vec<&RawAlive> = raw_scan
            .last_alive
            .iter()
            .filter(|((r, _), row)| *r == round && row.side == Side::T)
            .map(|(_, row)| row)
            .collect();
        if alive_rows.len() >= 5 {
            let alive_count = alive_rows.iter().filter(|row| row.alive).count();
            Some(5usize.saturating_sub(alive_count) as u32)
        } else {
            None
        }
    };

    let loss_paid = if target_won {
        0
    } else {
        let paid = if target_side == Side::CT {
            recorded
                .and_then(|r| r.ct_loss_paid)
                .or(update.ct_loss_paid)
        } else {
            recorded.and_then(|r| r.t_loss_paid).or(update.t_loss_paid)
        };
        paid.unwrap_or_else(|| {
            if target_side == Side::CT {
                if recorded.is_some() {
                    tracker
                        .loss_tracker
                        .preview_loss_paid_with(rules, Side::CT, round)
                } else {
                    0
                }
            } else if recorded.is_some() {
                tracker
                    .loss_tracker
                    .preview_loss_paid_with(rules, Side::T, round)
            } else {
                0
            }
        })
    };

    let mut team_income = 0.0f64;
    let mut income_sigma = 0.0f64;

    if target_won {
        let win_income = rules.win_income(reason) as f64 * 5.0;
        team_income += win_income;
        income_basis.push(format!(
            "win reward ${:.0} x5 ({})",
            rules.win_income(reason),
            if reason.is_objective() {
                "objective"
            } else {
                "elimination/time"
            }
        ));
        if target_side == Side::CT && defused {
            team_income += rules.defuser_bonus as f64;
            income_basis.push(format!("defuser bonus ${}", rules.defuser_bonus));
        }
        if target_side == Side::T && planted {
            team_income += rules.planter_bonus as f64;
            income_basis.push(format!("planter bonus ${}", rules.planter_bonus));
        }
    } else if timeout_zero {
        let (deaths, known) = if kills_available {
            (killed_target_keys.len() as u32, true)
        } else {
            let mut dead = 0u32;
            let mut uncertain = 5usize.saturating_sub(roster.len());
            for (index, _entry) in roster.iter().enumerate() {
                let row = raw_scan.last_alive.iter().find(|((r, _), row)| {
                    *r == round
                        && row.side == target_side
                        && key_matches_identity(
                            roster,
                            index,
                            row.id.as_deref(),
                            row.name.as_deref(),
                        )
                });
                match row {
                    Some((_, row)) if !row.alive => dead += 1,
                    Some(_) => {}
                    None => uncertain += 1,
                }
            }
            assumptions.push(format!(
                "timeout with no plant: {dead} known dead T players paid loss bonus; {uncertain} slots alive/unobserved assumed alive"
            ));
            let sigma = uncertain as f64 * loss_paid as f64 * 0.5;
            income_sigma = (income_sigma * income_sigma + sigma * sigma).sqrt();
            (dead, true)
        };
        team_income += loss_paid as f64 * deaths as f64;
        income_basis.push(format!(
            "timeout-zero loss bonus ${} x{} T deaths{}",
            loss_paid,
            deaths,
            if known { "" } else { " (unknown)" }
        ));
        if !known {
            income_sigma = (income_sigma * income_sigma + 1500.0 * 1500.0).sqrt();
            unknowns.push(
                "timeout-zero T deaths not observable from saved evidence; loss-bonus slice uncertain (assumed 0)"
                    .to_string(),
            );
        }
        if target_side == Side::T && planted {
            team_income += rules.planter_bonus as f64;
        }
    } else {
        team_income += loss_paid as f64 * 5.0;
        income_basis.push(format!("loss bonus ${} x5", loss_paid));
        if target_side == Side::T && planted && defused {
            team_income += rules.t_defused_bonus as f64 * 5.0;
            income_basis.push(format!("T-defused bonus ${} x5", rules.t_defused_bonus));
        }
        if target_side == Side::T && planted {
            team_income += rules.planter_bonus as f64;
            income_basis.push(format!("planter bonus ${}", rules.planter_bonus));
        }
    }

    if target_side == Side::CT {
        if let Some(deaths) = t_deaths_known {
            let bonus = rules.ct_team_kill_bonus_per_death as f64 * deaths as f64 * 5.0;
            if bonus != 0.0 {
                team_income += bonus;
                income_basis.push(format!(
                    "CT team kill bonus ${} x {} T deaths x5",
                    rules.ct_team_kill_bonus_per_death, deaths
                ));
            }
        } else {
            let sigma = 350.0;
            income_sigma = (income_sigma * income_sigma + sigma * sigma).sqrt();
            unknowns.push(
                "T death count not observable for CT team-kill bonus; assumed 0 with uncertainty"
                    .to_string(),
            );
        }
    }

    if kills_available {
        team_income += total_kill_awards;
        income_basis.push(format!(
            "observed kill awards ${:.0} ({} kills)",
            total_kill_awards,
            schema.kills.len()
        ));
    } else {
        let sigma = 650.0;
        income_sigma = (income_sigma * income_sigma + sigma * sigma).sqrt();
        unknowns.push(
            "killfeed/kill awards not observed in saved session; team income excludes kill awards with uncertainty"
                .to_string(),
        );
    }

    // Per-known-player rules income (reconciliation residual is distributed
    // later across unknown slots or matched players).
    let mut known_incomes = vec![0.0f64; roster.len()];
    for (index, entry) in roster.iter().enumerate() {
        let dead_from_kills = schema.kills.iter().any(|kill| {
            if kill.suicide.unwrap_or(false) {
                return false;
            }
            let victim_key = norm_opt(kill.victim_id.as_deref().or(kill.victim_name.as_deref()));
            let matches_identity = victim_key.is_some()
                && (entry.id_norm == victim_key
                    || entry.name_norm == victim_key
                    || norm_opt(entry.player_id.as_deref()) == victim_key
                    || norm_opt(entry.name.as_deref()) == victim_key);
            matches_identity
                && (kill.victim_side.is_none() || kill.victim_side == Some(target_side))
        });
        let alive = if dead_from_kills {
            false
        } else {
            raw_scan
                .last_alive
                .iter()
                .find(|((r, _), row)| {
                    *r == round
                        && row.side == target_side
                        && key_matches_identity(
                            roster,
                            index,
                            row.id.as_deref(),
                            row.name.as_deref(),
                        )
                })
                .map(|(_, row)| row.alive)
                .unwrap_or(true)
        };
        let is_planter = target_side == Side::T
            && planted
            && key_matches_identity(
                roster,
                index,
                schema.planter_id.as_deref(),
                schema.planter_name.as_deref(),
            );
        let is_defuser = target_side == Side::CT
            && target_won
            && defused
            && key_matches_identity(
                roster,
                index,
                schema.defuser_id.as_deref(),
                schema.defuser_name.as_deref(),
            );
        let kill_awards: f64 = attacker_awards
            .iter()
            .filter(|(key, _)| {
                entry.id_norm.as_deref() == Some(key.as_str())
                    || entry.name_norm.as_deref() == Some(key.as_str())
            })
            .map(|(_, award)| *award)
            .sum();
        let input = RoundIncomeInput {
            side: target_side,
            alive,
            won: target_won,
            reason,
            planted,
            defused,
            is_defuser,
            is_planter,
            t_deaths: t_deaths_known.unwrap_or(0),
            loss_bonus: if target_won { 0 } else { loss_paid },
            kill_awards: kill_awards.round() as i32,
        };
        known_incomes[index] = compute_round_income_with(&input, rules).total as f64;
    }
    income_basis.extend(assumptions);
    unknowns.retain(|note| !income_basis.iter().any(|basis| basis == note));
    (
        team_income.max(0.0),
        income_sigma,
        income_basis,
        unknowns,
        known_incomes,
    )
}

fn source_names(sources: &BTreeSet<String>) -> Vec<String> {
    sources.iter().cloned().collect()
}

fn select_rounds(selection: &RoundSelection, available: &[u32]) -> Result<Vec<u32>, ProtocolError> {
    match selection {
        RoundSelection::All => Ok(available.to_vec()),
        RoundSelection::List(requested) => {
            for round in requested {
                if !available.contains(round) {
                    return Err(ProtocolError::invalid_request(format!(
                        "round {round} is not a completed recorded round (available: {available:?})"
                    )));
                }
            }
            Ok(requested.clone())
        }
        RoundSelection::Range { from, to } => {
            let selected: Vec<u32> = available
                .iter()
                .copied()
                .filter(|round| {
                    from.map(|f| *round >= f).unwrap_or(true)
                        && to.map(|t| *round <= t).unwrap_or(true)
                })
                .collect();
            if selected.is_empty() {
                return Err(ProtocolError::invalid_request(format!(
                    "round selection matched no completed rounds (available: {available:?})"
                )));
            }
            Ok(selected)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_prior_input(
    input: &mut SmoothingRoundInput,
    prior: &RoundPriorInput,
    is_player_mode: bool,
) -> Result<(), ProtocolError> {
    if let Some(pre) = prior.pre_buy_prior {
        validate_non_negative(pre, &format!("priors[round {}].preBuyPrior", prior.round))?;
        let sigma = prior.pre_buy_prior_sigma.ok_or_else(|| {
            ProtocolError::invalid_request(format!(
                "priors[round {}].preBuyPriorSigma is required when preBuyPrior is supplied",
                prior.round
            ))
        })?;
        validate_positive(
            sigma,
            &format!("priors[round {}].preBuyPriorSigma", prior.round),
        )?;
        input.pre_buy_prior = Some(pre);
        input.pre_buy_prior_sigma = sigma;
    }
    if let Some(post) = prior.post_buy_prior {
        validate_non_negative(post, &format!("priors[round {}].postBuyPrior", prior.round))?;
        let sigma = prior.post_buy_prior_sigma.ok_or_else(|| {
            ProtocolError::invalid_request(format!(
                "priors[round {}].postBuyPriorSigma is required when postBuyPrior is supplied",
                prior.round
            ))
        })?;
        validate_positive(
            sigma,
            &format!("priors[round {}].postBuyPriorSigma", prior.round),
        )?;
        input.post_buy_prior = Some(post);
        input.post_buy_prior_sigma = sigma;
    }
    if let Some(mean) = prior.spend_ratio_mean {
        if !mean.is_finite() || !(0.0..=1.0).contains(&mean) {
            return Err(ProtocolError::invalid_request(format!(
                "priors[round {}].spendRatioMean must be in 0..=1",
                prior.round
            )));
        }
        input.spend_ratio_mean = mean;
    }
    if let Some(sigma) = prior.spend_ratio_sigma {
        validate_positive(
            sigma,
            &format!("priors[round {}].spendRatioSigma", prior.round),
        )?;
        input.spend_ratio_sigma = sigma;
    }
    if is_player_mode {
        for player in &mut input.players {
            if prior.spend_ratio_mean.is_some() {
                player.spend_ratio_mean = input.spend_ratio_mean;
            }
            if prior.spend_ratio_sigma.is_some() {
                player.spend_ratio_sigma = input.spend_ratio_sigma;
            }
        }
    }
    Ok(())
}

/// Smooth a persisted session's completed rounds post-match (deterministic).
pub fn smooth_session(
    parts: &SessionSmoothingParts<'_>,
    params: &Value,
) -> Result<Value, ProtocolError> {
    let parsed = parse_request(params)?;
    let options = validate_options(&parsed.options)?;
    let rules = &parts.model.rules;
    let behavior = parts
        .model
        .enemy_behavior
        .clone()
        .unwrap_or_else(EnemyBehaviorCalibration::builtin);
    let perspective = perspective_for(parts.tracker, parts.ledger, parts.overrides);
    let target_side = resolve_target_side(&parsed, &perspective)?;
    let available_rounds: Vec<u32> = parts.tracker.recorded_rounds.keys().copied().collect();
    if available_rounds.is_empty() {
        return Err(ProtocolError::invalid_request(
            "session has no completed recorded rounds to smooth",
        ));
    }
    let selected_rounds = select_rounds(&parsed.rounds, &available_rounds)?;

    // Validate caller priors/observations structure early.
    let mut caller_priors: BTreeMap<u32, RoundPriorInput> = BTreeMap::new();
    for prior in &parsed.priors {
        if prior.round == 0 {
            return Err(ProtocolError::invalid_request(
                "priors[].round must be >= 1",
            ));
        }
        if caller_priors.insert(prior.round, prior.clone()).is_some() {
            return Err(ProtocolError::invalid_request(format!(
                "duplicate priors entry for round {}",
                prior.round
            )));
        }
        if prior.pre_buy_prior.is_some() && prior.pre_buy_prior_sigma.is_none() {
            return Err(ProtocolError::invalid_request(format!(
                "priors[round {}].preBuyPriorSigma is required when preBuyPrior is supplied",
                prior.round
            )));
        }
        if prior.post_buy_prior.is_some() && prior.post_buy_prior_sigma.is_none() {
            return Err(ProtocolError::invalid_request(format!(
                "priors[round {}].postBuyPriorSigma is required when postBuyPrior is supplied",
                prior.round
            )));
        }
    }
    let mut caller_observations: BTreeMap<u32, CallerObservationInput> = BTreeMap::new();
    for obs in &parsed.observations {
        if obs.round == 0 {
            return Err(ProtocolError::invalid_request(
                "observations[].round must be >= 1",
            ));
        }
        if let Some(value) = obs.team_post_buy {
            validate_non_negative(
                value,
                &format!("observations[round {}].teamPostBuy", obs.round),
            )?;
        }
        if let Some(sigma) = obs.team_sigma {
            validate_positive(
                sigma,
                &format!("observations[round {}].teamSigma", obs.round),
            )?;
        }
        for (index, player) in obs.players.iter().enumerate() {
            if player.player_id.is_none() && player.name.is_none() {
                return Err(ProtocolError::invalid_request(format!(
                    "observations[round {}].players[{}] needs playerId or name",
                    obs.round, index
                )));
            }
            if let Some(value) = player.post_buy {
                validate_non_negative(
                    value,
                    &format!("observations[round {}].players[{index}].postBuy", obs.round),
                )?;
            }
            if let Some(sigma) = player.sigma {
                validate_positive(
                    sigma,
                    &format!("observations[round {}].players[{index}].sigma", obs.round),
                )?;
            }
        }
        if caller_observations.insert(obs.round, obs.clone()).is_some() {
            return Err(ProtocolError::invalid_request(format!(
                "duplicate observations entry for round {}",
                obs.round
            )));
        }
    }
    for round in caller_priors.keys() {
        if !available_rounds.contains(round) {
            return Err(ProtocolError::invalid_request(format!(
                "prior supplied for round {round}, which is not a completed recorded round"
            )));
        }
    }
    for round in caller_observations.keys() {
        if !available_rounds.contains(round) {
            return Err(ProtocolError::invalid_request(format!(
                "observation supplied for round {round}, which is not a completed recorded round"
            )));
        }
    }

    let raw_scan = scan_raw_payloads(parts.entries, rules);
    let manual_players = collect_manual_players(parts.overrides, target_side, &perspective);

    let prefix_priors =
        compute_prefix_priors(parts, &raw_scan, &available_rounds, target_side, &options);

    // Side rosters can legitimately change at half/OT resets (CS2 side swap).
    // Smooth each reset-bounded segment independently with its own roster and
    // merge outputs; within a segment the roster must be <=5 and consistent.
    let mut segments: Vec<Vec<u32>> = Vec::new();
    let mut current: Vec<u32> = Vec::new();
    for &round in &available_rounds {
        if !current.is_empty() && rules.is_half_start(round) {
            segments.push(std::mem::take(&mut current));
        }
        current.push(round);
    }
    if !current.is_empty() {
        segments.push(current);
    }

    let mut schema_by_round: BTreeMap<u32, RoundSchema> = BTreeMap::new();
    for &round in &available_rounds {
        let schema = build_round_schema(
            round,
            parts.tracker,
            parts.ledger,
            options.use_ledger_observations,
        )?;
        schema_by_round.insert(round, schema);
    }

    let mut loss_tracker = LossBonusTracker::new();
    let mut evidence_sources: BTreeSet<String> = BTreeSet::new();
    let mut global_unknowns: BTreeSet<String> = BTreeSet::new();
    let mut global_assumptions: BTreeSet<String> = BTreeSet::new();
    let mut summaries: BTreeMap<u32, InputSummary> = BTreeMap::new();
    let mut segment_results: Vec<SmoothedTeamRound> = Vec::new();
    let mut segment_meta: Vec<Value> = Vec::new();
    let mut union_roster: Vec<IdentityEntry> = Vec::new();
    let mut prefix_rounds_used = 0usize;
    let mut caller_priors_used = 0usize;
    let mut max_known_players = 0usize;
    let mut max_unknown_slots = 0usize;

    for (segment_index, segment_rounds) in segments.iter().enumerate() {
        let segment_set: BTreeSet<u32> = segment_rounds.iter().copied().collect();
        let segment_last_round = *segment_rounds.last().unwrap();

        // Build this segment's roster from evidence inside the segment.
        let mut roster: Vec<IdentityEntry> = Vec::new();
        for &round in segment_rounds {
            if let Some(rows) = raw_scan.live_obs.get(&round) {
                for row in rows {
                    if row.side == target_side {
                        register_identity(
                            &mut roster,
                            row.steam_id.as_deref(),
                            row.name.as_deref(),
                            "raw_gsi",
                        );
                    }
                }
            }
        }
        if options.use_ledger_observations {
            for &round in segment_rounds {
                let Some(ledger_round) = parts.ledger.round(round) else {
                    continue;
                };
                for entry in &ledger_round.roster {
                    if entry.side == Some(target_side) {
                        register_identity(
                            &mut roster,
                            entry.player_id.as_deref(),
                            entry.name.as_deref(),
                            "ledger_roster",
                        );
                    }
                }
                for row in &ledger_round.scoreboard {
                    if row.side == Some(target_side) {
                        register_identity(
                            &mut roster,
                            row.player_id.as_deref(),
                            row.name.as_deref(),
                            "ledger_scoreboard",
                        );
                    }
                }
                for player in &ledger_round.players {
                    if player.side == Some(target_side) {
                        register_identity(
                            &mut roster,
                            player.player_id.as_deref(),
                            player.name.as_deref(),
                            "ledger_player",
                        );
                    }
                }
            }
        }
        if options.include_manual_observations {
            for (id, name, _) in &manual_players {
                register_identity(&mut roster, id.as_deref(), name.as_deref(), "manual");
            }
        }
        for caller in caller_observations.values() {
            if !segment_set.contains(&caller.round) {
                continue;
            }
            for player in &caller.players {
                register_identity(
                    &mut roster,
                    player.player_id.as_deref(),
                    player.name.as_deref(),
                    "caller_observation",
                );
            }
        }
        if segment_last_round == *available_rounds.last().unwrap()
            && perspective.local_side == Some(target_side)
        {
            let local_id = parts
                .tracker
                .local_steam_id
                .clone()
                .or_else(|| perspective.local_player_id.clone());
            let local_name = parts
                .tracker
                .local_observation
                .as_ref()
                .and_then(|o| o.name.clone())
                .or_else(|| perspective.local_player_name.clone());
            register_identity(
                &mut roster,
                local_id.as_deref(),
                local_name.as_deref(),
                "local_anchor",
            );
        }
        // Ledger rows with side=None that match an existing segment identity.
        if options.use_ledger_observations {
            for &round in segment_rounds {
                let Some(ledger_round) = parts.ledger.round(round) else {
                    continue;
                };
                for row in &ledger_round.scoreboard {
                    if row.side.is_none() {
                        if let Some(index) = find_roster_index(
                            &roster,
                            row.player_id.as_deref(),
                            row.name.as_deref(),
                        ) {
                            let entry = &mut roster[index];
                            if entry.player_id.is_none() {
                                entry.player_id = row.player_id.clone();
                            }
                            if entry.name.is_none() {
                                entry.name = row.name.clone();
                            }
                            entry.id_norm = norm_opt(entry.player_id.as_deref());
                            entry.name_norm = norm_opt(entry.name.as_deref());
                            entry.sources.insert("ledger_scoreboard".to_string());
                        }
                    }
                }
                for player in &ledger_round.players {
                    if player.side.is_none() {
                        if let Some(index) = find_roster_index(
                            &roster,
                            player.player_id.as_deref(),
                            player.name.as_deref(),
                        ) {
                            let entry = &mut roster[index];
                            if entry.player_id.is_none() {
                                entry.player_id = player.player_id.clone();
                            }
                            if entry.name.is_none() {
                                entry.name = player.name.clone();
                            }
                            entry.id_norm = norm_opt(entry.player_id.as_deref());
                            entry.name_norm = norm_opt(entry.name.as_deref());
                            entry.sources.insert("ledger_player".to_string());
                        }
                    }
                }
            }
        }
        roster.retain(|entry| entry.player_id.is_some() || entry.name.is_some());
        if roster.len() > 5 {
            return Err(ProtocolError::invalid_request(format!(
                "saved session segment {}..{} observes {} players on side {} (max 5)",
                segment_rounds.first().copied().unwrap_or(0),
                segment_rounds.last().copied().unwrap_or(0),
                roster.len(),
                target_side.as_str()
            )));
        }
        roster.sort_by(|a, b| {
            let ka = a
                .id_norm
                .clone()
                .or_else(|| a.name_norm.clone())
                .unwrap_or_default();
            let kb = b
                .id_norm
                .clone()
                .or_else(|| b.name_norm.clone())
                .unwrap_or_default();
            ka.cmp(&kb)
        });
        for entry in &roster {
            let existing = union_roster.iter().position(|candidate| {
                (entry.id_norm.is_some() && candidate.id_norm == entry.id_norm)
                    || (entry.name_norm.is_some() && candidate.name_norm == entry.name_norm)
            });
            match existing {
                Some(index) => {
                    union_roster[index]
                        .sources
                        .extend(entry.sources.iter().cloned());
                }
                None => union_roster.push(entry.clone()),
            }
        }

        // Observations for this segment.
        let mut observations_by_round: BTreeMap<
            u32,
            (Option<DerivedObs>, BTreeMap<usize, DerivedObs>),
        > = BTreeMap::new();
        let mut has_player_obs = false;
        for &round in segment_rounds {
            let (team_obs, player_obs) = build_input_observation(
                round,
                target_side,
                &roster,
                &raw_scan,
                parts.ledger,
                &manual_players,
                caller_observations.get(&round),
                &options,
                parts.tracker,
                &perspective,
                parts.overrides,
                &behavior,
            );
            if !player_obs.is_empty() {
                has_player_obs = true;
            }
            observations_by_round.insert(round, (team_obs, player_obs));
        }
        let use_player_mode = match options.player_mode.as_str() {
            "team" => false,
            "player" => true,
            _ => !roster.is_empty() && has_player_obs,
        };
        let slot_count = 5usize;
        let segment_unknown_slots = slot_count.saturating_sub(roster.len());
        max_known_players = max_known_players.max(roster.len());
        max_unknown_slots = max_unknown_slots.max(segment_unknown_slots);

        let mut segment_inputs: Vec<SmoothingRoundInput> = Vec::with_capacity(segment_rounds.len());
        for &round in segment_rounds {
            let schema = schema_by_round.get(&round).unwrap();
            let (team_obs, player_obs) = observations_by_round.get(&round).unwrap();
            let (team_income, income_sigma, income_basis, round_unknowns, known_incomes) =
                derive_income_and_schema(
                    schema,
                    parts.tracker,
                    &raw_scan,
                    &roster,
                    target_side,
                    rules,
                    &behavior,
                    &mut loss_tracker,
                );
            for unknown in round_unknowns {
                global_unknowns.insert(format!("round {round}: {unknown}"));
            }
            if !income_basis.is_empty() {
                global_assumptions.insert(format!(
                    "round {round} team income derived from rules/evidence: {}",
                    income_basis.join(", ")
                ));
            }
            if let Some(obs) = team_obs.as_ref() {
                evidence_sources.insert(obs.source.clone());
                if let Some(moment) = &obs.moment {
                    evidence_sources.insert(format!("{}:{}", obs.source, moment));
                }
            }
            for obs in player_obs.values() {
                evidence_sources.insert(obs.source.clone());
                if let Some(moment) = &obs.moment {
                    if !moment.is_empty() {
                        evidence_sources.insert(format!("{}:{}", obs.source, moment));
                    }
                }
            }
            if team_obs.is_none() && player_obs.is_empty() {
                evidence_sources.insert("prior_only".to_string());
            }

            let bucket = round_bucket(round, rules.start_money_for_round(round));
            let (ratio_mean, ratio_sigma) = match behavior.static_bucket(target_side, bucket) {
                Some(stat) => {
                    let pre_mean = stat.pre_mean.max(1.0);
                    let mean = (stat.spent_mean / pre_mean).clamp(0.0, 1.0);
                    let sigma = (((stat.spent_p90 - stat.spent_p10).max(0.0) / 2.563_2) / pre_mean)
                        .clamp(0.08, 0.55);
                    (mean, sigma)
                }
                None => (0.65, 0.25),
            };
            let start_money = rules.start_money_for_round(round);
            let pre_reset_team = start_money.map(|start| start as f64 * 5.0);
            let pre_reset_player = start_money.map(|start| start as f64);

            let mut player_summaries = Vec::new();
            let mut input_players = Vec::new();
            let slot_income_sigma = if use_player_mode {
                income_sigma / (slot_count as f64).sqrt()
            } else {
                income_sigma
            };
            let mut final_team_income = team_income;
            if use_player_mode {
                let mut slot_incomes = vec![0.0f64; slot_count];
                let mut known_sum = 0.0;
                for index in 0..roster.len().min(known_incomes.len()) {
                    slot_incomes[index] = known_incomes[index];
                    known_sum += known_incomes[index];
                }
                let residual = team_income - known_sum;
                if roster.len() < slot_count {
                    let share = residual / (slot_count - roster.len()) as f64;
                    for slot in slot_incomes.iter_mut().skip(roster.len()) {
                        *slot = share;
                    }
                    global_unknowns.insert(format!(
                        "round {round}: {} of 5 roster slots are unknown; anonymous slots share residual team income ${:.0}",
                        slot_count - roster.len(),
                        residual
                    ));
                } else if residual.abs() > 0.01 {
                    let delta = residual / slot_count as f64;
                    for slot in &mut slot_incomes {
                        *slot += delta;
                    }
                    global_assumptions.insert(format!(
                        "round {round}: ${:.0} unattributed team bonus/kill award residual distributed evenly across 5 players",
                        residual
                    ));
                }
                if options.player_attribution == "anonymous" {
                    let each = team_income / slot_count as f64;
                    slot_incomes.fill(each);
                }
                final_team_income = slot_incomes.iter().sum();
                for (slot, &slot_income) in slot_incomes.iter().enumerate() {
                    let known = roster.get(slot);
                    let obs = known.and_then(|_| player_obs.get(&slot));
                    let (player_id, name) = match known {
                        Some(entry) => (entry.player_id.clone(), entry.name.clone()),
                        None => (None, None),
                    };
                    let observed_post_buy = obs.map(|o| o.value);
                    let observation_sigma = obs.map(|o| o.sigma).unwrap_or(0.0);
                    input_players.push(PlayerSmoothingRoundInput {
                        player_id,
                        name,
                        income: slot_income,
                        income_sigma: slot_income_sigma,
                        pre_reset: pre_reset_player,
                        observed_post_buy,
                        observation_sigma,
                        spend_ratio_mean: ratio_mean,
                        spend_ratio_sigma: ratio_sigma,
                        spend_sigma_floor: 100.0,
                        pre_buy_prior: None,
                        pre_buy_prior_sigma: 0.0,
                        post_buy_prior: None,
                        post_buy_prior_sigma: 0.0,
                    });
                    if let Some(obs) = obs {
                        player_summaries.push(json!({
                            "slot": slot,
                            "playerId": known.and_then(|e| e.player_id.clone()),
                            "name": known.and_then(|e| e.name.clone()),
                            "known": known.is_some(),
                            "postBuyMoney": obs.value,
                            "sigma": obs.sigma,
                            "source": obs.source,
                            "confidence": obs.confidence,
                            "moment": obs.moment,
                        }));
                    } else if known.is_none() {
                        player_summaries.push(json!({
                            "slot": slot,
                            "known": false,
                            "unknownSlot": true,
                            "source": "anonymous_prior",
                        }));
                    }
                }
            }
            let team_obs = team_obs.clone();
            let mut input = SmoothingRoundInput {
                round,
                team_income: final_team_income,
                income_sigma: if use_player_mode { 0.0 } else { income_sigma },
                pre_reset: pre_reset_team,
                observed_post_buy: team_obs.as_ref().map(|o| o.value),
                observation_sigma: team_obs.as_ref().map(|o| o.sigma).unwrap_or(0.0),
                spend_ratio_mean: ratio_mean,
                spend_ratio_sigma: ratio_sigma,
                spend_sigma_floor: 250.0,
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
                players: input_players,
            };

            let mut prior_meta = json!({"source": "none"});
            if let Some(prior) = prefix_priors.get(&round) {
                let mut used = false;
                if let Some(pre) = prior.pre_point {
                    input.pre_buy_prior = Some(pre);
                    input.pre_buy_prior_sigma = prior.pre_sigma.unwrap_or(1500.0);
                    used = true;
                }
                if let Some(post) = prior.post_point {
                    input.post_buy_prior = Some(post);
                    input.post_buy_prior_sigma = prior.post_sigma.unwrap_or(1500.0);
                    used = true;
                }
                if let (Some(spent), Some(pre)) = (prior.spent_point, prior.pre_point) {
                    let den = pre.max(1.0);
                    input.spend_ratio_mean = (spent / den).clamp(0.0, 1.0);
                    input.spend_ratio_sigma =
                        (prior.spent_sigma.unwrap_or(1500.0) / den).clamp(0.05, 0.55);
                    for player in &mut input.players {
                        player.spend_ratio_mean = input.spend_ratio_mean;
                        player.spend_ratio_sigma = input.spend_ratio_sigma;
                    }
                    used = true;
                }
                if used {
                    prefix_rounds_used += 1;
                    prior_meta = json!({
                        "source": "prefix_rules",
                        "preBuyPrior": prior.pre_point,
                        "preBuyPriorSigma": prior.pre_sigma,
                        "postBuyPrior": prior.post_point,
                        "postBuyPriorSigma": prior.post_sigma,
                        "spentPrior": prior.spent_point,
                        "spentPriorSigma": prior.spent_sigma,
                    });
                }
            }
            if let Some(caller_prior) = caller_priors.get(&round) {
                apply_prior_input(&mut input, caller_prior, use_player_mode)?;
                caller_priors_used += 1;
                let source = if prior_meta["source"] == "prefix_rules" {
                    "prefix_rules+caller"
                } else {
                    "caller"
                };
                prior_meta = json!({
                    "source": source,
                    "preBuyPrior": input.pre_buy_prior,
                    "preBuyPriorSigma": input.pre_buy_prior_sigma,
                    "postBuyPrior": input.post_buy_prior,
                    "postBuyPriorSigma": input.post_buy_prior_sigma,
                    "spendRatioMean": input.spend_ratio_mean,
                    "spendRatioSigma": input.spend_ratio_sigma,
                });
            }

            summaries.insert(
                round,
                InputSummary {
                    round,
                    team_income: final_team_income,
                    income_sigma,
                    income_basis,
                    pre_reset: pre_reset_team,
                    team_observation: team_obs.as_ref().map(|obs| {
                        json!({
                            "postBuyMoney": obs.value,
                            "sigma": obs.sigma,
                            "source": obs.source,
                            "confidence": obs.confidence,
                            "moment": obs.moment,
                        })
                    }),
                    player_observations: player_summaries,
                    prior: prior_meta,
                    spend_ratio_mean: input.spend_ratio_mean,
                    spend_ratio_sigma: input.spend_ratio_sigma,
                    player_mode: use_player_mode,
                },
            );
            segment_inputs.push(input);
        }

        // Fallback start prior when a segment starts mid-half/OT and has no
        // reset/causal/caller/config initial prior.
        if let Some(first) = segment_inputs.first_mut() {
            if first.pre_reset.is_none()
                && first.pre_buy_prior.is_none()
                && parsed.config.initial_pre_mean.is_none()
            {
                let bucket = round_bucket(first.round, rules.start_money_for_round(first.round));
                let (mean, sigma) = match behavior.static_bucket(target_side, bucket) {
                    Some(stat) => {
                        let sigma =
                            ((stat.pre_p90 - stat.pre_p10).max(0.0) / (2.0 * Z80)).max(1000.0);
                        (stat.pre_mean.max(0.0), sigma)
                    }
                    None => (20_000.0, 8_000.0),
                };
                first.pre_buy_prior = Some(mean);
                first.pre_buy_prior_sigma = sigma;
                global_assumptions.insert(format!(
                    "saved sequence segment starts mid-half/OT at round {}; static {} bucket pre-buy prior (${:.0} +/- ${:.0}) used instead of a causal reset",
                    first.round,
                    bucket,
                    mean,
                    sigma
                ));
                if let Some(summary) = summaries.get_mut(&first.round) {
                    summary.prior = json!({
                        "source": "static_bucket_start_fallback",
                        "preBuyPrior": mean,
                        "preBuyPriorSigma": sigma,
                    });
                }
            }
        }
        if use_player_mode && roster.len() < slot_count {
            global_assumptions.insert(format!(
                "segment {}..{}: player-aware smoothing models all 5 slots: {} observed identity slots and {} anonymous unknown slots with exact ${:.0} per-player cap",
                segment_rounds.first().copied().unwrap_or(0),
                segment_rounds.last().copied().unwrap_or(0),
                roster.len(),
                slot_count - roster.len(),
                parsed.config.player_cash_cap
            ));
        }
        if use_player_mode && options.player_attribution == "anonymous" {
            global_assumptions.insert(
                "playerAttribution=anonymous equalized team income across 5 slots instead of observed planter/defuser/kill attribution"
                    .to_string(),
            );
        }

        let smoothed = smooth_team_rounds(&segment_inputs, &parsed.config).map_err(|err| {
            ProtocolError::invalid_request(format!(
                "smoothing failed for segment {}..{}: {err}",
                segment_rounds.first().copied().unwrap_or(0),
                segment_rounds.last().copied().unwrap_or(0)
            ))
        })?;
        let segment_roster_json: Vec<Value> = roster
            .iter()
            .map(|entry| {
                json!({
                    "playerId": entry.player_id,
                    "name": entry.name,
                    "sources": source_names(&entry.sources),
                })
            })
            .collect();
        let segment_method = smoothed
            .first()
            .map(|row| row.method.clone())
            .unwrap_or_default();
        let segment_version = smoothed
            .first()
            .map(|row| row.version.clone())
            .unwrap_or_default();
        let segment_player_mode = smoothed.iter().any(|row| !row.players.is_empty());
        let segment_exact_caps = smoothed.iter().any(|row| row.exact_player_caps);
        segment_meta.push(json!({
            "index": segment_index,
            "fromRound": segment_rounds.first().copied(),
            "toRound": segment_rounds.last().copied(),
            "roundCount": segment_rounds.len(),
            "playerMode": segment_player_mode,
            "exactPlayerCaps": segment_exact_caps,
            "method": segment_method,
            "version": segment_version,
            "knownPlayers": roster.len(),
            "unknownSlots": segment_unknown_slots,
            "roster": segment_roster_json,
        }));
        segment_results.extend(smoothed);
    }

    if !options.include_manual_observations && !manual_players.is_empty() {
        global_assumptions.insert(
            "manual override observations disabled by options.includeManualObservations=false; manual data not used as snapshots"
                .to_string(),
        );
    }
    if !options.use_raw_snapshots {
        global_assumptions.insert(
            "raw GSI post-buy snapshots disabled by options.useRawSnapshots=false".to_string(),
        );
    }
    if !options.use_ledger_observations {
        global_assumptions.insert(
            "normalized observation ledger disabled by options.useLedgerObservations=false"
                .to_string(),
        );
    }

    let selected_set: BTreeSet<u32> = selected_rounds.iter().copied().collect();
    let kept_rounds: Vec<SmoothedTeamRound> = segment_results
        .into_iter()
        .filter(|round| selected_set.contains(&round.round))
        .collect();
    let kept_inputs: Vec<Value> = selected_rounds
        .iter()
        .filter_map(|round| summaries.get(round))
        .map(|summary| {
            json!({
                "round": summary.round,
                "teamIncome": summary.team_income,
                "incomeSigma": summary.income_sigma,
                "incomeBasis": summary.income_basis,
                "preReset": summary.pre_reset,
                "teamObservation": summary.team_observation,
                "playerObservations": summary.player_observations,
                "prior": summary.prior,
                "spendRatioMean": summary.spend_ratio_mean,
                "spendRatioSigma": summary.spend_ratio_sigma,
                "playerMode": summary.player_mode,
            })
        })
        .collect();
    if kept_rounds.is_empty() {
        return Err(ProtocolError::invalid_request(
            "round selection produced no smoothed rounds",
        ));
    }
    let mut methods: BTreeSet<String> = BTreeSet::new();
    let mut versions: BTreeSet<String> = BTreeSet::new();
    for row in &kept_rounds {
        methods.insert(row.method.clone());
        versions.insert(row.version.clone());
    }
    let method = if methods.len() == 1 {
        methods.into_iter().next().unwrap_or_default()
    } else {
        "mixed_segment_methods".to_string()
    };
    let version = if versions.len() == 1 {
        versions.into_iter().next().unwrap_or_default()
    } else {
        "mixed_segment_versions".to_string()
    };
    let player_mode = kept_rounds.iter().any(|round| !round.players.is_empty());
    let exact_player_caps = kept_rounds.iter().any(|round| round.exact_player_caps);
    let calibration_version = resolve_smoothing_calibration(&parsed.config)
        .map(|calibration| calibration.version)
        .unwrap_or_else(|| "none".to_string());
    let roster_json: Vec<Value> = union_roster
        .iter()
        .map(|entry| {
            json!({
                "playerId": entry.player_id,
                "name": entry.name,
                "sources": source_names(&entry.sources),
            })
        })
        .collect();
    let causal_prior_source = if caller_priors_used > 0 && prefix_rounds_used > 0 {
        "prefix_rules+caller"
    } else if caller_priors_used > 0 {
        "caller"
    } else if prefix_rounds_used > 0 {
        "prefix_rules"
    } else {
        "none"
    };
    let selection_json = match &parsed.rounds {
        RoundSelection::All => json!({"mode": "all", "rounds": selected_rounds}),
        RoundSelection::List(_) => json!({"mode": "list", "rounds": selected_rounds}),
        RoundSelection::Range { from, to } => json!({
            "mode": "range",
            "from": from,
            "to": to,
            "rounds": selected_rounds,
        }),
    };
    let response_unknowns: Vec<Value> = global_unknowns
        .iter()
        .map(|reason| json!({"path": "session.smooth.inputs", "reason": reason}))
        .collect();
    let mut response_assumptions: Vec<String> = global_assumptions.into_iter().collect();
    response_assumptions.sort();
    response_assumptions.insert(
        0,
        "post-match non-causal smoothing over persisted completed rounds; not a causal live estimate"
            .to_string(),
    );
    response_assumptions.push(format!(
        "observation sigmas: team ${:.0}, player ${:.0}, manual ${:.0} (modeled measurement noise; configurable)",
        options.team_sigma, options.player_sigma, options.manual_sigma
    ));

    Ok(json!({
        "sessionId": parts.session_id,
        "postMatch": true,
        "causal": false,
        "deterministic": true,
        "side": target_side,
        "method": method,
        "version": version,
        "playerMode": player_mode,
        "exactPlayerCaps": exact_player_caps,
        "roster": roster_json,
        "knownPlayers": max_known_players,
        "unknownSlots": max_unknown_slots,
        "distinctKnownPlayers": union_roster.len(),
        "segments": segment_meta,
        "selection": selection_json,
        "availableRounds": available_rounds,
        "causalPriorSource": causal_prior_source,
        "versions": {
            "smoothingMethod": method,
            "smoothingVersion": version,
            "intervalCalibrationVersion": calibration_version,
            "rulesetVersion": rules.ruleset_version,
            "calibrationVersion": parts.model.calibration.version,
            "behaviorVersion": behavior.version,
            "modelSource": parts.model.source,
        },
        "evidence": {
            "sources": evidence_sources.into_iter().collect::<Vec<_>>(),
            "rawPayloadCount": parts.entries.len(),
            "ledgerBatchCount": parts.batches.len(),
            "recordedRounds": available_rounds.len(),
            "selectedRounds": selected_rounds.len(),
            "causalPriorRounds": prefix_rounds_used,
            "callerPriorRounds": caller_priors_used,
            "manualOverrideActive": !parts.overrides.is_empty(),
        },
        "inputs": kept_inputs,
        "rounds": kept_rounds,
        "assumptions": response_assumptions,
        "unknowns": response_unknowns,
    }))
}

/// Compact deterministic replay summary for `session.replay`.
pub fn replay_smoothing_summary(parts: &SessionSmoothingParts<'_>) -> Value {
    match smooth_session(parts, &json!({})) {
        Ok(result) => {
            let latest_round = result
                .get("rounds")
                .and_then(Value::as_array)
                .and_then(|rounds| rounds.last())
                .cloned()
                .unwrap_or(Value::Null);
            json!({
                "available": true,
                "postMatch": true,
                "causal": false,
                "method": result.get("method").cloned().unwrap_or(Value::Null),
                "version": result.get("version").cloned().unwrap_or(Value::Null),
                "side": result.get("side").cloned().unwrap_or(Value::Null),
                "playerMode": result.get("playerMode").cloned().unwrap_or(Value::Null),
                "exactPlayerCaps": result.get("exactPlayerCaps").cloned().unwrap_or(Value::Null),
                "roundCount": result.get("rounds").and_then(Value::as_array).map(|r| r.len()).unwrap_or(0),
                "latestRound": latest_round,
                "versions": result.get("versions").cloned().unwrap_or(Value::Null),
                "unknownCount": result.get("unknowns").and_then(Value::as_array).map(|u| u.len()).unwrap_or(0),
            })
        }
        Err(err) => json!({
            "available": false,
            "postMatch": true,
            "causal": false,
            "reason": err.message,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::derive_session_with_rules;
    use crate::store::PayloadLogEntry;
    use gegenschlag_core::economy_estimation::observations::EconomyObservation;
    use gegenschlag_core::overrides::parse_overrides;
    use serde_json::json;

    fn fixture_file(name: &str) -> String {
        std::fs::read_to_string(format!(
            "{}/../../fixtures/sessions/slice6-session/{name}",
            env!("CARGO_MANIFEST_DIR")
        ))
        .unwrap()
    }

    fn load_fixture() -> (
        LiveTracker,
        Vec<PayloadLogEntry>,
        ManualOverrides,
        Vec<EconomyObservationBatch>,
    ) {
        let entries: Vec<PayloadLogEntry> = fixture_file("payloads.ndjson")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let overrides =
            parse_overrides(&serde_json::from_str(&fixture_file("overrides.json")).unwrap())
                .unwrap();
        let batches: Vec<EconomyObservationBatch> = fixture_file("observations.ndjson")
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let rules = RuleTable::default();
        let derivation = derive_session_with_rules(
            "20261227T120000000Z-syn006",
            1_766_656_000_000,
            Some(1_766_656_010_000),
            &entries,
            &rules,
        );
        (derivation.tracker, entries, overrides, batches)
    }

    fn run_fixture(params: Value) -> Result<Value, ProtocolError> {
        let model = EconomyModel::builtin();
        let (tracker, entries, overrides, batches) = load_fixture();
        let mut ledger = ObservationLedger::new();
        for batch in &batches {
            let _ = ledger.ingest_batch(batch);
        }
        let parts = SessionSmoothingParts {
            session_id: "20261227T120000000Z-syn006",
            tracker: &tracker,
            entries: &entries,
            overrides: &overrides,
            batches: &batches,
            ledger: &ledger,
            model: &model,
        };
        smooth_session(&parts, &params)
    }

    #[test]
    fn fixture_observations_parse() {
        let (_, _, _, batches) = load_fixture();
        assert_eq!(batches.len(), 3);
    }

    #[test]
    fn saved_session_smoothing_is_deterministic_and_uses_ledger_evidence() {
        let params = json!({
            "side": "CT",
            "config": {"playerParticles": 64, "playerTrajectories": 64}
        });
        let first = run_fixture(params.clone()).unwrap();
        let second = run_fixture(params).unwrap();
        assert_eq!(first, second);
        assert_eq!(first["postMatch"], true);
        assert_eq!(first["causal"], false);
        assert_eq!(first["deterministic"], true);
        assert_eq!(first["side"], "CT");
        assert_eq!(first["playerMode"], true);
        assert_eq!(first["exactPlayerCaps"], true);
        assert_eq!(first["knownPlayers"], 5);
        assert_eq!(first["unknownSlots"], 0);
        assert_eq!(first["method"], "player_factored_grid_smoother_v1");
        assert_eq!(first["rounds"].as_array().unwrap().len(), 4);
        let inputs = first["inputs"].as_array().unwrap();
        assert_eq!(inputs.len(), 4);
        assert_eq!(inputs[1]["playerObservations"].as_array().unwrap().len(), 5);
        let alice = inputs[1]["playerObservations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "alice")
            .unwrap();
        assert_eq!(alice["source"], "raw_gsi");
        let bob = inputs[1]["playerObservations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "bob")
            .unwrap();
        assert_eq!(bob["source"], "ledger_vision");
        assert_eq!(bob["postBuyMoney"], 2960.0);
        // Round 4 ledger killfeed observes one T death + one $300 CT kill award.
        let round4_income = inputs[3]["teamIncome"].as_f64().unwrap();
        assert!(
            (round4_income - (7000.0 + 250.0 + 300.0)).abs() < 0.01,
            "income={round4_income}"
        );
        assert_eq!(inputs[1]["prior"]["source"], "prefix_rules");
        assert_eq!(first["causalPriorSource"], "prefix_rules");
        let rounds = first["rounds"].as_array().unwrap();
        // Half-start reset pre-buy is exact for team and players.
        assert_eq!(rounds[0]["preBuyMoney"]["low"], 4000.0);
        assert_eq!(rounds[0]["preBuyMoney"]["high"], 4000.0);
        assert_eq!(rounds[1]["evidenceClass"], "observed");
        assert!(rounds[1]["players"].as_array().unwrap().iter().all(|p| {
            p["endCash"]["high"].as_f64().unwrap() <= 16000.0 + 1e-6
                && p["preBuyMoney"]["low"].as_f64().unwrap() >= -1e-6
        }));
    }

    #[test]
    fn session_smoothing_supports_round_selection_prior_only_team_and_caller_inputs() {
        // Round range filters returned rounds while full sequence context is used.
        let range = run_fixture(json!({
            "side": "CT",
            "rounds": {"from": 2, "to": 3},
            "config": {"playerParticles": 32, "playerTrajectories": 32}
        }))
        .unwrap();
        assert_eq!(range["rounds"].as_array().unwrap().len(), 2);
        assert_eq!(range["inputs"].as_array().unwrap().len(), 2);
        assert_eq!(range["selection"]["mode"], "range");

        // Prior-only static team mode (no observations).
        let prior_only = run_fixture(json!({
            "side": "CT",
            "options": {
                "useLedgerObservations": false,
                "useRawSnapshots": false,
                "includeManualObservations": false,
                "causalPrior": "none",
                "playerMode": "team"
            },
            "config": {"gridStep": 250.0}
        }))
        .unwrap();
        assert_eq!(prior_only["playerMode"], false);
        assert_eq!(prior_only["causalPriorSource"], "none");
        assert!(prior_only["rounds"][0]["players"].as_array().is_none());
        assert_eq!(prior_only["rounds"][1]["evidenceClass"], "prior_only");

        // Caller team observation + prior in team mode, and caller player
        // observation in player mode, override derived evidence explicitly.
        let caller = run_fixture(json!({
            "side": "CT",
            "options": {
                "useLedgerObservations": false,
                "useRawSnapshots": false,
                "includeManualObservations": false,
                "causalPrior": "none",
                "playerMode": "team"
            },
            "observations": [{"round": 2, "teamPostBuy": 12345.0, "teamSigma": 300.0}],
            "priors": [{"round": 2, "preBuyPrior": 20000.0, "preBuyPriorSigma": 1000.0}],
            "config": {"gridStep": 250.0, "useIntervalCalibration": false}
        }))
        .unwrap();
        assert_eq!(caller["inputs"][1]["teamObservation"]["source"], "caller");
        assert_eq!(
            caller["inputs"][1]["teamObservation"]["postBuyMoney"],
            12345.0
        );
        assert_eq!(caller["inputs"][1]["prior"]["source"], "caller");
        assert_eq!(caller["causalPriorSource"], "caller");
        let caller_player = run_fixture(json!({
            "side": "CT",
            "options": {
                "useLedgerObservations": false,
                "useRawSnapshots": false,
                "includeManualObservations": false,
                "causalPrior": "none",
                "playerMode": "player"
            },
            "observations": [{"round": 2, "players": [
                {"name": "alice", "postBuy": 2222.0, "sigma": 200.0}
            ]}],
            "config": {"playerParticles": 32, "playerTrajectories": 32}
        }))
        .unwrap();
        assert_eq!(caller_player["playerMode"], true);
        let alice = caller_player["inputs"][1]["playerObservations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "alice")
            .unwrap();
        assert_eq!(alice["source"], "caller");
        assert_eq!(alice["postBuyMoney"], 2222.0);
    }

    #[test]
    fn session_smoothing_handles_half_time_roster_swaps_per_segment() {
        let model = EconomyModel::builtin();
        let (_tracker, mut entries, overrides, mut batches) = load_fixture();
        // Append a second-half sequence (rounds 13..16) with a different 5-player
        // CT roster, as happens after the CS2 side swap.
        let first_half_entries = entries.clone();
        for round in 1..=4u32 {
            let new_round = round + 12;
            for phase in ["freezetime", "live", "over"] {
                let mut payload = first_half_entries
                    .iter()
                    .find(|entry| {
                        entry.raw["map"]["round"].as_str().map(str::parse::<u32>) == Some(Ok(round))
                            && entry.raw["round"]["phase"] == phase
                    })
                    .unwrap()
                    .raw
                    .clone();
                payload["map"]["round"] = json!(new_round.to_string());
                payload["provider"]["steamid"] = json!("76561198000010001");
                payload["player"]["steamid"] = json!("76561198000010001");
                payload["player"]["name"] = json!("swap1");
                let seq = entries.len() as u64 + 1;
                entries.push(crate::store::PayloadLogEntry {
                    seq,
                    received_at_ms: 1_766_656_000_000 + new_round as u64 * 1000,
                    raw: payload,
                });
            }
        }
        let first_half_batches = batches.clone();
        for batch in first_half_batches {
            if batch.round > 4 {
                continue;
            }
            let mut swapped = batch.clone();
            swapped.batch_id = format!("swap-{}", swapped.batch_id);
            swapped.round += 12;
            for observation in &mut swapped.observations {
                match observation {
                    EconomyObservation::ScoreboardRow(row) => {
                        let idx = match row.name.as_deref() {
                            Some("alice") => 1,
                            Some("bob") => 2,
                            Some("carol") => 3,
                            Some("dave") => 4,
                            Some("erin") => 5,
                            _ => continue,
                        };
                        row.player_id = Some(format!("7656119800001{idx:04}"));
                        row.name = Some(format!("swap{idx}"));
                    }
                    EconomyObservation::PlayerState(player) => {
                        player.player_id = Some("76561198000010001".to_string());
                        player.name = Some("swap1".to_string());
                    }
                    _ => {}
                }
            }
            batches.push(swapped);
        }
        // Re-derive tracker from the extended payload log (derivation state is
        // returned by load_fixture only; build a fresh one here).
        let derivation = derive_session_with_rules(
            "swap-session",
            1_766_656_000_000,
            Some(1_766_656_020_000),
            &entries,
            &RuleTable::default(),
        );
        let mut ledger = ObservationLedger::new();
        for batch in &batches {
            let _ = ledger.ingest_batch(batch);
        }
        let parts = SessionSmoothingParts {
            session_id: "swap-session",
            tracker: &derivation.tracker,
            entries: &entries,
            overrides: &overrides,
            batches: &batches,
            ledger: &ledger,
            model: &model,
        };
        let result = smooth_session(
            &parts,
            &json!({
                "side": "CT",
                "config": {"playerParticles": 32, "playerTrajectories": 32}
            }),
        )
        .unwrap();
        assert_eq!(result["rounds"].as_array().unwrap().len(), 8);
        assert_eq!(result["segments"].as_array().unwrap().len(), 2);
        assert_eq!(result["distinctKnownPlayers"], 10);
        assert_eq!(result["knownPlayers"], 5);
        for segment in result["segments"].as_array().unwrap() {
            assert_eq!(segment["knownPlayers"], 5);
            assert_eq!(segment["unknownSlots"], 0);
            assert_eq!(segment["playerMode"], true);
        }
        assert_eq!(result["playerMode"], true);
        assert_eq!(result["method"], "player_factored_grid_smoother_v1");
    }

    #[test]
    fn session_smoothing_rejects_bad_requests_and_handles_partial_manual_roster() {
        let bad_side = run_fixture(json!({"side": "XX"})).unwrap_err();
        assert_eq!(bad_side.code, "INVALID_REQUEST");
        let bad_round = run_fixture(json!({"side": "CT", "rounds": [99]})).unwrap_err();
        assert_eq!(bad_round.code, "INVALID_REQUEST");
        let bad_prior = run_fixture(json!({
            "side": "CT",
            "priors": [{"round": 2, "preBuyPrior": 1000.0}]
        }))
        .unwrap_err();
        assert_eq!(bad_prior.code, "INVALID_REQUEST");
        let bad_option = run_fixture(json!({
            "side": "CT",
            "options": {"playerMode": "bogus"}
        }))
        .unwrap_err();
        assert_eq!(bad_option.code, "INVALID_REQUEST");

        // Manual-only roster: one known teammate + manual team total, no raw
        // or ledger evidence; unknown slots are explicit.
        let model = EconomyModel::builtin();
        let (tracker, entries, _, _) = load_fixture();
        let overrides = parse_overrides(&json!({
            "team": {"averageMoney": 3000},
            "teammates": {"76561198000000002": {"name": "bob", "side": "CT", "money": 2800}}
        }))
        .unwrap();
        let ledger = ObservationLedger::new();
        let batches = Vec::new();
        let parts = SessionSmoothingParts {
            session_id: "manual-only",
            tracker: &tracker,
            entries: &entries,
            overrides: &overrides,
            batches: &batches,
            ledger: &ledger,
            model: &model,
        };
        let result = smooth_session(
            &parts,
            &json!({
                "side": "CT",
                "options": {
                    "useLedgerObservations": false,
                    "useRawSnapshots": false,
                    "includeManualObservations": true,
                    "causalPrior": "none"
                },
                "config": {"playerParticles": 32, "playerTrajectories": 32}
            }),
        )
        .unwrap();
        assert_eq!(result["playerMode"], true);
        assert_eq!(result["knownPlayers"], 2);
        assert_eq!(result["unknownSlots"], 3);
        assert_eq!(
            result["inputs"][0]["teamObservation"]["source"],
            "manual_static"
        );
        assert_eq!(
            result["inputs"][0]["teamObservation"]["postBuyMoney"],
            15000.0
        );
        let bob = result["inputs"][0]["playerObservations"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "bob")
            .unwrap();
        assert_eq!(bob["source"], "manual_static");
        let unknown = result["rounds"][0]["players"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["unknownSlot"] == true)
            .count();
        assert_eq!(unknown, 3);
        assert_eq!(result["rounds"][0]["exactPlayerCaps"], true);
    }
}
