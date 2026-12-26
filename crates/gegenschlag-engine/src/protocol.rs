//! NDJSON stdio protocol v0 server and transport framing.

use crate::capture_runtime::CaptureEvent;
use crate::engine::{Engine, PendingEvent};
use gegenschlag_gsi::RawGsiPayload;
use serde_json::{json, Value};
use std::io::Write;
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;

/// Max inbound protocol line length (2 MiB).
pub const MAX_PROTOCOL_LINE_BYTES: usize = 2 * 1024 * 1024;

/// Protocol error response payload.
#[derive(Clone, Debug, PartialEq)]
pub struct ProtocolError {
    /// Stable error code.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// Optional details object.
    pub details: Option<Value>,
}

impl ProtocolError {
    /// Construct an error with code/message/details.
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details,
        }
    }

    /// `INVALID_REQUEST` helper.
    pub fn invalid_request(message: impl Into<String>) -> Self {
        Self::new("INVALID_REQUEST", message, None)
    }

    /// `INTERNAL_ERROR` helper.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("INTERNAL_ERROR", message, None)
    }

    /// Serialize to `{code,message,details?}`.
    pub fn to_value(&self) -> Value {
        let mut value = json!({"code": self.code, "message": self.message});
        if let Some(details) = &self.details {
            value["details"] = details.clone();
        }
        value
    }
}

enum LoopMsg {
    Line(String),
    Payload(Box<RawGsiPayload>),
    Capture(Box<CaptureEvent>),
    Eof,
    Signal,
}

fn write_json_line(value: &Value) -> std::io::Result<()> {
    let line = serde_json::to_string(value)
        .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
    let stdout = std::io::stdout();
    let mut lock = stdout.lock();
    lock.write_all(line.as_bytes())?;
    lock.write_all(b"\n")?;
    lock.flush()
}

fn response_ok(id: Value, result: Value) -> Value {
    json!({"id": id, "ok": true, "result": result})
}

fn response_err(id: Value, error: &ProtocolError) -> Value {
    json!({"id": id, "ok": false, "error": error.to_value()})
}

fn drain_events(engine: &mut Engine) {
    let events: Vec<PendingEvent> = std::mem::take(&mut engine.pending_events);
    for event in events {
        engine.event_seq = engine.event_seq.saturating_add(1);
        let seq = engine.event_seq;
        let msg = json!({"event": event.event, "seq": seq, "params": event.params});
        if write_json_line(&msg).is_err() {
            break;
        }
    }
}

fn parse_id(value: &Value) -> Option<Value> {
    match value {
        Value::String(s) if !s.is_empty() => Some(value.clone()),
        Value::Number(_) => Some(value.clone()),
        _ => None,
    }
}

fn optional_session_id(params: &Value) -> Result<Option<&str>, ProtocolError> {
    match params.get("sessionId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(ProtocolError::invalid_request("sessionId must be a string")),
    }
}

fn required_session_id(params: &Value) -> Result<&str, ProtocolError> {
    match optional_session_id(params)? {
        Some(id) => Ok(id),
        None => Err(ProtocolError::invalid_request("sessionId is required")),
    }
}

