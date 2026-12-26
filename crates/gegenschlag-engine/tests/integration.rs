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
    // Additive detailed enemy-economy estimate from public tracker replay.
    let enemy_economy = &snapshot["enemyEconomy"];
    assert_eq!(enemy_economy["round"], 5);
    assert_eq!(enemy_economy["enemySide"], "T");
    assert_eq!(enemy_economy["rulesetVersion"], "cs2-2025.12");
    assert!(enemy_economy["estimatorVersion"].is_string());
    assert!(enemy_economy["teamPreBuyMoney"]["point"].is_i64());
    assert!(enemy_economy["teamPreBuyMoney"]["low"].is_i64());
    assert!(enemy_economy["teamPreBuyMoney"]["high"].is_i64());
    assert_eq!(enemy_economy["teamPreBuyMoney"]["source"], "inferred");
    assert!(enemy_economy["evidence"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "public"));
    assert!(enemy_economy["unknowns"]
        .as_array()
        .unwrap()
        .iter()
        .any(|u| u["path"] == "enemyTeam.teamPreBuyMoney"));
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
    let updated_enemy_economy = &updated["enemyEconomy"];
    assert_eq!(updated_enemy_economy["teamPostBuyMoney"]["point"], 22500);
    assert_eq!(
        updated_enemy_economy["teamPostBuyMoney"]["source"],
        "manual"
    );
    assert_eq!(updated_enemy_economy["teamEquipValue"]["point"], 25500);
    assert_eq!(updated_enemy_economy["teamEquipValue"]["source"], "manual");
    assert_eq!(updated_enemy_economy["teamBuyTag"]["point"], "full");
    assert_eq!(updated_enemy_economy["teamBuyTag"]["source"], "manual");
    assert!(updated_enemy_economy["evidence"]["sources"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "manual"));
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
    assert_eq!(
        replay["result"]["snapshot"]["enemyEconomy"]["teamPostBuyMoney"]["source"],
        "manual"
    );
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

fn read_fixture_jsonl(name: &str) -> Vec<Value> {
    let path = format!("{}/../../fixtures/gsi/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {path}: {e}"))
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).expect("fixture JSONL line"))
        .collect()
}

fn wait_for_snapshot(engine: &mut EngineProcess, predicate: impl Fn(&Value) -> bool) -> Value {
    engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
        predicate(&event["params"])
    })["params"]
        .clone()
}

