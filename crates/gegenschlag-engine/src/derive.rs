//! Live state derivation from raw GSI payloads.
//!
//! Keeps sticky canonical state across partial/delta payloads (blocks/fields
//! absent in a payload do not erase previously observed values), tracks the
//! local anchor (`provider.steamid` vs `player.steamid` spectating), records
//! observable completed rounds/transitions and builds deterministic replay
//! frames/events from stored raw payloads.

use gegenschlag_core::ledger::infer_reason;
use gegenschlag_core::rules::{LossBonusTracker, RoundEndReason, RuleTable, Side};
use gegenschlag_gsi::model::{
    BombRoundState, BombState, GameState, MapPhase, Player, PlayerActivity, PlayerTeam, RoundPhase,
    WinningTeam,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Compact match stats snapshot.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct MatchStatsSnapshot {
    /// Match kills.
    pub kills: i32,
    /// Match assists.
    pub assists: i32,
    /// Match deaths.
    pub deaths: i32,
    /// Round MVPs.
    pub mvps: i32,
    /// Match score.
    pub score: i32,
}

/// Observed player fields.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlayerObservation {
    /// SteamID.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Player activity (`playing`/`menu`/`textinput`/`unknown`) when observed.
    pub activity: Option<String>,
    /// Observer slot when observed (0..=9 standard; casual captures use 1..=18).
    pub observer_slot: Option<u32>,
    /// Side.
    pub side: Option<Side>,
    /// Alive flag.
    pub alive: Option<bool>,
    /// Health.
    pub health: Option<i32>,
    /// Armor.
    pub armor: Option<i32>,
    /// Helmet.
    pub helmet: Option<bool>,
    /// Defuse kit.
    pub defuse_kit: Option<bool>,
    /// Money.
    pub money: Option<i32>,
    /// Equipment value.
    pub equipment_value: Option<i32>,
    /// Round kills.
    pub round_kills: Option<i32>,
    /// Round headshot kills.
    pub round_headshot_kills: Option<i32>,
    /// Round total damage.
    pub round_total_damage: Option<i32>,
    /// Match stats.
    pub match_stats: Option<MatchStatsSnapshot>,
    /// Weapons in slot order.
    pub weapons: Vec<String>,
}

impl PlayerObservation {
    /// Build from the GSI player model; field blocks absent in the raw payload
    /// are left unknown where detectable.
    #[allow(dead_code)]
    pub fn from_gsi_player(player: &Player, state_block_present: bool) -> Self {
        let match_stats = Some(MatchStatsSnapshot {
            kills: player.match_stats.kills,
            assists: player.match_stats.assists,
            deaths: player.match_stats.deaths,
            mvps: player.match_stats.mvps,
            score: player.match_stats.score,
        });
        let weapons = sorted_weapons(player);
        Self {
            steam_id: non_empty(&player.steamid),
            name: non_empty(&player.name),
            activity: Some(activity_str(player.activity).to_string()),
            observer_slot: player.observer_slot.map(u32::from),
            side: side_from_team(player.team),
            alive: state_block_present.then_some(player.state.health > 0),
            health: state_block_present.then_some(player.state.health),
            armor: state_block_present.then_some(player.state.armor),
            helmet: state_block_present.then_some(player.state.helmet),
            defuse_kit: state_block_present.then_some(player.state.defusekit),
            money: state_block_present.then_some(player.state.money),
            equipment_value: state_block_present.then_some(player.state.equip_value),
            round_kills: state_block_present.then_some(player.state.round_kills),
            round_headshot_kills: state_block_present.then_some(player.state.round_killhs),
            round_total_damage: state_block_present.then_some(player.state.round_totaldmg),
            match_stats,
            weapons,
        }
    }

    /// Merge a possibly-partial player block into an existing observation.
    pub fn merge_from_gsi(
        existing: Option<&PlayerObservation>,
        player: &Player,
        raw_player: &Value,
    ) -> Self {
        let key = |name: &str| raw_player.get(name).is_some();
        let state_present = key("state");
        let raw_state = raw_player.get("state");
        let state_key = |name: &str| raw_state.and_then(|s| s.get(name)).is_some();
        let mut out = existing.cloned().unwrap_or_default();
        if key("steamid") {
            out.steam_id = non_empty(&player.steamid);
        }
        if key("name") {
            out.name = non_empty(&player.name);
        }
        if key("activity") {
            out.activity = Some(activity_str(player.activity).to_string());
        }
        if key("observer_slot") {
            out.observer_slot = player.observer_slot.map(u32::from);
        }
        if key("team") {
            out.side = side_from_team(player.team);
        }
        if state_present {
            if state_key("health") {
                out.health = Some(player.state.health);
                out.alive = Some(player.state.health > 0);
            }
            if state_key("armor") {
                out.armor = Some(player.state.armor);
            }
            if state_key("helmet") {
                out.helmet = Some(player.state.helmet);
            }
            if state_key("defusekit") {
                out.defuse_kit = Some(player.state.defusekit);
            }
            if state_key("money") {
                out.money = Some(player.state.money);
            }
            if state_key("equip_value") {
                out.equipment_value = Some(player.state.equip_value);
            }
            if state_key("round_kills") {
                out.round_kills = Some(player.state.round_kills);
            }
            if state_key("round_killhs") {
                out.round_headshot_kills = Some(player.state.round_killhs);
            }
            if state_key("round_totaldmg") {
                out.round_total_damage = Some(player.state.round_totaldmg);
            }
        }
        if key("match_stats") {
            out.match_stats = Some(MatchStatsSnapshot {
                kills: player.match_stats.kills,
                assists: player.match_stats.assists,
                deaths: player.match_stats.deaths,
                mvps: player.match_stats.mvps,
                score: player.match_stats.score,
            });
        }
        if key("weapons") {
            out.weapons = sorted_weapons(player);
        }
        out
    }
}

fn sorted_weapons(player: &Player) -> Vec<String> {
    let mut weapons: Vec<String> = player
        .weapons
        .values()
        .map(|w| w.name.clone())
        .filter(|name| !name.trim().is_empty())
        .collect();
    weapons.sort_by_key(|name| weapon_sort_key(name));
    weapons
}

fn weapon_sort_key(name: &str) -> (u8, String) {
    let key = name.to_ascii_lowercase();
    let rank = if key.contains("knife") {
        0
    } else if key.starts_with("weapon_") {
        1
    } else {
        2
    };
    (rank, key)
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Canonical lowercase activity label for an observed player block.
pub fn activity_str(activity: PlayerActivity) -> &'static str {
    match activity {
        PlayerActivity::Menu => "menu",
        PlayerActivity::Playing => "playing",
        PlayerActivity::Textinput => "textinput",
        PlayerActivity::Unknown => "unknown",
    }
}

fn side_from_team(team: PlayerTeam) -> Option<Side> {
    match team {
        PlayerTeam::CT => Some(Side::CT),
        PlayerTeam::T => Some(Side::T),
        PlayerTeam::Unassigned => None,
    }
}

/// Current round phase string (`freezetime`/`live`/`over`/`unknown`).
pub fn round_phase_str(phase: RoundPhase) -> &'static str {
    match phase {
        RoundPhase::Freezetime => "freezetime",
        RoundPhase::Live => "live",
        RoundPhase::Over => "over",
        RoundPhase::Unknown => "unknown",
    }
}

