//! End-to-end tests spawning the real `gegenschlag-engine` binary and speaking
//! NDJSON over stdio plus posting synthetic GSI fixtures to the loopback port.

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const ENGINE_BIN: &str = env!("CARGO_BIN_EXE_gegenschlag-engine");

struct EngineProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: Receiver<Value>,
    events: Vec<Value>,
    history: Vec<Value>,
    stderr: Arc<Mutex<String>>,
    next_id: u64,
}

impl EngineProcess {
    fn spawn(args: &[String]) -> Self {
        let mut child = Command::new(ENGINE_BIN)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn gegenschlag-engine");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr_pipe = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel::<Value>();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                match line {
                    Ok(line) => {
                        if line.trim().is_empty() {
                            continue;
                        }
                        let value: Value = serde_json::from_str(&line)
                            .unwrap_or_else(|err| panic!("non-JSON stdout line {line:?}: {err}"));
                        if tx.send(value).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        });
        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_clone = stderr.clone();
        thread::spawn(move || {
            let reader = BufReader::new(stderr_pipe);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let mut guard = stderr_clone.lock().unwrap();
                guard.push_str(&line);
                guard.push('\n');
            }
        });
        Self {
            child,
            stdin,
            rx,
            events: Vec::new(),
            history: Vec::new(),
            stderr,
            next_id: 1,
        }
    }

    fn send_request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let line = json!({"id": id, "method": method, "params": params}).to_string();
        self.write_line(&line);
        self.wait_for_response(id, Duration::from_secs(10))
    }

    fn write_line(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("stdin open");
        stdin.write_all(line.as_bytes()).unwrap();
        stdin.write_all(b"\n").unwrap();
        stdin.flush().unwrap();
    }

    fn wait_for_response(&mut self, id: u64, timeout: Duration) -> Value {
        let deadline = Instant::now() + timeout;
        let target = json!(id);
        loop {
            if let Some(pos) = self
                .events
                .iter()
                .position(|event| event.get("id") == Some(&target))
            {
                let value = self.events.remove(pos);
                self.history.push(value.clone());
                return value;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(
                !remaining.is_zero(),
                "timed out waiting for response id {id}; events={:?}",
                self.events
            );
            match self.rx.recv_timeout(remaining) {
                Ok(value) => {
                    if value.get("id") == Some(&target) {
                        self.history.push(value.clone());
                        return value;
                    }
                    self.history.push(value.clone());
                    self.events.push(value);
                }
                Err(RecvTimeoutError::Timeout) => panic!("timed out waiting for response id {id}"),
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("engine stdout closed while waiting for response id {id}")
                }
            }
        }
    }

    fn wait_for_event(&mut self, event_name: &str, timeout: Duration) -> Value {
        self.wait_for_event_where(event_name, timeout, |_| true)
    }

    fn wait_for_event_where(
        &mut self,
        event_name: &str,
        timeout: Duration,
        predicate: impl Fn(&Value) -> bool,
    ) -> Value {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(pos) = self.events.iter().position(|event| {
                event.get("event").and_then(Value::as_str) == Some(event_name) && predicate(event)
            }) {
                let value = self.events.remove(pos);
                return value;
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .unwrap_or(Duration::ZERO);
            assert!(
                !remaining.is_zero(),
                "timed out waiting for event {event_name}; events={:?}",
                self.events
            );
            match self.rx.recv_timeout(remaining) {
                Ok(value) => {
                    self.history.push(value.clone());
                    self.events.push(value);
                }
                Err(RecvTimeoutError::Timeout) => {
                    panic!("timed out waiting for event {event_name}")
                }
                Err(RecvTimeoutError::Disconnected) => {
                    panic!("engine stdout closed while waiting for event {event_name}")
                }
            }
        }
    }

    fn finish(mut self) -> (i32, String, Vec<Value>) {
        let response = self.send_request("shutdown", json!({}));
        assert_eq!(response["ok"], true, "shutdown response: {response}");
        drop(self.stdin.take());
        let status = self.child.wait().expect("wait engine");
        thread::sleep(Duration::from_millis(100));
        let stderr = self.stderr.lock().unwrap().clone();
        let mut all = self.history.clone();
        all.extend(self.events.iter().cloned());
        (status.code().unwrap_or(-1), stderr, all)
    }
}

impl Drop for EngineProcess {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn fixture_value(name: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/gsi/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&text).unwrap()
}

