//! Manual override schema and merge precedence.
//!
//! The stored override document is an open JSON object (unknown keys are
//! preserved); recognized fields are deserialized into these types for
//! effective snapshot merging. Precedence: GSI direct facts > manual >
//! inferred/rules; conflicts are surfaced, never silently swallowed.

use crate::rules::Side;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::BTreeMap;

/// Accept `assumptions` as either a single string or an array of strings.
fn deserialize_assumptions<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Input {
        One(String),
        Many(Vec<String>),
    }
    let raw = Option::<Input>::deserialize(deserializer)?;
    let mut out = Vec::new();
    match raw {
        None => {}
        Some(Input::One(text)) => {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
        Some(Input::Many(items)) => {
            for item in items {
                let trimmed = item.trim();
                if !trimmed.is_empty() {
                    out.push(trimmed.to_string());
                }
            }
        }
    }
    Ok(out)
}

/// Normalize a manual buy tag string (lowercase, trimmed, empty -> None).
pub fn normalize_buy_tag_string(value: Option<&str>) -> Option<String> {
    value
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
}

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
    /// Free-form buy tag hint (arbitrary lowercase tag, e.g. `full`, `force`, `pistol`).
    pub buy_tag: Option<String>,
    /// Free-form notes.
    pub notes: Option<String>,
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
    /// Free-form buy tag hint.
    pub buy_tag: Option<String>,
    /// Free-form notes.
    pub notes: Option<String>,
    /// Open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Manual override fields shared by team/enemy aggregate targets.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamAggregateOverride {
    /// Display label for the team.
    #[serde(alias = "name")]
    pub label: Option<String>,
    /// Team side.
    pub side: Option<Side>,
    /// Team average cash.
    pub average_money: Option<i32>,
    /// Team equipment value (average or representative).
    pub equipment_value: Option<i32>,
    /// Team buy tag hint.
    pub buy_tag: Option<String>,
    /// Team-level weapons list.
    pub weapons: Option<Vec<String>>,
    /// Team-level armor value.
    pub armor: Option<i32>,
    /// Team-level helmet flag.
    pub helmet: Option<bool>,
    /// Team-level defuse kit flag.
    pub defuse_kit: Option<bool>,
    /// Team-level alive flag.
    pub alive: Option<bool>,
    /// Free-form notes.
    pub notes: Option<String>,
    /// Open extra fields.
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

/// Team-level manual estimate.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TeamOverride {
    /// Aggregate team fields.
    #[serde(flatten)]
    pub aggregate: TeamAggregateOverride,
}

impl TeamOverride {
    /// Label.
    pub fn label(&self) -> Option<&str> {
        self.aggregate.label.as_deref()
    }
    /// Side.
    pub fn side(&self) -> Option<Side> {
        self.aggregate.side
    }
    /// Average money.
    pub fn average_money(&self) -> Option<i32> {
        self.aggregate.average_money
    }
    /// Equipment value.
    pub fn equipment_value(&self) -> Option<i32> {
        self.aggregate.equipment_value
    }
    /// Buy tag hint.
    pub fn buy_tag(&self) -> Option<&str> {
        self.aggregate.buy_tag.as_deref()
    }
    /// Weapons.
    pub fn weapons(&self) -> Option<&Vec<String>> {
        self.aggregate.weapons.as_ref()
    }
}

/// Enemy-team manual estimate and optional per-player entries.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyTeamOverride {
    /// Aggregate enemy fields.
    #[serde(flatten)]
    pub aggregate: TeamAggregateOverride,
    /// Optional per-player enemy estimates keyed by label/SteamID.
    pub players: Option<BTreeMap<String, PlayerOverride>>,
}