/// Current map phase string.
pub fn map_phase_str(phase: MapPhase) -> &'static str {
    match phase {
        MapPhase::Warmup => "warmup",
        MapPhase::Live => "live",
        MapPhase::Intermission => "intermission",
        MapPhase::Gameover => "gameover",
        MapPhase::Unknown => "unknown",
    }
}

/// Current bomb state string.
pub fn bomb_state_str(state: BombRoundState) -> &'static str {
    match state {
        BombRoundState::None => "none",
        BombRoundState::Planted => "planted",
        BombRoundState::Defused => "defused",
        BombRoundState::Exploded => "exploded",
    }
}

fn winner_from_gsi(winner: WinningTeam) -> Option<Side> {
    match winner {
        WinningTeam::Ct => Some(Side::CT),
        WinningTeam::T => Some(Side::T),
        WinningTeam::None => None,
    }
}

fn parse_round_win_winner(value: &str) -> Option<Side> {
    let lower = value.trim().to_ascii_lowercase();
    if lower.starts_with("ct") || lower.contains("ct_win") {
        Some(Side::CT)
    } else if lower.starts_with('t') || lower.contains("t_win") {
        Some(Side::T)
    } else {
        None
    }
}

/// Deterministic transition event emitted while applying one payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TransitionEvent {
    /// Event code/type (e.g. `round.over`, `round.recorded`, `bomb.planted`).
    pub code: String,
    /// Round number if relevant.
    pub round: Option<u32>,
    /// Short detail value (phase/winner/reason).
    pub detail: Option<String>,
    /// Winner side for `round.recorded` (if known).
    pub winner: Option<String>,
    /// Bomb state for `round.recorded` (if known).
    pub bomb: Option<String>,
}

impl TransitionEvent {
    fn new(code: impl Into<String>, round: Option<u32>, detail: Option<String>) -> Self {
        Self {
            code: code.into(),
            round,
            detail,
            winner: None,
            bomb: None,
        }
    }
}

/// A round recorded when `round.phase == over` and a winner was observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordedRound {
    /// Round number.
    pub round: u32,
    /// Winner.
    pub winner: Side,
    /// Local side at round end.
    pub local_side: Option<Side>,
    /// Bomb state at round end.
    pub bomb_state: Option<String>,
    /// Inferred/observed round end reason.
    pub reason: Option<RoundEndReason>,
    /// Whether bomb was observed planted in this round.
    pub planted: Option<bool>,
    /// Whether bomb was observed defused in this round.
    pub defused: Option<bool>,
    /// Loss bonus paid to CT if CT lost this round.
    pub ct_loss_paid: Option<i32>,
    /// Loss bonus paid to T if T lost this round.
    pub t_loss_paid: Option<i32>,
    /// Local player money observed at round end.
    pub local_money_at_over: Option<i32>,
    /// Local alive state observed at round end.
    pub local_alive_at_over: Option<bool>,
    /// Local round kills observed at round end.
    pub local_round_kills: Option<i32>,
    /// Local money observed on next round first payload.
    pub local_money_next: Option<i32>,
    /// Local money delta observed on the next round's first payload.
    pub observed_money_delta: Option<i32>,
    /// Observed local/player snapshots captured at round end.
    pub observed_players: BTreeMap<String, PlayerObservation>,
}

/// Sticky derived state for the active session.
#[derive(Clone, Debug, Default)]
pub struct LiveTracker {
    /// Map name.
    pub map_name: Option<String>,
    /// Mode.
    pub mode: Option<String>,
    /// Map phase string.
    pub map_phase: Option<String>,
    /// Round number (map.round) if known and > 0.
    pub round_number: Option<u32>,
    /// Round phase string.
    pub round_phase: Option<String>,
    /// Round winner if observed.
    pub round_winner: Option<Side>,
    /// Bomb state string.
    pub bomb_state: Option<String>,
    /// Bomb observed planted in current round.
    pub current_round_planted: Option<bool>,
    /// Bomb observed defused in current round.
    pub current_round_defused: Option<bool>,
    /// CT score.
    pub score_ct: Option<u32>,
    /// T score.
    pub score_t: Option<u32>,
    /// CT consecutive round losses.
    pub loss_streak_ct: Option<u32>,
    /// T consecutive round losses.
    pub loss_streak_t: Option<u32>,
    /// Local anchor SteamID (`provider.steamid` preferred).
    pub local_steam_id: Option<String>,
    /// Last directly observed local player state.
    pub local_observation: Option<PlayerObservation>,
    /// Last directly observed player block while spectating another player
    /// (`player.steamid != provider.steamid`). May be a teammate or an enemy
    /// seen through the spectator camera; kept separately from local state.
    pub spectated_observation: Option<PlayerObservation>,
    /// Whether the current player block is a spectated player/dead local anchor.
    pub watching: bool,
    /// Whether the latest payload lacked a player block (last-known state used).
    pub local_player_absent: bool,
    /// Observed allplayers (observer mode), keyed by SteamID.
    pub allplayers: BTreeMap<String, PlayerObservation>,
    /// Per-round last player observations, keyed by round then SteamID/label.
    pub round_snapshots: BTreeMap<u32, BTreeMap<String, PlayerObservation>>,
    /// Observed `map.round_wins` entries keyed by round.
    pub map_round_wins: BTreeMap<u32, Side>,
    /// Whether loss tracker was hydrated from `map.round_wins`.
    pub loss_tracker_hydrated: bool,
    /// Distinct rounds seen.
    pub rounds_seen: BTreeSet<u32>,
    /// Completed rounds observed in order.
    pub recorded_rounds: BTreeMap<u32, RecordedRound>,
    /// Loss-bonus tracker updated on observed completed rounds/hydrated map history.
    pub loss_tracker: LossBonusTracker,
    /// Whether a gameover payload was observed (next non-gameover starts new session).
    pub had_gameover: bool,
    /// Whether live match activity has been observed in this session.
    pub had_active_match: bool,
    /// Whether map block was ever observed.
    pub saw_map: bool,
    /// Transition events emitted by the most recent `apply`.
    pub last_events: Vec<TransitionEvent>,
}

impl LiveTracker {
    /// Create fresh state.
    pub fn new() -> Self {
        Self::default()
    }

    /// Transition events emitted by the most recent `apply`.
    pub fn last_events(&self) -> &[TransitionEvent] {
        &self.last_events
    }

    /// Returns true when this payload indicates a new match/session boundary.
    pub fn needs_new_session(&self, state: &GameState, raw: &serde_json::Value) -> bool {
        let Some(map) = state.map.as_ref() else {
            return false;
        };
        if raw.get("map").is_none() {
            return false;
        }
        let cur_map = non_empty(&map.name);
        let cur_mode = non_empty(&map.mode);
        if let (Some(prev), Some(cur)) = (&self.map_name, &cur_map) {
            if prev != cur {
                return true;
            }
        }
        if let (Some(prev), Some(cur)) = (&self.mode, &cur_mode) {
            if prev != cur {
                return true;
            }
        }
        let cur_phase = map_phase_str(map.phase);
        if self.had_gameover && cur_phase != "gameover" {
            return true;
        }
        if self.map_phase.as_deref() == Some("warmup")
            && cur_phase == "live"
            && self.had_active_match
        {
            return true;
        }
        // Same-map new match: round resets to 1 after a later round was seen.
        if let Some(prev_round) = self.round_number {
            if prev_round > 1 && map.round <= 1 {
                return true;
            }
        }
        false
    }

