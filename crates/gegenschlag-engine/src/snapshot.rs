//! Typed `EconomySnapshot` contract structs and builder.
//!
//! See `docs/protocol.md` for the authoritative shape. All effective values
//! are wrapped in [`Tracked`] with explicit provenance/unknowns; manual
//! overrides merge with GSI precedence and conflict recording.

use crate::cli::{ENGINE_VERSION, PROTOCOL_VERSION};
use crate::derive::{LiveTracker, PlayerObservation};
use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::economy::{
    project_next_round_with_rules, LedgerEntry, LedgerSummary, LocalProjectionSummary,
    NextRoundProjection, ProjectionInput, RoundProjectionContext,
};
use gegenschlag_core::economy_estimation::{
    AdaptivePolicySummary, EconomyEstimate, EconomyForecast, ObservationSummary,
    OnlineBehaviorOverlaySummary,
};
use gegenschlag_core::enemy_economy::EnemyTeamEstimate;
use gegenschlag_core::ledger::{
    build_ledger_entry, build_local_projection_summary, infer_reason, summarize_ledger,
    PlayerRoundLedgerInput, RoundLedgerInput,
};
use gegenschlag_core::loadout::{
    classify_individual, classify_loadout_with_prices, classify_team, observed_loadout_tag,
    owned_items, summarize_weapons, team_buy_metrics, BuyTag, LoadoutClassification,
    TeamBuyMetrics, WeaponSummary,
};
use gegenschlag_core::overrides::{normalize_buy_tag_string, ManualOverrides, PlayerOverride};
use gegenschlag_core::provenance::{
    merge_gsi_manual, Confidence, Source, Tracked, TrackedConflict,
};
use gegenschlag_core::rules::Side;
use gegenschlag_core::suggestions::{
    estimate_enemy_with_context, suggest_buy_with_model, suggest_drop_with_model,
    suggest_force_with_model, BuySuggestionInput, DropPlayerState, DropSuggestionInput,
    EnemyEstimates, EnemyPriorEstimates, Suggestion,
};
use serde::{Deserialize, Serialize};

/// Nonfatal warning object used in status/snapshot/protocol events.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct WarningItem {
    /// Stable warning code, e.g. `GSI_CFG_RESTART_NEEDED`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Human-readable message.
    pub message: String,
    /// Optional details (never tokens/secrets).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl WarningItem {
    /// Construct a warning.
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: Some(code.into()),
            message: message.into(),
            details: None,
        }
    }
}

/// GSI status subset inside a snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotGsi {
    /// Whether GSI is currently connected (listener running + recent payload).
    pub connected: bool,
    /// Last accepted payload epoch ms.
    pub last_payload_at_ms: Option<u64>,
    /// Payload count for this session.
    pub payload_count: u64,
    /// Age of last payload at snapshot build time.
    pub payload_age_ms: Option<u64>,
}

/// Match context snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotMatch {
    /// Map name.
    pub map: Tracked<Option<String>>,
    /// Game mode.
    pub mode: Tracked<Option<String>>,
    /// Map phase.
    pub phase: Tracked<Option<String>>,
    /// Round number.
    pub round: Tracked<Option<u32>>,
    /// Round phase.
    pub round_phase: Tracked<Option<String>>,
    /// Team scores.
    pub score: ScoreTracked,
    /// Team consecutive round loss streaks.
    pub loss_streak: LossStreakTracked,
    /// Round winner if observed.
    pub win_team: Tracked<Option<Side>>,
    /// Round bomb state.
    pub bomb: Tracked<Option<String>>,
}

/// Tracked CT/T scores.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ScoreTracked {
    /// CT score.
    pub ct: Tracked<Option<u32>>,
    /// T score.
    pub t: Tracked<Option<u32>>,
}

/// Tracked CT/T loss streaks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LossStreakTracked {
    /// CT consecutive round losses.
    pub ct: Tracked<Option<u32>>,
    /// T consecutive round losses.
    pub t: Tracked<Option<u32>>,
}

/// Match stats summary value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MatchStatsValue {
    /// Kills.
    pub kills: i32,
    /// Assists.
    pub assists: i32,
    /// Deaths.
    pub deaths: i32,
    /// MVPs.
    pub mvps: i32,
    /// Score.
    pub score: i32,
}

/// Separate observation of the spectated player block (`player.steamid !=
/// provider.steamid`). The spectated player can be a teammate or an enemy
/// depending on the spectator camera; it is never merged into local facts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SpectatedPlayerSnapshot {
    /// SteamID of the spectated player.
    pub steam_id: Tracked<Option<String>>,
    /// Display name.
    pub name: Tracked<Option<String>>,
    /// Side.
    pub side: Tracked<Option<Side>>,
    /// Activity label.
    pub activity: Tracked<Option<String>>,
    /// Observer slot.
    pub observer_slot: Tracked<Option<u32>>,
    /// Alive state.
    pub alive: Tracked<Option<bool>>,
    /// Health.
    pub health: Tracked<Option<i32>>,
    /// Armor.
    pub armor: Tracked<Option<i32>>,
    /// Helmet.
    pub helmet: Tracked<Option<bool>>,
    /// Defuse kit.
    pub defuse_kit: Tracked<Option<bool>>,
    /// Money.
    pub money: Tracked<Option<i32>>,
    /// Equipment value.
    pub equipment_value: Tracked<Option<i32>>,
    /// Round kills.
    pub round_kills: Tracked<Option<i32>>,
    /// Round headshot kills.
    pub round_headshot_kills: Tracked<Option<i32>>,
    /// Match stats.
    pub match_stats: Tracked<Option<MatchStatsValue>>,
    /// Weapons.
    pub weapons: Tracked<Option<Vec<WeaponSummary>>>,
}

/// Local player snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotLocalPlayer {
    /// SteamID anchor.
    pub steam_id: Tracked<Option<String>>,
    /// Display name.
    pub name: Tracked<Option<String>>,
    /// Side.
    pub side: Tracked<Option<Side>>,
    /// Whether the player block is a spectated player/dead local anchor.
    pub watching: Tracked<Option<bool>>,
    /// Alive state.
    pub alive: Tracked<Option<bool>>,
    /// Health.
    pub health: Tracked<Option<i32>>,
    /// Armor.
    pub armor: Tracked<Option<i32>>,
    /// Helmet.
    pub helmet: Tracked<Option<bool>>,
    /// Defuse kit.
    pub defuse_kit: Tracked<Option<bool>>,
    /// Money.
    pub money: Tracked<Option<i32>>,
    /// Equipment value.
    pub equipment_value: Tracked<Option<i32>>,
    /// Round kills.
    pub round_kills: Tracked<Option<i32>>,
    /// Round headshot kills.
    pub round_headshot_kills: Tracked<Option<i32>>,
    /// Match stats.
    pub match_stats: Tracked<Option<MatchStatsValue>>,
    /// Weapons.
    pub weapons: Tracked<Option<Vec<WeaponSummary>>>,
    /// Effective local buy tag hint.
    pub buy_tag: Tracked<Option<String>>,
    /// Manual local notes if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Actual observed loadout vs affordability classification (slice 2).
    #[serde(default)]
    pub loadout: Option<LoadoutClassification>,
    /// Player activity (`playing`/`menu`/...) when observed (additive, recorded fixtures).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub activity: Option<Tracked<Option<String>>>,
    /// Observer slot when observed (additive, recorded fixtures; casual slots can exceed 9).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer_slot: Option<Tracked<Option<u32>>>,
    /// Current spectated player block when `watching` is true (additive, recorded fixtures).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectated: Option<SpectatedPlayerSnapshot>,
}

/// Team player entry.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamPlayerSnapshot {
    /// SteamID if known.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Tracked<Option<String>>,
    /// Primary provenance source for this entry.
    pub source: Source,
    /// Side.
    pub side: Tracked<Option<Side>>,
    /// Alive.
    pub alive: Tracked<Option<bool>>,
    /// Money.
    pub money: Tracked<Option<i32>>,
    /// Equipment value.
    pub equipment_value: Tracked<Option<i32>>,
    /// Buy tag.
    pub buy_tag: Tracked<Option<String>>,
    /// Weapons.
    pub weapons: Tracked<Option<Vec<WeaponSummary>>>,
    /// Free-form notes supplied with the manual override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Observed/manual actual loadout tag (separate from buy intent).
    #[serde(default)]
    pub actual_buy_tag: Tracked<Option<String>>,
    /// Affordability template tag (separate from buy intent).
    #[serde(default)]
    pub affordability_buy_tag: Tracked<Option<String>>,
}

