//! Manual override schema and merge precedence.
//!
//! The stored override document is an open JSON object (unknown keys are
//! preserved); recognized fields are deserialized into these types for
//! effective snapshot merging. Precedence: GSI direct facts > manual >
//! inferred/rules; conflicts are surfaced, never silently swallowed.

use crate::loadout::BuyTag;
use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Local player manual override fields (applied only where GSI is unknown,
/// or recorded as a conflict when GSI has a differing direct value).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalPlayerOverride {
    /// Display name.
    pub name: Option<String>,
    /// Side.
    pub side: Option<Side>,
    /// Alive state.
    pub alive: Option<bool>,
    /// Health 0..=100.
    pub health: Option<i32>,
    /// Armor 0..=100.
    pub armor: Option<i32>,
    /// Helmet flag.
    pub helmet: Option<bool>,
    /// Defuse kit flag.
    pub defuse_kit: Option<bool>,
    /// Cash.
    pub money: Option<i32>,
    /// Equipment value.
    pub equipment_value: Option<i32>,
    /// Weapon names.
    pub weapons: Option<Vec<String>>,
    /// Buy tag hint.
    pub buy_tag: Option<BuyTag>,
    /// Reserved/open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Player override entry used for teammates and enemy players.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerOverride {
    /// Display name.
    pub name: Option<String>,
    /// Side.
    pub side: Option<Side>,
    /// Alive state.
    pub alive: Option<bool>,
    /// Health 0..=100.
    pub health: Option<i32>,
    /// Armor 0..=100.
    pub armor: Option<i32>,
    /// Helmet flag.
    pub helmet: Option<bool>,
    /// Defuse kit flag.
    pub defuse_kit: Option<bool>,
    /// Cash.
    pub money: Option<i32>,
    /// Equipment value.
    pub equipment_value: Option<i32>,
    /// Weapon names.
    pub weapons: Option<Vec<String>>,
    /// Buy tag hint.
    pub buy_tag: Option<BuyTag>,
    /// Open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Team-level manual estimate.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamOverride {
    /// Team average cash.
    pub average_money: Option<i32>,
    /// Team equipment value (average or representative).
    pub equipment_value: Option<i32>,
    /// Team buy tag.
    pub buy_tag: Option<BuyTag>,
    /// Open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Enemy-team manual estimate and optional per-player entries.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyTeamOverride {
    /// Enemy average cash.
    pub average_money: Option<i32>,
    /// Enemy equipment value.
    pub equipment_value: Option<i32>,
    /// Enemy buy tag.
    pub buy_tag: Option<BuyTag>,
    /// Optional per-player enemy estimates keyed by label/SteamID.
    pub players: Option<BTreeMap<String, PlayerOverride>>,
    /// Open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Recognized top-level manual override document.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ManualOverrides {
    /// Local player overrides.
    pub local_player: Option<LocalPlayerOverride>,
    /// Teammate overrides keyed by SteamID/label.
    pub teammates: Option<BTreeMap<String, PlayerOverride>>,
    /// Team-level estimates.
    pub team: Option<TeamOverride>,
    /// Enemy-team estimates.
    pub enemy_team: Option<EnemyTeamOverride>,
    /// Free-form notes.
    pub notes: Option<String>,
    /// Assumptions attached to the manual inputs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Open extra keys preserved from storage.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl ManualOverrides {
    /// Returns true when no recognized override section is populated.
    pub fn is_empty(&self) -> bool {
        self.local_player.is_none()
            && self
                .teammates
                .as_ref()
                .map(|m| m.is_empty())
                .unwrap_or(true)
            && self.team.is_none()
            && self.enemy_team.is_none()
            && self.notes.is_none()
            && self.assumptions.is_empty()
    }
}

/// Parse a JSON value into [`ManualOverrides`]; must be a JSON object.
pub fn parse_overrides(value: &serde_json::Value) -> Result<ManualOverrides, String> {
    if !value.is_object() {
        return Err("overrides must be a JSON object".to_string());
    }
    serde_json::from_value(value.clone()).map_err(|err| format!("invalid overrides: {err}"))
}

/// Validate that a JSON value is an acceptable override document object.
pub fn validate_overrides_value(value: &serde_json::Value) -> Result<(), String> {
    parse_overrides(value).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_documented_override_shape_and_preserves_extras() {
        let value = serde_json::json!({
            "localPlayer": {
                "money": 4200,
                "side": "CT",
                "helmet": true,
                "customField": "kept"
            },
            "teammates": {
                "76561198000000002": {
                    "name": "bob",
                    "money": 4000,
                    "buyTag": "full"
                }
            },
            "enemyTeam": {
                "averageMoney": 4500,
                "equipmentValue": 5100,
                "buyTag": "full"
            },
            "notes": "enemy saved",
            "assumptions": ["guessed"],
            "unknownTop": {"a": 1}
        });
        let parsed = parse_overrides(&value).unwrap();
        assert_eq!(parsed.local_player.as_ref().unwrap().money, Some(4200));
        assert_eq!(parsed.local_player.as_ref().unwrap().side, Some(Side::CT));
        assert_eq!(
            parsed
                .local_player
                .as_ref()
                .unwrap()
                .extra
                .get("customField"),
            Some(&serde_json::json!("kept"))
        );
        assert_eq!(
            parsed
                .teammates
                .as_ref()
                .unwrap()
                .get("76561198000000002")
                .unwrap()
                .buy_tag,
            Some(BuyTag::Full)
        );
        assert_eq!(
            parsed.enemy_team.as_ref().unwrap().average_money,
            Some(4500)
        );
        assert_eq!(parsed.notes.as_deref(), Some("enemy saved"));
        assert_eq!(parsed.assumptions, vec!["guessed"]);
        assert!(parsed.extra.contains_key("unknownTop"));
        assert!(!parsed.is_empty());
    }

    #[test]
    fn rejects_non_object_and_invalid_side() {
        assert!(parse_overrides(&serde_json::json!([])).is_err());
        assert!(parse_overrides(&serde_json::json!({
            "localPlayer": {"side": "NOPE"}
        }))
        .is_err());
        assert!(parse_overrides(&serde_json::json!({})).unwrap().is_empty());
    }
}