    fn hydrate_loss_tracker(&mut self, rules: &RuleTable) {
        if self.loss_tracker_hydrated || !self.recorded_rounds.is_empty() {
            return;
        }
        if self.map_round_wins.is_empty() {
            return;
        }
        let current = self.round_number.unwrap_or(u32::MAX);
        let rounds: Vec<(u32, Side)> = self
            .map_round_wins
            .iter()
            .filter(|(round, _)| **round < current)
            .map(|(round, side)| (*round, *side))
            .collect();
        for (round, winner) in rounds {
            self.loss_tracker.record_round_with(rules, round, winner);
        }
        self.loss_tracker_hydrated = true;
    }

    /// Apply a parsed payload plus cleaned raw JSON with default rules.
    #[allow(dead_code)]
    pub fn apply(&mut self, state: &GameState, raw: &serde_json::Value) {
        let rules = RuleTable::default();
        self.apply_with_rules(state, raw, &rules);
    }

    /// Apply a parsed payload plus cleaned raw JSON using an explicit rule table.
    pub fn apply_with_rules(
        &mut self,
        state: &GameState,
        raw: &serde_json::Value,
        rules: &RuleTable,
    ) {
        self.last_events.clear();
        let prev_round_number = self.round_number;
        let prev_round_phase = self.round_phase.clone();
        let prev_map_phase = self.map_phase.clone();
        let prev_winner = self.round_winner;
        let prev_bomb = self.bomb_state.clone();
        let prev_watching = self.watching;
        let prev_local_alive = self.local_observation.as_ref().and_then(|o| o.alive);
        let prev_local_activity = self
            .local_observation
            .as_ref()
            .and_then(|o| o.activity.clone());
        let prev_score = (self.score_ct, self.score_t);

        // Provider anchor.
        if let Some(provider_raw) = raw.get("provider") {
            if provider_raw.get("steamid").is_some() {
                if let Some(steamid) = non_empty(&state.provider.steamid) {
                    self.local_steam_id = Some(steamid);
                }
            }
        }

        // Top-level sections explicitly removed in a delta payload
        // (`previously.<section> == true` and the section is absent).
        if let Some(previous_obj) = raw.get("previously").and_then(Value::as_object) {
            for section in ["map", "round", "player", "provider"] {
                if previous_obj.get(section) == Some(&Value::Bool(true))
                    && raw.get(section).is_none()
                {
                    self.last_events.push(TransitionEvent::new(
                        format!("{section}.removed"),
                        self.round_number,
                        Some("previously=true".to_string()),
                    ));
                }
            }
        }

        // Map block (field-presence aware for partial/delta payloads).
        if let Some(raw_map) = raw.get("map") {
            if let Some(map) = state.map.as_ref() {
                self.saw_map = true;
                if raw_map.get("name").is_some() {
                    if let Some(name) = non_empty(&map.name) {
                        self.map_name = Some(name);
                    }
                }
                if raw_map.get("mode").is_some() {
                    if let Some(mode) = non_empty(&map.mode) {
                        self.mode = Some(mode);
                    }
                }
                if raw_map.get("phase").is_some() || !matches!(map.phase, MapPhase::Unknown) {
                    let phase = map_phase_str(map.phase);
                    self.map_phase = Some(phase.to_string());
                    if phase == "live" || phase == "gameover" {
                        self.had_active_match = true;
                    }
                    if phase == "gameover" {
                        self.had_gameover = true;
                        self.last_events.push(TransitionEvent::new(
                            "match.gameover",
                            self.round_number,
                            Some(phase.to_string()),
                        ));
                    } else if phase == "warmup" && prev_map_phase.as_deref() != Some("warmup") {
                        self.last_events.push(TransitionEvent::new(
                            "match.warmup",
                            self.round_number,
                            Some(phase.to_string()),
                        ));
                    }
                    if prev_map_phase.as_deref() != Some(phase)
                        && phase != "gameover"
                        && phase != "warmup"
                    {
                        self.last_events.push(TransitionEvent::new(
                            "map.phase",
                            self.round_number,
                            Some(phase.to_string()),
                        ));
                    }
                }
                if let Some(team_ct) = raw_map.get("team_ct") {
                    if team_ct.get("score").is_some() || map.team_ct.score > 0 {
                        self.score_ct = Some(map.team_ct.score);
                    }
                    if team_ct.get("consecutive_round_losses").is_some() {
                        self.loss_streak_ct = Some(map.team_ct.consecutive_round_losses);
                    }
                }
                if let Some(team_t) = raw_map.get("team_t") {
                    if team_t.get("score").is_some() || map.team_t.score > 0 {
                        self.score_t = Some(map.team_t.score);
                    }
                    if team_t.get("consecutive_round_losses").is_some() {
                        self.loss_streak_t = Some(map.team_t.consecutive_round_losses);
                    }
                }
                if (raw_map.get("round").is_some() || map.round > 0) && map.round > 0 {
                    let changed = prev_round_number != Some(map.round);
                    self.round_number = Some(map.round);
                    self.rounds_seen.insert(map.round);
                    if changed {
                        // New round: clear previous-round transient state so a
                        // delta payload that omits win_team/bomb cannot leak the
                        // previous round's winner/bomb into the new round.
                        self.round_winner = None;
                        self.bomb_state = None;
                        self.current_round_planted = None;
                        self.current_round_defused = None;
                        if is_half_start_round(map.round) {
                            self.last_events.push(TransitionEvent::new(
                                "half.start",
                                Some(map.round),
                                None,
                            ));
                        } else {
                            self.last_events.push(TransitionEvent::new(
                                "round.started",
                                Some(map.round),
                                None,
                            ));
                        }
                    }
                }
                if let Some(round_wins) = raw_map.get("round_wins") {
                    if let Some(object) = round_wins.as_object() {
                        let mut parsed = BTreeMap::new();
                        for (key, value) in object {
                            if let (Ok(round), Some(text)) = (key.parse::<u32>(), value.as_str()) {
                                if let Some(side) = parse_round_win_winner(text) {
                                    parsed.insert(round, side);
                                }
                            }
                        }
                        self.map_round_wins = parsed;
                    }
                }
                self.hydrate_loss_tracker(rules);
            }
        }

        // Round block.
        let round_changed = prev_round_number != self.round_number;
        let mut transient_reset = round_changed;
        if let Some(raw_round) = raw.get("round") {
            if let Some(round) = state.round.as_ref() {
                let phase = round_phase_str(round.phase);
                if round_changed
                    || (prev_round_phase.as_deref() == Some("over")
                        && matches!(round.phase, RoundPhase::Freezetime | RoundPhase::Live))
                {
                    self.round_winner = None;
                    self.bomb_state = None;
                    self.current_round_planted = None;
                    self.current_round_defused = None;
                    transient_reset = true;
                }
                if raw_round.get("phase").is_some() || !matches!(round.phase, RoundPhase::Unknown) {
                    if prev_round_phase.as_deref() != Some(phase) {
                        self.last_events.push(TransitionEvent::new(
                            "round.phase",
                            self.round_number,
                            Some(phase.to_string()),
                        ));
                        if phase == "over" {
                            self.last_events.push(TransitionEvent::new(
                                "round.over",
                                self.round_number,
                                Some(phase.to_string()),
                            ));
                        }
                    }
                    self.round_phase = Some(phase.to_string());
                    if phase == "live" || phase == "over" {
                        self.had_active_match = true;
                    }
                }
                if raw_round.get("win_team").is_some() {
                    self.round_winner = winner_from_gsi(round.win_team);
                    if self.round_winner.is_some()
                        && (self.round_winner != prev_winner || transient_reset)
                    {
                        self.last_events.push(TransitionEvent::new(
                            "round.winner",
                            self.round_number,
                            self.round_winner.map(|s| s.as_str().to_string()),
                        ));
                    }
                }
                if raw_round.get("bomb").is_some() {
                    let bomb = bomb_state_str(round.bomb);
                    self.bomb_state = Some(bomb.to_string());
                    match round.bomb {
                        BombRoundState::Planted => {
                            self.current_round_planted = Some(true);
                        }
                        BombRoundState::Defused => {
                            self.current_round_planted = Some(true);
                            self.current_round_defused = Some(true);
                        }
                        BombRoundState::Exploded => {
                            self.current_round_planted = Some(true);
                            self.current_round_defused = Some(false);
                        }
                        BombRoundState::None => {}
                    }
                }
            }
        }

        // Root bomb block (observer/spectator only).
        if let Some(raw_bomb) = raw.get("bomb") {
            if let Some(bomb) = state.bomb.as_ref() {
                let mapped = match bomb.state {
                    BombState::Planted | BombState::Planting | BombState::Defusing => {
                        Some("planted")
                    }
                    BombState::Defused => Some("defused"),
                    BombState::Exploded => Some("exploded"),
                    _ => None,
                };
                if let Some(state_text) = mapped {
                    if raw_bomb.get("state").is_some() || self.bomb_state.is_none() {
                        self.bomb_state = Some(state_text.to_string());
                    }
                }
                match bomb.state {
                    BombState::Planted | BombState::Planting => {
                        self.current_round_planted = Some(true);
                    }
                    BombState::Defusing | BombState::Defused => {
                        self.current_round_planted = Some(true);
                        self.current_round_defused = Some(bomb.state == BombState::Defused);
                    }
                    BombState::Exploded => {
                        self.current_round_planted = Some(true);
                        self.current_round_defused = Some(false);
                    }
                    _ => {}
                }
            }
        }
        if self.bomb_state != prev_bomb || transient_reset {
            if let Some(state_text) = self.bomb_state.as_deref() {
                match state_text {
                    "planted" => self.last_events.push(TransitionEvent::new(
                        "bomb.planted",
                        self.round_number,
                        Some(state_text.to_string()),
                    )),
                    "defused" => self.last_events.push(TransitionEvent::new(
                        "bomb.defused",
                        self.round_number,
                        Some(state_text.to_string()),
                    )),
                    "exploded" => self.last_events.push(TransitionEvent::new(
                        "bomb.exploded",
                        self.round_number,
                        Some(state_text.to_string()),
                    )),
                    _ => {}
                }
            }
        }

        // Local player / local anchor.
        let player_block_present = raw.get("player").is_some();
        if player_block_present {
            self.local_player_absent = false;
            if let (Some(player), Some(raw_player)) = (state.player.as_ref(), raw.get("player")) {
                let player_steamid = if raw_player.get("steamid").is_some() {
                    non_empty(&player.steamid)
                } else {
                    self.local_observation
                        .as_ref()
                        .and_then(|o| o.steam_id.clone())
                        .or_else(|| non_empty(&player.steamid))
                };
                if self.local_steam_id.is_none() {
                    self.local_steam_id = player_steamid.clone();
                }
                let is_watching = match (&self.local_steam_id, &player_steamid) {
                    (Some(local), Some(shown)) => local != shown,
                    _ => false,
                };
                self.watching = is_watching;
                if is_watching {
                    // Keep the last known local observation; track the
                    // spectated player's own block separately (spectated
                    // player may be a teammate or an enemy).
                    let existing = self
                        .spectated_observation
                        .as_ref()
                        .filter(|obs| obs.steam_id.as_deref() == player_steamid.as_deref());
                    let merged = PlayerObservation::merge_from_gsi(existing, player, raw_player);
                    self.spectated_observation = Some(merged);
                } else {
                    let merged = PlayerObservation::merge_from_gsi(
                        self.local_observation.as_ref(),
                        player,
                        raw_player,
                    );
                    self.local_observation = Some(merged);
                    self.spectated_observation = None;
                }
            }
        } else {
            self.local_player_absent = self.local_observation.is_some();
            // Keep last known local observation if player block is absent.
        }
        if prev_watching != self.watching {
            self.last_events.push(TransitionEvent::new(
                if self.watching {
                    "spectating.started"
                } else {
                    "spectating.ended"
                },
                self.round_number,
                Some(self.watching.to_string()),
            ));
        }
        if !self.watching {
            let local_activity = self
                .local_observation
                .as_ref()
                .and_then(|o| o.activity.clone());
            if local_activity.is_some() && local_activity != prev_local_activity {
                self.last_events.push(TransitionEvent::new(
                    "player.activity",
                    self.round_number,
                    local_activity.clone(),
                ));
            }
        }
        let local_alive = self.local_observation.as_ref().and_then(|o| o.alive);
        if prev_local_alive.is_some() && local_alive.is_some() && prev_local_alive != local_alive {
            self.last_events.push(TransitionEvent::new(
                if local_alive == Some(false) {
                    "local.death"
                } else {
                    "local.alive"
                },
                self.round_number,
                local_alive.map(|v| v.to_string()),
            ));
        }

        // allplayers (observer mode) - merge entries field-presence aware;
        // empty object clears, absent block keeps previous observations.
        if let Some(raw_allplayers) = raw.get("allplayers") {
            if raw_object_empty(raw_allplayers) {
                self.allplayers.clear();
            } else if let Some(raw_object) = raw_allplayers.as_object() {
                let mut updates: Vec<(String, PlayerObservation)> = Vec::new();
                for (steamid, raw_player) in raw_object {
                    if let Some(player) = state.allplayers.get(steamid) {
                        let existing = self.allplayers.get(steamid);
                        let merged =
                            PlayerObservation::merge_from_gsi(existing, player, raw_player);
                        updates.push((steamid.clone(), merged));
                    }
                }
                for (steamid, merged) in updates {
                    self.allplayers.insert(steamid, merged);
                }
            }
        }

        // Capture per-round player snapshots.
        if let Some(round) = self.round_number {
            let snapshot = self.round_snapshots.entry(round).or_default();
            if let Some(local) = self.local_observation.as_ref() {
                let key = local
                    .steam_id
                    .clone()
                    .unwrap_or_else(|| "local".to_string());
                snapshot.insert(key, local.clone());
            }
            for (steamid, player) in &self.allplayers {
                snapshot.insert(steamid.clone(), player.clone());
            }
        }

        // Completed-round recording and next-round money delta observation.
        if let Some(round) = self.round_number {
            let winner = self.round_winner;
            let phase_is_over = self.round_phase.as_deref() == Some("over");
            let local_money = self.local_observation.as_ref().and_then(|obs| obs.money);
            let local_side = self.local_observation.as_ref().and_then(|obs| obs.side);
            let local_round_kills = self
                .local_observation
                .as_ref()
                .and_then(|obs| obs.round_kills);
            let local_alive = self.local_observation.as_ref().and_then(|obs| obs.alive);

            if phase_is_over {
                if let Some(winner) = winner {
                    if !self.recorded_rounds.contains_key(&round) {
                        let update = self.loss_tracker.record_round_with(rules, round, winner);
                        let recorded = RecordedRound {
                            round,
                            winner,
                            local_side,
                            bomb_state: self.bomb_state.clone(),
                            reason: infer_reason(Some(winner), self.bomb_state.as_deref(), None),
                            planted: self.current_round_planted,
                            defused: self.current_round_defused,
                            ct_loss_paid: update.ct_loss_paid,
                            t_loss_paid: update.t_loss_paid,
                            local_money_at_over: local_money,
                            local_alive_at_over: local_alive,
                            local_round_kills,
                            local_money_next: None,
                            observed_money_delta: None,
                            observed_players: self
                                .round_snapshots
                                .get(&round)
                                .cloned()
                                .unwrap_or_default(),
                        };
                        let mut event = TransitionEvent::new(
                            "round.recorded",
                            Some(round),
                            Some(winner.as_str().to_string()),
                        );
                        event.winner = Some(winner.as_str().to_string());
                        event.bomb = self.bomb_state.clone();
                        self.last_events.push(event);
                        self.recorded_rounds.insert(round, recorded);
                    }
                }
            } else {
                // First payload of a new round: measure previous round money delta.
                if let Some(prev_round) = round.checked_sub(1) {
                    let local_next = local_money;
                    if let Some(prev) = self.recorded_rounds.get_mut(&prev_round) {
                        if prev.round + 1 == round && !is_half_start_round(round) {
                            if prev.local_money_next.is_none() {
                                prev.local_money_next = local_next;
                            }
                            if prev.observed_money_delta.is_none() {
                                if let (Some(before), Some(after)) =
                                    (prev.local_money_at_over, local_next)
                                {
                                    prev.observed_money_delta = Some(after - before);
                                }
                            }
                        }
                    }
                }
            }
        }

        if prev_score != (self.score_ct, self.score_t) && self.score_ct.is_some() {
            self.last_events.push(TransitionEvent::new(
                "round.score",
                self.round_number,
                Some(format!(
                    "{}-{}",
                    self.score_ct.unwrap_or(0),
                    self.score_t.unwrap_or(0)
                )),
            ));
        }
    }