/// Team snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotTeam {
    /// Local/team side.
    pub side: Tracked<Option<Side>>,
    /// Known players.
    pub players: Vec<TeamPlayerSnapshot>,
    /// Known player count.
    pub known_players: Tracked<Option<u32>>,
    /// Unknown teammate slots (standard 5-player team).
    pub unknown_slots: Tracked<Option<u32>>,
    /// Team average money if computable/manual.
    pub average_money: Tracked<Option<i32>>,
    /// Team equipment value if computable/manual.
    pub equipment_value: Tracked<Option<i32>>,
    /// Team buy tag.
    pub buy_tag: Tracked<Option<String>>,
    /// Team label supplied by manual override.
    pub label: Tracked<Option<String>>,
    /// Team-level weapons supplied by manual override.
    pub weapons: Tracked<Option<Vec<String>>>,
    /// Team-level armor supplied by manual override.
    pub armor: Tracked<Option<i32>>,
    /// Team-level helmet supplied by manual override.
    pub helmet: Tracked<Option<bool>>,
    /// Team-level defuse kit supplied by manual override.
    pub defuse_kit: Tracked<Option<bool>>,
    /// Team-level alive flag supplied by manual override.
    pub alive: Tracked<Option<bool>>,
    /// Team-level notes supplied by manual override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Assumptions attached to manual inputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Team actual observed loadout tag.
    #[serde(default)]
    pub actual_buy_tag: Tracked<Option<String>>,
    /// Team affordability tag.
    #[serde(default)]
    pub affordability_buy_tag: Tracked<Option<String>>,
    /// Team buy metrics (actual vs affordability distribution).
    #[serde(default)]
    pub buy_metrics: Option<TeamBuyMetrics>,
}

/// Enemy team snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotEnemyTeam {
    /// Whether enemy data is known/manual.
    pub known: Tracked<Option<bool>>,
    /// Estimated average money.
    pub estimated_average_money: Tracked<Option<i32>>,
    /// Estimated equipment value.
    pub estimated_equipment_value: Tracked<Option<i32>>,
    /// Estimated buy tag.
    pub buy_tag: Tracked<Option<String>>,
    /// Enemy side supplied by manual override (if any).
    pub side: Tracked<Option<Side>>,
    /// Enemy label supplied by manual override (if any).
    pub label: Tracked<Option<String>>,
    /// Enemy-level weapons supplied by manual override.
    pub weapons: Tracked<Option<Vec<String>>>,
    /// Enemy-level armor supplied by manual override.
    pub armor: Tracked<Option<i32>>,
    /// Enemy-level helmet supplied by manual override.
    pub helmet: Tracked<Option<bool>>,
    /// Enemy-level defuse kit supplied by manual override.
    pub defuse_kit: Tracked<Option<bool>>,
    /// Enemy-level alive flag supplied by manual override.
    pub alive: Tracked<Option<bool>>,
    /// Enemy-level notes supplied by manual override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// Enemy estimate assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Optional manual enemy player entries.
    pub players: Vec<TeamPlayerSnapshot>,
    /// Calibrated enemy priors/ranges/probabilities (inferred/manual).
    #[serde(default)]
    pub priors: Option<EnemyPriorEstimates>,
}

/// Projection section.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotProjection {
    /// Next-round projection.
    pub next_round: NextRoundProjection,
    /// Full observed round ledger/history.
    pub ledger: Vec<LedgerEntry>,
    /// Local saved-value/purchasing-power summary.
    #[serde(default)]
    pub local: Option<LocalProjectionSummary>,
    /// Aggregate ledger summary.
    #[serde(default)]
    pub summary: Option<LedgerSummary>,
}

/// Active overrides summary in a snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotOverrides {
    /// Whether overrides are active.
    pub active: bool,
    /// Last override update epoch ms.
    pub updated_at_ms: Option<u64>,
    /// Override document summary.
    pub summary: serde_json::Value,
    /// Conflicts between GSI direct facts and manual values.
    pub conflicts: Vec<TrackedConflict>,
}

/// Explicit unknown entry.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct UnknownItem {
    /// Snapshot path.
    pub path: String,
    /// Why the value is unknown.
    pub reason: String,
    /// Suggested action to fill it.
    pub hint: String,
}

/// Generic foundation snapshot fields (additive; empty/None when unavailable).
#[derive(Clone, Debug, Default)]
pub struct SnapshotFoundation {
    /// Generic economy estimates for own/enemy team subjects.
    pub economy_estimates: Vec<EconomyEstimate>,
    /// Causal scenario forecasts for own/enemy teams.
    pub economy_forecasts: Vec<EconomyForecast>,
    /// Observation ledger summary when observations were ingested.
    pub economy_observations: Option<ObservationSummary>,
    /// Active adaptive policy summary.
    pub economy_adaptive: Option<AdaptivePolicySummary>,
    /// Active online behavior overlay summary (when observations active).
    pub behavior_overlay: Option<OnlineBehaviorOverlaySummary>,
}

/// Complete economy snapshot payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EconomySnapshot {
    /// Ruleset version.
    pub ruleset_version: String,
    /// Active calibration version.
    #[serde(default)]
    pub calibration_version: String,
    /// Active calibration/model source.
    #[serde(default)]
    pub calibration_source: String,
    /// Protocol version.
    pub protocol: u32,
    /// Engine version.
    pub engine_version: String,
    /// Session id.
    pub session_id: String,
    /// Snapshot revision sequence.
    pub seq: u64,
    /// Build timestamp (epoch ms).
    pub at_ms: u64,
    /// GSI subset.
    pub gsi: SnapshotGsi,
    /// Match context.
    pub r#match: SnapshotMatch,
    /// Local player.
    pub local_player: SnapshotLocalPlayer,
    /// Team.
    pub team: SnapshotTeam,
    /// Enemy team.
    pub enemy_team: SnapshotEnemyTeam,
    /// Projection/ledger.
    pub projection: SnapshotProjection,
    /// Transparent suggestions.
    pub suggestions: Vec<Suggestion>,
    /// Enemy estimates (legacy manual/priors summary).
    pub enemy_estimates: EnemyEstimates,
    /// Detailed causal enemy-economy estimate (additive; estimator/calibration
    /// versions, intervals, players, evidence and unknowns).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enemy_economy: Option<EnemyTeamEstimate>,
    /// Generic foundation estimates for own/enemy teams (additive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub economy_estimates: Vec<EconomyEstimate>,
    /// Causal scenario forecasts for own/enemy teams (additive).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub economy_forecasts: Vec<EconomyForecast>,
    /// Observation ledger summary when observations were ingested (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub economy_observations: Option<ObservationSummary>,
    /// Adaptive policy summary (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub economy_adaptive: Option<AdaptivePolicySummary>,
    /// Online behavior overlay summary (additive).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub behavior_overlay: Option<OnlineBehaviorOverlaySummary>,
    /// Active overrides summary.
    pub overrides: SnapshotOverrides,
    /// Explicit unknowns.
    pub unknowns: Vec<UnknownItem>,
    /// Warnings.
    pub warnings: Vec<WarningItem>,
}

/// Inputs for building a snapshot.
pub struct SnapshotInput<'a> {
    /// Session id.
    pub session_id: &'a str,
    /// Snapshot revision sequence.
    pub seq: u64,
    /// Build timestamp (epoch ms).
    pub at_ms: u64,
    /// Whether GSI is currently connected.
    pub connected: bool,
    /// Last accepted payload epoch ms.
    pub last_payload_at_ms: Option<u64>,
    /// Payload count in the session.
    pub payload_count: u64,
    /// Live tracker state.
    pub tracker: &'a LiveTracker,
    /// Raw override document.
    pub overrides_raw: &'a serde_json::Value,
    /// Parsed override document.
    pub overrides: &'a ManualOverrides,
    /// Overrides update epoch ms.
    pub overrides_updated_at_ms: Option<u64>,
    /// Warnings to include.
    pub warnings: Vec<WarningItem>,
    /// Active pure economy model (rules/prices/calibration).
    pub model: &'a EconomyModel,
    /// Optional precomputed enemy-economy estimate (engine adapter/cache).
    pub enemy_economy: Option<EnemyTeamEstimate>,
    /// Generic foundation data (estimates/forecasts/observations/adaptive).
    pub foundation: SnapshotFoundation,
}

fn merge_field<T>(
    observed: Option<T>,
    manual: Option<T>,
    path: &str,
    conflicts: &mut Vec<TrackedConflict>,
) -> Tracked<Option<T>>
where
    T: Clone + PartialEq + Serialize,
{
    let gsi = match observed {
        Some(value) => Tracked::gsi(value),
        None => Tracked::unknown(),
    };
    merge_gsi_manual(gsi, manual, path, conflicts)
}

fn merge_player_field<T>(
    observed: Option<T>,
    manual: Option<T>,
    path: &str,
    conflicts: &mut Vec<TrackedConflict>,
) -> Tracked<Option<T>>
where
    T: Clone + PartialEq + Serialize,
{
    merge_field(observed, manual, path, conflicts)
}

fn optional_notes(value: Option<&String>) -> Option<String> {
    value
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
}

fn manual_or_unknown<T>(value: Option<T>, assumption: &str) -> Tracked<Option<T>> {
    match value {
        Some(value) => Tracked::manual(value).with_assumption(assumption.to_string()),
        None => Tracked::unknown(),
    }
}

fn manual_buy_tag_from_money(
    side: Option<Side>,
    money: Option<i32>,
    equipment_value: Option<i32>,
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
    defuse_kit: Option<bool>,
) -> Tracked<Option<String>> {
    if equipment_value.is_some() || !weapons.is_empty() {
        let tag = observed_loadout_tag(equipment_value, weapons, armor, helmet);
        return Tracked::inferred(tag.as_str().to_string(), Confidence::Low)
            .with_assumption("heuristic from observed equipmentValue/loadout");
    }
    if let (Some(side), Some(money)) = (side, money) {
        let owned = owned_items(weapons, armor, helmet, defuse_kit);
        let tag = classify_individual(side, money, &owned);
        return Tracked::inferred(tag.as_str().to_string(), Confidence::Low)
            .with_assumption("affordability heuristic from known money and owned gear");
    }
    Tracked::unknown()
}