#[test]
fn slice2_multi_payload_replay_events_ledger_and_calibration() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    let payloads = read_fixture_jsonl("multi_round_session.jsonl");
    assert_eq!(payloads.len(), 19);
    for payload in &payloads {
        assert_eq!(post_json(port, payload), 200, "post payload");
    }
    // Final warmup after gameover started a new same-map session. Wait for
    // both sessions via session.list first; the old session also begins with a
    // warmup/payloadCount=1 snapshot, so matching only that predicate can race
    // on a loaded CI runner and select the old session.
    let deadline = Instant::now() + Duration::from_secs(10);
    let (sessions, current_session) = loop {
        let list = engine.send_request("session.list", json!({}));
        let sessions = list["result"]["sessions"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if sessions.len() == 2 {
            let current = sessions
                .iter()
                .find(|s| s["payloadCount"] == 1 && s["endedAtMs"].is_null())
                .expect("new active same-map session")["sessionId"]
                .as_str()
                .unwrap()
                .to_string();
            break (sessions, current);
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for gameover->warmup session boundary: {sessions:?}"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let current = wait_for_snapshot(&mut engine, |snap| {
        snap["sessionId"].as_str() == Some(current_session.as_str())
    });
    assert_eq!(current["match"]["phase"]["value"], "warmup");
    assert_eq!(current["match"]["map"]["value"], "de_dust2");
    assert_eq!(current["gsi"]["payloadCount"], 1);
    assert_eq!(sessions.len(), 2, "gameover->warmup boundary: {sessions:?}");
    let first_session = sessions
        .iter()
        .find(|s| s["payloadCount"] == 18)
        .expect("first session with 18 payloads")
        .clone();
    let first_session_id = first_session["sessionId"].as_str().unwrap().to_string();
    assert_ne!(first_session_id, current_session);
    assert!(first_session["endedAtMs"].is_u64());
    assert!(first_session["roundsSeen"].as_u64().unwrap() >= 7);
    assert_eq!(sessions[0]["sessionId"], current_session);
    assert_eq!(sessions[0]["endedAtMs"], Value::Null);

    // Replay is deterministic (same frames/events/snapshot ledger).
    let replay1 = engine.send_request("session.replay", json!({"sessionId": first_session_id}));
    assert_eq!(replay1["ok"], true, "replay: {replay1}");
    let replay2 = engine.send_request("session.replay", json!({"sessionId": first_session_id}));
    assert_eq!(replay2["result"]["frames"], replay1["result"]["frames"]);
    assert_eq!(replay2["result"]["events"], replay1["result"]["events"]);
    assert_eq!(
        replay2["result"]["snapshot"]["projection"]["ledger"],
        replay1["result"]["snapshot"]["projection"]["ledger"]
    );
    let result = &replay1["result"];
    assert_eq!(result["payloadCount"], 18);
    let frames = result["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 18);
    // Partial/delta payload (seq 7) updates state without losing map/round.
    let partial_frame = frames.iter().find(|f| f["seq"] == 7).unwrap();
    assert_eq!(partial_frame["localMoney"], 6000);
    assert_eq!(partial_frame["round"], 3);
    assert_eq!(partial_frame["map"], "de_dust2");
    assert!(partial_frame["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "round.phase"));
    // Half start / overtime events present.
    let event_types: Vec<String> = result["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str().map(str::to_string))
        .collect();
    assert!(event_types.iter().any(|e| e == "session.created"));
    assert!(event_types.iter().any(|e| e == "session.ended"));
    assert!(event_types.iter().any(|e| e == "half.start"));
    assert!(event_types.iter().any(|e| e == "round.recorded"));
    assert!(
        event_types.iter().any(|e| e == "bomb.planted")
            || event_types.iter().any(|e| e == "bomb.defused")
    );

    // Replay events exactly match stored events.ndjson recomputation.
    let session_dir = tmp.path().join("data/sessions").join(&first_session_id);
    let stored_events: Vec<Value> = std::fs::read_to_string(session_dir.join("events.ndjson"))
        .unwrap()
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .collect();
    assert_eq!(
        stored_events,
        result["events"].as_array().unwrap().clone(),
        "events.ndjson must be recomputable from stored payloads"
    );

    // Per-round/player ledger history from multi-payload transitions.
    let ledger = result["snapshot"]["projection"]["ledger"]
        .as_array()
        .unwrap();
    let rounds: Vec<u64> = ledger
        .iter()
        .map(|e| e["round"].as_u64().unwrap())
        .collect();
    assert_eq!(rounds, vec![1, 2, 3, 12, 24, 25, 26]);

    let round1 = ledger.iter().find(|e| e["round"] == 1).unwrap();
    assert_eq!(round1["winner"]["value"], "CT");
    assert_eq!(round1["reason"]["value"], "bomb_defused");
    assert_eq!(round1["planted"]["value"], true);
    assert_eq!(round1["defused"]["value"], true);
    let r1_local = &round1["players"][0];
    assert_eq!(r1_local["estimatedIncome"]["value"], 3500);
    assert_eq!(r1_local["observedMoneyDelta"]["value"], 3500);
    assert_eq!(r1_local["reconciliation"]["difference"]["value"], 0);
    assert!(r1_local["incomeLines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["code"] == "win.round"));

    let round3 = ledger.iter().find(|e| e["round"] == 3).unwrap();
    let r3_local = &round3["players"][0];
    assert_eq!(r3_local["roundKills"]["value"], 1);
    assert_eq!(r3_local["estimatedIncome"]["value"], 3800);
    assert_eq!(r3_local["observedMoneyDelta"]["value"], 3800);
    assert_eq!(r3_local["reconciliation"]["difference"]["value"], 0);
    assert!(r3_local["incomeLines"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l["code"] == "kill.awards" && l["amount"]["source"] == "inferred"));

    // Half-start resets money; the transition is not treated as income.
    let round12 = ledger.iter().find(|e| e["round"] == 12).unwrap();
    let r12_local = &round12["players"][0];
    assert_eq!(round12["winner"]["value"], "CT");
    assert_eq!(r12_local["estimatedIncome"]["value"], 3500);
    assert_eq!(r12_local["observedMoneyDelta"]["value"], Value::Null);
    assert!(r12_local["reconciliation"].is_null());

    // Round 25: T loses overtime half-start, gets $1900 loss override + $600 T defused.
    let round25 = ledger.iter().find(|e| e["round"] == 25).unwrap();
    let r25_local = &round25["players"][0];
    assert_eq!(round25["localSide"]["value"], "T");
    assert_eq!(r25_local["estimatedIncome"]["value"], 2500);
    assert_eq!(r25_local["observedMoneyDelta"]["value"], 2500);
    assert_eq!(r25_local["reconciliation"]["difference"]["value"], 0);
    let r25_codes: Vec<&str> = r25_local["incomeLines"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|l| l["code"].as_str())
        .collect();
    assert!(r25_codes.contains(&"loss.bonus"));
    assert!(r25_codes.contains(&"loss.t_defused"));

    assert_eq!(
        result["snapshot"]["projection"]["summary"]["roundsRecorded"]["value"],
        7
    );
    assert!(result["snapshot"]["projection"]["local"]["purchasingPower"].is_object());
    assert!(result["snapshot"]["localPlayer"]["loadout"]["actual"]["tag"].is_string());
    assert!(result["snapshot"]["team"]["buyMetrics"].is_object());
    assert!(result["snapshot"]["enemyEstimates"]["priors"]["buyProbability"].is_null());
    assert!(result["snapshot"]["enemyEstimates"]["priors"]["buyProbabilities"]["full"].is_object());
    let suggestion_ids: Vec<&str> = result["snapshot"]["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(suggestion_ids, vec!["team-buy", "team-drop", "team-force"]);

    // Current (second) session has its own independent state.
    let current_replay =
        engine.send_request("session.replay", json!({"sessionId": current_session}));
    assert_eq!(current_replay["result"]["payloadCount"], 1);
    assert!(current_replay["result"]["snapshot"]["projection"]["ledger"]
        .as_array()
        .unwrap()
        .is_empty());

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
}

#[test]
fn slice2_calibration_overlay_and_manual_override_feedthrough() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join("calibration.json"),
        serde_json::to_vec(&json!({
            "version": "cal-test-2025.12",
            "rulesetVersion": "cs2-2025.12",
            "enemyPriors": {
                "mid": {
                    "full": 0.1,
                    "half": 0.1,
                    "force": 0.7,
                    "eco": 0.1,
                    "averageMoney": 3000,
                    "moneySpread": 500,
                    "equipmentValue": 2500,
                    "equipmentSpread": 400,
                    "notes": ["local test prior"]
                }
            },
            "drop": {
                "safetyBuffer": 1000,
                "minSurplus": 100,
                "weaponPriority": ["AWP", "AK-47"],
                "recipientNeedBelow": 1500
            },
            "prices": {"AK-47": 2800},
            "rules": {
                "rulesetVersion": "cs2-2025.12",
                "winRewardElimination": 3300
            }
        }))
        .unwrap(),
    )
    .unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    let status = engine.send_request("engine.status", json!({}));
    assert_eq!(
        status["result"]["calibration"]["version"],
        "cal-test-2025.12"
    );
    assert!(status["result"]["calibration"]["source"]
        .as_str()
        .unwrap()
        .ends_with("calibration.json"));
    assert_eq!(status["result"]["retention"]["maxSessions"], Value::Null);

    let rules = engine.send_request("rules.get", json!({}));
    assert_eq!(rules["result"]["rulesetVersion"], "cs2-2025.12");
    assert_eq!(rules["result"]["constants"]["winRewardElimination"], 3300);
    assert_eq!(rules["result"]["prices"]["AK-47"], 2800);
    assert_eq!(rules["result"]["calibrationVersion"], "cal-test-2025.12");
    assert_eq!(rules["result"]["calibration"]["drop"]["safetyBuffer"], 1000);

    assert_eq!(post_json(port, &fixture_value("live_player")), 200);
    let snapshot = wait_for_snapshot(&mut engine, |snap| {
        snap["localPlayer"]["name"]["value"] == "alice"
    });
    assert_eq!(snapshot["calibrationVersion"], "cal-test-2025.12");
    assert!(snapshot["calibrationSource"]
        .as_str()
        .unwrap()
        .ends_with("calibration.json"));
    // Calibrated win reward feeds projection: 3500 current + 3300 = 6800.
    assert_eq!(
        snapshot["projection"]["nextRound"]["ifWin"]["totalMoney"]["value"],
        6800
    );
    // Mid bucket calibrated prior: force probabilities/average.
    let priors = &snapshot["enemyEstimates"]["priors"];
    assert_eq!(priors["buyTag"]["value"], "force");
    assert_eq!(priors["buyTag"]["source"], "inferred");
    assert_eq!(priors["averageMoney"]["value"], 3000);
    assert!(
        (priors["buyProbabilities"]["force"]["value"]
            .as_f64()
            .unwrap()
            - 0.7)
            .abs()
            < 1e-9
    );
    assert_eq!(priors["moneyRange"]["min"]["value"], 2500);
    assert_eq!(priors["moneyRange"]["max"]["value"], 3500);
    assert_eq!(
        snapshot["suggestions"][0]["inputs"]["enemyPriorBuyTag"]["value"],
        "force"
    );

    // Manual teammate + enemy inputs feed suggestions/priors as marked manual values.
    let response = engine.send_request(
        "manual.set",
        json!({"overrides": {
            "teammates": {
                "76561198000000002": {
                    "name": "bob", "side": "CT", "money": 900, "equipmentValue": 200,
                    "buyTag": "eco", "weapons": ["weapon_glock"], "alive": true
                }
            },
            "enemyTeam": {
                "label": "Enemy", "side": "T", "averageMoney": 4000,
                "equipmentValue": 3000, "buyTag": "force", "notes": "manual enemy"
            }
        }}),
    );
    assert_eq!(response["ok"], true, "manual.set: {response}");
    let snap = &response["result"];
    let drop = snap["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "team-drop")
        .unwrap();
    assert_eq!(drop["recommendation"]["value"], "drop_to_recipient");
    assert_eq!(drop["donor"], "alice");
    assert_eq!(drop["recipient"], "bob");
    assert_eq!(drop["safetyBuffer"]["value"], 1000);
    assert_eq!(drop["weaponPriority"], json!(["AWP", "AK-47"]));
    assert_eq!(drop["side"]["value"], "CT");
    assert_eq!(snap["enemyTeam"]["known"]["value"], true);
    assert_eq!(snap["enemyTeam"]["priors"]["buyTag"]["value"], "force");
    assert_eq!(snap["enemyTeam"]["priors"]["buyTag"]["source"], "manual");
    assert_eq!(snap["enemyTeam"]["priors"]["averageMoney"]["value"], 4000);
    assert_eq!(
        snap["enemyTeam"]["priors"]["averageMoney"]["source"],
        "manual"
    );
    assert_eq!(snap["enemyEstimates"]["averageMoney"]["value"], 4000);
    assert_eq!(snap["enemyEstimates"]["averageMoney"]["source"], "manual");
    let buy = snap["suggestions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == "team-buy")
        .unwrap();
    assert_eq!(buy["inputs"]["enemyBuyTag"]["value"], "force");
    assert_eq!(buy["inputs"]["enemyBuyTag"]["source"], "manual");
    assert_eq!(buy["inputs"]["enemyPriorBuyTag"]["value"], "force");
    assert_eq!(buy["inputs"]["enemyPriorBuyTag"]["source"], "manual");
    assert_eq!(snap["team"]["knownPlayers"]["value"], 2);
    let bob = snap["team"]["players"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"]["value"] == "bob")
        .unwrap();
    assert_eq!(bob["money"]["value"], 900);
    assert_eq!(bob["money"]["source"], "manual");
    assert_eq!(bob["affordabilityBuyTag"]["value"], "eco");

    // Invalid calibration overlay falls back to builtins with a warning.
    let tmp2 = TempDir::new().unwrap();
    let data_dir2 = tmp2.path().join("data");
    std::fs::create_dir_all(&data_dir2).unwrap();
    std::fs::write(data_dir2.join("calibration.json"), "{not-json").unwrap();
    let mut engine2 = EngineProcess::spawn(&data_args(&tmp2, true));
    let status2 = engine2.send_request("engine.status", json!({}));
    assert_eq!(status2["result"]["calibration"]["source"], "builtin");
    assert_eq!(
        status2["result"]["calibration"]["version"],
        "calibration-2025.12"
    );
    assert!(status2["result"]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w["code"] == "CALIBRATION_INVALID"));

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    let (code2, stderr2, _history2) = engine2.finish();
    assert_eq!(code2, 0, "stderr2: {stderr2}");
}

#[test]
fn capture_obs_mock_end_to_end_correlation_retention_replay_and_timed_capture() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let password = "capture-test-pw";
    let mock = rt
        .block_on(gegenschlag_capture::mock::MockObsServer::start(password))
        .unwrap();
    let mock_port = mock.port();
    let expected_kind = if cfg!(windows) {
        "monitor_capture"
    } else {
        "xshm_input_v2"
    };

    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    let status = engine.send_request("engine.status", json!({}));
    assert_eq!(status["result"]["capture"]["provider"], "obs-websocket-v5");
    assert_eq!(status["result"]["capture"]["running"], false);

    let preflight = engine.send_request("capture.preflight", json!({}));
    assert_eq!(preflight["ok"], true, "{preflight}");
    assert_eq!(preflight["result"]["bestEffort"], true);
    assert!(!preflight["result"]["limitations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(preflight["result"]["launchMode"], "managed");
    assert_eq!(
        preflight["result"]["webSocketEndpoint"],
        json!("ws://127.0.0.1:4460")
    );

    let configured = engine.send_request(
        "capture.configure",
        json!({
            "launchMode": "existing",
            "obsWebSocketPort": mock_port,
            "webSocketPassword": password,
            "intervalMs": 60000,
            "captureOnTransitions": false,
            "imageFormat": "png",
            "imageWidth": 64,
            "imageCompressionQuality": 80,
            "skewToleranceMs": 5000,
            "maxFrames": 2,
            "requireCleanGame": true
        }),
    );
    assert_eq!(configured["ok"], true, "configure: {configured}");
    assert_eq!(configured["result"]["changed"], true);
    assert_eq!(configured["result"]["running"], false);
    assert_eq!(configured["result"]["launchMode"], "existing");
    assert_eq!(configured["result"]["sourceKind"], expected_kind);
    assert_eq!(
        configured["result"]["obsWebSocketEndpoint"],
        json!(format!("ws://127.0.0.1:{mock_port}"))
    );
    assert_eq!(configured["result"]["captureMethod"], "obs-display-capture");
    assert_eq!(configured["result"]["safety"]["displayCaptureOnly"], true);
    assert_eq!(configured["result"]["safety"]["gameInjection"], false);
    assert_eq!(configured["result"]["safety"]["hlaeIntegration"], false);
    assert!(
        !configured.to_string().contains(password),
        "password leaked in configure response"
    );
    let capture_json = tmp.path().join("data/capture.json");
    let capture_json_text = std::fs::read_to_string(&capture_json).unwrap();
    assert!(
        capture_json_text.contains(password),
        "local capture.json keeps password"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&capture_json)
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let started = engine.send_request("capture.start", json!({}));
    assert_eq!(started["ok"], true, "start: {started}");
    assert_eq!(started["result"]["state"], "running");
    assert_eq!(started["result"]["running"], true);
    assert_eq!(started["result"]["connected"], true);
    assert_eq!(started["result"]["obsRunning"], true);
    assert_eq!(started["result"]["obsVersion"], "33.0.3");
    assert_eq!(started["result"]["obsWebSocketVersion"], "5.7.6");
    assert_eq!(started["result"]["sourceKind"], expected_kind);
    assert_eq!(started["result"]["sceneName"], "GegenschlagCapture");
    assert_eq!(started["result"]["sourceName"], "GegenschlagDisplay");
    assert_eq!(started["result"]["profileName"], "GegenschlagCapture");
    assert_eq!(started["result"]["collectionName"], "GegenschlagCapture");
    assert_eq!(started["result"]["guard"]["bestEffort"], true);
    assert!(!started.to_string().contains(password));
    let start_event = engine.wait_for_event_where("capture.status", Duration::from_secs(3), |e| {
        e["params"]["running"] == true
    });
    assert_eq!(start_event["params"]["connected"], true);

    // Manual screenshot before any GSI payload/session is explicit.
    let no_session = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(no_session["ok"], false);
    assert_eq!(no_session["error"]["code"], "NO_ACTIVE_SESSION");

    // Feed a GSI fixture to create the active session and context sample.
    assert_eq!(post_json(port, &fixture_value("live_player")), 200);
    let snapshot = wait_for_snapshot(&mut engine, |snap| {
        snap["localPlayer"]["name"]["value"] == "alice"
    });
    let session_id = snapshot["sessionId"].as_str().unwrap().to_string();

    let shot = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(shot["ok"], true, "screenshot: {shot}");
    let frame = &shot["result"];
    assert_eq!(frame["frameId"], 1);
    assert_eq!(frame["sessionId"], session_id);
    assert_eq!(frame["trigger"], "manual");
    assert_eq!(frame["sourceName"], "GegenschlagDisplay");
    assert_eq!(frame["sourceKind"], expected_kind);
    assert_eq!(frame["width"], 1);
    assert_eq!(frame["height"], 1);
    assert_eq!(frame["format"], "png");
    assert_eq!(frame["roi"]["width"], 1);
    assert_eq!(frame["roi"]["height"], 1);
    assert_eq!(frame["filePath"], "capture/frames/frame-00000001.png");
    assert_eq!(frame["correlation"]["sessionId"], session_id);
    assert_eq!(frame["correlation"]["payloadSeq"], 1);
    assert_eq!(frame["correlation"]["map"], "de_dust2");
    assert_eq!(frame["correlation"]["round"], 5);
    assert_eq!(frame["correlation"]["skewToleranceMs"], 5000);
    assert_eq!(frame["correlation"]["withinTolerance"], true);
    assert_eq!(frame["correlation"]["matchQuality"], "within_tolerance");
    assert!(frame["correlation"]["deltaMs"].is_i64());
    assert!(frame["capturedAtMs"].is_u64());
    assert!(frame["requestedAtMs"].is_u64());
    assert!(frame["responseAtMs"].is_u64());
    assert!(!frame.to_string().contains(password));

    let frame_event = engine.wait_for_event_where("capture.frame", Duration::from_secs(3), |e| {
        e["params"]["frameId"] == 1
    });
    assert_eq!(frame_event["params"]["trigger"], "manual");
    assert_eq!(frame_event["params"]["correlation"]["payloadSeq"], 1);

    let session_dir = tmp.path().join("data/sessions").join(&session_id);
    assert!(session_dir
        .join("capture/frames/frame-00000001.png")
        .is_file());
    let manifest_path = session_dir.join("capture/manifest.json");
    let manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    assert_eq!(manifest["format"], 0);
    assert_eq!(manifest["sessionId"], session_id);
    assert_eq!(manifest["frames"].as_array().unwrap().len(), 1);
    assert_eq!(manifest["frames"][0]["frameId"], 1);

    let frames = engine.send_request("capture.frames", json!({}));
    assert_eq!(frames["ok"], true, "{frames}");
    assert_eq!(frames["result"]["sessionId"], session_id);
    assert_eq!(frames["result"]["count"], 1);
    assert_eq!(frames["result"]["frames"][0]["frameId"], 1);
    let frames_explicit = engine.send_request("capture.frames", json!({"sessionId": session_id}));
    assert_eq!(frames_explicit["result"]["count"], 1);

    let frame_get = engine.send_request(
        "capture.frame.get",
        json!({"sessionId": session_id, "frameId": 1, "includeImage": true}),
    );
    assert_eq!(frame_get["ok"], true, "{frame_get}");
    assert_eq!(frame_get["result"]["frameId"], 1);
    let image_data = frame_get["result"]["imageData"].as_str().unwrap();
    assert!(image_data.starts_with("data:image/png;base64,"));
    assert!(!frame_get.to_string().contains(password));
    let frame_meta = engine.send_request(
        "capture.frame.get",
        json!({"frameId": 1, "includeImage": false}),
    );
    assert_eq!(frame_meta["ok"], true);
    assert!(frame_meta["result"].get("imageData").is_none());

    let replay = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(replay["ok"], true, "{replay}");
    assert_eq!(
        replay["result"]["captureFrames"].as_array().unwrap().len(),
        1
    );
    assert_eq!(replay["result"]["captureFrames"][0]["frameId"], 1);

    // Configure while running is rejected explicitly.
    let busy = engine.send_request("capture.configure", json!({"intervalMs": 1000}));
    assert_eq!(busy["ok"], false);
    assert_eq!(busy["error"]["code"], "CAPTURE_ALREADY_RUNNING");

    // Retention cap maxFrames=2 evicts the oldest frame/file.
    let shot2 = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(shot2["ok"], true, "{shot2}");
    assert_eq!(shot2["result"]["frameId"], 2);
    let shot3 = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(shot3["ok"], true, "{shot3}");
    assert_eq!(shot3["result"]["frameId"], 3);
    assert!(!session_dir
        .join("capture/frames/frame-00000001.png")
        .exists());
    assert!(session_dir
        .join("capture/frames/frame-00000003.png")
        .is_file());
    let frames_after = engine.send_request("capture.frames", json!({}));
    assert_eq!(frames_after["result"]["count"], 2);
    let ids: Vec<u64> = frames_after["result"]["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["frameId"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, vec![2, 3]);
    let missing = engine.send_request("capture.frame.get", json!({"frameId": 1}));
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["error"]["code"], "FRAME_NOT_FOUND");
    let status = engine.send_request("capture.status", json!({}));
    assert_eq!(status["result"]["framesCaptured"], 3);
    assert_eq!(status["result"]["framesEvicted"], 1);
    assert_eq!(status["result"]["lastFrame"]["frameId"], 3);

    let stopped = engine.send_request("capture.stop", json!({}));
    assert_eq!(stopped["ok"], true, "{stopped}");
    assert_eq!(stopped["result"]["state"], "stopped");
    assert_eq!(stopped["result"]["running"], false);
    assert_eq!(stopped["result"]["connected"], false);
    let _ = engine.wait_for_event_where("capture.status", Duration::from_secs(3), |e| {
        e["params"]["running"] == false
    });
    let not_running = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(not_running["ok"], false);
    assert_eq!(not_running["error"]["code"], "CAPTURE_NOT_RUNNING");

    // Timed low-rate capture end-to-end (250 ms interval).
    let reconfigured = engine.send_request(
        "capture.configure",
        json!({
            "intervalMs": 250,
            "captureOnTransitions": false,
            "maxFrames": 5
        }),
    );
    assert_eq!(reconfigured["ok"], true, "{reconfigured}");
    let restarted = engine.send_request("capture.start", json!({}));
    assert_eq!(restarted["ok"], true, "restart: {restarted}");
    let timed_event = engine.wait_for_event_where("capture.frame", Duration::from_secs(4), |e| {
        e["params"]["trigger"] == "timed"
    });
    assert_eq!(timed_event["params"]["correlation"]["payloadSeq"], 1);
    assert_eq!(
        timed_event["params"]["correlation"]["withinTolerance"],
        true
    );
    let stopped2 = engine.send_request("capture.stop", json!({}));
    assert_eq!(stopped2["ok"], true);
    let _ = engine.wait_for_event_where("capture.status", Duration::from_secs(3), |e| {
        e["params"]["running"] == false
    });

    let (code, stderr, history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !stderr.contains(password),
        "capture password leaked to stderr"
    );
    let hist_text = serde_json::to_string(&history).unwrap();
    assert!(
        !hist_text.contains(password),
        "capture password leaked to stdout protocol"
    );
    drop(mock);
    rt.shutdown_background();
}

#[test]
fn capture_auth_failure_is_coded_and_never_leaks_password() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let right_password = "right-pw";
    let wrong_password = "wrong-capture-pw";
    let mock = rt
        .block_on(gegenschlag_capture::mock::MockObsServer::start(
            right_password,
        ))
        .unwrap();
    let mock_port = mock.port();

    let tmp = TempDir::new().unwrap();
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let configured = engine.send_request(
        "capture.configure",
        json!({
            "launchMode": "existing",
            "obsWebSocketPort": mock_port,
            "webSocketPassword": wrong_password,
            "requestTimeoutMs": 1000,
            "startTimeoutMs": 2000
        }),
    );
    assert_eq!(configured["ok"], true, "{configured}");
    let started = engine.send_request("capture.start", json!({}));
    assert_eq!(started["ok"], false);
    assert_eq!(started["error"]["code"], "CAPTURE_OBS_AUTH_FAILED");
    assert!(!started.to_string().contains(wrong_password));
    let status = engine.send_request("capture.status", json!({}));
    assert_eq!(status["result"]["state"], "error");
    assert_eq!(status["result"]["running"], false);
    assert_eq!(status["result"]["connected"], false);
    assert!(status["result"]["lastError"]
        .as_str()
        .unwrap()
        .contains("authentication failed"));
    assert!(!status.to_string().contains(wrong_password));
    let warning = engine.wait_for_event_where("warning", Duration::from_secs(3), |e| {
        e["params"]["code"] == "CAPTURE_OBS_AUTH_FAILED"
    });
    assert!(!warning.to_string().contains(wrong_password));
    let screenshot = engine.send_request("capture.screenshot", json!({}));
    assert_eq!(screenshot["ok"], false);
    assert_eq!(screenshot["error"]["code"], "CAPTURE_NOT_RUNNING");

    let (code, stderr, history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        !stderr.contains(wrong_password),
        "password leaked to stderr"
    );
    let hist_text = serde_json::to_string(&history).unwrap();
    assert!(
        !hist_text.contains(wrong_password),
        "password leaked to stdout protocol"
    );
    drop(mock);
    rt.shutdown_background();
}

#[test]
fn capture_older_obs_version_starts_with_unexpected_version_warning() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let mock = rt
        .block_on(gegenschlag_capture::mock::MockObsServer::start("pw-old"))
        .unwrap();
    mock.set_obs_version("32.1.0");
    let mock_port = mock.port();
    let tmp = TempDir::new().unwrap();
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let configured = engine.send_request(
        "capture.configure",
        json!({
            "launchMode": "existing",
            "obsWebSocketPort": mock_port,
            "webSocketPassword": "pw-old",
            "requestTimeoutMs": 1000,
            "startTimeoutMs": 2000
        }),
    );
    assert_eq!(configured["ok"], true, "{configured}");
    let started = engine.send_request("capture.start", json!({}));
    assert_eq!(started["ok"], true, "start: {started}");
    assert_eq!(started["result"]["obsVersion"], "32.1.0");
    assert_eq!(started["result"]["running"], true);
    let warnings = started["result"]["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w["code"] == "OBS_VERSION_UNEXPECTED"),
        "expected OBS_VERSION_UNEXPECTED warning, got {warnings:?}"
    );
    let warning_event = engine.wait_for_event_where("warning", Duration::from_secs(3), |e| {
        e["params"]["code"] == "OBS_VERSION_UNEXPECTED"
    });
    assert!(warning_event["params"]["message"]
        .as_str()
        .unwrap()
        .contains("32.1.0"));
    let stopped = engine.send_request("capture.stop", json!({}));
    assert_eq!(stopped["ok"], true);
    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
    drop(mock);
    rt.shutdown_background();
}

fn recorded_fixture_value(name: &str) -> Value {
    let path = format!(
        "{}/../../fixtures/gsi/recorded-ggsc-testtool/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {path}: {e}"));
    serde_json::from_str(&text).unwrap()
}

#[test]
fn recorded_ggsc_testtool_payloads_ingest_persist_and_replay() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    let sequence = [
        "rec-01-round-over-spectating-other.json",
        "rec-02-freezetime-local-added-weapon.json",
        "rec-03-live-unchanged-weapons-delta.json",
        "rec-04-live-observer-slot-change.json",
        "rec-05-live-menu-activity-dead-zeroed.json",
        "rec-06-menu-partial-sections-removed.json",
        "rec-12-menu-partial-map-removed-previous-state.json",
    ];
    for name in sequence {
        assert_eq!(
            post_json(port, &recorded_fixture_value(name)),
            200,
            "fixture {name}"
        );
    }
    let snapshot_event =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["gsi"]["payloadCount"] == 7
        });
    let snapshot = &snapshot_event["params"];
    assert_eq!(snapshot["localPlayer"]["activity"]["value"], "menu");
    assert_eq!(snapshot["localPlayer"]["money"]["value"], 0);
    assert_eq!(snapshot["match"]["map"]["value"], "de_dust2");
    assert_eq!(snapshot["match"]["round"]["value"], 9);
    assert_eq!(snapshot["match"]["bomb"]["value"], Value::Null);
    assert_eq!(snapshot["match"]["winTeam"]["value"], Value::Null);

    let list = engine.send_request("session.list", json!({}));
    let sessions = list["result"]["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    let session_id = sessions[0]["sessionId"].as_str().unwrap().to_string();
    let session_dir = tmp.path().join("data/sessions").join(&session_id);
    let payload_lines: Vec<Value> = std::fs::read_to_string(session_dir.join("payloads.ndjson"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(payload_lines.len(), 7);
    // Raw request fields (previously/added/xpoverload) survive persistence.
    assert_eq!(payload_lines[0]["raw"]["player"]["xpoverload"], 3);
    assert!(payload_lines[1]["raw"]["added"].is_object());
    assert!(payload_lines[1]["raw"]["previously"].is_object());
    assert_eq!(
        payload_lines[5]["raw"]["previously"]["map"],
        Value::Bool(true)
    );

    let replay = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(replay["ok"], true, "replay: {replay}");
    let result = &replay["result"];
    assert_eq!(result["payloadCount"], 7);
    let frames = result["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 7);
    assert_eq!(frames[0]["localWatching"], true);
    assert_eq!(frames[0]["spectatedName"], "spectated_player");
    assert_eq!(frames[0]["spectatedMoney"], 3100);
    assert_eq!(frames[1]["localWatching"], false);
    assert_eq!(frames[1]["localActivity"], "playing");
    assert_eq!(frames[1]["localObserverSlot"], 18);
    assert_eq!(frames[1]["localMoney"], 200);
    assert_eq!(frames[4]["localActivity"], "menu");
    assert!(frames[4]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "player.activity"));
    assert!(frames[5]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "map.removed"));
    assert!(frames[5]["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e == "round.removed"));
    let event_types: Vec<&str> = result["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["type"].as_str())
        .collect();
    assert!(event_types.contains(&"map.removed"));
    assert!(event_types.contains(&"round.removed"));

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
}

#[test]
fn economy_foundation_observe_estimate_forecast_and_replay() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    assert_eq!(post_json(port, &fixture_value("live_player")), 200);
    let snapshot_event =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["localPlayer"]["name"]["value"] == "alice"
        });
    let snapshot = &snapshot_event["params"];
    // Additive generic foundation fields are populated for own/enemy teams and forecasts.
    assert_eq!(snapshot["economyEstimates"].as_array().unwrap().len(), 2);
    assert_eq!(snapshot["economyForecasts"].as_array().unwrap().len(), 2);
    assert!(snapshot["economyAdaptive"]["version"].is_string());
    assert!(snapshot["economyObservations"].is_null());
    for estimate in snapshot["economyEstimates"].as_array().unwrap() {
        assert!(estimate["resolved"]["kind"].is_string());
        assert!(estimate["metrics"]["preBuyMoney"]["point"].is_number());
        assert!(estimate["metrics"]["postBuyMoney"]["point"].is_number());
        assert!(estimate["versions"]["strategyId"].is_string());
        assert!(estimate["evidence"]["sources"].is_array());
    }
    let own = snapshot["economyEstimates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["subject"]["kind"] == "ownTeam")
        .expect("own team estimate");
    assert_eq!(own["resolved"]["side"], "CT");
    assert!(own["unknowns"].is_array());
    let enemy = snapshot["economyEstimates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["subject"]["kind"] == "enemyTeam")
        .expect("enemy team estimate");
    assert_eq!(enemy["resolved"]["side"], "T");
    assert!(enemy["unknowns"].is_array());
    for forecast in snapshot["economyForecasts"].as_array().unwrap() {
        assert!(!forecast["branches"].as_array().unwrap().is_empty());
        assert!(forecast["targetRound"].is_number());
        let first = &forecast["branches"][0];
        assert!(first["metrics"]["nextRoundPreBuyMoney"]["point"].is_number());
        assert!(first["scenario"]["label"].is_string());
    }

    // Strategy introspection includes registered estimators/forecasters and policy.
    let strategy = engine.send_request("economy.strategy", json!({}));
    assert_eq!(strategy["ok"], true, "strategy: {strategy}");
    let strat = &strategy["result"];
    assert_eq!(strat["defaultEstimator"], "generic-rules");
    assert_eq!(strat["defaultForecaster"], "scenario-rules");
    assert!(strat["estimators"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == "enemy-economy-particle"));
    assert!(strat["forecasters"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["id"] == "scenario-rules"));
    assert!(strat["adaptivePolicy"]["version"].is_string());
    assert!(strat["adaptivePolicy"]["arms"].is_array());

    // Generic explicit estimate request for own/enemy + local player.
    let estimate = engine.send_request(
        "economy.estimate",
        json!({"subjects": ["ownTeam", "enemyTeam", {"kind": "localPlayer"}], "strategy": "generic-rules"}),
    );
    assert_eq!(estimate["ok"], true, "estimate: {estimate}");
    let estimate_result = &estimate["result"];
    assert_eq!(estimate_result["estimates"].as_array().unwrap().len(), 3);
    let local = estimate_result["estimates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["subject"]["kind"] == "localPlayer")
        .expect("local player estimate");
    assert_eq!(
        local["metrics"]["postBuyMoney"]["point"].as_f64(),
        Some(3500.0)
    );
    assert_eq!(
        local["metrics"]["equipValue"]["point"].as_f64(),
        Some(5000.0)
    );
    assert_eq!(local["metrics"]["postBuyMoney"]["source"], "gsi");

    // Generic forecast with explicit scenarios/probabilities.
    let forecast = engine.send_request(
        "economy.forecast",
        json!({
            "subjects": ["ownTeam", "enemyTeam"],
            "estimateOptions": {"strategy": "generic-rules"},
            "options": {
                "horizon": 1,
                "scenarios": [
                    {"label": "unit_win", "winner": "CT", "probability": 0.6, "basis": "speculative"},
                    {"label": "unit_loss", "winner": "T", "probability": 0.4, "basis": "speculative"}
                ]
            }
        }),
    );
    assert_eq!(forecast["ok"], true, "forecast: {forecast}");
    let forecasts = forecast["result"]["forecasts"].as_array().unwrap();
    assert_eq!(forecasts.len(), 2);
    for item in forecasts {
        assert_eq!(item["branches"].as_array().unwrap().len(), 2);
        assert!(item["expected"]["metrics"]["nextRoundPreBuyMoney"]["point"].is_number());
        assert!(item["branches"][0]["metrics"]
            .as_object()
            .unwrap()
            .contains_key("nextRoundEquipValue"));
    }

    // Ingest normalized observations (including pre/spend fields activating the
    // online behavior overlay) and a vision observation batch.
    let session_list = engine.send_request("session.list", json!({}));
    let session_id = session_list["result"]["sessions"][0]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let observe = engine.send_request(
        "economy.observe",
        json!({
            "batches": [{
                "batchId": "test-obs-1",
                "round": 5,
                "moment": "freeze_end",
                "observedAtMs": 123456,
                "source": "gsi",
                "channel": "gsi_scoreboard",
                "confidence": 1.0,
                "observations": [
                    {
                        "type": "playerState",
                        "moment": "freeze_end",
                        "playerId": "76561198000000001",
                        "name": "alice",
                        "side": "CT",
                        "money": 3500,
                        "equipmentValue": 5000,
                        "preBuyMoney": 4000,
                        "spent": 500,
                        "source": "gsi",
                        "confidence": 1.0
                    },
                    {
                        "type": "scoreboardRow",
                        "moment": "freeze_end",
                        "playerId": "76561198000000002",
                        "name": "bob",
                        "side": "T",
                        "money": 2400,
                        "equipmentValue": 3200,
                        "source": "vision",
                        "confidence": 0.9
                    },
                    {"type":"scoreboardRow","moment":"freeze_end","playerId":"c2","name":"c2","side":"CT","money":3000,"equipmentValue":4500,"source":"vision","confidence":0.9},
                    {"type":"scoreboardRow","moment":"freeze_end","playerId":"c3","name":"c3","side":"CT","money":3100,"equipmentValue":4600,"source":"vision","confidence":0.9},
                    {"type":"scoreboardRow","moment":"freeze_end","playerId":"c4","name":"c4","side":"CT","money":3200,"equipmentValue":4700,"source":"vision","confidence":0.9},
                    {"type":"scoreboardRow","moment":"freeze_end","playerId":"c5","name":"c5","side":"CT","money":3300,"equipmentValue":4800,"source":"vision","confidence":0.9}
                ]
            }],
            "visionBatches": [{
                "round": 5,
                "moment": "live",
                "batch": {
                    "seq": 42,
                    "observedAtMs": 123456,
                    "source": "test-ocr",
                    "confidence": 0.9,
                    "observations": [
                        {"killfeedKill": {"killer": "alice", "victim": "bob", "weapon": "ak47", "confidence": 0.9}},
                        {"bombEvent": {"kind": "planted", "confidence": 0.85}}
                    ]
                }
            }]
        }),
    );
    assert_eq!(observe["ok"], true, "observe: {observe}");
    let observe_result = &observe["result"];
    assert_eq!(observe_result["sessionId"], session_id);
    assert_eq!(observe_result["reports"].as_array().unwrap().len(), 2);
    assert!(observe_result["reports"][0]["accepted"].as_u64().unwrap() >= 2);
    assert!(observe_result["reports"][1]["accepted"].as_u64().unwrap() >= 2);
    assert_eq!(observe_result["summary"]["rounds"], 1);
    assert_eq!(observe_result["summary"]["batches"], 2);
    assert!(
        observe_result["behaviorOverlay"]["observations"]
            .as_u64()
            .unwrap()
            >= 1
    );
    let snapshot_after = &observe_result["snapshot"];
    assert_eq!(snapshot_after["economyObservations"]["rounds"], 1);
    assert!(!snapshot_after["economyEstimates"]
        .as_array()
        .unwrap()
        .is_empty());
    // Observation event emitted alongside snapshot event.
    let obs_event = engine.wait_for_event("economy.observation", Duration::from_secs(3));
    assert_eq!(obs_event["params"]["sessionId"], session_id);
    assert!(obs_event["params"]["updatesScored"].is_number());
    let _ = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));

    // Observing a duplicate batch is suppressed (no duplicate persist/rounds).
    let duplicate = engine.send_request(
        "economy.observe",
        json!({
            "batches": [{
                "batchId": "test-obs-1",
                "round": 5,
                "moment": "freeze_end",
                "observedAtMs": 123457,
                "source": "gsi",
                "channel": "gsi_scoreboard",
                "confidence": 1.0,
                "observations": []
            }]
        }),
    );
    assert_eq!(duplicate["ok"], true);
    assert_eq!(duplicate["result"]["reports"][0]["duplicates"], 1);
    let _ = engine.wait_for_event("economy.observation", Duration::from_secs(3));
    let _ = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));

    // Invalid observe request does not corrupt state.
    let bad = engine.send_request("economy.observe", json!({"batches": "not-an-array"}));
    assert_eq!(bad["ok"], false);
    assert_eq!(bad["error"]["code"], "INVALID_REQUEST");

    // Observations and adaptive policy persist for deterministic replay.
    let session_dir = tmp.path().join("data/sessions").join(&session_id);
    assert!(session_dir.join("observations.ndjson").is_file());
    let obs_file = std::fs::read_to_string(session_dir.join("observations.ndjson")).unwrap();
    assert_eq!(obs_file.lines().count(), 2);
    assert!(session_dir.join("adaptive_policy.json").is_file());
    let replay = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(replay["ok"], true, "replay: {replay}");
    let replay_snapshot = &replay["result"]["snapshot"];
    assert_eq!(replay_snapshot["economyObservations"]["rounds"], 1);
    assert_eq!(replay_snapshot["economyObservations"]["batches"], 2);
    assert!(!replay_snapshot["economyEstimates"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(!replay_snapshot["economyForecasts"]
        .as_array()
        .unwrap()
        .is_empty());
    assert!(
        replay_snapshot["behaviorOverlay"]["observations"]
            .as_u64()
            .unwrap()
            >= 1
    );

    let (code, _stderr, _history) = engine.finish();
    assert_eq!(code, 0);
}

#[test]
fn economy_observe_accepts_vision_cli_bridge_payloads() {
    let tmp = TempDir::new().unwrap();
    let cfg_dir = tmp.path().join("cfg");
    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let (_configured, port, _bound) = configure_cfg(&mut engine, &cfg_dir);

    assert_eq!(post_json(port, &fixture_value("live_player")), 200);
    let _snapshot_event =
        engine.wait_for_event_where("economy.snapshot", Duration::from_secs(5), |event| {
            event["params"]["localPlayer"]["name"]["value"] == "alice"
        });

    let fixture_path = |name: &str| {
        format!(
            "{}/../../fixtures/vision/bridge/{name}",
            env!("CARGO_MANIFEST_DIR")
        )
    };
    let killfeed_request: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture_path("economy_observe_killfeed.json")).unwrap(),
    )
    .unwrap();
    let scoreboard_request: Value = serde_json::from_str(
        &std::fs::read_to_string(fixture_path("economy_observe_scoreboard.json")).unwrap(),
    )
    .unwrap();

    let killfeed = engine.send_request("economy.observe", killfeed_request);
    assert_eq!(killfeed["ok"], true, "killfeed observe: {killfeed}");
    assert_eq!(killfeed["result"]["reports"][0]["accepted"], 3);
    assert_eq!(
        killfeed["result"]["summary"]["evidence"]["killsObserved"],
        3
    );
    let _ = engine.wait_for_event("economy.observation", Duration::from_secs(3));
    let _ = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));

    let scoreboard = engine.send_request("economy.observe", scoreboard_request);
    assert_eq!(scoreboard["ok"], true, "scoreboard observe: {scoreboard}");
    assert_eq!(scoreboard["result"]["reports"][0]["accepted"], 10);
    let scoreboard_summary = &scoreboard["result"]["summary"];
    assert_eq!(scoreboard_summary["evidence"]["scoreboardRowsObserved"], 10);
    assert_eq!(scoreboard_summary["rounds"], 1);
    let _ = engine.wait_for_event("economy.observation", Duration::from_secs(3));
    let _ = engine.wait_for_event("economy.snapshot", Duration::from_secs(3));

    // Confirm the vision rows persisted in the ledger/snapshot path.
    let status = engine.send_request("engine.status", json!({}));
    assert_eq!(status["ok"], true);

    let (code, _stderr, _history) = engine.finish();
    assert_eq!(code, 0);
}

#[test]
fn saved_session_fixture_smooth_protocol_and_replay_summary_are_deterministic() {
    let tmp = TempDir::new().unwrap();
    let session_id = "20261227T120000000Z-syn006";
    let session_dir = tmp.path().join("data/sessions").join(session_id);
    std::fs::create_dir_all(&session_dir).unwrap();
    let fixture_dir = std::path::PathBuf::from(format!(
        "{}/../../fixtures/sessions/slice6-session",
        env!("CARGO_MANIFEST_DIR")
    ));
    for name in [
        "meta.json",
        "payloads.ndjson",
        "observations.ndjson",
        "overrides.json",
    ] {
        std::fs::copy(fixture_dir.join(name), session_dir.join(name)).unwrap();
    }

    let mut engine = EngineProcess::spawn(&data_args(&tmp, true));
    let request = json!({
        "sessionId": session_id,
        "side": "CT",
        "rounds": {"from": 1, "to": 4},
        "options": {"playerMode": "auto", "causalPrior": "prefix"},
        "config": {"playerParticles": 48, "playerTrajectories": 48}
    });
    let first = engine.send_request("session.smooth", request.clone());
    assert_eq!(first["ok"], true, "smooth: {first}");
    let result = &first["result"];
    assert_eq!(result["postMatch"], true);
    assert_eq!(result["causal"], false);
    assert_eq!(result["deterministic"], true);
    assert_eq!(result["side"], "CT");
    assert_eq!(result["playerMode"], true);
    assert_eq!(result["exactPlayerCaps"], true);
    assert_eq!(result["knownPlayers"], 5);
    assert_eq!(result["rounds"].as_array().unwrap().len(), 4);
    assert_eq!(result["inputs"][0]["preReset"], 4000.0);
    assert!(result["rounds"][1]["postBuyMoney"]["point"].is_number());
    assert!(result["unknowns"].is_array());

    let second = engine.send_request("session.smooth", request);
    assert_eq!(
        first["result"], second["result"],
        "session.smooth must be deterministic"
    );

    let replay1 = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(replay1["ok"], true, "replay: {replay1}");
    let summary = &replay1["result"]["postMatchSmoothing"];
    assert_eq!(summary["available"], true);
    assert_eq!(summary["postMatch"], true);
    assert_eq!(summary["causal"], false);
    assert_eq!(summary["roundCount"], 4);
    assert_eq!(summary["latestRound"]["round"], 4);
    let replay2 = engine.send_request("session.replay", json!({"sessionId": session_id}));
    assert_eq!(
        replay1["result"], replay2["result"],
        "replay smoothing summary deterministic"
    );

    let bad_round = engine.send_request(
        "session.smooth",
        json!({"sessionId": session_id, "side": "CT", "rounds": [99]}),
    );
    assert_eq!(bad_round["ok"], false);
    assert_eq!(bad_round["error"]["code"], "INVALID_REQUEST");
    let missing = engine.send_request(
        "session.smooth",
        json!({"sessionId": "20261227T120000000Z-note99", "side": "CT"}),
    );
    assert_eq!(missing["ok"], false);
    assert_eq!(missing["error"]["code"], "SESSION_NOT_FOUND");

    let (code, stderr, _history) = engine.finish();
    assert_eq!(code, 0, "stderr: {stderr}");
}