    /// Local side observation helper.
    pub fn local_side(&self) -> Option<Side> {
        self.local_observation.as_ref().and_then(|o| o.side)
    }

    /// Completed-round ledger entries sorted by round number.
    pub fn completed_rounds(&self) -> Vec<&RecordedRound> {
        self.recorded_rounds.values().collect()
    }
}

fn is_half_start_round(round: u32) -> bool {
    round == 1 || round == 13 || (round >= 25 && (round - 25).is_multiple_of(3))
}

fn raw_object_empty(value: &Value) -> bool {
    value.as_object().map(|o| o.is_empty()).unwrap_or(false)
}

/// Deterministic `session.created` events.ndjson line.
pub fn session_created_event(session_id: &str, created_at_ms: u64) -> Value {
    json!({
        "type": "session.created",
        "atMs": created_at_ms,
        "sessionId": session_id,
    })
}

/// Deterministic `session.ended` events.ndjson line.
pub fn session_ended_event(session_id: &str, ended_at_ms: u64) -> Value {
    json!({
        "type": "session.ended",
        "atMs": ended_at_ms,
        "sessionId": session_id,
    })
}

/// Deterministic payload/transition events for one applied payload.
pub fn payload_events(
    seq: u64,
    received_at_ms: u64,
    tracker: &LiveTracker,
    transitions: &[TransitionEvent],
) -> Vec<Value> {
    let mut events = vec![json!({
        "type": "payload.received",
        "seq": seq,
        "receivedAtMs": received_at_ms,
        "map": tracker.map_name,
        "round": tracker.round_number,
        "mapPhase": tracker.map_phase,
        "roundPhase": tracker.round_phase,
    })];
    for transition in transitions {
        let mut event = json!({
            "type": transition.code,
            "payloadSeq": seq,
            "receivedAtMs": received_at_ms,
        });
        if let Some(round) = transition.round {
            event["round"] = json!(round);
        }
        if let Some(detail) = &transition.detail {
            event["detail"] = json!(detail);
        }
        if let Some(winner) = &transition.winner {
            event["winner"] = json!(winner);
        }
        if let Some(bomb) = &transition.bomb {
            event["bomb"] = json!(bomb);
        }
        events.push(event);
    }
    events
}