fn with_auth(mut value: Value, token: &str) -> Value {
    value["auth"] = json!({"token": token});
    value
}

fn post_json(port: u16, body: &Value) -> u16 {
    let bytes = serde_json::to_vec(body).unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let head = format!(
        "POST / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        bytes.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(&bytes).unwrap();
    stream.flush().unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0)
}

fn read_token(data_dir: &std::path::Path) -> String {
    let raw = std::fs::read_to_string(data_dir.join("gsi.json")).unwrap();
    let value: Value = serde_json::from_str(&raw).unwrap();
    value["token"].as_str().unwrap().to_string()
}

fn data_args(tmp: &TempDir, no_auth: bool) -> Vec<String> {
    let mut args = vec![
        "--data-dir".to_string(),
        tmp.path().join("data").to_string_lossy().to_string(),
        "--port".to_string(),
        "0".to_string(),
    ];
    if no_auth {
        args.push("--no-auth".to_string());
    }
    args
}

fn configure_cfg(engine: &mut EngineProcess, cfg_dir: &std::path::Path) -> (Value, u16, String) {
    let response = engine.send_request(
        "gsi.configure",
        json!({"cfgDir": cfg_dir.to_string_lossy()}),
    );
    assert_eq!(response["ok"], true, "configure response: {response}");
    let result = response["result"].clone();
    assert_eq!(result["changed"], true);
    assert_eq!(result["running"], true);
    assert_eq!(result["cfgInstalled"], true);
    assert_eq!(result["cfgMatchesCurrent"], true);
    assert_eq!(result["requiresCs2Restart"], true);
    let port = result["port"].as_u64().unwrap() as u16;
    assert!(port > 0);
    assert_eq!(result["boundAddr"], json!(format!("127.0.0.1:{port}")));
    assert!(result["cfgPath"]
        .as_str()
        .unwrap()
        .ends_with("gamestate_integration_Gegenschlag.cfg"));
    (result, port, format!("127.0.0.1:{port}"))
}

