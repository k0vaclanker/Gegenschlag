//! Top-level GameState model.
//!
//! The root JSON document POSTed by Counter-Strike 2 to its Game State
//! Integration endpoint. Every node is optional — the cfg file decides which
//! sections CS2 includes — so missing or null sub-objects deserialize to
//! their `Default` value rather than failing.

mod auth;
mod bomb;
mod grenade;
mod helpers;
mod map;
mod player;
mod provider;
mod round;
mod tournament;

pub use auth::Auth;
pub use bomb::{Bomb, BombState};
pub use grenade::{Grenade, GrenadeKind};
pub use map::{Map, MapPhase, TeamStatistics};
pub use player::{
    MatchStats, Player, PlayerActivity, PlayerState, PlayerTeam, Weapon, WeaponKind, WeaponState,
};
pub use provider::Provider;
pub use round::{BombRoundState, Round, RoundPhase, WinningTeam};
pub use tournament::{PhaseCountdowns, TournamentDraft};

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Strip an optional UTF-8 BOM prefix from raw GSI bytes. Real captured files
/// (dotnet logger output) sometimes carry a BOM; network POSTs normally do not.
pub fn strip_utf8_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes)
}

/// Strip an optional UTF-8 BOM prefix from a GSI JSON string.
pub fn strip_utf8_bom_str(text: &str) -> &str {
    text.strip_prefix('\u{feff}').unwrap_or(text)
}

/// Root GSI document received from CS2.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct GameState {
    /// Authentication block declared in the cfg file. CS2 itself never adds
    /// a token, but tokens you wrote into the cfg appear here.
    #[serde(default)]
    pub auth: Auth,

    /// Producer of the payload (the CS2 client itself).
    #[serde(default)]
    pub provider: Provider,

    /// Series / map state. Absent when the player is not in a match.
    #[serde(default)]
    pub map: Option<Map>,

    /// Per-round state. Absent outside of an active round.
    #[serde(default)]
    pub round: Option<Round>,

    /// Player snapshot from the local client's point-of-view (the player or
    /// the spectated entity). Absent on the main menu.
    #[serde(default)]
    pub player: Option<Player>,

    /// All known players keyed by SteamID. Only populated when the cfg file
    /// requests `allplayers_*` sections AND the local client is permitted to
    /// see them (e.g. spectator / replay / GOTV).
    #[serde(default)]
    pub allplayers: BTreeMap<String, Player>,

    /// Countdown for the current map / round phase.
    #[serde(default, rename = "phase_countdowns")]
    pub phase_countdowns: Option<PhaseCountdowns>,

    /// Detailed bomb info.
    #[serde(default)]
    pub bomb: Option<Bomb>,

    /// All in-flight / active grenades, keyed by entity index.
    #[serde(default, alias = "allgrenades")]
    pub grenades: BTreeMap<String, Grenade>,

    /// Tournament-mode draft state.
    #[serde(default, alias = "tournamentdraft")]
    pub tournament_draft: Option<TournamentDraft>,

    /// CS2 may include a `previously` block listing the values of fields
    /// that just changed. cs2-gsi performs its own diff and does not rely on
    /// this — it is exposed here as raw JSON for advanced consumers.
    #[serde(default)]
    pub previously: Option<serde_json::Value>,

    /// CS2 may include an `added` block listing fields that appeared for the
    /// first time. Exposed as raw JSON for advanced consumers.
    #[serde(default)]
    pub added: Option<serde_json::Value>,
}

impl GameState {
    /// Parse a GSI payload from raw bytes (tolerating a leading UTF-8 BOM).
    pub fn from_slice(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        serde_json::from_slice(strip_utf8_bom(bytes))
    }

