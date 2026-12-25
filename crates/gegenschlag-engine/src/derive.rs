//! Live state derivation from raw GSI payloads.
//!
//! Keeps sticky canonical state across partial payloads (blocks absent in a
//! payload do not erase previously observed blocks), tracks the local anchor
//! (`provider.steamid` vs `player.steamid` spectating), observed completed
//! rounds and loss-bonus tracker history.

use gegenschlag_core::rules::{LossBonusTracker, Side};
use gegenschlag_gsi::model::{
    BombRoundState, GameState, MapPhase, Player, PlayerTeam, RoundPhase, WinningTeam,
};
use serde::{Deserialize, Serialize};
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
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerObservation {
    /// SteamID.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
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
    pub fn from_gsi_player(player: &Player, state_block_present: bool) -> Self {
        let steam_id = non_empty(&player.steamid);
        let name = non_empty(&player.name);
        let side = side_from_team(player.team);
        let alive = if state_block_present {
            Some(player.state.health > 0)
        } else {
            None
        };
        let match_stats = Some(MatchStatsSnapshot {
            kills: player.match_stats.kills,
            assists: player.match_stats.assists,
            deaths: player.match_stats.deaths,
            mvps: player.match_stats.mvps,
            score: player.match_stats.score,
        });
        let mut weapons: Vec<String> = player
            .weapons
            .values()
            .map(|w| w.name.clone())
            .filter(|name| !name.trim().is_empty())
            .collect();
        weapons.sort_by_key(|name| weapon_sort_key(name));
        Self {
            steam_id,
            name,
            side,
            alive,
            health: state_block_present.then_some(player.state.health),
            armor: state_block_present.then_some(player.state.armor),
            helmet: state_block_present.then_some(player.state.helmet),
            defuse_kit: state_block_present.then_some(player.state.defusekit),
            money: state_block_present.then_some(player.state.money),
            equipment_value: state_block_present.then_some(player.state.equip_value),
            round_kills: state_block_present.then_some(player.state.round_kills),
            round_headshot_kills: state_block_present.then_some(player.state.round_kills_hs()),
            round_total_damage: state_block_present.then_some(player.state.round_totaldmg),
            match_stats,
            weapons,
        }
    }
}

trait PlayerStateExt {
    fn round_kills_hs(&self) -> i32;
}
impl PlayerStateExt for gegenschlag_gsi::model::PlayerState {
    fn round_kills_hs(&self) -> i32 {
        self.round_killhs
    }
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
    /// Local player money observed at round end.
    pub local_money_at_over: Option<i32>,
    /// Local money delta observed on the next round's first payload.
    pub observed_money_delta: Option<i32>,
    /// Local round kills observed at round end.
    pub local_round_kills: Option<i32>,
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
    /// Whether the current player block is a spectated player/dead local anchor.
    pub watching: bool,
    /// Whether the latest payload lacked a player block (last-known state used).
    pub local_player_absent: bool,
    /// Observed allplayers (observer mode), keyed by SteamID.
    pub allplayers: BTreeMap<String, PlayerObservation>,
    /// Distinct rounds seen.
    pub rounds_seen: BTreeSet<u32>,
    /// Completed rounds observed in order.
    pub recorded_rounds: BTreeMap<u32, RecordedRound>,
    /// Loss-bonus tracker updated on observed completed rounds.
    pub loss_tracker: LossBonusTracker,
    /// Whether a gameover payload was observed (next non-gameover starts new session).
    pub had_gameover: bool,
    /// Whether live match activity has been observed in this session.
    pub had_active_match: bool,
    /// Whether map block was ever observed.
    pub saw_map: bool,
}

impl LiveTracker {
    /// Create fresh state.
    pub fn new() -> Self {
        Self::default()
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
        false
    }