#[test]
fn protocol_handshake_configure_uninstall_and_cfg_guards() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("game/csgo/cfg");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let training_cfg = cfg_dir.join("gamestate_integration_demolab.cfg");
    std::fs::write(&training_cfg, "training-gsi-cfg").unwrap();

    let mut engine = EngineProcess::spawn(&data_args(&tmp, false));

    let hello = engine.send_request("hello", json!({"client": "test", "clientVersion": "0.1"}));
    assert_eq!(hello["ok"], true);
    assert_eq!(hello["result"]["engine"], "gegenschlag-engine");
    assert_eq!(hello["result"]["protocol"], 0);
    assert_eq!(hello["result"]["rulesetVersion"], "cs2-2025.12");
    assert!(hello["result"]["features"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f == "gsi"));

    let status = engine.send_request("engine.status", json!({}));
    assert_eq!(status["ok"], true);
    assert_eq!(status["result"]["protocol"], 0);
    assert_eq!(status["result"]["session"]["currentSessionId"], Value::Null);
    assert_eq!(status["result"]["session"]["sessionCount"], 0);
    let gsi_before = &status["result"]["gsi"];
    assert_eq!(gsi_before["running"], true);
    assert_eq!(gsi_before["cfgInstalled"], false);
    assert_eq!(gsi_before["sessionId"], Value::Null);

    let (configured, port, bound) = configure_cfg(&mut engine, &cfg_dir);
    assert!(!configured["warnings"].as_array().unwrap().is_empty());

    // gsi.status event emitted after configure response.
    let event = engine.wait_for_event("gsi.status", Duration::from_secs(3));
    assert_eq!(event["params"]["running"], true);
    assert_eq!(event["params"]["port"], port);
    assert_eq!(event["params"]["cfgMatchesCurrent"], true);
    let _ = engine.wait_for_event("warning", Duration::from_secs(3));

    let status_event = engine.send_request("gsi.status", json!({}));
    assert_eq!(status_event["ok"], true);
    assert_eq!(status_event["result"]["port"], port);
    assert_eq!(status_event["result"]["boundAddr"], bound);
    assert_eq!(status_event["result"]["cfgInstalled"], true);
    assert_eq!(status_event["result"]["requiresCs2Restart"], true);

    // Inspect written cfg: unique name, no BOM, loopback URI, minimal sections.
    let cfg_path = cfg_dir.join("gamestate_integration_Gegenschlag.cfg");
    let cfg_bytes = std::fs::read(&cfg_path).unwrap();
    assert!(!cfg_bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    let cfg_text = String::from_utf8(cfg_bytes).unwrap();
    assert!(cfg_text.contains(&format!("\"uri\"          \"http://127.0.0.1:{port}/\"")));
    assert!(cfg_text.contains("\"timeout\"      \"5.0\""));
    assert!(cfg_text.contains("\"buffer\"       \"0.1\""));
    assert!(cfg_text.contains("\"throttle\"     \"0.1\""));
    assert!(cfg_text.contains("\"heartbeat\"    \"15.0\""));
    assert!(cfg_text.contains("\"auth\""));
    assert!(cfg_text.contains("\"token\""));
    for section in [
        "provider",
        "map",
        "round",
        "player_id",
        "player_state",
        "player_weapons",
    ] {
        assert!(
            cfg_text.contains(&format!("\"{section}\"")),
            "missing {section}"
        );
    }
    for section in [
        "allplayers_id",
        "allplayers_state",
        "allgrenades",
        "bomb",
        "phase_countdowns",
    ] {
        assert!(
            !cfg_text.contains(&format!("\"{section}\"")),
            "unexpected {section}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(&training_cfg).unwrap(),
        "training-gsi-cfg"
    );

    let token = read_token(&tmp.path().join("data"));
    assert_eq!(token.len(), 32);
    assert!(cfg_text.contains(&token), "cfg should carry auth token");
    let public = engine.send_request("gsi.status", json!({}));
    assert!(
        !public.to_string().contains(&token),
        "token must not be in protocol"
    );

    // Explicit configure error paths surface coded errors and do not corrupt cfg.
    let bad_cfg = engine.send_request(
        "gsi.configure",
        json!({"cfgDir": training_cfg.to_string_lossy()}),
    );
    assert_eq!(bad_cfg["ok"], false);
    assert_eq!(bad_cfg["error"]["code"], "GSI_CFG_WRITE_FAILED");
    let bad_port = engine.send_request("gsi.configure", json!({"port": 70000}));
    assert_eq!(bad_port["ok"], false);
    assert_eq!(bad_port["error"]["code"], "INVALID_REQUEST");
    assert!(
        cfg_path.is_file(),
        "failed configure must keep previous cfg"
    );

    // Bind failure surfaces GSI_BIND_FAILED and keeps the previous listener running.
    let squatter = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let busy_port = squatter.local_addr().unwrap().port();
    let bind_fail = engine.send_request("gsi.configure", json!({"port": busy_port}));
    assert_eq!(bind_fail["ok"], false);
    assert_eq!(bind_fail["error"]["code"], "GSI_BIND_FAILED");
    let still_running = engine.send_request("gsi.status", json!({}));
    assert_eq!(still_running["result"]["running"], true);
    assert_eq!(still_running["result"]["port"], port);
    assert_eq!(still_running["result"]["cfgMatchesCurrent"], true);
    assert!(!still_running["result"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "GSI_BIND_FAILED"));
    drop(squatter);

    let uninstall = engine.send_request("gsi.uninstall", json!({}));
    assert_eq!(uninstall["ok"], true);
    assert_eq!(uninstall["result"]["removed"], true);
    assert_eq!(uninstall["result"]["cfgInstalled"], false);
    assert!(!cfg_path.exists());
    assert!(training_cfg.exists(), "must never remove training cfg");
    assert_eq!(
        std::fs::read_to_string(&training_cfg).unwrap(),
        "training-gsi-cfg"
    );
    let _ = engine.wait_for_event("gsi.status", Duration::from_secs(3));

    let unknown = engine.send_request("does.not.exist", json!({}));
    assert_eq!(unknown["ok"], false);
    assert_eq!(unknown["error"]["code"], "UNKNOWN_METHOD");

    let invalid = engine.send_request("session.replay", json!({}));
    assert_eq!(invalid["ok"], false);
    assert_eq!(invalid["error"]["code"], "INVALID_REQUEST");

    let vision = engine.send_request("vision.status", json!({}));
    assert_eq!(
        vision["result"],
        json!({"available": false, "provider": "stub", "capabilities": []})
    );
    let rules = engine.send_request("rules.get", json!({}));
    assert_eq!(rules["result"]["rulesetVersion"], "cs2-2025.12");
    assert_eq!(rules["result"]["prices"]["AK-47"], 2700);

    let (code, stderr, history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(!stderr.contains(&token), "token leaked to stderr: {stderr}");
    let hist_text = serde_json::to_string(&history).unwrap();
    assert!(
        !hist_text.contains(&token),
        "token leaked to stdout protocol"
    );
    assert!(!tmp
        .path()
        .join("data/sessions")
        .read_dir()
        .unwrap()
        .any(|e| e.is_ok()));
}

#[test]
fn auth_payload_snapshot_manual_roundtrip_and_no_token_leaks() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, false));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);
    let token = read_token(&tmp.path().join("data"));

    // Wrong and missing auth are rejected (403) without polluting state.
    assert_eq!(
        post_json(
            port,
            &with_auth(fixture_value("live_player"), "wrong-token")
        ),
        403
    );
    assert_eq!(post_json(port, &fixture_value("live_player")), 403);
    let warning = engine.wait_for_event_where("warning", Duration::from_secs(3), |event| {
        event["params"]["code"] == "GSI_AUTH_REJECTED"
    });
    assert_eq!(warning["params"]["code"], "GSI_AUTH_REJECTED");
    assert!(warning["params"]["message"]
        .as_str()
        .unwrap()
        .contains("Rejected"));
    assert!(!warning.to_string().contains(&token));

    let list = engine.send_request("session.list", json!({}));
    assert_eq!(list["result"]["sessions"], json!([]));
    let state = engine.send_request("economy.getState", json!({}));
    assert_eq!(state["result"], Value::Null);
    let status = engine.send_request("gsi.status", json!({}));
    assert_eq!(status["result"]["payloadCount"], 0);
    assert_eq!(status["result"]["sessionId"], Value::Null);

    // Valid fixture with auth token is accepted and persisted.
    let live = with_auth(fixture_value("live_player"), &token);
    assert_eq!(post_json(port, &live), 200);
    let snapshot_event =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["localPlayer"]["name"]["value"] == "alice"
        });
    let snapshot = &snapshot_event["params"];
    assert_eq!(snapshot["rulesetVersion"], "cs2-2025.12");
    assert_eq!(snapshot["match"]["map"]["value"], "de_dust2");
    assert_eq!(snapshot["match"]["map"]["source"], "gsi");
    assert_eq!(snapshot["localPlayer"]["money"]["value"], 3500);
    assert_eq!(snapshot["localPlayer"]["money"]["source"], "gsi");
    assert_eq!(snapshot["localPlayer"]["side"]["value"], "CT");
    assert_eq!(snapshot["team"]["knownPlayers"]["value"], 1);
    assert_eq!(snapshot["team"]["unknownSlots"]["value"], 4);
    assert_eq!(snapshot["team"]["buyTag"]["value"], "full");
    assert_eq!(snapshot["enemyTeam"]["known"]["value"], false);
    assert_eq!(
        snapshot["enemyTeam"]["estimatedAverageMoney"]["value"],
        Value::Null
    );
    assert_eq!(
        snapshot["enemyTeam"]["estimatedAverageMoney"]["source"],
        "unknown"
    );
    assert_eq!(
        snapshot["projection"]["nextRound"]["ifWin"]["totalMoney"]["value"],
        6750
    );
    assert_eq!(
        snapshot["projection"]["nextRound"]["ifLoss"]["totalMoney"]["value"],
        4900
    );
    assert!(snapshot["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["path"] == "enemyTeam.estimatedAverageMoney"));
    assert!(snapshot["suggestions"].as_array().unwrap().iter().any(|s| {
        s["id"] == "team-buy"
            && s["recommendation"]["value"] == "half_buy"
            && s["recommendation"]["source"] == "inferred"
    }));
    assert_eq!(snapshot["gsi"]["payloadCount"], 1);
    assert_eq!(snapshot["gsi"]["connected"], true);

    let list = engine.send_request("session.list", json!({}));
    let sessions = list["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    let session_id = sessions[0]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(sessions[0]["mapName"], "de_dust2");
    assert_eq!(sessions[0]["payloadCount"], 1);
    assert_eq!(sessions[0]["localSteamId"], "76561198000000001");
    assert_eq!(sessions[0]["side"], "CT");

    // Inspect raw store files; auth token must not be persisted in payload log.
    let session_dir = tmp.path().join("data/sessions").join(&session_id);
    assert!(session_dir.join("meta.json").is_file());
    assert!(session_dir.join("payloads.ndjson").is_file());
    assert!(session_dir.join("events.ndjson").is_file());
    let payload_text = std::fs::read_to_string(session_dir.join("payloads.ndjson")).unwrap();
    assert_eq!(payload_text.lines().count(), 1);
    assert!(
        !payload_text.contains(&token),
        "raw payload log must not contain token"
    );
    let payload_entry: Value = serde_json::from_str(payload_text.lines().next().unwrap()).unwrap();
    assert_eq!(payload_entry["seq"], 1);
    assert!(payload_entry["raw"].get("auth").is_none());

    // Manual get/set/clear round trip.
    let manual_get = engine.send_request("manual.get", json!({}));
    assert_eq!(manual_get["result"]["sessionId"], session_id);
    assert_eq!(manual_get["result"]["overrides"], json!({}));
    assert_eq!(manual_get["result"]["updatedAtMs"], Value::Null);

    let overrides = json!({
        "localPlayer": {"money": 4200, "helmet": false},
        "teammates": {
            "76561198000000002": {"name": "bob", "money": 4000, "equipmentValue": 4800, "buyTag": "full", "side": "CT"}
        },
        "enemyTeam": {"averageMoney": 4500, "equipmentValue": 5100, "buyTag": "full"},
        "notes": "test override",
        "assumptions": ["synthetic test"]
    });
    let manual_set = engine.send_request("manual.set", json!({"overrides": overrides}));
    assert_eq!(manual_set["ok"], true, "manual.set: {manual_set}");
    let updated = &manual_set["result"];
    assert_eq!(
        updated["localPlayer"]["money"]["value"], 3500,
        "GSI direct fact wins"
    );
    assert_eq!(updated["localPlayer"]["money"]["source"], "gsi");
    assert_eq!(updated["localPlayer"]["helmet"]["value"], true);
    assert_eq!(updated["overrides"]["active"], true);
    let conflicts = updated["overrides"]["conflicts"].as_array().unwrap();
    assert!(conflicts.iter().any(|c| c["path"] == "localPlayer.money"));
    assert!(conflicts.iter().any(|c| c["path"] == "localPlayer.helmet"));
    assert_eq!(updated["team"]["knownPlayers"]["value"], 2);
    assert_eq!(updated["team"]["unknownSlots"]["value"], 3);
    let bob = updated["team"]["players"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"]["value"] == "bob")
        .unwrap();
    assert_eq!(bob["money"]["value"], 4000);
    assert_eq!(bob["money"]["source"], "manual");
    assert_eq!(updated["enemyTeam"]["known"]["value"], true);
    assert_eq!(updated["enemyTeam"]["estimatedAverageMoney"]["value"], 4500);
    assert_eq!(
        updated["enemyTeam"]["estimatedAverageMoney"]["source"],
        "manual"
    );
    assert_eq!(updated["enemyTeam"]["buyTag"]["value"], "full");
    assert_eq!(
        updated["suggestions"][0]["inputs"]["enemyBuyTag"]["value"],
        "full"
    );
    let manual_event = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));
    assert_eq!(manual_event["params"]["overrides"]["active"], true);
    assert_eq!(
        manual_event["params"]["enemyTeam"]["buyTag"]["value"],
        "full"
    );

    let manual_get_after = engine.send_request("manual.get", json!({}));
    assert_eq!(manual_get_after["result"]["overrides"], overrides);
    assert!(manual_get_after["result"]["updatedAtMs"].is_u64());
    let overrides_file = std::fs::read_to_string(session_dir.join("overrides.json")).unwrap();
    assert!(overrides_file.contains("enemyTeam"));
    assert!(!overrides_file.contains(&token));

    let replay = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(replay["ok"], true, "replay: {replay}");
    assert_eq!(replay["result"]["payloadCount"], 1);
    assert_eq!(
        replay["result"]["snapshot"]["localPlayer"]["money"]["value"],
        3500
    );
    assert_eq!(replay["result"]["snapshot"]["overrides"]["active"], true);
    let replay_get = engine.send_request("economy.getState", json!({"sessionId": session_id}));
    assert_eq!(replay_get["result"]["sessionId"], session_id);
    assert_eq!(
        replay_get["result"]["localPlayer"]["name"]["value"],
        "alice"
    );

    let manual_clear = engine.send_request("manual.clear", json!({}));
    assert_eq!(manual_clear["ok"], true);
    assert_eq!(manual_clear["result"]["overrides"]["active"], false);
    assert_eq!(manual_clear["result"]["overrides"]["conflicts"], json!([]));
    assert_eq!(manual_clear["result"]["enemyTeam"]["known"]["value"], false);
    assert_eq!(
        manual_clear["result"]["localPlayer"]["money"]["value"],
        3500
    );
    let _ = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));

    let (code, stderr, history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(!stderr.contains(&token), "token leaked to stderr");
    let hist_text = serde_json::to_string(&history).unwrap();
    assert!(
        !hist_text.contains(&token),
        "token leaked to stdout protocol"
    );
    // Check all session files (including latest/events) do not contain token.
    for entry in std::fs::read_dir(&session_dir).unwrap() {
        let path = entry.unwrap().path();
        let text = std::fs::read(&path).unwrap();
        let text = String::from_utf8_lossy(&text);
        assert!(
            !text.contains(&token),
            "token leaked into session file {}",
            path.display()
        );
    }
}