fn loadout_tag_tracked(loadout: &LoadoutClassification, actual: bool) -> Tracked<Option<String>> {
    let (tag, assumptions) = if actual {
        (loadout.actual.tag, loadout.actual.assumptions.clone())
    } else {
        (
            loadout.affordability.tag,
            loadout.affordability.assumptions.clone(),
        )
    };
    if tag == BuyTag::Unknown {
        Tracked::unknown()
    } else {
        Tracked::inferred(tag.as_str().to_string(), Confidence::Low).with_assumptions(assumptions)
    }
}

/// Build an enemy/team player snapshot from manual fields only.
fn manual_player_snapshot(
    key: &str,
    player: &PlayerOverride,
    model: &EconomyModel,
) -> TeamPlayerSnapshot {
    let side = match player.side {
        Some(side) => Tracked::manual(side),
        None => Tracked::unknown(),
    };
    let name = match &player.name {
        Some(name) => Tracked::manual(name.clone()),
        None => Tracked::manual(key.to_string())
            .with_assumption("override key used as player label")
            .with_assumption("manual teammate/enemy label"),
    };
    let alive = match player.alive {
        Some(value) => Tracked::manual(value),
        None => Tracked::unknown(),
    };
    let money = match player.money {
        Some(value) => Tracked::manual(value),
        None => Tracked::unknown(),
    };
    let equipment_value = match player.equipment_value {
        Some(value) => Tracked::manual(value),
        None => Tracked::unknown(),
    };
    let weapons = match &player.weapons {
        Some(weapons) => Tracked::manual(weapons.clone()),
        None => Tracked::unknown(),
    };
    let buy_tag = match normalize_buy_tag_string(player.buy_tag.as_deref()) {
        Some(tag) => Tracked::manual(tag).with_assumption("manual buy tag override"),
        None => manual_buy_tag_from_money(
            player.side,
            player.money,
            player.equipment_value,
            player.weapons.as_deref().unwrap_or(&[]),
            player.armor,
            player.helmet,
            player.defuse_kit,
        ),
    };
    let notes = optional_notes(player.notes.as_ref());
    let weapon_list = player.weapons.clone().unwrap_or_default();
    let loadout = classify_loadout_with_prices(
        player.side,
        player.money,
        player.equipment_value,
        &weapon_list,
        player.armor,
        player.helmet,
        player.defuse_kit,
        &model.prices,
    );
    let actual_buy_tag = loadout_tag_tracked(&loadout, true);
    let affordability_buy_tag = loadout_tag_tracked(&loadout, false);
    TeamPlayerSnapshot {
        steam_id: if key.chars().all(|c| c.is_ascii_digit()) {
            Some(key.to_string())
        } else {
            None
        },
        name,
        source: Source::Manual,
        side,
        alive,
        money,
        equipment_value,
        buy_tag,
        weapons: map_weapons_tracked(weapons),
        notes,
        actual_buy_tag,
        affordability_buy_tag,
    }
}

fn map_weapons_tracked(
    weapons: Tracked<Option<Vec<String>>>,
) -> Tracked<Option<Vec<WeaponSummary>>> {
    let mapped = weapons.value.as_ref().map(|list| summarize_weapons(list));
    Tracked {
        value: mapped,
        source: weapons.source,
        confidence: weapons.confidence,
        assumptions: weapons.assumptions,
    }
}