/// One deterministic replay frame derived from a stored raw payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReplayFrame {
    /// Stored payload sequence.
    pub seq: u64,
    /// Stored payload received timestamp (epoch ms).
    pub received_at_ms: u64,
    /// Map name after applying the payload.
    pub map: Option<String>,
    /// Game mode after applying the payload.
    pub mode: Option<String>,
    /// Map phase after applying the payload.
    pub map_phase: Option<String>,
    /// Round number after applying the payload.
    pub round: Option<u32>,
    /// Round phase after applying the payload.
    pub round_phase: Option<String>,
    /// Round winner if observed.
    pub winner: Option<Side>,
    /// Bomb state label.
    pub bomb: Option<String>,
    /// CT score.
    pub score_ct: Option<u32>,
    /// T score.
    pub score_t: Option<u32>,
    /// Local anchor SteamID.
    pub local_steam_id: Option<String>,
    /// Local side.
    pub local_side: Option<Side>,
    /// Local alive state.
    pub local_alive: Option<bool>,
    /// Whether player block is spectated/other player.
    pub local_watching: bool,
    /// Local money observed.
    pub local_money: Option<i32>,
    /// Local equipment value observed.
    pub local_equipment_value: Option<i32>,
    /// Local player activity label (`playing`/`menu`/...) when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_activity: Option<String>,
    /// Local observer slot when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_observer_slot: Option<u32>,
    /// SteamID of the currently spectated player block (when `localWatching`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectated_steam_id: Option<String>,
    /// Display name of the currently spectated player block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectated_name: Option<String>,
    /// Money of the currently spectated player block (if present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectated_money: Option<i32>,
    /// Equipment value of the currently spectated player block (if present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spectated_equipment_value: Option<i32>,
    /// Event codes emitted on this payload.
    pub events: Vec<String>,
}