/// Execute one request line; returns `true` when shutdown was requested.
async fn handle_line(engine: &mut Engine, line: &str) -> bool {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return false;
    }
    if line.len() > MAX_PROTOCOL_LINE_BYTES {
        let err = ProtocolError::invalid_request("protocol line exceeds 2 MiB limit");
        let _ = write_json_line(&response_err(Value::Null, &err));
        return false;
    }
    let parsed: Value = match serde_json::from_str(trimmed) {
        Ok(value) => value,
        Err(err) => {
            let err = ProtocolError::invalid_request(format!("invalid JSON line: {err}"));
            let _ = write_json_line(&response_err(Value::Null, &err));
            return false;
        }
    };
    let object = match parsed.as_object() {
        Some(obj) => obj,
        None => {
            let err = ProtocolError::invalid_request("request must be a JSON object");
            let _ = write_json_line(&response_err(Value::Null, &err));
            return false;
        }
    };
    let id = match object.get("id").and_then(parse_id) {
        Some(id) => id,
        None => {
            let err = ProtocolError::invalid_request(
                "request must include id (non-empty string or number)",
            );
            let _ = write_json_line(&response_err(Value::Null, &err));
            return false;
        }
    };
    let method = match object.get("method").and_then(Value::as_str) {
        Some(method) if !method.is_empty() => method.to_string(),
        _ => {
            let err = ProtocolError::invalid_request("request must include a method string");
            let _ = write_json_line(&response_err(id, &err));
            return false;
        }
    };
    let params = match object.get("params") {
        None | Some(Value::Null) => json!({}),
        Some(value) if value.is_object() => value.clone(),
        Some(_) => {
            let err = ProtocolError::invalid_request("params must be a JSON object");
            let _ = write_json_line(&response_err(id, &err));
            return false;
        }
    };

    let mut shutdown = false;
    let result: Result<Value, ProtocolError> = match method.as_str() {
        "hello" => Ok(Engine::hello_result()),
        "engine.status" => Ok(engine.engine_status_result()),
        "gsi.status" => Ok(engine.gsi_status_result()),
        "gsi.configure" => engine.gsi_configure(params).await,
        "gsi.uninstall" => engine.gsi_uninstall(),
        "economy.getState" => {
            let session = optional_session_id(&params);
            match session {
                Ok(session) => engine.economy_get_state(session),
                Err(err) => Err(err),
            }
        }
        "manual.get" => match optional_session_id(&params) {
            Ok(session) => engine.manual_get(session),
            Err(err) => Err(err),
        },
        "manual.set" => match optional_session_id(&params) {
            Ok(session) => match params.get("overrides") {
                Some(overrides) if overrides.is_object() => {
                    engine.manual_set(session, overrides.clone())
                }
                Some(_) => Err(ProtocolError::invalid_request(
                    "overrides must be a JSON object",
                )),
                None => Err(ProtocolError::invalid_request("overrides is required")),
            },
            Err(err) => Err(err),
        },
        "manual.clear" => match optional_session_id(&params) {
            Ok(session) => engine.manual_set(session, json!({})),
            Err(err) => Err(err),
        },
        "session.list" => Ok(engine.session_list()),
        "session.replay" => match required_session_id(&params) {
            Ok(session) => engine.session_replay(session),
            Err(err) => Err(err),
        },
        "session.smooth" => engine.session_smooth(&params),
        "rules.get" => Ok(engine.rules_get_result()),
        "economy.estimate" => engine.economy_estimate(&params),
        "economy.forecast" => engine.economy_forecast(&params),
        "economy.observe" => match optional_session_id(&params) {
            Ok(session) => engine.economy_observe(session, &params),
            Err(err) => Err(err),
        },
        "economy.smooth" => engine.economy_smooth(&params),
        "economy.strategy" => Ok(engine.economy_strategy()),
        "vision.status" => Ok(engine.vision_status_result()),
        "vision.configure" => engine.vision_configure(params),
        "vision.analyze" => engine.vision_analyze(params).await,
        "capture.status" => Ok(engine.capture_status_result()),
        "capture.preflight" => Ok(engine.capture_preflight_result()),
        "capture.configure" => engine.capture_configure(params).await,
        "capture.start" => engine.capture_start().await,
        "capture.stop" => engine.capture_stop().await,
        "capture.screenshot" => engine.capture_screenshot().await,
        "capture.frames" => match optional_session_id(&params) {
            Ok(session) => engine.capture_frames(session),
            Err(err) => Err(err),
        },
        "capture.frame.get" => engine.capture_frame_get(&params),
        "shutdown" => {
            shutdown = true;
            Ok(json!({"shuttingDown": true}))
        }
        other => Err(ProtocolError::new(
            "UNKNOWN_METHOD",
            format!("Unknown method: {other}"),
            None,
        )),
    };

    let response = match result {
        Ok(result) => response_ok(id, result),
        Err(err) => response_err(id, &err),
    };
    let _ = write_json_line(&response);
    if shutdown {
        return true;
    }
    drain_events(engine);
    false
}