/// Build an effective snapshot from live state + overrides.
pub fn build_snapshot(input: SnapshotInput<'_>) -> EconomySnapshot {
    let tracker = input.tracker;
    let overrides = input.overrides;
    let model = input.model;
    let mut conflicts: Vec<TrackedConflict> = Vec::new();

    // ---------------- Local player effective values ----------------
    let local_manual = overrides.local_player.as_ref();
    let obs = tracker.local_observation.as_ref();
    let local_steam_id = match &tracker.local_steam_id {
        Some(id) => Tracked::gsi(id.clone()),
        None => Tracked::unknown(),
    };
    let name = merge_field(
        obs.and_then(|o| o.name.clone()),
        local_manual.and_then(|m| m.name.clone()),
        "localPlayer.name",
        &mut conflicts,
    );
    let side = merge_field(
        obs.and_then(|o| o.side),
        local_manual.and_then(|m| m.side),
        "localPlayer.side",
        &mut conflicts,
    );
    let watching = if tracker.local_steam_id.is_some() || tracker.saw_map {
        let mut tracked = Tracked::gsi(tracker.watching);
        if tracker.watching {
            tracked = tracked.with_assumption(
                "player block is a spectated player; local state keeps last directly observed values",
            );
        } else {
            tracked = tracked.with_assumption(
                "watching=true means the player block is a spectated teammate/dead local player",
            );
        }
        tracked
    } else {
        Tracked::unknown()
    };
    let alive = merge_field(
        obs.and_then(|o| o.alive),
        local_manual.and_then(|m| m.alive),
        "localPlayer.alive",
        &mut conflicts,
    );
    let health = merge_field(
        obs.and_then(|o| o.health),
        local_manual.and_then(|m| m.health),
        "localPlayer.health",
        &mut conflicts,
    );
    let armor = merge_field(
        obs.and_then(|o| o.armor),
        local_manual.and_then(|m| m.armor),
        "localPlayer.armor",
        &mut conflicts,
    );
    let helmet = merge_field(
        obs.and_then(|o| o.helmet),
        local_manual.and_then(|m| m.helmet),
        "localPlayer.helmet",
        &mut conflicts,
    );
    let defuse_kit = merge_field(
        obs.and_then(|o| o.defuse_kit),
        local_manual.and_then(|m| m.defuse_kit),
        "localPlayer.defuseKit",
        &mut conflicts,
    );
    let money = merge_field(
        obs.and_then(|o| o.money),
        local_manual.and_then(|m| m.money),
        "localPlayer.money",
        &mut conflicts,
    );
    let equipment_value = merge_field(
        obs.and_then(|o| o.equipment_value),
        local_manual.and_then(|m| m.equipment_value),
        "localPlayer.equipmentValue",
        &mut conflicts,
    );
    let round_kills = merge_field(
        obs.and_then(|o| o.round_kills),
        None,
        "localPlayer.roundKills",
        &mut conflicts,
    );
    let round_headshot_kills = merge_field(
        obs.and_then(|o| o.round_headshot_kills),
        None,
        "localPlayer.roundHeadshotKills",
        &mut conflicts,
    );
    let match_stats = match obs.and_then(|o| o.match_stats.clone()) {
        Some(stats) => Tracked::gsi(MatchStatsValue {
            kills: stats.kills,
            assists: stats.assists,
            deaths: stats.deaths,
            mvps: stats.mvps,
            score: stats.score,
        }),
        None => Tracked::unknown(),
    };
    let observed_weapons = obs.and_then(|o| {
        if o.weapons.is_empty() {
            None
        } else {
            Some(o.weapons.clone())
        }
    });
    let weapons_raw = merge_field(
        observed_weapons,
        local_manual.and_then(|m| m.weapons.clone()),
        "localPlayer.weapons",
        &mut conflicts,
    );
    let weapons = map_weapons_tracked(weapons_raw);
    let effective_weapon_names: Vec<String> = weapons
        .value
        .as_ref()
        .map(|list| list.iter().map(|w| w.name.clone()).collect())
        .unwrap_or_default();
    let local_buy_tag =
        match normalize_buy_tag_string(local_manual.and_then(|m| m.buy_tag.as_deref())) {
            Some(tag) => Tracked::manual(tag).with_assumption("manual local buy tag override"),
            None => manual_buy_tag_from_money(
                side.value,
                money.value,
                equipment_value.value,
                &effective_weapon_names,
                armor.value,
                helmet.value,
                defuse_kit.value,
            ),
        };
    let local_notes = optional_notes(local_manual.and_then(|m| m.notes.as_ref()));
    let local_loadout = classify_loadout_with_prices(
        side.value,
        money.value,
        equipment_value.value,
        &effective_weapon_names,
        armor.value,
        helmet.value,
        defuse_kit.value,
        &model.prices,
    );
    let local_actual_tag = loadout_tag_tracked(&local_loadout, true);
    let local_affordability_tag = loadout_tag_tracked(&local_loadout, false);

    let local_activity = obs.and_then(|o| o.activity.clone()).map(|activity| {
        let mut tracked = Tracked::gsi(activity.clone());
        if activity == "menu" {
            tracked = tracked.with_assumption(
                "player.activity=menu (scoreboard/overlay or left match); local state fields may be stale or zeroed",
            );
        }
        tracked
    });
    let local_observer_slot = obs.and_then(|o| o.observer_slot).map(Tracked::gsi);
    let spectated = if tracker.watching {
        tracker.spectated_observation.as_ref().map(|sp| {
            let match_stats = sp.match_stats.as_ref().map(|stats| MatchStatsValue {
                kills: stats.kills,
                assists: stats.assists,
                deaths: stats.deaths,
                mvps: stats.mvps,
                score: stats.score,
            });
            SpectatedPlayerSnapshot {
                steam_id: match &sp.steam_id {
                    Some(v) => Tracked::gsi(v.clone()),
                    None => Tracked::unknown(),
                },
                name: match &sp.name {
                    Some(v) => Tracked::gsi(v.clone()),
                    None => Tracked::unknown(),
                },
                side: match sp.side {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                activity: match &sp.activity {
                    Some(v) => Tracked::gsi(v.clone()),
                    None => Tracked::unknown(),
                },
                observer_slot: match sp.observer_slot {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                alive: match sp.alive {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                health: match sp.health {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                armor: match sp.armor {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                helmet: match sp.helmet {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                defuse_kit: match sp.defuse_kit {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                money: match sp.money {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                equipment_value: match sp.equipment_value {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                round_kills: match sp.round_kills {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                round_headshot_kills: match sp.round_headshot_kills {
                    Some(v) => Tracked::gsi(v),
                    None => Tracked::unknown(),
                },
                match_stats: match match_stats {
                    Some(stats) => Tracked::gsi(stats),
                    None => Tracked::unknown(),
                },
                weapons: Tracked::gsi(summarize_weapons(&sp.weapons)),
            }
        })
    } else {
        None
    };
    let local_player = SnapshotLocalPlayer {
        steam_id: local_steam_id.clone(),
        name: name.clone(),
        side: side.clone(),
        watching,
        alive: alive.clone(),
        health,
        armor: armor.clone(),
        helmet: helmet.clone(),
        defuse_kit: defuse_kit.clone(),
        money: money.clone(),
        equipment_value: equipment_value.clone(),
        round_kills,
        round_headshot_kills,
        match_stats,
        weapons: weapons.clone(),
        buy_tag: local_buy_tag.clone(),
        notes: local_notes.clone(),
        loadout: Some(local_loadout.clone()),
        activity: local_activity,
        observer_slot: local_observer_slot,
        spectated,
    };

    // ---------------- Match context ----------------
    let tracked_opt = |value: Option<String>| -> Tracked<Option<String>> {
        match value {
            Some(v) => Tracked::gsi(v),
            None => Tracked::unknown(),
        }
    };
    let match_phase = match &tracker.map_phase {
        Some(phase) => Tracked::gsi(phase.clone()),
        None => Tracked::unknown(),
    };
    let round_phase = match &tracker.round_phase {
        Some(phase) => Tracked::gsi(phase.clone()),
        None => Tracked::unknown(),
    };
    let round_tracked = match tracker.round_number {
        Some(r) => Tracked::gsi(r),
        None => Tracked::unknown(),
    };
    let win_team = match tracker.round_winner {
        Some(side) => Tracked::gsi(side),
        None => Tracked::unknown(),
    };
    let bomb = match &tracker.bomb_state {
        Some(state) => {
            let mut tracked = Tracked::gsi(state.clone());
            if state == "none" {
                tracked = tracked.with_assumption(
                    "round.bomb is not populated for live players with default sections",
                );
                tracked.confidence = Confidence::Medium;
            }
            tracked
        }
        None => Tracked::unknown(),
    };
    let score_ct = match tracker.score_ct {
        Some(v) => Tracked::gsi(v),
        None => Tracked::unknown(),
    };
    let score_t = match tracker.score_t {
        Some(v) => Tracked::gsi(v),
        None => Tracked::unknown(),
    };
    let loss_streak_ct = match tracker.loss_streak_ct {
        Some(v) => Tracked::gsi(v).with_assumption("from map.team_ct.consecutive_round_losses"),
        None => Tracked::unknown(),
    };
    let loss_streak_t = match tracker.loss_streak_t {
        Some(v) => Tracked::gsi(v).with_assumption("from map.team_t.consecutive_round_losses"),
        None => Tracked::unknown(),
    };
    let match_snapshot = SnapshotMatch {
        map: tracked_opt(tracker.map_name.clone()),
        mode: tracked_opt(tracker.mode.clone()),
        phase: match_phase,
        round: round_tracked,
        round_phase,
        score: ScoreTracked {
            ct: score_ct,
            t: score_t,
        },
        loss_streak: LossStreakTracked {
            ct: loss_streak_ct,
            t: loss_streak_t,
        },
        win_team,
        bomb,
    };

    // ---------------- Team players ----------------
    let effective_side = side.value;
    let mut team_players: Vec<TeamPlayerSnapshot> = Vec::new();
    let mut team_conflicts: Vec<TrackedConflict> = Vec::new();

    // Local entry first (using effective local values, with buy tag resolution).
    let local_has_identity = local_steam_id.value.is_some() || name.value.is_some();
    if local_has_identity {
        team_players.push(TeamPlayerSnapshot {
            steam_id: local_steam_id.value.clone(),
            name: name.clone(),
            source: if local_steam_id.value.is_some() {
                Source::Gsi
            } else {
                Source::Manual
            },
            side: side.clone(),
            alive: alive.clone(),
            money: money.clone(),
            equipment_value: equipment_value.clone(),
            buy_tag: local_buy_tag.clone(),
            weapons: weapons.clone(),
            notes: local_notes.clone(),
            actual_buy_tag: local_actual_tag.clone(),
            affordability_buy_tag: local_affordability_tag.clone(),
        });
    }

    // Observed allplayers (observer mode) on same side as local.
    for (sid, player) in &tracker.allplayers {
        if let Some(local_id) = local_steam_id.value.as_deref() {
            if local_id == sid {
                continue;
            }
        }
        if let Some(side_value) = effective_side {
            if player.side != Some(side_value) {
                continue;
            }
        }
        let manual = overrides.teammates.as_ref().and_then(|map| map.get(sid));
        let entry = merge_observed_player(sid, player, manual, &mut team_conflicts, model);
        team_players.push(entry);
    }

    // Manual teammates entries not already present as GSI allplayers.
    if let Some(teammates) = overrides.teammates.as_ref() {
        for (key, manual) in teammates {
            let existing_index = team_players.iter().position(|entry| {
                entry.steam_id.as_deref() == Some(key.as_str())
                    || entry.name.value.as_deref() == Some(key.as_str())
                    || (manual.name.is_some() && entry.name.value == manual.name)
            });
            if let Some(index) = existing_index {
                // Merge manual into existing non-local entry conflict-aware.
                let entry = &mut team_players[index];
                let path = format!("team.players.{key}");
                entry.name = merge_player_field(
                    entry.name.value.clone(),
                    manual.name.clone(),
                    &format!("{path}.name"),
                    &mut team_conflicts,
                );
                entry.side = merge_player_field(
                    entry.side.value,
                    manual.side,
                    &format!("{path}.side"),
                    &mut team_conflicts,
                );
                entry.alive = merge_player_field(
                    entry.alive.value,
                    manual.alive,
                    &format!("{path}.alive"),
                    &mut team_conflicts,
                );
                entry.money = merge_player_field(
                    entry.money.value,
                    manual.money,
                    &format!("{path}.money"),
                    &mut team_conflicts,
                );
                entry.equipment_value = merge_player_field(
                    entry.equipment_value.value,
                    manual.equipment_value,
                    &format!("{path}.equipmentValue"),
                    &mut team_conflicts,
                );
                if let Some(tag) = normalize_buy_tag_string(manual.buy_tag.as_deref()) {
                    entry.buy_tag =
                        Tracked::manual(tag).with_assumption("manual teammate buy tag override");
                }
                if let Some(weapons) = manual.weapons.clone() {
                    entry.weapons = Tracked::manual(summarize_weapons(&weapons));
                }
                if let Some(notes) = optional_notes(manual.notes.as_ref()) {
                    entry.notes = Some(notes);
                }
            } else {
                team_players.push(manual_player_snapshot(key, manual, model));
            }
        }
    }

    // Team aggregates.
    let known_count = team_players.len() as u32;
    let known_players = if known_count > 0 {
        let source = if local_has_identity {
            Source::Gsi
        } else {
            Source::Manual
        };
        let confidence = if source == Source::Gsi {
            Confidence::High
        } else {
            Confidence::Medium
        };
        Tracked::of(known_count, source, confidence)
    } else {
        Tracked::unknown()
    };
    let unknown_slots = if effective_side.is_some() {
        Tracked::inferred(5u32.saturating_sub(known_count), Confidence::Medium)
            .with_assumption(
                "standard 5-player team; live GSI does not expose teammates without observer/allplayers sections",
            )
    } else {
        Tracked::unknown()
    };

    let team_manual = overrides.team.as_ref();
    let mut team_side = side.clone();
    if let Some(manual_side) = team_manual.and_then(|t| t.side()) {
        match side.value {
            Some(gsi_side) if gsi_side != manual_side => {
                let mut conflict = TrackedConflict::new("team.side", gsi_side, manual_side);
                conflict.message =
                    "GSI local side takes precedence; manual team side is ignored for this field"
                        .to_string();
                conflicts.push(conflict);
            }
            Some(_) => {}
            None => {
                team_side =
                    Tracked::manual(manual_side).with_assumption("manual team side estimate");
            }
        }
    }
    let average_money = if let Some(value) = team_manual.and_then(|t| t.average_money()) {
        Tracked::manual(value).with_assumption("manual team average money estimate")
    } else if team_players.len() >= 5 {
        let moneys: Vec<i32> = team_players.iter().filter_map(|p| p.money.value).collect();
        if moneys.len() == team_players.len() && !moneys.is_empty() {
            let avg = moneys.iter().sum::<i32>() / moneys.len() as i32;
            Tracked::inferred(avg, Confidence::Low)
                .with_assumption("average of 5 known team players")
        } else {
            Tracked::unknown()
        }
    } else {
        Tracked::unknown()
    };
    let team_equipment_value = if let Some(value) = team_manual.and_then(|t| t.equipment_value()) {
        Tracked::manual(value).with_assumption("manual team equipment value estimate")
    } else if team_players.len() >= 5 {
        let values: Vec<i32> = team_players
            .iter()
            .filter_map(|p| p.equipment_value.value)
            .collect();
        if values.len() == team_players.len() && !values.is_empty() {
            let avg = values.iter().sum::<i32>() / values.len() as i32;
            Tracked::inferred(avg, Confidence::Low)
                .with_assumption("average of 5 known team players")
        } else {
            Tracked::unknown()
        }
    } else if let Some(value) = equipment_value.value {
        Tracked::of(value, Source::Gsi, Confidence::Low)
            .with_assumption("only local player observed")
    } else {
        Tracked::unknown()
    };
    let team_buy_tag = if let Some(tag) =
        normalize_buy_tag_string(team_manual.and_then(|t| t.buy_tag()))
    {
        Tracked::manual(tag).with_assumption("manual team buy tag estimate")
    } else {
        let tags: Vec<BuyTag> = team_players
            .iter()
            .filter_map(|p| p.buy_tag.value.as_deref())
            .filter_map(BuyTag::parse)
            .collect();
        if tags.is_empty() {
            Tracked::unknown()
        } else if team_players.len() < 5 {
            // Partial team knowledge: mirror the strongest observed tag rather
            // than applying full-team heuristics.
            let tag = tags
                .iter()
                .copied()
                .max_by_key(|t| match t {
                    BuyTag::Full => 4,
                    BuyTag::Half => 3,
                    BuyTag::Force => 2,
                    BuyTag::Eco => 1,
                    BuyTag::Unknown => 0,
                })
                .unwrap_or(BuyTag::Unknown);
            let assumption = if team_players.len() == 1 {
                "single observed player; team average unknown".to_string()
            } else {
                format!(
                    "partial team observation ({} of 5 known); team tag mirrors strongest known player tag",
                    team_players.len()
                )
            };
            Tracked::inferred(tag.as_str().to_string(), Confidence::Low).with_assumption(assumption)
        } else {
            let tag = classify_team(&tags);
            Tracked::inferred(tag.as_str().to_string(), Confidence::Low)
                .with_assumption("derived from known team player buy tags")
        }
    };

    let team_label = manual_or_unknown(
        team_manual.and_then(|t| t.label().map(str::to_string)),
        "manual team label",
    );
    let team_weapons = manual_or_unknown(
        team_manual.and_then(|t| t.weapons().cloned()),
        "manual team weapons",
    );
    let team_armor = manual_or_unknown(
        team_manual.and_then(|t| t.aggregate.armor),
        "manual team armor estimate",
    );
    let team_helmet = manual_or_unknown(
        team_manual.and_then(|t| t.aggregate.helmet),
        "manual team helmet estimate",
    );
    let team_defuse_kit = manual_or_unknown(
        team_manual.and_then(|t| t.aggregate.defuse_kit),
        "manual team defuse kit estimate",
    );
    let team_alive = manual_or_unknown(
        team_manual.and_then(|t| t.aggregate.alive),
        "manual team alive estimate",
    );
    let team_notes = optional_notes(team_manual.and_then(|t| t.aggregate.notes.as_ref()));
    let team_assumptions = overrides.assumptions.clone();

    let unknown_slots_for_unknowns = unknown_slots.value;
    let actual_tags: Vec<BuyTag> = team_players
        .iter()
        .filter_map(|p| p.actual_buy_tag.value.as_deref())
        .filter_map(BuyTag::parse)
        .collect();
    let affordability_tags: Vec<BuyTag> = team_players
        .iter()
        .filter_map(|p| p.affordability_buy_tag.value.as_deref())
        .filter_map(BuyTag::parse)
        .collect();
    let buy_metrics = team_buy_metrics(&actual_tags, &affordability_tags);
    let team_actual_buy_tag = if buy_metrics.actual_team_tag == BuyTag::Unknown {
        Tracked::unknown()
    } else {
        Tracked::inferred(
            buy_metrics.actual_team_tag.as_str().to_string(),
            Confidence::Low,
        )
        .with_assumption("team actual loadout tag derived from known player actual tags")
    };
    let team_affordability_buy_tag = if buy_metrics.affordability_team_tag == BuyTag::Unknown {
        Tracked::unknown()
    } else {
        Tracked::inferred(
            buy_metrics.affordability_team_tag.as_str().to_string(),
            Confidence::Low,
        )
        .with_assumption("team affordability tag derived from known player template capability")
    };
    let team = SnapshotTeam {
        side: team_side,
        players: team_players,
        known_players,
        unknown_slots,
        average_money,
        equipment_value: team_equipment_value,
        buy_tag: team_buy_tag,
        label: team_label,
        weapons: team_weapons,
        armor: team_armor,
        helmet: team_helmet,
        defuse_kit: team_defuse_kit,
        alive: team_alive,
        notes: team_notes,
        assumptions: team_assumptions,
        actual_buy_tag: team_actual_buy_tag,
        affordability_buy_tag: team_affordability_buy_tag,
        buy_metrics: Some(buy_metrics),
    };

    // ---------------- Enemy estimates / enemy team ----------------
    let enemy_manual = overrides.enemy_team.as_ref();
    let enemy_estimates = estimate_enemy_with_context(
        tracker.round_number,
        enemy_manual,
        &model.calibration,
        &overrides.assumptions,
    );
    let has_manual_enemy = enemy_manual
        .map(|e| {
            e.aggregate.average_money.is_some()
                || e.aggregate.equipment_value.is_some()
                || normalize_buy_tag_string(e.buy_tag()).is_some()
                || e.players.as_ref().map(|p| !p.is_empty()).unwrap_or(false)
                || e.label().is_some()
                || e.side().is_some()
                || e.aggregate.weapons.is_some()
                || e.aggregate.armor.is_some()
                || e.aggregate.helmet.is_some()
                || e.aggregate.defuse_kit.is_some()
                || e.aggregate.alive.is_some()
                || optional_notes(e.aggregate.notes.as_ref()).is_some()
        })
        .unwrap_or(false);
    let enemy_known = if has_manual_enemy {
        Tracked::manual(true).with_assumption("enemy data supplied via manual overrides")
    } else {
        Tracked::from_option(Some(false), Source::Unknown, Confidence::Unknown)
    };
    let enemy_players: Vec<TeamPlayerSnapshot> = overrides
        .enemy_team
        .as_ref()
        .and_then(|e| e.players.as_ref())
        .map(|players| {
            players
                .iter()
                .map(|(key, player)| manual_player_snapshot(key, player, model))
                .collect()
        })
        .unwrap_or_default();
    let enemy_side = manual_or_unknown(
        enemy_manual.and_then(|e| e.side()),
        "manual enemy side estimate",
    );
    let enemy_label = manual_or_unknown(
        enemy_manual.and_then(|e| e.label().map(str::to_string)),
        "manual enemy label",
    );
    let enemy_weapons = manual_or_unknown(
        enemy_manual.and_then(|e| e.aggregate.weapons.clone()),
        "manual enemy weapons",
    );
    let enemy_armor = manual_or_unknown(
        enemy_manual.and_then(|e| e.aggregate.armor),
        "manual enemy armor estimate",
    );
    let enemy_helmet = manual_or_unknown(
        enemy_manual.and_then(|e| e.aggregate.helmet),
        "manual enemy helmet estimate",
    );
    let enemy_defuse_kit = manual_or_unknown(
        enemy_manual.and_then(|e| e.aggregate.defuse_kit),
        "manual enemy defuse kit estimate",
    );
    let enemy_alive = manual_or_unknown(
        enemy_manual.and_then(|e| e.aggregate.alive),
        "manual enemy alive estimate",
    );
    let enemy_notes = optional_notes(enemy_manual.and_then(|e| e.aggregate.notes.as_ref()));
    let enemy_team = SnapshotEnemyTeam {
        known: enemy_known,
        estimated_average_money: enemy_estimates.average_money.clone(),
        estimated_equipment_value: enemy_estimates.equipment_value.clone(),
        buy_tag: enemy_estimates.buy_tag.clone(),
        side: enemy_side,
        label: enemy_label,
        weapons: enemy_weapons,
        armor: enemy_armor,
        helmet: enemy_helmet,
        defuse_kit: enemy_defuse_kit,
        alive: enemy_alive,
        notes: enemy_notes,
        assumptions: enemy_estimates.assumptions.clone(),
        players: enemy_players,
        priors: Some(enemy_estimates.priors.clone()),
    };

    // ---------------- Projection / ledger ----------------
    let current_context = RoundProjectionContext {
        planted: tracker.current_round_planted,
        defused: tracker.current_round_defused,
        local_alive: obs.and_then(|o| o.alive),
        local_round_kills: obs.and_then(|o| o.round_kills),
        t_deaths: None,
        is_defuser: None,
        is_planter: None,
        reason: if tracker.round_phase.as_deref() == Some("over") {
            infer_reason(tracker.round_winner, tracker.bomb_state.as_deref(), None)
        } else {
            None
        },
    };
    let local_loss_streak = match effective_side {
        Some(Side::CT) => tracker.loss_streak_ct,
        Some(Side::T) => tracker.loss_streak_t,
        None => None,
    };
    let projection = project_next_round_with_rules(
        &ProjectionInput {
            current_round: tracker.round_number,
            side: side.clone(),
            current_money: money.clone(),
            current_round_phase: tracker.round_phase.clone(),
            current_winner: tracker.round_winner,
            current_bomb_state: tracker.bomb_state.clone(),
            loss_tracker: tracker.loss_tracker.clone(),
            round_context: current_context,
        },
        &model.rules,
    );
    let mut ledger = Vec::new();
    for recorded in tracker.completed_rounds() {
        let local_id = tracker
            .local_steam_id
            .clone()
            .or_else(|| recorded.observed_players.keys().next().cloned());
        let local_obs = local_id
            .as_ref()
            .and_then(|id| recorded.observed_players.get(id))
            .or_else(|| recorded.observed_players.values().next());
        let mut players: Vec<PlayerRoundLedgerInput> = Vec::new();
        players.push(PlayerRoundLedgerInput {
            steam_id: local_id.clone(),
            name: local_obs
                .and_then(|o| o.name.clone())
                .or_else(|| name.value.clone()),
            side: recorded.local_side,
            alive: recorded.local_alive_at_over,
            source: Source::Gsi,
            won: None,
            round_kills: recorded.local_round_kills,
            observed_money_at_over: recorded.local_money_at_over,
            observed_money_next: recorded.local_money_next,
            observed_money_delta: recorded.observed_money_delta,
            is_defuser: None,
            is_planter: None,
            t_deaths: None,
            kill_awards: None,
            assumptions: vec![
                "local player round facts from GSI player block/payload transition".to_string(),
            ],
        });
        for (sid, observation) in &recorded.observed_players {
            if local_id.as_deref() == Some(sid.as_str()) {
                continue;
            }
            players.push(PlayerRoundLedgerInput {
                steam_id: Some(sid.clone()),
                name: observation.name.clone(),
                side: observation.side,
                alive: observation.alive,
                source: Source::Gsi,
                won: None,
                round_kills: observation.round_kills,
                observed_money_at_over: observation.money,
                observed_money_next: None,
                observed_money_delta: None,
                is_defuser: None,
                is_planter: None,
                t_deaths: None,
                kill_awards: None,
                assumptions: vec![
                    "observed player snapshot (observer/allplayers or manual)".to_string()
                ],
            });
        }
        if let Some(teammates) = overrides.teammates.as_ref() {
            for (key, manual) in teammates {
                let already = players.iter().any(|p| {
                    p.steam_id.as_deref() == Some(key.as_str())
                        || (manual.name.is_some() && p.name == manual.name)
                });
                if !already {
                    players.push(PlayerRoundLedgerInput {
                        steam_id: if key.chars().all(|c| c.is_ascii_digit()) {
                            Some(key.clone())
                        } else {
                            None
                        },
                        name: manual.name.clone().or_else(|| Some(key.clone())),
                        side: manual.side.or(recorded.local_side),
                        alive: manual.alive,
                        source: Source::Manual,
                        won: None,
                        round_kills: None,
                        observed_money_at_over: manual.money,
                        observed_money_next: None,
                        observed_money_delta: None,
                        is_defuser: manual.defuse_kit,
                        is_planter: None,
                        t_deaths: None,
                        kill_awards: None,
                        assumptions: vec![
                            "manual teammate/player estimate used for historical income lines"
                                .to_string(),
                        ],
                    });
                }
            }
        }
        let round_input = RoundLedgerInput {
            round: recorded.round,
            winner: Some(recorded.winner),
            reason: recorded.reason,
            planted: recorded.planted,
            defused: recorded.defused,
            bomb_state: recorded.bomb_state.clone(),
            t_deaths: None,
            ct_loss_paid: recorded.ct_loss_paid,
            t_loss_paid: recorded.t_loss_paid,
            players,
            assumptions: Vec::new(),
        };
        ledger.push(build_ledger_entry(&model.rules, &round_input));
    }
    let projection_summary = summarize_ledger(&ledger);
    let local_projection = build_local_projection_summary(&money, &equipment_value, &projection);
    let snapshot_projection = SnapshotProjection {
        next_round: projection,
        ledger,
        local: Some(local_projection),
        summary: Some(projection_summary),
    };

    // ---------------- Suggestions ----------------
    let owned = owned_items(
        &effective_weapon_names,
        armor.value,
        helmet.value,
        defuse_kit.value,
    );
    let enemy_prior_tag = enemy_estimates.priors.buy_tag.clone();
    let buy_input = BuySuggestionInput {
        side: effective_side,
        money: money.clone(),
        owned: owned.clone(),
        enemy_buy_tag: enemy_estimates.buy_tag.clone(),
        teammate_known: known_count as usize,
        round: tracker.round_number,
        loss_streak: local_loss_streak,
        team_buy_tag: team.buy_tag.clone(),
        team_affordability_tag: team.affordability_buy_tag.clone(),
        team_actual_tag: team.actual_buy_tag.clone(),
        enemy_prior_buy_tag: enemy_prior_tag.clone(),
    };
    let buy_suggestion = suggest_buy_with_model(&buy_input, model);
    let local_drop_state = DropPlayerState {
        steam_id: local_steam_id.value.clone(),
        name: name.value.clone(),
        source: if local_steam_id.value.is_some() {
            Source::Gsi
        } else {
            Source::Manual
        },
        money: money.value,
        equipment_value: equipment_value.value,
        buy_tag: local_buy_tag.value.clone(),
        actual_tag: if local_loadout.actual.tag == BuyTag::Unknown {
            None
        } else {
            Some(local_loadout.actual.tag.as_str().to_string())
        },
        weapons: effective_weapon_names.clone(),
        alive: alive.value,
    };
    let teammate_drop_states: Vec<DropPlayerState> = team
        .players
        .iter()
        .enumerate()
        .filter(|(index, player)| {
            if local_has_identity && *index == 0 {
                return false;
            }
            match (&local_steam_id.value, &player.steam_id) {
                (Some(local), Some(sid)) => local != sid,
                _ => true,
            }
        })
        .map(|(_, player)| DropPlayerState {
            steam_id: player.steam_id.clone(),
            name: player.name.value.clone(),
            source: player.source,
            money: player.money.value.or(player.equipment_value.value),
            equipment_value: player.equipment_value.value,
            buy_tag: player.buy_tag.value.clone(),
            actual_tag: player.actual_buy_tag.value.clone(),
            weapons: player
                .weapons
                .value
                .as_ref()
                .map(|list| list.iter().map(|w| w.name.clone()).collect())
                .unwrap_or_default(),
            alive: player.alive.value,
        })
        .collect();
    let drop_input = DropSuggestionInput {
        side: effective_side,
        local: Some(local_drop_state),
        teammates: teammate_drop_states,
        enemy_buy_tag: enemy_estimates.buy_tag.clone(),
        enemy_prior_buy_tag: enemy_prior_tag.clone(),
        round: tracker.round_number,
        loss_streak: local_loss_streak,
        team_buy_tag: team.buy_tag.clone(),
        team_affordability_tag: team.affordability_buy_tag.clone(),
        team_actual_tag: team.actual_buy_tag.clone(),
        teammate_known: known_count as usize,
    };
    let drop_suggestion = suggest_drop_with_model(&drop_input, model);
    let force_suggestion = suggest_force_with_model(&buy_input, model);
    let suggestions = vec![buy_suggestion, drop_suggestion, force_suggestion];

    // ---------------- Overrides summary ----------------
    conflicts.extend(team_conflicts);
    let overrides_active = input
        .overrides_raw
        .as_object()
        .map(|map| !map.is_empty())
        .unwrap_or(false);
    let snapshot_overrides = SnapshotOverrides {
        active: overrides_active,
        updated_at_ms: input.overrides_updated_at_ms,
        summary: input.overrides_raw.clone(),
        conflicts,
    };

    // ---------------- Unknowns ----------------
    let mut unknowns = Vec::new();
    if !enemy_team.estimated_average_money.is_known() {
        unknowns.push(UnknownItem {
            path: "enemyTeam.estimatedAverageMoney".to_string(),
            reason: "live GSI does not expose enemy economy".to_string(),
            hint: "Add a manual enemy estimate in the live UI".to_string(),
        });
    }
    if !enemy_team.buy_tag.is_known() {
        unknowns.push(UnknownItem {
            path: "enemyTeam.buyTag".to_string(),
            reason: "live GSI does not expose enemy economy".to_string(),
            hint: "Add a manual enemy estimate in the live UI".to_string(),
        });
    }
    if unknown_slots_for_unknowns.unwrap_or(0) > 0 {
        unknowns.push(UnknownItem {
            path: "team.unknownSlots".to_string(),
            reason: "live GSI exposes only the local player by default".to_string(),
            hint: "Add manual teammate estimates or enable observer sections".to_string(),
        });
    }
    if !local_player.money.is_known() {
        unknowns.push(UnknownItem {
            path: "localPlayer.money".to_string(),
            reason: "local GSI money is unavailable".to_string(),
            hint: "Add manual local money or wait for a GSI payload".to_string(),
        });
    }
    if !local_player.side.is_known() {
        unknowns.push(UnknownItem {
            path: "localPlayer.side".to_string(),
            reason: "local player side is unavailable".to_string(),
            hint: "Add manual local side or wait for a GSI payload".to_string(),
        });
    }

    if tracker.completed_rounds().is_empty() {
        unknowns.push(UnknownItem {
            path: "projection.ledger".to_string(),
            reason: "no completed round observed yet".to_string(),
            hint: "Wait for a round to end or replay a stored session".to_string(),
        });
    }

    let last_payload_at_ms = input.last_payload_at_ms;
    let payload_age_ms = last_payload_at_ms.map(|t| input.at_ms.saturating_sub(t));

    EconomySnapshot {
        ruleset_version: model.rules.ruleset_version.clone(),
        calibration_version: model.calibration.version.clone(),
        calibration_source: model.source.clone(),
        protocol: PROTOCOL_VERSION,
        engine_version: ENGINE_VERSION.to_string(),
        session_id: input.session_id.to_string(),
        seq: input.seq,
        at_ms: input.at_ms,
        gsi: SnapshotGsi {
            connected: input.connected,
            last_payload_at_ms,
            payload_count: input.payload_count,
            payload_age_ms,
        },
        r#match: match_snapshot,
        local_player,
        team,
        enemy_team,
        projection: snapshot_projection,
        suggestions,
        enemy_estimates,
        enemy_economy: input.enemy_economy,
        economy_estimates: input.foundation.economy_estimates,
        economy_forecasts: input.foundation.economy_forecasts,
        economy_observations: input.foundation.economy_observations,
        economy_adaptive: input.foundation.economy_adaptive,
        behavior_overlay: input.foundation.behavior_overlay,
        overrides: snapshot_overrides,
        unknowns,
        warnings: input.warnings,
    }
}

fn merge_observed_player(
    sid: &str,
    observed: &PlayerObservation,
    manual: Option<&PlayerOverride>,
    conflicts: &mut Vec<TrackedConflict>,
    model: &EconomyModel,
) -> TeamPlayerSnapshot {
    let path = format!("team.players.{sid}");
    let name = merge_player_field(
        observed.name.clone(),
        manual.and_then(|m| m.name.clone()),
        &format!("{path}.name"),
        conflicts,
    );
    let side = merge_player_field(
        observed.side,
        manual.and_then(|m| m.side),
        &format!("{path}.side"),
        conflicts,
    );
    let alive = merge_player_field(
        observed.alive,
        manual.and_then(|m| m.alive),
        &format!("{path}.alive"),
        conflicts,
    );
    let money = merge_player_field(
        observed.money,
        manual.and_then(|m| m.money),
        &format!("{path}.money"),
        conflicts,
    );
    let equipment_value = merge_player_field(
        observed.equipment_value,
        manual.and_then(|m| m.equipment_value),
        &format!("{path}.equipmentValue"),
        conflicts,
    );
    let weapons_raw = merge_player_field(
        if observed.weapons.is_empty() {
            None
        } else {
            Some(observed.weapons.clone())
        },
        manual.and_then(|m| m.weapons.clone()),
        &format!("{path}.weapons"),
        conflicts,
    );
    let buy_tag = match normalize_buy_tag_string(manual.and_then(|m| m.buy_tag.as_deref())) {
        Some(tag) => Tracked::manual(tag).with_assumption("manual teammate buy tag override"),
        None => {
            let tag = observed_loadout_tag(
                observed.equipment_value,
                &observed.weapons,
                observed.armor,
                observed.helmet,
            );
            Tracked::inferred(tag.as_str().to_string(), Confidence::Low)
                .with_assumption("heuristic from observed equipmentValue/loadout")
        }
    };
    let notes = optional_notes(manual.and_then(|m| m.notes.as_ref()));
    let loadout = classify_loadout_with_prices(
        observed.side,
        observed.money,
        observed.equipment_value,
        &observed.weapons,
        observed.armor,
        observed.helmet,
        observed.defuse_kit,
        &model.prices,
    );
    let actual_buy_tag = loadout_tag_tracked(&loadout, true);
    let affordability_buy_tag = loadout_tag_tracked(&loadout, false);
    TeamPlayerSnapshot {
        steam_id: Some(sid.to_string()),
        name,
        source: Source::Gsi,
        side,
        alive,
        money,
        equipment_value,
        buy_tag,
        weapons: map_weapons_tracked(weapons_raw),
        notes,
        actual_buy_tag,
        affordability_buy_tag,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::derive::LiveTracker;
    use gegenschlag_core::overrides::{parse_overrides, EnemyTeamOverride, LocalPlayerOverride};
    use gegenschlag_gsi::model::GameState;

    fn fixture(name: &str) -> (GameState, serde_json::Value) {
        let path = format!(
            "{}/../../fixtures/gsi/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let state: GameState = serde_json::from_str(&text).unwrap();
        (state, value)
    }

    fn build(
        tracker: &LiveTracker,
        overrides_raw: &serde_json::Value,
        seq: u64,
        at_ms: u64,
    ) -> EconomySnapshot {
        let parsed = parse_overrides(overrides_raw).unwrap();
        let model = EconomyModel::builtin();
        build_snapshot(SnapshotInput {
            session_id: "20261225T101500000Z-ab12cd",
            seq,
            at_ms,
            connected: true,
            last_payload_at_ms: Some(at_ms - 500),
            payload_count: 12,
            tracker,
            overrides_raw,
            overrides: &parsed,
            overrides_updated_at_ms: None,
            warnings: Vec::new(),
            model: &model,
            enemy_economy: None,
            foundation: SnapshotFoundation::default(),
        })
    }

    #[test]
    fn snapshot_from_live_fixture_has_expected_provenance_and_unknowns() {
        let (state, raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        let empty = serde_json::json!({});
        let snapshot = build(&tracker, &empty, 4, 1_766_657_700_000);
        assert_eq!(snapshot.ruleset_version, "cs2-2025.12");
        assert_eq!(snapshot.protocol, 0);
        assert_eq!(snapshot.session_id, "20261225T101500000Z-ab12cd");
        assert_eq!(snapshot.seq, 4);
        assert_eq!(snapshot.r#match.map.value.as_deref(), Some("de_dust2"));
        assert_eq!(snapshot.r#match.map.source, Source::Gsi);
        assert_eq!(snapshot.local_player.name.value.as_deref(), Some("alice"));
        assert_eq!(snapshot.local_player.money.value, Some(3500));
        assert_eq!(snapshot.local_player.equipment_value.value, Some(5000));
        assert_eq!(snapshot.local_player.side.value, Some(Side::CT));
        assert_eq!(snapshot.local_player.watching.value, Some(false));
        assert_eq!(snapshot.local_player.alive.value, Some(true));
        assert_eq!(snapshot.local_player.helmet.value, Some(true));
        assert_eq!(snapshot.local_player.defuse_kit.value, Some(true));
        assert_eq!(snapshot.team.known_players.value, Some(1));
        assert_eq!(snapshot.team.unknown_slots.value, Some(4));
        assert_eq!(snapshot.team.average_money.value, None);
        assert_eq!(snapshot.team.buy_tag.value.as_deref(), Some("full"));
        assert_eq!(snapshot.enemy_team.known.value, Some(false));
        assert!(!snapshot.enemy_estimates.feeds_into.is_empty());
        assert_eq!(snapshot.projection.next_round.round_number.value, Some(6));
        assert_eq!(
            snapshot.projection.next_round.if_win.total_money.value,
            Some(6750)
        );
        assert_eq!(
            snapshot.projection.next_round.if_loss.total_money.value,
            Some(4900)
        );
        assert!(snapshot
            .unknowns
            .iter()
            .any(|u| u.path == "enemyTeam.estimatedAverageMoney"));
        assert!(snapshot
            .unknowns
            .iter()
            .any(|u| u.path == "team.unknownSlots"));
        assert!(!snapshot.overrides.active);
        assert!(snapshot.suggestions.iter().any(|s| s.id == "team-buy"));
        assert!(snapshot.suggestions.iter().any(|s| s.id == "team-drop"));
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["localPlayer"]["money"]["source"], "gsi");
        assert_eq!(
            json["projection"]["nextRound"]["ifWin"]["lines"][0]["amount"]["source"],
            "rules"
        );
    }

    #[test]
    fn snapshot_wraps_all_player_with_manual_enemy_and_conflict() {
        let (state, raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        let overrides = serde_json::json!({
            "localPlayer": {"money": 4200, "helmet": false},
            "teammates": {
                "76561198000000002": {"name": "bob", "money": 4000, "equipmentValue": 4800, "buyTag": "full", "side": "CT"}
            },
            "enemyTeam": {"averageMoney": 4500, "equipmentValue": 5100, "buyTag": "full", "players": {"enemy-1": {"money": 4500, "buyTag": "full"}}},
            "notes": "enemy saved last round",
            "assumptions": ["enemy guessed"]
        });
        let parsed = parse_overrides(&overrides).unwrap();
        assert_eq!(parsed.enemy_team.as_ref().unwrap().buy_tag(), Some("full"));
        assert!(matches!(
            parsed.local_player.as_ref().unwrap(),
            LocalPlayerOverride {
                money: Some(4200),
                ..
            }
        ));
        let snapshot = build_snapshot(SnapshotInput {
            session_id: "s1",
            seq: 5,
            at_ms: 1_766_657_700_000,
            connected: true,
            last_payload_at_ms: Some(1_766_657_699_500),
            payload_count: 12,
            tracker: &tracker,
            overrides_raw: &overrides,
            overrides: &parsed,
            overrides_updated_at_ms: Some(1_766_657_700_000),
            warnings: Vec::new(),
            model: &EconomyModel::builtin(),
            enemy_economy: None,
            foundation: SnapshotFoundation::default(),
        });
        // GSI direct fact wins for local money/helmet and conflicts recorded.
        assert_eq!(snapshot.local_player.money.value, Some(3500));
        assert_eq!(snapshot.local_player.money.source, Source::Gsi);
        assert_eq!(snapshot.local_player.helmet.value, Some(true));
        assert!(snapshot
            .overrides
            .conflicts
            .iter()
            .any(|c| c.path == "localPlayer.money"));
        assert!(snapshot
            .overrides
            .conflicts
            .iter()
            .any(|c| c.path == "localPlayer.helmet"));
        assert!(snapshot.overrides.active);
        // Manual teammate added; known count 2, unknown slots 3.
        assert_eq!(snapshot.team.known_players.value, Some(2));
        assert_eq!(snapshot.team.unknown_slots.value, Some(3));
        let bob = snapshot
            .team
            .players
            .iter()
            .find(|p| p.name.value.as_deref() == Some("bob"))
            .unwrap();
        assert_eq!(bob.money.value, Some(4000));
        assert_eq!(bob.money.source, Source::Manual);
        assert_eq!(bob.buy_tag.value.as_deref(), Some("full"));
        // Enemy manual estimates feed enemyTeam + estimates + suggestion input.
        assert_eq!(snapshot.enemy_team.known.value, Some(true));
        assert_eq!(
            snapshot.enemy_team.estimated_average_money.value,
            Some(4500)
        );
        assert_eq!(
            snapshot.enemy_team.estimated_average_money.source,
            Source::Manual
        );
        assert_eq!(snapshot.enemy_team.buy_tag.value.as_deref(), Some("full"));
        assert_eq!(snapshot.enemy_team.players.len(), 1);
        assert_eq!(
            snapshot.suggestions[0]
                .inputs
                .enemy_buy_tag
                .value
                .as_deref(),
            Some("full")
        );
        assert!(snapshot
            .enemy_estimates
            .feeds_into
            .contains(&"suggestions".to_string()));
        // No enemy unknown entry needed now, but teammate unknown slots remains.
        assert!(!snapshot
            .unknowns
            .iter()
            .any(|u| u.path == "enemyTeam.estimatedAverageMoney"));
        assert!(snapshot
            .unknowns
            .iter()
            .any(|u| u.path == "team.unknownSlots"));
    }

    #[test]
    fn half_start_projection_in_snapshot() {
        let (state, raw) = fixture("freezetime_round6");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        // Change round to 12 (next is half start 13).
        let mut raw12 = raw.clone();
        raw12["map"]["round"] = serde_json::json!("12");
        let mut state12 = state.clone();
        state12.map.as_mut().unwrap().round = 12;
        tracker.apply(&state12, &raw12);
        let empty = serde_json::json!({});
        let snapshot = build(&tracker, &empty, 1, 1_766_657_700_000);
        assert_eq!(snapshot.projection.next_round.round_number.value, Some(13));
        assert_eq!(snapshot.projection.next_round.start_money.value, Some(800));
        assert_eq!(
            snapshot.projection.next_round.if_win.total_money.value,
            Some(800)
        );
    }

    #[test]
    fn ledger_and_watching_snapshot() {
        let (live_state, live_raw) = fixture("live_player");
        let (over_state, over_raw) = fixture("round_over_ct_defuse");
        let (spec_state, spec_raw) = fixture("spectating_teammate");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        tracker.apply(&over_state, &over_raw);
        tracker.apply(&spec_state, &spec_raw);
        let empty = serde_json::json!({});
        let snapshot = build(&tracker, &empty, 2, 1_766_657_700_000);
        assert_eq!(snapshot.local_player.watching.value, Some(true));
        assert_eq!(snapshot.projection.ledger.len(), 1);
        let entry = &snapshot.projection.ledger[0];
        assert_eq!(entry.round, 5);
        assert_eq!(entry.winner.value, Some(Side::CT));
        assert_eq!(entry.local_outcome.value.as_deref(), Some("win"));
        assert!(entry.estimated_income.is_known());
        assert_eq!(entry.estimated_income.source, Source::Inferred);
        assert!(!entry.players.is_empty());
        assert!(entry.players[0]
            .income_lines
            .iter()
            .any(|l| l.code == "win.round"));
    }

    #[test]
    fn manual_override_only_fields_apply_when_gsi_unknown() {
        let (state, raw) = fixture("partial_provider_only");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        let overrides = serde_json::json!({
            "localPlayer": {"money": 4200, "side": "T", "health": 80, "alive": true, "armor": 100, "helmet": true, "defuseKit": false, "name": "alice", "weapons": ["weapon_ak47"]}
        });
        let parsed = parse_overrides(&overrides).unwrap();
        let snapshot = build_snapshot(SnapshotInput {
            session_id: "s1",
            seq: 1,
            at_ms: 1000,
            connected: true,
            last_payload_at_ms: Some(900),
            payload_count: 1,
            tracker: &tracker,
            overrides_raw: &overrides,
            overrides: &parsed,
            overrides_updated_at_ms: Some(1000),
            warnings: Vec::new(),
            model: &EconomyModel::builtin(),
            enemy_economy: None,
            foundation: SnapshotFoundation::default(),
        });
        assert_eq!(snapshot.local_player.money.value, Some(4200));
        assert_eq!(snapshot.local_player.money.source, Source::Manual);
        assert_eq!(snapshot.local_player.health.value, Some(80));
        assert_eq!(snapshot.local_player.side.value, Some(Side::T));
        assert_eq!(snapshot.local_player.name.value.as_deref(), Some("alice"));
        assert!(snapshot.overrides.conflicts.is_empty());
        // Manual local money feeds projection and suggestion.
        assert_eq!(
            snapshot.projection.next_round.if_win.total_money.value,
            Some(7450)
        );
        assert_eq!(
            snapshot.suggestions[0].recommendation.value.as_deref(),
            Some("full_buy")
        );
    }

    #[test]
    fn empty_enemy_manual_section_stays_unknown() {
        let (state, raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        let overrides = serde_json::json!({"enemyTeam": {}});
        let parsed = parse_overrides(&overrides).unwrap();
        let estimates = estimate_enemy_with_context(
            Some(5),
            parsed.enemy_team.as_ref(),
            &gegenschlag_core::calibration::CalibrationProfile::default(),
            &parsed.assumptions,
        );
        let _ = EnemyTeamOverride::default();
        assert_eq!(estimates.buy_tag.value, None);
        assert_eq!(estimates.average_money.value, None);
    }

    #[test]
    fn recorded_fixtures_surface_activity_observer_slot_and_spectated_player() {
        let read = |name: &str| {
            let path = format!(
                "{}/../../fixtures/gsi/recorded-ggsc-testtool/{name}",
                env!("CARGO_MANIFEST_DIR")
            );
            let text = std::fs::read_to_string(path).unwrap();
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let state: GameState = serde_json::from_str(&text).unwrap();
            (state, value)
        };
        let empty = serde_json::json!({});

        let (state, raw) = read("rec-01-round-over-spectating-other.json");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        let snapshot = build(&tracker, &empty, 1, 1_755_707_452_000);
        assert_eq!(snapshot.local_player.watching.value, Some(true));
        assert!(snapshot.local_player.activity.is_none());
        let spectated = snapshot.local_player.spectated.as_ref().unwrap();
        assert_eq!(spectated.name.value.as_deref(), Some("spectated_player"));
        assert_eq!(spectated.money.value, Some(3100));
        assert_eq!(spectated.equipment_value.value, Some(6350));
        assert_eq!(spectated.observer_slot.value, Some(1));

        let (state, raw) = read("rec-02-freezetime-local-added-weapon.json");
        tracker.apply(&state, &raw);
        let snapshot = build(&tracker, &empty, 2, 1_755_707_460_000);
        assert_eq!(snapshot.local_player.watching.value, Some(false));
        assert!(snapshot.local_player.spectated.is_none());
        let activity = snapshot.local_player.activity.as_ref().unwrap();
        assert_eq!(activity.value.as_deref(), Some("playing"));
        assert_eq!(activity.source, Source::Gsi);
        assert_eq!(
            snapshot.local_player.observer_slot.as_ref().unwrap().value,
            Some(18)
        );
        assert_eq!(snapshot.local_player.money.value, Some(200));

        let (state, raw) = read("rec-05-live-menu-activity-dead-zeroed.json");
        tracker.apply(&state, &raw);
        let snapshot = build(&tracker, &empty, 3, 1_755_707_570_000);
        let activity = snapshot.local_player.activity.as_ref().unwrap();
        assert_eq!(activity.value.as_deref(), Some("menu"));
        assert!(activity
            .assumptions
            .iter()
            .any(|a| a.contains("player.activity=menu")));
        assert_eq!(snapshot.r#match.round.value, Some(9));
        assert_eq!(snapshot.r#match.bomb.value, None);
        assert_eq!(snapshot.r#match.win_team.value, None);
    }
}