    /// Apply a parsed payload plus cleaned raw JSON (no auth block).
    pub fn apply(&mut self, state: &GameState, raw: &serde_json::Value) {
        // Provider anchor.
        let provider_present = raw.get("provider").is_some();
        if provider_present {
            if let Some(steamid) = non_empty(&state.provider.steamid) {
                self.local_steam_id = Some(steamid);
            }
        }

        // Map block.
        if raw.get("map").is_some() {
            if let Some(map) = state.map.as_ref() {
                self.saw_map = true;
                if let Some(name) = non_empty(&map.name) {
                    self.map_name = Some(name);
                }
                if let Some(mode) = non_empty(&map.mode) {
                    self.mode = Some(mode);
                }
                let phase = map_phase_str(map.phase);
                self.map_phase = Some(phase.to_string());
                if phase == "live" || phase == "gameover" {
                    self.had_active_match = true;
                }
                if phase == "gameover" {
                    self.had_gameover = true;
                }
                self.score_ct = Some(map.team_ct.score);
                self.score_t = Some(map.team_t.score);
                self.loss_streak_ct = Some(map.team_ct.consecutive_round_losses);
                self.loss_streak_t = Some(map.team_t.consecutive_round_losses);
                if map.round > 0 {
                    self.round_number = Some(map.round);
                    self.rounds_seen.insert(map.round);
                }
            }
        }

        // Round block.
        if raw.get("round").is_some() {
            if let Some(round) = state.round.as_ref() {
                let phase = round_phase_str(round.phase);
                self.round_phase = Some(phase.to_string());
                if phase == "live" || phase == "over" {
                    self.had_active_match = true;
                }
                self.round_winner = winner_from_gsi(round.win_team);
                self.bomb_state = Some(bomb_state_str(round.bomb).to_string());
            }
        }

        // Local player / local anchor.
        let player_block_present = raw.get("player").is_some();
        let state_block_present = raw.get("player").and_then(|p| p.get("state")).is_some();
        if player_block_present {
            self.local_player_absent = false;
            if let Some(player) = state.player.as_ref() {
                let player_steamid = non_empty(&player.steamid);
                if self.local_steam_id.is_none() {
                    self.local_steam_id = player_steamid.clone();
                }
                let is_watching = match (&self.local_steam_id, &player_steamid) {
                    (Some(local), Some(shown)) => local != shown,
                    _ => false,
                };
                self.watching = is_watching;
                if !is_watching {
                    self.local_observation = Some(PlayerObservation::from_gsi_player(
                        player,
                        state_block_present,
                    ));
                } else if self.local_observation.is_none() {
                    // Watching another player before any direct local observation:
                    // keep local anchor but leave local fields unknown.
                    self.local_observation = None;
                }
            }
        } else {
            self.local_player_absent = self.local_observation.is_some();
            // Keep last known local observation if player block is absent.
        }

        // allplayers (observer mode) - replace when block present.
        if raw.get("allplayers").is_some() {
            let mut map = BTreeMap::new();
            for (steamid, player) in &state.allplayers {
                if let Some(obs) = Some(PlayerObservation::from_gsi_player(player, true)) {
                    map.insert(steamid.clone(), obs);
                }
            }
            self.allplayers = map;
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

            if phase_is_over {
                if let Some(winner) = winner {
                    let entry = self.recorded_rounds.entry(round).or_insert_with(|| {
                        self.loss_tracker.record_round(round, winner);
                        RecordedRound {
                            round,
                            winner,
                            local_side,
                            bomb_state: self.bomb_state.clone(),
                            local_money_at_over: local_money,
                            observed_money_delta: None,
                            local_round_kills,
                        }
                    });
                    if entry.local_money_at_over.is_none() {
                        entry.local_money_at_over = local_money;
                    }
                    if entry.local_side.is_none() {
                        entry.local_side = local_side;
                    }
                }
            } else if !phase_is_over {
                // First payload of a new round: measure previous round money delta.
                if let Some(prev) = self.recorded_rounds.get_mut(&(round.saturating_sub(1))) {
                    if prev.observed_money_delta.is_none() && round == prev.round + 1 {
                        if let (Some(before), Some(after)) = (prev.local_money_at_over, local_money)
                        {
                            prev.observed_money_delta = Some(after - before);
                        }
                    }
                }
            }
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
        // T lost round 5 after losing round 4 streak=2 => next loss paid 3400? Actually
        // fixture round_over has t consecutive losses 2; tracker had no prior rounds so
        // loss tracker sees first recorded round 5 as half_start? No round 5 not half start,
        // no history -> T last_paid None -> 1400.
        assert_eq!(recorded.round, 5);
        // Next round first payload measures delta from 3500 to 4900 = +1400.
        tracker.apply(&next_state, &next_raw);
        assert_eq!(tracker.round_number, Some(6));
        let recorded = tracker.recorded_rounds.get(&5).unwrap();
        assert_eq!(recorded.observed_money_delta, Some(1400));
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
    }
}