impl EnemyTeamOverride {
    /// Label.
    pub fn label(&self) -> Option<&str> {
        self.aggregate.label.as_deref()
    }
    /// Side.
    pub fn side(&self) -> Option<Side> {
        self.aggregate.side
    }
    /// Average money.
    pub fn average_money(&self) -> Option<i32> {
        self.aggregate.average_money
    }
    /// Equipment value.
    pub fn equipment_value(&self) -> Option<i32> {
        self.aggregate.equipment_value
    }
    /// Buy tag hint.
    pub fn buy_tag(&self) -> Option<&str> {
        self.aggregate.buy_tag.as_deref()
    }
    /// Weapons.
    pub fn weapons(&self) -> Option<&Vec<String>> {
        self.aggregate.weapons.as_ref()
    }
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
    /// Assumptions attached to the manual inputs (accepts string or string array).
    #[serde(
        default,
        deserialize_with = "deserialize_assumptions",
        skip_serializing_if = "Vec::is_empty"
    )]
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
                "buyTag": "pistol",
                "notes": "local note",
                "customField": "kept"
            },
            "teammates": {
                "76561198000000002": {
                    "name": "bob",
                    "money": 4000,
                    "buyTag": "full"
                }
            },
            "team": {
                "label": "Stack",
                "side": "CT",
                "averageMoney": 4000,
                "buyTag": "full",
                "weapons": ["weapon_m4a1"],
                "armor": 100,
                "helmet": true,
                "defuseKit": true,
                "alive": true,
                "notes": "team note"
            },
            "enemyTeam": {
                "label": "Enemy",
                "side": "T",
                "averageMoney": 4500,
                "equipmentValue": 5100,
                "buyTag": "force",
                "weapons": ["weapon_ak47"],
                "armor": 100,
                "helmet": true,
                "defuseKit": false,
                "alive": true,
                "notes": "enemy note"
            },
            "notes": "enemy saved",
            "assumptions": "single string assumption",
            "unknownTop": {"a": 1}
        });
        let parsed = parse_overrides(&value).unwrap();
        assert_eq!(parsed.local_player.as_ref().unwrap().money, Some(4200));
        assert_eq!(parsed.local_player.as_ref().unwrap().side, Some(Side::CT));
        assert_eq!(
            parsed.local_player.as_ref().unwrap().buy_tag.as_deref(),
            Some("pistol")
        );
        assert_eq!(
            parsed.local_player.as_ref().unwrap().notes.as_deref(),
            Some("local note")
        );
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
                .buy_tag
                .as_deref(),
            Some("full")
        );
        let team = parsed.team.as_ref().unwrap();
        assert_eq!(team.label(), Some("Stack"));
        assert_eq!(team.side(), Some(Side::CT));
        assert_eq!(team.average_money(), Some(4000));
        assert_eq!(team.buy_tag(), Some("full"));
        assert_eq!(team.weapons().unwrap(), &vec!["weapon_m4a1".to_string()]);
        assert_eq!(team.aggregate.armor, Some(100));
        assert_eq!(team.aggregate.helmet, Some(true));
        assert_eq!(team.aggregate.defuse_kit, Some(true));
        assert_eq!(team.aggregate.alive, Some(true));
        assert_eq!(team.aggregate.notes.as_deref(), Some("team note"));
        let enemy = parsed.enemy_team.as_ref().unwrap();
        assert_eq!(enemy.label(), Some("Enemy"));
        assert_eq!(enemy.side(), Some(Side::T));
        assert_eq!(enemy.average_money(), Some(4500));
        assert_eq!(enemy.equipment_value(), Some(5100));
        assert_eq!(enemy.buy_tag(), Some("force"));
        assert_eq!(enemy.aggregate.notes.as_deref(), Some("enemy note"));
        assert_eq!(parsed.notes.as_deref(), Some("enemy saved"));
        assert_eq!(parsed.assumptions, vec!["single string assumption"]);
        assert!(parsed.extra.contains_key("unknownTop"));
        assert!(!parsed.is_empty());
    }

    #[test]
    fn accepts_assumptions_array_and_empty_values() {
        let parsed = parse_overrides(&serde_json::json!({
            "assumptions": ["one", " two ", ""]
        }))
        .unwrap();
        assert_eq!(parsed.assumptions, vec!["one", "two"]);
        let empty = parse_overrides(&serde_json::json!({ "assumptions": "" })).unwrap();
        assert!(empty.assumptions.is_empty());
        assert_eq!(
            normalize_buy_tag_string(Some(" FORCE ")).as_deref(),
            Some("force")
        );
        assert_eq!(normalize_buy_tag_string(Some("  ")), None);
    }

    #[test]
    fn rejects_non_object_and_invalid_side() {
        assert!(parse_overrides(&serde_json::json!([])).is_err());
        assert!(parse_overrides(&serde_json::json!({
            "localPlayer": {"side": "NOPE"}
        }))
        .is_err());
        assert!(parse_overrides(&serde_json::json!({"localPlayer": {"buyTag": 5}})).is_err());
        assert!(parse_overrides(&serde_json::json!({})).unwrap().is_empty());
    }
}