impl ReplayFrame {
    /// Build a frame from the current tracker state.
    pub fn from_tracker(
        seq: u64,
        received_at_ms: u64,
        tracker: &LiveTracker,
        transitions: &[TransitionEvent],
    ) -> Self {
        let mut events = vec!["payload.received".to_string()];
        events.extend(transitions.iter().map(|t| t.code.clone()));
        Self {
            seq,
            received_at_ms,
            map: tracker.map_name.clone(),
            mode: tracker.mode.clone(),
            map_phase: tracker.map_phase.clone(),
            round: tracker.round_number,
            round_phase: tracker.round_phase.clone(),
            winner: tracker.round_winner,
            bomb: tracker.bomb_state.clone(),
            score_ct: tracker.score_ct,
            score_t: tracker.score_t,
            local_steam_id: tracker.local_steam_id.clone(),
            local_side: tracker.local_observation.as_ref().and_then(|o| o.side),
            local_alive: tracker.local_observation.as_ref().and_then(|o| o.alive),
            local_watching: tracker.watching,
            local_money: tracker.local_observation.as_ref().and_then(|o| o.money),
            local_equipment_value: tracker
                .local_observation
                .as_ref()
                .and_then(|o| o.equipment_value),
            local_activity: tracker
                .local_observation
                .as_ref()
                .and_then(|o| o.activity.clone()),
            local_observer_slot: tracker
                .local_observation
                .as_ref()
                .and_then(|o| o.observer_slot),
            spectated_steam_id: tracker
                .spectated_observation
                .as_ref()
                .and_then(|o| o.steam_id.clone()),
            spectated_name: tracker
                .spectated_observation
                .as_ref()
                .and_then(|o| o.name.clone()),
            spectated_money: tracker.spectated_observation.as_ref().and_then(|o| o.money),
            spectated_equipment_value: tracker
                .spectated_observation
                .as_ref()
                .and_then(|o| o.equipment_value),
            events,
        }
    }
}

/// Deterministic derivation pipeline output for stored payloads.
#[derive(Clone, Debug)]
pub struct SessionDerivation {
    /// Final tracker state.
    pub tracker: LiveTracker,
    /// Per-payload frames in stored order.
    pub frames: Vec<ReplayFrame>,
    /// Deterministic events matching events.ndjson recomputation.
    pub events: Vec<Value>,
    /// Skipped payload entries (seq, error) if any.
    pub skipped: Vec<(u64, String)>,
}

/// Deterministically derive tracker/frames/events from stored raw payloads
/// using the default rule table.
#[allow(dead_code)]
pub fn derive_session(
    session_id: &str,
    created_at_ms: u64,
    ended_at_ms: Option<u64>,
    entries: &[crate::store::PayloadLogEntry],
) -> SessionDerivation {
    let rules = RuleTable::default();
    derive_session_with_rules(session_id, created_at_ms, ended_at_ms, entries, &rules)
}