#[test]
fn round_ledger_spectating_boundaries_and_noauth_fixture_mode() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    for name in [
        "live_player",
        "round_over_ct_defuse",
        "freezetime_round6",
        "spectating_teammate",
    ] {
        assert_eq!(post_json(port, &fixture_value(name)), 200, "fixture {name}");
    }

    // Wait until a snapshot reflects the final spectating fixture.
    let snapshot_event =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["localPlayer"]["watching"]["value"] == true
        });
    let snapshot = &snapshot_event["params"];
    assert_eq!(snapshot["localPlayer"]["name"]["value"], "alice");
    assert_eq!(snapshot["localPlayer"]["money"]["value"], 4900);
    let ledger = snapshot["projection"]["ledger"].as_array().unwrap();
    assert!(
        !ledger.is_empty(),
        "expected observed completed round ledger"
    );
    let round5 = ledger.iter().find(|e| e["round"] == 5).unwrap();
    assert_eq!(round5["winner"]["value"], "CT");
    assert_eq!(round5["localOutcome"]["value"], "win");
    assert_eq!(round5["observedMoneyDelta"]["value"], 1400);
    assert_eq!(snapshot["gsi"]["payloadCount"], 4);

    let list = engine.send_request("session.list", json!({}));
    let sessions = list["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    let first_session = sessions[0]["sessionId"].as_str().unwrap().to_string();
    assert_eq!(sessions[0]["payloadCount"], 4);
    assert_eq!(sessions[0]["roundsSeen"], 2);

    let session_dir = tmp.path().join("data/sessions").join(&first_session);
    let payloads = std::fs::read_to_string(session_dir.join("payloads.ndjson")).unwrap();
    assert_eq!(payloads.lines().count(), 4);
    let meta: Value =
        serde_json::from_str(&std::fs::read_to_string(session_dir.join("meta.json")).unwrap())
            .unwrap();
    assert_eq!(meta["payloadCount"], 4);
    assert_eq!(meta["format"], 0);
    assert!(session_dir.join("latest.json").is_file());
    let events = std::fs::read_to_string(session_dir.join("events.ndjson")).unwrap();
    assert!(events.contains("round.recorded"));

    // Map change creates a new session and marks the old one ended.
    let mut mirage = fixture_value("live_player");
    mirage["map"]["name"] = json!("de_mirage");
    assert_eq!(post_json(port, &mirage), 200);
    let new_snapshot =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["sessionId"].as_str() != Some(first_session.as_str())
                && event["params"]["match"]["map"]["value"] == "de_mirage"
        });
    let session2 = new_snapshot["params"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    assert_ne!(session2, first_session);
    assert_eq!(new_snapshot["params"]["gsi"]["payloadCount"], 1);

    let list2 = engine.send_request("session.list", json!({}));
    let sessions2 = list2["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions2.len(), 2);
    let old = sessions2
        .iter()
        .find(|s| s["sessionId"] == first_session)
        .unwrap();
    assert!(old["endedAtMs"].is_u64());
    let latest = sessions2
        .iter()
        .find(|s| s["sessionId"] == session2)
        .unwrap();
    assert_eq!(latest["mapName"], "de_mirage");
    assert_eq!(latest["payloadCount"], 1);

    let replay = engine.send_request("session.replay", json!({"sessionId": first_session}));
    assert_eq!(replay["ok"], true, "replay: {replay}");
    assert_eq!(replay["result"]["payloadCount"], 4);
    assert_eq!(
        replay["result"]["snapshot"]["localPlayer"]["watching"]["value"],
        true
    );
    assert_eq!(
        replay["result"]["snapshot"]["projection"]["ledger"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
}

#[test]
fn cli_help_version_and_selftest_modes() {
    let version = Command::new(ENGINE_BIN).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert!(String::from_utf8_lossy(&version.stdout).contains("gegenschlag-engine"));
    let help = Command::new(ENGINE_BIN).arg("--help").output().unwrap();
    assert!(help.status.success());
    assert!(String::from_utf8_lossy(&help.stdout).contains("--data-dir"));
    let selftest = Command::new(ENGINE_BIN).arg("--selftest").output().unwrap();
    assert!(
        selftest.status.success(),
        "selftest stderr: {}",
        String::from_utf8_lossy(&selftest.stderr)
    );
    assert!(String::from_utf8_lossy(&selftest.stdout).contains("selftest ok"));
    let bad = Command::new(ENGINE_BIN).arg("--bogus").output().unwrap();
    assert_eq!(bad.status.code(), Some(2));
}

#[test]
fn manual_override_alignment_with_demolab_schema_and_effective_snapshot() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);
    assert_eq!(post_json(port, &fixture_value("live_player")), 200);
    let _initial =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["localPlayer"]["name"]["value"] == "alice"
        });

    let overrides = json!({
        "localPlayer": {"money": 3000, "name": "Me (manual)", "buyTag": "pistol", "notes": "local manual note"},
        "teammates": {
            "76561198000000002": {
                "name": "bob", "side": "CT", "money": 4000, "equipmentValue": 4800,
                "buyTag": "full", "armor": 100, "helmet": true, "defuseKit": false,
                "alive": true, "notes": "teammate note"
            }
        },
        "team": {
            "label": "Stack", "side": "CT", "averageMoney": 1800, "equipmentValue": 1900,
            "buyTag": "eco", "weapons": ["weapon_m4a1"], "armor": 100, "helmet": true,
            "defuseKit": true, "alive": true, "notes": "team note"
        },
        "enemyTeam": {
            "label": "Enemy team", "side": "T", "averageMoney": 3200, "equipmentValue": 2100,
            "buyTag": "force", "weapons": ["ak47", "flashbang"], "armor": 100, "helmet": true,
            "defuseKit": false, "alive": true, "notes": "estimated from buy pattern",
            "players": {
                "enemy-1": {
                    "name": "e1", "money": 3500, "equipmentValue": 3600,
                    "buyTag": "force", "notes": "enemy player note"
                }
            }
        },
        "notes": "estimated after eco",
        "assumptions": "keep assumption"
    });
    let response = engine.send_request("manual.set", json!({"overrides": overrides}));
    assert_eq!(response["ok"], true, "manual.set failed: {response}");
    let snapshot = &response["result"];

    // GSI stays authoritative for local direct facts with conflicts recorded.
    assert_eq!(snapshot["localPlayer"]["money"]["value"], 3500);
    assert_eq!(snapshot["localPlayer"]["money"]["source"], "gsi");
    assert_eq!(snapshot["localPlayer"]["name"]["value"], "alice");
    assert!(snapshot["overrides"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["path"] == "localPlayer.money" && c["gsi"] == 3500 && c["manual"] == 3000));
    assert!(snapshot["overrides"]["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c["path"] == "localPlayer.name" && c["gsi"] == "alice"));

    // Manual-only local fields and arbitrary buy tags are accepted and surfaced.
    assert_eq!(snapshot["localPlayer"]["buyTag"]["value"], "pistol");
    assert_eq!(snapshot["localPlayer"]["buyTag"]["source"], "manual");
    assert_eq!(snapshot["localPlayer"]["notes"], "local manual note");

    // Team aggregate manual fields are surfaced with manual provenance.
    let team = &snapshot["team"];
    assert_eq!(team["label"]["value"], "Stack");
    assert_eq!(team["label"]["source"], "manual");
    assert_eq!(team["side"]["value"], "CT");
    assert_eq!(team["averageMoney"]["value"], 1800);
    assert_eq!(team["averageMoney"]["source"], "manual");
    assert_eq!(team["equipmentValue"]["value"], 1900);
    assert_eq!(team["equipmentValue"]["source"], "manual");
    assert_eq!(team["buyTag"]["value"], "eco");
    assert_eq!(team["buyTag"]["source"], "manual");
    assert_eq!(team["weapons"]["value"], json!(["weapon_m4a1"]));
    assert_eq!(team["weapons"]["source"], "manual");
    assert_eq!(team["armor"]["value"], 100);
    assert_eq!(team["armor"]["source"], "manual");
    assert_eq!(team["helmet"]["value"], true);
    assert_eq!(team["defuseKit"]["value"], true);
    assert_eq!(team["alive"]["value"], true);
    assert_eq!(team["notes"], "team note");
    assert_eq!(team["assumptions"], json!(["keep assumption"]));

    let bob = team["players"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"]["value"] == "bob")
        .unwrap();
    assert_eq!(bob["money"]["value"], 4000);
    assert_eq!(bob["money"]["source"], "manual");
    assert_eq!(bob["buyTag"]["value"], "full");
    assert_eq!(bob["buyTag"]["source"], "manual");
    assert_eq!(bob["notes"], "teammate note");

    // Enemy manual fields/estimates are surfaced separately from GSI facts.
    let enemy = &snapshot["enemyTeam"];
    assert_eq!(enemy["known"]["value"], true);
    assert_eq!(enemy["known"]["source"], "manual");
    assert_eq!(enemy["label"]["value"], "Enemy team");
    assert_eq!(enemy["side"]["value"], "T");
    assert_eq!(enemy["side"]["source"], "manual");
    assert_eq!(enemy["estimatedAverageMoney"]["value"], 3200);
    assert_eq!(enemy["estimatedAverageMoney"]["source"], "manual");
    assert_eq!(enemy["estimatedEquipmentValue"]["value"], 2100);
    assert_eq!(enemy["estimatedEquipmentValue"]["source"], "manual");
    assert_eq!(enemy["buyTag"]["value"], "force");
    assert_eq!(enemy["buyTag"]["source"], "manual");
    assert_eq!(enemy["weapons"]["value"], json!(["ak47", "flashbang"]));
    assert_eq!(enemy["armor"]["value"], 100);
    assert_eq!(enemy["helmet"]["value"], true);
    assert_eq!(enemy["defuseKit"]["value"], false);
    assert_eq!(enemy["alive"]["value"], true);
    assert_eq!(enemy["notes"], "estimated from buy pattern");
    assert!(enemy["assumptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a == "keep assumption"));
    let enemy_player = &enemy["players"][0];
    assert_eq!(enemy_player["name"]["value"], "e1");
    assert_eq!(enemy_player["money"]["value"], 3500);
    assert_eq!(enemy_player["buyTag"]["value"], "force");
    assert_eq!(enemy_player["notes"], "enemy player note");
    assert_eq!(snapshot["enemyEstimates"]["averageMoney"]["value"], 3200);
    assert_eq!(
        snapshot["enemyEstimates"]["averageMoney"]["source"],
        "manual"
    );
    assert_eq!(snapshot["enemyEstimates"]["buyTag"]["value"], "force");
    assert_eq!(
        snapshot["suggestions"][0]["inputs"]["enemyBuyTag"]["value"],
        "force"
    );
    assert_eq!(snapshot["overrides"]["active"], true);
    assert!(snapshot["overrides"]["updatedAtMs"].is_u64());

    // Stored overrides preserve the raw document (string assumptions kept).
    let got = engine.send_request("manual.get", json!({}));
    assert_eq!(got["result"]["overrides"]["assumptions"], "keep assumption");
    assert_eq!(got["result"]["overrides"]["team"]["label"], "Stack");
    assert_eq!(
        got["result"]["overrides"]["enemyTeam"]["label"],
        "Enemy team"
    );
    assert_eq!(
        got["result"]["overrides"]["localPlayer"]["buyTag"],
        "pistol"
    );

    let cleared = engine.send_request("manual.clear", json!({}));
    assert_eq!(cleared["ok"], true);
    assert_eq!(cleared["result"]["overrides"]["active"], false);
    assert_eq!(cleared["result"]["enemyTeam"]["known"]["value"], false);
    assert_eq!(cleared["result"]["team"]["label"]["value"], Value::Null);

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
}