    /// Parse a GSI payload from a string (tolerating a leading UTF-8 BOM).
    /// Provided as an inherent method for discoverability — the conflicting
    /// [`std::str::FromStr`] impl has the same semantics.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(strip_utf8_bom_str(s))
    }

    /// Convenience: returns `true` when the local player is dead (HP == 0
    /// AND in the `playing` activity). Returns `false` when no player block
    /// is present.
    pub fn local_is_dead(&self) -> bool {
        match &self.player {
            Some(p) => matches!(p.activity, PlayerActivity::Playing) && p.state.health == 0,
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recorded_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/gsi/recorded-ggsc-testtool")
    }

    #[test]
    fn parses_all_recorded_ggsc_testtool_fixtures_and_tolerates_bom() {
        let dir = recorded_dir();
        let mut files = 0usize;
        let mut saw_previously = 0usize;
        let mut saw_added = 0usize;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if path.file_name().and_then(|n| n.to_str()) == Some("manifest.json") {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            let state = GameState::from_slice(&bytes)
                .unwrap_or_else(|err| panic!("parse {}: {err}", path.display()));
            // A leading BOM must also parse (real logger output had one).
            let mut bom = vec![0xEF, 0xBB, 0xBF];
            bom.extend_from_slice(&bytes);
            let from_bom = GameState::from_slice(&bom).unwrap();
            assert_eq!(
                from_bom,
                state,
                "BOM parsing mismatch for {}",
                path.display()
            );
            if state.previously.is_some() {
                saw_previously += 1;
            }
            if state.added.is_some() {
                saw_added += 1;
            }
            if let Some(player) = &state.player {
                if player.name == "local_player" {
                    assert!(player.activity != PlayerActivity::Unknown || state.map.is_none());
                }
            }
            files += 1;
        }
        assert_eq!(files, 18, "expected representative fixture count");
        assert!(saw_previously >= 15);
        assert!(saw_added >= 3);
    }

    #[test]
    fn recorded_quirk_fields_are_mapped() {
        let dir = recorded_dir();
        let read = |name: &str| -> GameState {
            let bytes = std::fs::read(dir.join(name)).unwrap();
            GameState::from_slice(&bytes).unwrap()
        };
        let rec01 = read("rec-01-round-over-spectating-other.json");
        let provider = &rec01.provider;
        assert_eq!(provider.appid, 730);
        assert_eq!(provider.version, 14096);
        assert_eq!(provider.timestamp, Some(1755707452));
        let map = rec01.map.as_ref().unwrap();
        assert_eq!(map.name, "de_dust2");
        assert_eq!(map.mode, "casual");
        assert_eq!(map.round, 8);
        let p = rec01.player.as_ref().unwrap();
        assert_eq!(p.xp_overload_level, Some(3));
        assert_eq!(p.activity, PlayerActivity::Playing);
        assert_eq!(p.observer_slot, Some(1));
        assert_eq!(p.team, PlayerTeam::CT);
        assert_eq!(p.state.money, 3100);
        assert_eq!(p.state.equip_value, 6350);
        assert!(p.weapons.contains_key("weapon_2"));
        let prev = rec01.previously.as_ref().unwrap();
        assert_eq!(prev["player"]["state"]["money"], 2950);

        let rec03 = read("rec-03-live-unchanged-weapons-delta.json");
        let p = rec03.player.as_ref().unwrap();
        assert!(
            p.weapons.is_empty(),
            "delta payload omits unchanged weapons"
        );
        assert!(rec03.added.is_none());

        let rec05 = read("rec-05-live-menu-activity-dead-zeroed.json");
        let p = rec05.player.as_ref().unwrap();
        assert_eq!(p.activity, PlayerActivity::Menu);
        assert_eq!(p.state.health, 0);
        assert_eq!(p.team, PlayerTeam::T);

        let rec06 = read("rec-06-menu-partial-sections-removed.json");
        assert!(rec06.map.is_none());
        assert!(rec06.round.is_none());
        assert_eq!(
            rec06.previously.as_ref().unwrap()["map"],
            serde_json::Value::Bool(true)
        );
        let p = rec06.player.as_ref().unwrap();
        assert_eq!(p.name, "local_player");
        assert_eq!(p.activity, PlayerActivity::Menu);

        let rec10 = read("rec-10-warmup-taser-added.json");
        let p = rec10.player.as_ref().unwrap();
        let taser = p.weapons.get("weapon_4").unwrap();
        assert_eq!(taser.name, "weapon_taser");
        assert_eq!(taser.kind, WeaponKind::Unknown);
        assert!(rec10.added.is_some());

        let curated02 = read("curated-02-bomb-planted-and-win-team.json");
        let round = curated02.round.as_ref().unwrap();
        assert_eq!(round.phase, RoundPhase::Live);
        assert_eq!(round.bomb, BombRoundState::Planted);
        assert_eq!(round.win_team, WinningTeam::T);
        let map = curated02.map.as_ref().unwrap();
        assert_eq!(map.phase, MapPhase::Live);
    }
}
