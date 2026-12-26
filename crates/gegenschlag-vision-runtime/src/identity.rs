//! Local roster JSON loader for conservative identity resolution.

use crate::error::VisionRuntimeError;
use gegenschlag_core::identity::{IdentityResolver, IdentitySide, PlayerProfile};
use serde_json::Value;
use std::fs;
use std::path::Path;

fn parse_side(raw: &str) -> Option<IdentitySide> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "CT" | "COUNTER-TERRORIST" | "COUNTERTERRORIST" | "COUNTER_TERRORIST" => {
            Some(IdentitySide::CT)
        }
        "T" | "TERRORIST" | "TERRORISTS" => Some(IdentitySide::T),
        _ => None,
    }
}

fn add_entry(
    resolver: &mut IdentityResolver,
    key: &str,
    name: &str,
    side: Option<IdentitySide>,
    aliases: &[String],
) {
    if name.trim().is_empty() {
        return;
    }
    let mut profile = if key.trim().is_empty() {
        PlayerProfile::new(name, name)
    } else {
        PlayerProfile::gsi(key, name)
    };
    profile.side_hint = side;
    for alias in aliases {
        profile.add_alias(alias);
    }
    resolver.add_profile(profile);
}

fn parse_roster(text: &str) -> Result<IdentityResolver, VisionRuntimeError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|err| VisionRuntimeError::Config(format!("invalid roster JSON: {err}")))?;
    let mut resolver = IdentityResolver::new();
    let mut add = |item: &Value, key_field: Option<&str>| {
        let key = key_field
            .map(ToString::to_string)
            .or_else(|| {
                item.get("steamId")
                    .or_else(|| item.get("steam_id"))
                    .or_else(|| item.get("key"))
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            })
            .unwrap_or_default();
        let name = item
            .get("name")
            .or_else(|| item.get("displayName"))
            .or_else(|| item.get("canonicalName"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let side = item
            .get("side")
            .or_else(|| item.get("team"))
            .and_then(Value::as_str)
            .and_then(parse_side);
        let aliases: Vec<String> = item
            .get("aliases")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        add_entry(&mut resolver, &key, name, side, &aliases);
    };

    if let Some(items) = value.as_array() {
        for item in items {
            add(item, None);
        }
    } else if let Some(items) = value.get("players").and_then(Value::as_array) {
        for item in items {
            add(item, None);
        }
    } else if let Some(allplayers) = value.get("allplayers").and_then(Value::as_object) {
        for (steam_id, player) in allplayers {
            add(player, Some(steam_id.as_str()));
        }
    } else {
        return Err(VisionRuntimeError::Config(
            "roster JSON must be an array, {players:[...]} or GSI {allplayers:{...}}".to_string(),
        ));
    }
    if resolver.profiles.is_empty() {
        return Err(VisionRuntimeError::Config(
            "roster contained no usable players".to_string(),
        ));
    }
    Ok(resolver)
}

/// Load a roster JSON file into an `IdentityResolver`.
pub fn load_roster(path: &Path) -> Result<IdentityResolver, VisionRuntimeError> {
    let text = fs::read_to_string(path).map_err(|_| {
        VisionRuntimeError::BackendUnavailable("configured roster file is unavailable".to_string())
    })?;
    parse_roster(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_array_and_allplayers_rosters() {
        let resolver = parse_roster(
            r#"[{"steamId":"76561198000000101","name":"alpha_one","aliases":["a1pha_one"]},{"name":"solo"}]"#,
        )
        .unwrap();
        assert_eq!(resolver.profiles.len(), 2);
        let gsi = parse_roster(
            r#"{"allplayers":{"76561198000000101":{"name":"alpha_one","team":"CT"}}}"#,
        )
        .unwrap();
        assert_eq!(gsi.profiles.len(), 1);
        assert!(parse_roster(r#"{"players":[]}"#).is_err());
        assert!(parse_roster("not json").is_err());
    }
}