/// Deterministically derive tracker/frames/events from stored raw payloads
/// using an explicit rule table/model.
pub fn derive_session_with_rules(
    session_id: &str,
    created_at_ms: u64,
    ended_at_ms: Option<u64>,
    entries: &[crate::store::PayloadLogEntry],
    rules: &RuleTable,
) -> SessionDerivation {
    let mut tracker = LiveTracker::new();
    let mut frames = Vec::new();
    let mut events = Vec::new();
    let mut skipped = Vec::new();
    if !entries.is_empty() {
        events.push(session_created_event(session_id, created_at_ms));
    }
    for entry in entries {
        let raw = crate::store::redact_raw_payload(&entry.raw);
        match serde_json::from_value::<GameState>(raw.clone()) {
            Ok(state) => {
                tracker.apply_with_rules(&state, &raw, rules);
                let transitions = tracker.last_events().to_vec();
                events.extend(payload_events(
                    entry.seq,
                    entry.received_at_ms,
                    &tracker,
                    &transitions,
                ));
                frames.push(ReplayFrame::from_tracker(
                    entry.seq,
                    entry.received_at_ms,
                    &tracker,
                    &transitions,
                ));
            }
            Err(err) => {
                skipped.push((entry.seq, err.to_string()));
            }
        }
    }
    if let Some(ended) = ended_at_ms {
        events.push(session_ended_event(session_id, ended));
    }
    SessionDerivation {
        tracker,
        frames,
        events,
        skipped,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn derives_live_player_map_round_with_tolerant_numbers() {
        let (state, raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(tracker.mode.as_deref(), Some("competitive"));
        assert_eq!(tracker.map_phase.as_deref(), Some("live"));
        assert_eq!(tracker.round_number, Some(5));
        assert_eq!(tracker.round_phase.as_deref(), Some("live"));
        assert_eq!(tracker.round_winner, None);
        assert_eq!(tracker.bomb_state.as_deref(), Some("none"));
        assert_eq!(tracker.score_ct, Some(3));
        assert_eq!(tracker.score_t, Some(1));
        assert_eq!(tracker.loss_streak_ct, Some(0));
        assert_eq!(tracker.loss_streak_t, Some(1));
        assert_eq!(tracker.local_steam_id.as_deref(), Some("76561198000000001"));
        assert!(!tracker.watching);
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.name.as_deref(), Some("alice"));
        assert_eq!(local.side, Some(Side::CT));
        assert_eq!(local.money, Some(3500));
        assert_eq!(local.equipment_value, Some(5000));
        assert_eq!(local.health, Some(100));
        assert_eq!(local.helmet, Some(true));
        assert_eq!(local.defuse_kit, Some(true));
        assert_eq!(local.alive, Some(true));
        assert!(local.weapons.contains(&"weapon_glock".to_string()));
        assert!(local.weapons.contains(&"weapon_knife".to_string()));
        assert_eq!(local.match_stats.as_ref().unwrap().kills, 5);
        assert!(tracker
            .last_events()
            .iter()
            .any(|e| e.code == "round.started"));
    }

    #[test]
    fn spectating_preserves_last_known_local_state_and_marks_watching() {
        let (live_state, live_raw) = fixture("live_player");
        let (spec_state, spec_raw) = fixture("spectating_teammate");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        tracker.apply(&spec_state, &spec_raw);
        assert!(tracker.watching);
        assert_eq!(tracker.local_steam_id.as_deref(), Some("76561198000000001"));
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.name.as_deref(), Some("alice"));
        assert_eq!(local.money, Some(3500), "keeps last known local money");
        assert_eq!(local.side, Some(Side::CT));
        assert!(tracker
            .last_events()
            .iter()
            .any(|e| e.code == "spectating.started"));
    }

    #[test]
    fn partial_provider_only_payload_has_unknown_fields() {
        let (state, raw) = fixture("partial_provider_only");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        assert_eq!(tracker.local_steam_id.as_deref(), Some("76561198000000001"));
        assert!(tracker.map_name.is_none());
        assert!(tracker.local_observation.is_none());
        assert_eq!(tracker.local_side(), None);
    }

    #[test]
    fn empty_object_payload_is_tolerated() {
        let (state, raw) = fixture("empty_object");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        assert!(tracker.map_name.is_none());
        assert!(tracker.local_steam_id.is_none());
    }

    #[test]
    fn partial_delta_payload_preserves_known_fields() {
        let (live_state, live_raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        // State-only delta: only money changed.
        let raw = serde_json::json!({
            "player": {"state": {"money": "4200"}}
        });
        let state = GameState::from_str(&raw.to_string()).unwrap();
        tracker.apply(&state, &raw);
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.money, Some(4200));
        assert_eq!(local.name.as_deref(), Some("alice"));
        assert_eq!(local.health, Some(100));
        assert_eq!(local.weapons.len(), 2);
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(tracker.round_number, Some(5));

        // Round-only delta: phase change must not clobber map/player state.
        let raw_round =
            serde_json::json!({"round": {"phase": "over", "win_team": "CT", "bomb": "defused"}});
        let state_round = GameState::from_str(&raw_round.to_string()).unwrap();
        tracker.apply(&state_round, &raw_round);
        assert_eq!(tracker.round_phase.as_deref(), Some("over"));
        assert_eq!(tracker.round_winner, Some(Side::CT));
        assert_eq!(tracker.bomb_state.as_deref(), Some("defused"));
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(
            tracker.local_observation.as_ref().unwrap().money,
            Some(4200)
        );

        // Map-only partial delta: phase update without overwriting score/name.
        let raw_map = serde_json::json!({"map": {"phase": "intermission"}});
        let state_map = GameState::from_str(&raw_map.to_string()).unwrap();
        tracker.apply(&state_map, &raw_map);
        assert_eq!(tracker.map_phase.as_deref(), Some("intermission"));
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(tracker.score_ct, Some(3));
        assert_eq!(tracker.score_t, Some(1));
    }

    #[test]
    fn delta_payload_with_previously_and_added_blocks_is_tolerated() {
        let (live_state, live_raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        let raw = serde_json::json!({
            "previously": {"player": {"state": {"health": "100"}}},
            "added": {"player": {"state": {"money": "4100"}}},
            "player": {"state": {"health": "85", "money": "4100", "round_kills": "1"}},
            "round": {"phase": "live"}
        });
        let state = GameState::from_str(&raw.to_string()).unwrap();
        tracker.apply(&state, &raw);
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.health, Some(85));
        assert_eq!(local.alive, Some(true));
        assert_eq!(local.money, Some(4100));
        assert_eq!(local.round_kills, Some(1));
        assert_eq!(local.name.as_deref(), Some("alice"));
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
    }

    #[test]
    fn records_round_over_and_loss_tracker_and_money_delta() {
        let (live_state, live_raw) = fixture("live_player");
        let (over_state, over_raw) = fixture("round_over_ct_defuse");
        let (next_state, next_raw) = fixture("freezetime_round6");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        tracker.apply(&over_state, &over_raw);
        assert_eq!(tracker.round_phase.as_deref(), Some("over"));
        assert_eq!(tracker.round_winner, Some(Side::CT));
        let recorded = tracker.recorded_rounds.get(&5).unwrap();
        assert_eq!(recorded.winner, Side::CT);
        assert_eq!(recorded.local_side, Some(Side::CT));
        assert_eq!(recorded.local_money_at_over, Some(3500));
        assert_eq!(recorded.round, 5);
        assert_eq!(recorded.reason, Some(RoundEndReason::BombDefused));
        assert_eq!(recorded.planted, Some(true));
        assert_eq!(recorded.defused, Some(true));
        assert_eq!(recorded.t_loss_paid, Some(2400));
        assert!(tracker
            .last_events()
            .iter()
            .any(|e| e.code == "round.recorded"));
        // Next round first payload measures delta from 3500 to 4900 = +1400.
        tracker.apply(&next_state, &next_raw);
        assert_eq!(tracker.round_number, Some(6));
        let recorded = tracker.recorded_rounds.get(&5).unwrap();
        assert_eq!(recorded.observed_money_delta, Some(1400));
        assert_eq!(recorded.local_money_next, Some(4900));
        assert_eq!(tracker.local_side(), Some(Side::CT));
    }

    #[test]
    fn session_boundary_detection() {
        let (warmup_state, warmup_raw) = fixture("warmup");
        let (live_state, live_raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&warmup_state, &warmup_raw);
        assert!(!tracker.needs_new_session(&live_state, &live_raw));
        tracker.apply(&live_state, &live_raw);
        // Different map/mode triggers boundary.
        let mut other = live_raw.clone();
        other["map"]["name"] = serde_json::json!("de_mirage");
        let mut other_state: GameState = live_state.clone();
        other_state.map.as_mut().unwrap().name = "de_mirage".to_string();
        assert!(tracker.needs_new_session(&other_state, &other));
        // Gameover then next payload triggers boundary.
        let mut over_state = live_state.clone();
        over_state.map.as_mut().unwrap().phase = MapPhase::Gameover;
        let mut over_raw = live_raw.clone();
        over_raw["map"]["phase"] = serde_json::json!("gameover");
        tracker.apply(&over_state, &over_raw);
        assert!(tracker.needs_new_session(&live_state, &live_raw));
        // Same-map new match round reset to 1 triggers boundary.
        let mut reset_state = live_state.clone();
        reset_state.map.as_mut().unwrap().round = 1;
        let mut reset_raw = live_raw.clone();
        reset_raw["map"]["round"] = serde_json::json!("1");
        let mut tracker2 = LiveTracker::new();
        tracker2.apply(&live_state, &live_raw);
        assert!(tracker2.needs_new_session(&reset_state, &reset_raw));
    }

    fn recorded_fixture(name: &str) -> (GameState, serde_json::Value) {
        let path = format!(
            "{}/../../fixtures/gsi/recorded-ggsc-testtool/{name}",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let state: GameState = serde_json::from_str(&text).unwrap();
        (state, value)
    }

    #[test]
    fn recorded_ggsc_testtool_sequence_tracks_delta_spectating_activity_and_removals() {
        let mut tracker = LiveTracker::new();
        let apply = |tracker: &mut LiveTracker, name: &str| -> Vec<TransitionEvent> {
            let (state, raw) = recorded_fixture(name);
            tracker.apply(&state, &raw);
            tracker.last_events().to_vec()
        };

        // 1: spectating another player; local observation is not fabricated.
        let events = apply(&mut tracker, "rec-01-round-over-spectating-other.json");
        assert_eq!(tracker.local_steam_id.as_deref(), Some("76561198000000001"));
        assert!(tracker.watching);
        assert!(tracker.local_observation.is_none());
        let spectated = tracker.spectated_observation.as_ref().unwrap();
        assert_eq!(spectated.steam_id.as_deref(), Some("76561198000000002"));
        assert_eq!(spectated.name.as_deref(), Some("spectated_player"));
        assert_eq!(spectated.money, Some(3100));
        assert_eq!(spectated.equipment_value, Some(6350));
        assert_eq!(spectated.observer_slot, Some(1));
        assert_eq!(spectated.activity.as_deref(), Some("playing"));
        assert_eq!(tracker.round_phase.as_deref(), Some("over"));
        assert_eq!(tracker.round_winner, Some(Side::CT));
        assert!(events.iter().any(|e| e.code == "spectating.started"));
        assert!(tracker.recorded_rounds.contains_key(&8));

        // 2: freezetime local block; previous over winner is cleared even
        // though the real payload omits win_team/bomb.
        let events = apply(&mut tracker, "rec-02-freezetime-local-added-weapon.json");
        assert!(!tracker.watching);
        assert!(tracker.spectated_observation.is_none());
        assert_eq!(tracker.round_winner, None);
        assert_eq!(tracker.bomb_state, None);
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.name.as_deref(), Some("local_player"));
        assert_eq!(local.activity.as_deref(), Some("playing"));
        assert_eq!(local.observer_slot, Some(18));
        assert_eq!(local.money, Some(200));
        assert_eq!(local.equipment_value, Some(4400));
        assert_eq!(local.weapons.len(), 5);
        assert!(events.iter().any(|e| e.code == "spectating.ended"));
        assert!(events.iter().any(|e| e.code == "player.activity"));

        // 3: delta payload omits weapons -> previous weapons are preserved.
        apply(&mut tracker, "rec-03-live-unchanged-weapons-delta.json");
        assert_eq!(
            tracker.local_observation.as_ref().unwrap().weapons.len(),
            5,
            "omitted delta field must not clear weapons"
        );
        assert_eq!(tracker.local_observation.as_ref().unwrap().money, Some(200));

        // 4: observer_slot changed 18 -> 17.
        apply(&mut tracker, "rec-04-live-observer-slot-change.json");
        assert_eq!(
            tracker.local_observation.as_ref().unwrap().observer_slot,
            Some(17)
        );

        // 5: round 9 live; activity menu, health 0, money 0, empty weapons.
        let events = apply(&mut tracker, "rec-05-live-menu-activity-dead-zeroed.json");
        assert_eq!(tracker.round_number, Some(9));
        assert_eq!(tracker.round_phase.as_deref(), Some("live"));
        let local = tracker.local_observation.as_ref().unwrap();
        assert_eq!(local.activity.as_deref(), Some("menu"));
        assert_eq!(local.health, Some(0));
        assert_eq!(local.alive, Some(false));
        assert_eq!(local.money, Some(0));
        assert!(local.weapons.is_empty());
        assert!(events.iter().any(|e| e.code == "player.activity"));
        assert!(events.iter().any(|e| e.code == "local.death"));
        assert_eq!(tracker.loss_streak_ct, Some(1));
        assert_eq!(tracker.loss_streak_t, Some(3));

        // 6: menu partial payload removes map/round sections; sticky state is
        // kept and removal events are emitted; activity is menu.
        let events = apply(&mut tracker, "rec-06-menu-partial-sections-removed.json");
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(tracker.round_number, Some(9));
        assert!(events.iter().any(|e| e.code == "map.removed"));
        assert!(events.iter().any(|e| e.code == "round.removed"));
        assert_eq!(
            tracker
                .local_observation
                .as_ref()
                .unwrap()
                .activity
                .as_deref(),
            Some("menu")
        );
        assert_eq!(
            tracker.local_observation.as_ref().unwrap().money,
            Some(0),
            "partial player block without state keeps last known state"
        );

        // 7: menu partial payload removes map only (player block still present).
        let events = apply(
            &mut tracker,
            "rec-12-menu-partial-map-removed-previous-state.json",
        );
        assert!(events.iter().any(|e| e.code == "map.removed"));
        assert_eq!(tracker.map_name.as_deref(), Some("de_dust2"));
        assert_eq!(tracker.round_number, Some(9));
    }

    #[test]
    fn stale_winner_and_bomb_are_cleared_on_new_round_when_fields_are_omitted() {
        let (live_state, live_raw) = fixture("live_player");
        let (over_state, over_raw) = fixture("round_over_ct_defuse");
        let mut tracker = LiveTracker::new();
        tracker.apply(&live_state, &live_raw);
        tracker.apply(&over_state, &over_raw);
        assert_eq!(tracker.round_winner, Some(Side::CT));
        assert_eq!(tracker.bomb_state.as_deref(), Some("defused"));
        // Delta-style next-round freezetime payload that omits win_team/bomb.
        let raw = serde_json::json!({
            "map": {"round": "6", "phase": "live"},
            "round": {"phase": "freezetime"}
        });
        let state = GameState::from_str(&raw.to_string()).unwrap();
        tracker.apply(&state, &raw);
        assert_eq!(tracker.round_number, Some(6));
        assert_eq!(tracker.round_winner, None);
        assert_eq!(tracker.bomb_state, None);
        assert_eq!(tracker.current_round_planted, None);
        assert_eq!(tracker.current_round_defused, None);
    }

    #[test]
    fn recorded_bomb_quirk_fixture_sets_planted_while_live() {
        let (state, raw) = recorded_fixture("curated-02-bomb-planted-and-win-team.json");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        assert_eq!(tracker.round_phase.as_deref(), Some("live"));
        assert_eq!(tracker.bomb_state.as_deref(), Some("planted"));
        assert_eq!(tracker.current_round_planted, Some(true));
        assert_eq!(tracker.round_winner, Some(Side::T));
        assert!(tracker
            .last_events()
            .iter()
            .any(|e| e.code == "bomb.planted"));
    }

    #[test]
    fn loss_tracker_hydrates_from_map_round_wins() {
        let (state, raw) = fixture("live_player");
        let mut tracker = LiveTracker::new();
        tracker.apply(&state, &raw);
        assert!(tracker.loss_tracker_hydrated);
        // T lost round 1 (1900), won round 2, lost rounds 3/4 -> 1400, 1900.
        assert_eq!(
            tracker
                .loss_tracker
                .preview_loss_paid_with(&RuleTable::default(), Side::T, 5),
            2400
        );
        assert_eq!(
            tracker
                .loss_tracker
                .preview_loss_paid_with(&RuleTable::default(), Side::CT, 5),
            1400
        );
    }

    #[test]
    fn apply_with_rules_uses_overlaid_ladder_for_recorded_round() {
        let (live_state, live_raw) = fixture("live_player");
        let (over_state, over_raw) = fixture("round_over_ct_defuse");
        let custom = RuleTable {
            loss_ladder: vec![2_000, 2_500, 3_000, 3_500, 4_000],
            pistol_loss_override: 2_500,
            ..RuleTable::default()
        };
        let mut tracker = LiveTracker::new();
        tracker.apply_with_rules(&live_state, &live_raw, &custom);
        tracker.apply_with_rules(&over_state, &over_raw, &custom);
        let recorded = tracker.recorded_rounds.get(&5).unwrap();
        // Hydrated rounds 1-4 with custom ladder end at T last_paid 2500; round 5 loss -> 3000.
        assert_eq!(recorded.t_loss_paid, Some(3_000));
        assert_eq!(recorded.ct_loss_paid, None);
    }

    #[test]
    fn derive_session_is_deterministic_and_recomputes_events() {
        let entries: Vec<crate::store::PayloadLogEntry> =
            ["live_player", "round_over_ct_defuse", "freezetime_round6"]
                .iter()
                .enumerate()
                .map(|(index, name)| {
                    let (_, raw) = fixture(name);
                    crate::store::PayloadLogEntry {
                        seq: index as u64 + 1,
                        received_at_ms: 1_000 + index as u64 * 500,
                        raw,
                    }
                })
                .collect();
        let a = derive_session("session-test", 1_000, Some(9_000), &entries);
        let b = derive_session("session-test", 1_000, Some(9_000), &entries);
        assert_eq!(a.frames, b.frames);
        assert_eq!(a.events, b.events);
        assert_eq!(a.frames.len(), 3);
        assert_eq!(a.frames[0].round, Some(5));
        assert_eq!(a.frames[1].winner, Some(Side::CT));
        assert!(a.frames[1].events.iter().any(|e| e == "round.recorded"));
        assert_eq!(a.tracker.recorded_rounds.len(), 1);
        let json = serde_json::to_string(&a.events).unwrap();
        assert!(json.contains("session.created"));
        assert!(json.contains("round.recorded"));
        assert!(json.contains("session.ended"));
    }
}
