//! Validate/enrich GSI JSONL streams with the `gegenschlag-gsi` parser.
//!
//! Usage: cargo run -p gegenschlag-gsi --example validate_jsonl -- <file.jsonl> [...]
//! Prints a JSON coverage/validation summary to stdout; exits non-zero on any
//! parse/round-trip error.

use gegenschlag_gsi::model::GameState;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

fn collect_fields(value: &Value, prefix: &str, out: &mut BTreeSet<String>) {
    if let Value::Object(obj) = value {
        for (key, child) in obj {
            let path = if prefix.is_empty() {
                key.clone()
            } else {
                format!("{prefix}.{key}")
            };
            out.insert(path.clone());
            if let Value::Object(_) = child {
                collect_fields(child, &path, out);
            } else if let Value::Array(arr) = child {
                if let Some(Value::Object(_)) = arr.first() {
                    collect_fields(&arr[0], &format!("{path}[]"), out);
                }
            }
        }
    }
}

fn main() {
    let files: Vec<String> = std::env::args().skip(1).collect();
    if files.is_empty() {
        eprintln!("usage: validate_jsonl <file.jsonl> [...]");
        std::process::exit(2);
    }
    let mut lines = 0u64;
    let mut parsed = 0u64;
    let mut roundtrip = 0u64;
    let mut errors = Vec::new();
    let mut sections = BTreeMap::new();
    let mut phases = BTreeMap::new();
    let mut bomb_states = BTreeMap::new();
    let mut top_fields: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut weapons = BTreeSet::new();
    let mut utils = 0u64;

    for file in &files {
        let text = match std::fs::read_to_string(file) {
            Ok(t) => t,
            Err(err) => {
                errors.push(json!({"file": file, "line": 0, "error": err.to_string()}));
                continue;
            }
        };
        for (idx, line) in text.lines().enumerate() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            lines += 1;
            let value: Value = match serde_json::from_str(trimmed) {
                Ok(v) => v,
                Err(err) => {
                    errors.push(json!({"file": file, "line": idx + 1, "error": err.to_string()}));
                    continue;
                }
            };
            let state = match GameState::from_slice(trimmed.as_bytes()) {
                Ok(s) => s,
                Err(err) => {
                    errors.push(json!({"file": file, "line": idx + 1, "error": err.to_string()}));
                    continue;
                }
            };
            match serde_json::to_string(&state)
                .ok()
                .and_then(|encoded| GameState::from_slice(encoded.as_bytes()).ok())
            {
                Some(again) if again == state => roundtrip += 1,
                _ => errors
                    .push(json!({"file": file, "line": idx + 1, "error": "roundtrip mismatch"})),
            }
            parsed += 1;
            if let Value::Object(obj) = &value {
                for key in obj.keys() {
                    *sections.entry(key.clone()).or_insert(0) += 1;
                    let entry = top_fields.entry(key.clone()).or_default();
                    collect_fields(obj.get(key).unwrap(), key, entry);
                }
            }
            if let Some(map) = &state.map {
                *phases
                    .entry(format!("map.{}", map.phase_label()))
                    .or_insert(0) += 1;
                if map.team_ct.timeouts_remaining > 0 || map.team_t.timeouts_remaining > 0 {
                    utils += 1;
                }
            }
            if let Some(round) = &state.round {
                let phase = format!("{:?}", round.phase).to_lowercase();
                *phases.entry(format!("round.{phase}")).or_insert(0) += 1;
                let bomb = format!("{:?}", round.bomb).to_lowercase();
                *bomb_states.entry(bomb).or_insert(0) += 1;
            }
            if let Some(player) = &state.player {
                for weapon in player.weapons.values() {
                    if !weapon.name.is_empty() {
                        weapons.insert(weapon.name.clone());
                    }
                }
                if let Some(slot) = player.observer_slot {
                    *phases
                        .entry(format!("observer_slot_gt9={}", slot > 9))
                        .or_insert(0) += 1;
                }
            }
        }
    }

    let fields: Map<String, Value> = top_fields
        .into_iter()
        .map(|(k, v)| (k, json!(v.into_iter().collect::<Vec<_>>())))
        .collect();
    let summary = json!({
        "files": files,
        "lines": lines,
        "parsed": parsed,
        "roundtripOk": roundtrip,
        "errors": errors,
        "sections": sections,
        "phases": phases,
        "bombStates": bomb_states,
        "weapons": weapons.into_iter().collect::<Vec<_>>(),
        "timeoutsSeen": utils,
        "fields": fields,
    });
    println!("{}", serde_json::to_string_pretty(&summary).unwrap());
    if !errors.is_empty() || parsed != lines {
        std::process::exit(1);
    }
}

trait MapPhaseLabel {
    fn phase_label(&self) -> String;
}

impl MapPhaseLabel for gegenschlag_gsi::model::Map {
    fn phase_label(&self) -> String {
        format!("{:?}", self.phase).to_lowercase()
    }
}