async fn wait_for_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {},
                    _ = term.recv() => {},
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Run the NDJSON protocol loop on stdin/stdout; returns process exit code.
pub async fn run_stdio(engine: &mut Engine) -> i32 {
    let (tx, mut rx) = mpsc::unbounded_channel::<LoopMsg>();

    // Forward GSI payloads into the common loop channel.
    if let Some(mut payload_rx) = engine.take_payload_rx() {
        let payload_tx = tx.clone();
        tokio::spawn(async move {
            while let Some(payload) = payload_rx.recv().await {
                if payload_tx
                    .send(LoopMsg::Payload(Box::new(payload)))
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    // Forward capture worker events into the common loop channel.
    if let Some(mut capture_rx) = engine.take_capture_event_rx() {
        let capture_tx = tx.clone();
        tokio::spawn(async move {
            while let Some(event) = capture_rx.recv().await {
                if capture_tx.send(LoopMsg::Capture(Box::new(event))).is_err() {
                    break;
                }
            }
        });
    }

    // Stdin line reader.
    let stdin_tx = tx.clone();
    tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut reader = tokio::io::BufReader::new(stdin).lines();
        loop {
            match reader.next_line().await {
                Ok(Some(line)) => {
                    if stdin_tx.send(LoopMsg::Line(line)).is_err() {
                        break;
                    }
                }
                Ok(None) => {
                    let _ = stdin_tx.send(LoopMsg::Eof);
                    break;
                }
                Err(err) => {
                    tracing::warn!("stdin read error: {err}");
                    let _ = stdin_tx.send(LoopMsg::Eof);
                    break;
                }
            }
        }
    });

    // Signal handler.
    let signal_tx = tx.clone();
    tokio::spawn(async move {
        wait_for_signal().await;
        let _ = signal_tx.send(LoopMsg::Signal);
    });
    drop(tx);

    let mut ticker = tokio::time::interval(Engine::throttle_interval());
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut shutdown_requested = false;
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Some(LoopMsg::Line(line)) => {
                        if handle_line(engine, &line).await {
                            shutdown_requested = true;
                            break;
                        }
                    }
                    Some(LoopMsg::Payload(payload)) => {
                        engine.process_payload(*payload);
                        drain_events(engine);
                    }
                    Some(LoopMsg::Capture(event)) => {
                        engine.handle_capture_event(*event);
                        drain_events(engine);
                    }
                    Some(LoopMsg::Signal) | Some(LoopMsg::Eof) | None => {
                        break;
                    }
                }
            }
            _ = ticker.tick() => {
                engine.tick();
                drain_events(engine);
            }
        }
    }
    let _ = shutdown_requested;
    engine.shutdown().await;
    0
}

/// Validate that a fixture JSONL line has the expected protocol shape.
pub fn validate_fixture_line(value: &Value) -> Result<(), String> {
    let dir = value
        .get("dir")
        .and_then(Value::as_str)
        .ok_or_else(|| "fixture line missing dir".to_string())?;
    let msg = value
        .get("msg")
        .and_then(Value::as_object)
        .ok_or_else(|| "fixture line missing msg object".to_string())?;
    match dir {
        "c2s" => {
            if !msg.contains_key("id") || !msg.get("method").and_then(Value::as_str).is_some() {
                return Err("c2s fixture message must have id and method".to_string());
            }
        }
        "s2c" => {
            let is_event = msg.get("event").and_then(Value::as_str).is_some()
                && msg.get("seq").and_then(Value::as_u64).is_some();
            let is_response =
                msg.contains_key("id") && (msg.get("ok").and_then(Value::as_bool).is_some());
            if !is_event && !is_response {
                return Err("s2c fixture message must be response or event".to_string());
            }
        }
        other => return Err(format!("unexpected fixture dir: {other}")),
    }
    Ok(())
}

/// Validate a published protocol fixture JSONL file.
pub fn validate_protocol_fixture_file(file_name: &str) -> Result<usize, String> {
    let path = format!(
        "{}/../../fixtures/protocol/{file_name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).map_err(|err| format!("read {path}: {err}"))?;
    let mut count = 0usize;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(line)
            .map_err(|err| format!("fixture {file_name} line {}: {err}", index + 1))?;
        validate_fixture_line(&value)
            .map_err(|err| format!("fixture {file_name} line {}: {err}", index + 1))?;
        count += 1;
    }
    Ok(count)
}

/// Validate the published slice-1 protocol fixture JSONL (used in tests).
pub fn validate_protocol_fixture() -> Result<usize, String> {
    validate_protocol_fixture_file("slice1.jsonl")
}

/// Validate the published slice-2 protocol fixture JSONL.
pub fn validate_protocol_fixture_slice2() -> Result<usize, String> {
    validate_protocol_fixture_file("slice2.jsonl")
}

/// Validate the published slice-3 (OBS capture) protocol fixture JSONL.
pub fn validate_protocol_fixture_slice3() -> Result<usize, String> {
    validate_protocol_fixture_file("slice3.jsonl")
}

/// Validate the published slice-4 (enemy-economy estimator) fixture JSONL.
pub fn validate_protocol_fixture_slice4() -> Result<usize, String> {
    validate_protocol_fixture_file("slice4.jsonl")
}

/// Validate the published slice-5 (generic foundation/adaptive/observations)
/// protocol fixture JSONL.
pub fn validate_protocol_fixture_slice5() -> Result<usize, String> {
    validate_protocol_fixture_file("slice5.jsonl")
}

/// Validate the published slice-6 (saved-session post-match smoothing)
/// protocol fixture JSONL.
pub fn validate_protocol_fixture_slice6() -> Result<usize, String> {
    validate_protocol_fixture_file("slice6.jsonl")
}

/// Validate the published slice-7 (optional local vision runtime) protocol
/// fixture JSONL.
pub fn validate_protocol_fixture_slice7() -> Result<usize, String> {
    validate_protocol_fixture_file("slice7.jsonl")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_serializes_code_message_details() {
        let err = ProtocolError::new(
            "GSI_BIND_FAILED",
            "bind failed",
            Some(json!({"port": 3791})),
        );
        let value = err.to_value();
        assert_eq!(value["code"], "GSI_BIND_FAILED");
        assert_eq!(value["message"], "bind failed");
        assert_eq!(value["details"]["port"], 3791);
        let err = ProtocolError::invalid_request("bad");
        assert_eq!(err.to_value()["code"], "INVALID_REQUEST");
    }

    #[test]
    fn protocol_fixture_slice4_enemy_economy_shape() {
        let count = validate_protocol_fixture_slice4().unwrap();
        assert!(count >= 4);
        let path = format!(
            "{}/../../fixtures/protocol/slice4.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let hello = messages
            .iter()
            .find(|line| line["msg"]["id"] == 1 && line["dir"] == "s2c")
            .unwrap();
        let features = hello["msg"]["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert!(features.contains(&"enemy-economy"));
        let snapshot = messages
            .iter()
            .find(|line| line["msg"]["id"] == 2 && line["dir"] == "s2c")
            .unwrap();
        let enemy = &snapshot["msg"]["result"]["enemyEconomy"];
        assert_eq!(enemy["enemySide"], "T");
        assert_eq!(enemy["method"], "particle_filter");
        assert!(enemy["teamPreBuyMoney"]["point"].is_i64());
        assert!(enemy["teamPreBuyMoney"]["low"].is_i64());
        assert!(enemy["teamBuyTag"]["distribution"]["full"].is_number());
        assert!(enemy["evidence"]["sources"].is_array());
        assert!(enemy["unknowns"].is_array());
        assert!(enemy["estimatorVersion"].is_string());
        assert!(enemy["calibrationVersion"].is_string());
        let manual = messages
            .iter()
            .find(|line| line["msg"]["id"] == 3 && line["dir"] == "s2c")
            .unwrap();
        let manual_enemy = &manual["msg"]["result"]["enemyEconomy"];
        assert_eq!(manual_enemy["teamPostBuyMoney"]["source"], "manual");
        assert_eq!(manual_enemy["teamBuyTag"]["point"], "force");
        assert_eq!(manual_enemy["players"][0]["buyTag"]["source"], "manual");
    }

    #[test]
    fn protocol_fixture_jsonl_is_valid_contract_shapes() {
        let count = validate_protocol_fixture().unwrap();
        assert!(count >= 20, "fixture should include full slice1 transcript");
        let count2 = validate_protocol_fixture_slice2().unwrap();
        assert!(count2 >= 10, "fixture should include slice2 transcript");
        let path = format!(
            "{}/../../fixtures/protocol/slice2.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let hello = messages
            .iter()
            .find(|line| line["msg"]["id"] == 1 && line["dir"] == "s2c")
            .unwrap();
        let features = hello["msg"]["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        for feature in [
            "rules-parity",
            "replay-frames",
            "enemy-priors",
            "calibration",
        ] {
            assert!(features.contains(&feature), "missing feature {feature}");
        }
        let rules = messages
            .iter()
            .find(|line| line["msg"]["id"] == 3 && line["dir"] == "s2c")
            .unwrap();
        assert!(rules["msg"]["result"]["calibration"].is_object());
        assert_eq!(
            rules["msg"]["result"]["parityFixture"]["path"],
            "fixtures/parity/cs2-2025.12.json"
        );
        let snapshot = messages
            .iter()
            .find(|line| line["msg"]["id"] == 4 && line["dir"] == "s2c")
            .unwrap();
        let result = &snapshot["msg"]["result"];
        assert!(result["localPlayer"]["loadout"]["actual"]["tag"].is_string());
        assert!(result["projection"]["local"]["purchasingPower"].is_object());
        assert!(result["projection"]["summary"]["roundsRecorded"].is_object());
        assert!(result["projection"]["ledger"][0]["players"][0]["incomeLines"].is_array());
        assert!(result["enemyEstimates"]["priors"]["buyProbabilities"]["full"].is_object());
        assert_eq!(result["team"]["buyMetrics"]["affordabilityTeamTag"], "half");
        let suggestion_ids: Vec<&str> = result["suggestions"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|s| s["id"].as_str())
            .collect();
        assert!(suggestion_ids.contains(&"team-buy"));
        assert!(suggestion_ids.contains(&"team-drop"));
        assert!(suggestion_ids.contains(&"team-force"));
        let replay = messages
            .iter()
            .find(|line| line["msg"]["id"] == 5 && line["dir"] == "s2c")
            .unwrap();
        assert!(replay["msg"]["result"]["frames"].is_array());
        assert!(replay["msg"]["result"]["events"].is_array());
        assert!(replay["msg"]["result"]["rounds"].is_array());
        assert!(replay["msg"]["result"]["summary"]["frames"].is_u64());
        // Slice 2 transcript covers the same method/event surface as slice 1
        // (relay contract test compatibility with DemoLab's mirror).
        let mut methods = Vec::new();
        let mut events = Vec::new();
        for line in &messages {
            let msg = &line["msg"];
            if line["dir"] == "c2s" {
                if let Some(method) = msg["method"].as_str() {
                    methods.push(method.to_string());
                }
            } else if let Some(event) = msg["event"].as_str() {
                events.push(event.to_string());
            }
        }
        for required in [
            "hello",
            "engine.status",
            "gsi.configure",
            "manual.get",
            "manual.set",
            "session.list",
            "session.replay",
            "vision.status",
            "shutdown",
        ] {
            assert!(
                methods.iter().any(|m| m == required),
                "slice2 missing method {required}"
            );
        }
        for required in ["economy.snapshot", "gsi.status", "warning"] {
            assert!(
                events.iter().any(|e| e == required),
                "slice2 missing event {required}"
            );
        }
    }

    #[test]
    fn protocol_fixture_slice3_covers_capture_contract() {
        let count = validate_protocol_fixture_slice3().unwrap();
        assert!(
            count >= 10,
            "slice3 fixture should include capture transcript"
        );
        let path = format!(
            "{}/../../fixtures/protocol/slice3.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let hello = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 1)
            .unwrap();
        let features = hello["msg"]["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert!(features.contains(&"obs-capture"));
        let mut methods = Vec::new();
        let mut events = Vec::new();
        for line in &messages {
            if line["dir"] == "c2s" {
                if let Some(method) = line["msg"]["method"].as_str() {
                    methods.push(method.to_string());
                }
            } else if let Some(event) = line["msg"]["event"].as_str() {
                events.push(event.to_string());
            }
        }
        for required in [
            "capture.status",
            "capture.preflight",
            "capture.configure",
            "capture.start",
            "capture.screenshot",
            "capture.frames",
            "capture.frame.get",
            "capture.stop",
        ] {
            assert!(
                methods.iter().any(|m| m == required),
                "slice3 missing method {required}"
            );
        }
        assert!(events.iter().any(|e| e == "capture.status"));
        assert!(events.iter().any(|e| e == "capture.frame"));
        let frame = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 6)
            .unwrap();
        assert_eq!(frame["msg"]["result"]["frameId"], 1);
        assert!(frame["msg"]["result"]["correlation"]["deltaMs"].is_i64());
        assert_eq!(
            frame["msg"]["result"]["correlation"]["matchQuality"],
            "within_tolerance"
        );
        assert_eq!(frame["msg"]["result"]["sourceKind"], "xshm_input_v2");
        assert_eq!(frame["msg"]["result"]["roi"]["width"], 1920);
    }

    #[test]
    fn parse_id_validation() {
        assert!(parse_id(&json!(1)).is_some());
        assert!(parse_id(&json!("abc")).is_some());
        assert!(parse_id(&json!("")).is_none());
        assert!(parse_id(&json!(null)).is_none());
        assert!(parse_id(&json!(true)).is_none());
    }
    #[test]
    fn protocol_fixture_slice5_covers_foundation_adaptive_and_observation_contract() {
        let count = validate_protocol_fixture_slice5().unwrap();
        assert!(count >= 8);
        let path = format!(
            "{}/../../fixtures/protocol/slice5.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let hello = messages
            .iter()
            .find(|line| line["msg"]["id"] == 1 && line["dir"] == "s2c")
            .unwrap();
        let features = hello["msg"]["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        for feature in [
            "economy-foundation",
            "economy-forecast",
            "economy-observations",
            "economy-adaptive",
        ] {
            assert!(features.contains(&feature), "missing feature {feature}");
        }
        let strategy = messages
            .iter()
            .find(|line| line["msg"]["id"] == 2 && line["dir"] == "s2c")
            .unwrap();
        assert!(strategy["msg"]["result"]["estimators"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == "generic-rules"));
        assert!(strategy["msg"]["result"]["adaptivePolicy"]["version"].is_string());
        let estimate = messages
            .iter()
            .find(|line| line["msg"]["id"] == 3 && line["dir"] == "s2c")
            .unwrap();
        let first = &estimate["msg"]["result"]["estimates"][0];
        assert_eq!(first["resolved"]["kind"], "team");
        assert!(first["metrics"]["preBuyMoney"]["point"].is_number());
        assert!(first["tags"]["teamBuyTag"]["distribution"].is_object());
        assert!(first["versions"]["strategyId"].is_string());
        let forecast = messages
            .iter()
            .find(|line| line["msg"]["id"] == 4 && line["dir"] == "s2c")
            .unwrap();
        let branch = &forecast["msg"]["result"]["forecasts"][0]["branches"][0];
        assert!(branch["metrics"]["nextRoundPreBuyMoney"]["point"].is_number());
        assert!(branch["scenario"]["label"].is_string());
        let observe = messages
            .iter()
            .find(|line| line["msg"]["id"] == 5 && line["dir"] == "s2c")
            .unwrap();
        assert_eq!(observe["msg"]["result"]["reports"][0]["accepted"], 1);
        assert!(observe["msg"]["result"]["summary"]["rounds"].is_number());
        assert!(observe["msg"]["result"]["adaptivePolicy"]["version"].is_string());
        assert!(observe["msg"]["result"]["behaviorOverlay"]["observations"].is_number());
        assert!(messages
            .iter()
            .any(|line| line["msg"]["event"] == "economy.observation"));
    }

    #[test]
    fn protocol_fixture_slice6_covers_saved_session_smoothing_contract() {
        let count = validate_protocol_fixture_slice6().unwrap();
        assert!(count >= 8);
        let path = format!(
            "{}/../../fixtures/protocol/slice6.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let hello = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 1)
            .unwrap();
        let features = hello["msg"]["result"]["features"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>();
        assert!(features.contains(&"economy-smoothing"));
        let response = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 2)
            .unwrap();
        let result = &response["msg"]["result"];
        assert_eq!(result["postMatch"], true);
        assert_eq!(result["causal"], false);
        assert_eq!(result["deterministic"], true);
        assert_eq!(result["side"], "CT");
        assert!(result["method"].is_string());
        assert!(result["version"].is_string());
        assert_eq!(result["playerMode"], true);
        assert_eq!(result["exactPlayerCaps"], true);
        assert!(result["roster"].is_array());
        assert!(result["selection"]["rounds"].is_array());
        assert!(result["versions"]["rulesetVersion"].is_string());
        assert!(result["inputs"][0]["playerObservations"].is_array());
        assert!(result["rounds"][0]["preBuyMoney"]["point"].is_number());
        assert!(result["rounds"][0]["players"][0]["unknownSlot"].is_boolean());
        assert!(result["unknowns"].is_array());
        let replay = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 3)
            .unwrap();
        let smoothing = &replay["msg"]["result"]["postMatchSmoothing"];
        assert_eq!(smoothing["available"], true);
        assert_eq!(smoothing["postMatch"], true);
        assert_eq!(smoothing["causal"], false);
        assert_eq!(smoothing["latestRound"]["round"], 4);
    }

    #[test]
    fn protocol_fixture_manual_set_response_is_effective_overridden_snapshot() {
        let path = format!(
            "{}/../../fixtures/protocol/slice1.jsonl",
            env!("CARGO_MANIFEST_DIR")
        );
        let text = std::fs::read_to_string(path).unwrap();
        let messages: Vec<Value> = text
            .lines()
            .filter(|line| !line.trim().is_empty())
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect();
        let request = messages
            .iter()
            .find(|line| line["dir"] == "c2s" && line["msg"]["method"] == "manual.set")
            .expect("manual.set request in fixture");
        assert_eq!(
            request["msg"]["params"]["overrides"]["assumptions"],
            "estimated enemy force"
        );
        let response = messages
            .iter()
            .find(|line| line["dir"] == "s2c" && line["msg"]["id"] == 6)
            .expect("manual.set response in fixture");
        assert_eq!(response["msg"]["ok"], true);
        let snapshot = &response["msg"]["result"];
        assert_eq!(snapshot["overrides"]["active"], true);
        assert_eq!(
            snapshot["overrides"]["conflicts"][0]["path"],
            "localPlayer.money"
        );
        assert_eq!(snapshot["localPlayer"]["money"]["value"], 3500);
        assert_eq!(snapshot["localPlayer"]["money"]["source"], "gsi");
        assert_eq!(snapshot["localPlayer"]["notes"], "local guess");
        assert_eq!(snapshot["team"]["label"]["value"], "Stack");
        assert_eq!(snapshot["team"]["averageMoney"]["value"], 3000);
        assert_eq!(snapshot["team"]["averageMoney"]["source"], "manual");
        assert_eq!(snapshot["enemyTeam"]["known"]["value"], true);
        assert_eq!(snapshot["enemyTeam"]["label"]["value"], "Enemy");
        assert_eq!(snapshot["enemyTeam"]["side"]["value"], "T");
        assert_eq!(
            snapshot["enemyTeam"]["estimatedAverageMoney"]["value"],
            4500
        );
        assert_eq!(
            snapshot["enemyTeam"]["estimatedAverageMoney"]["source"],
            "manual"
        );
        assert_eq!(
            snapshot["enemyTeam"]["estimatedEquipmentValue"]["value"],
            5100
        );
        assert_eq!(snapshot["enemyTeam"]["buyTag"]["value"], "full");
        assert_eq!(
            snapshot["enemyTeam"]["weapons"]["value"],
            json!(["weapon_ak47"])
        );
        assert_eq!(snapshot["enemyTeam"]["armor"]["value"], 100);
        assert_eq!(snapshot["enemyTeam"]["helmet"]["value"], true);
        assert_eq!(snapshot["enemyTeam"]["defuseKit"]["value"], false);
        assert_eq!(snapshot["enemyTeam"]["alive"]["value"], true);
        assert_eq!(snapshot["enemyTeam"]["notes"], "estimated from buy pattern");
        assert_eq!(
            snapshot["enemyTeam"]["assumptions"][0],
            "estimated enemy force"
        );
        assert_eq!(snapshot["enemyEstimates"]["averageMoney"]["value"], 4500);
        assert_eq!(
            snapshot["enemyEstimates"]["averageMoney"]["source"],
            "manual"
        );
        assert_eq!(
            snapshot["suggestions"][0]["inputs"]["enemyBuyTag"]["value"],
            "full"
        );
        assert_eq!(
            snapshot["overrides"]["summary"]["localPlayer"]["money"],
            4200
        );
    }
}
