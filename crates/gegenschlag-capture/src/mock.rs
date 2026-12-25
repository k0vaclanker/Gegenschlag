//! In-process mock OBS WebSocket v5 server for local/dev tests (no OBS needed).
//!
//! Implements only the handshake/auth + request subset used by
//! `ObsCaptureProvider`, plus a few inspection helpers for assertions. This is
//! test/dev tooling only and is never used by the engine at runtime.

use crate::error::{CaptureError, CaptureResult};
use crate::ws::{obs_auth_string, WsConn, WsMessage};
use base64::Engine as _;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAACXBIWXMAAAABAAAAAQBPJcTWAAAADElEQVR4nGNkYPgPAAEHAQElawuqAAAAAElFTkSuQmCC";
const TINY_JPG_B64: &str = "/9j/4AAQSkZJRgABAgAAAQABAAD//gAQTGF2YzYyLjExLjEwMAD/2wBDAAgEBAQEBAUFBQUFBQYGBgYGBgYGBgYGBgYHBwcICAgHBwcGBgcHCAgICAkJCQgICAgJCQoKCgwMCwsODg4RERT/xABMAAEBAAAAAAAAAAAAAAAAAAAABwEBAQAAAAAAAAAAAAAAAAAABQcQAQAAAAAAAAAAAAAAAAAAAAARAQAAAAAAAAAAAAAAAAAAAAD/wAARCAABAAEDASIAAhEAAxEA/9oADAMBAAIRAxEAPwCOAL+Kf//Z";

#[derive(Clone, Debug)]
struct MockInput {
    kind: String,
    settings: Value,
}

#[derive(Default, Debug)]
struct MockState {
    scenes: BTreeSet<String>,
    scene_items: HashMap<String, Vec<String>>,
    inputs: HashMap<String, MockInput>,
    current_program_scene: Option<String>,
    requests: Vec<String>,
    ping_after_identify: bool,
    obs_version: String,
    errors: Vec<String>,
}

/// In-process mock OBS WebSocket v5 server bound to `127.0.0.1:<ephemeral>`.
pub struct MockObsServer {
    port: u16,
    password: String,
    state: Arc<Mutex<MockState>>,
    abort: tokio::task::AbortHandle,
}

impl Drop for MockObsServer {
    fn drop(&mut self) {
        self.abort.abort();
    }
}

impl MockObsServer {
    /// Start the mock server on an ephemeral loopback port.
    pub async fn start(password: &str) -> CaptureResult<Self> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let port = listener.local_addr()?.port();
        let state = Arc::new(Mutex::new(MockState {
            obs_version: "33.0.3".to_string(),
            ..MockState::default()
        }));
        let password_owned = password.to_string();
        let state_clone = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let password = password_owned.clone();
                let state = state_clone.clone();
                let state_for_errors = state_clone.clone();
                tokio::spawn(async move {
                    if let Err(err) = handle_connection(stream, &password, state).await {
                        state_for_errors
                            .lock()
                            .unwrap()
                            .errors
                            .push(err.to_string());
                    }
                });
            }
        });
        let abort = task.abort_handle();
        Ok(Self {
            port,
            password: password.to_string(),
            state,
            abort,
        })
    }

    /// Bound port.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Configured password.
    pub fn password(&self) -> &str {
        &self.password
    }

    /// Request types received by the mock (in order).
    pub fn requests(&self) -> Vec<String> {
        self.state.lock().unwrap().requests.clone()
    }

    /// Pre-populate an existing input (e.g. to simulate an unsafe game_capture source).
    pub fn add_input(&self, name: &str, kind: &str, scene: &str) {
        let mut state = self.state.lock().unwrap();
        state.scenes.insert(scene.to_string());
        state.inputs.insert(
            name.to_string(),
            MockInput {
                kind: kind.to_string(),
                settings: json!({}),
            },
        );
        let items = state.scene_items.entry(scene.to_string()).or_default();
        if !items.iter().any(|s| s == name) {
            items.push(name.to_string());
        }
    }

    /// Current settings of an input.
    pub fn input_settings(&self, name: &str) -> Option<Value> {
        self.state
            .lock()
            .unwrap()
            .inputs
            .get(name)
            .map(|i| i.settings.clone())
    }

    /// Current program scene.
    pub fn current_program_scene(&self) -> Option<String> {
        self.state.lock().unwrap().current_program_scene.clone()
    }

    /// Ask the mock server to send a Ping right after `Identified` (tests
    /// client pong masking/flow control).
    pub fn enable_ping_after_identify(&self) {
        self.state.lock().unwrap().ping_after_identify = true;
    }

    /// Protocol errors recorded while handling client connections.
    pub fn errors(&self) -> Vec<String> {
        self.state.lock().unwrap().errors.clone()
    }

    /// Override the OBS Studio version reported by `GetVersion`/`Hello`.
    pub fn set_obs_version(&self, version: &str) {
        self.state.lock().unwrap().obs_version = version.to_string();
    }
}

async fn send_json(conn: &mut WsConn, value: &Value) -> CaptureResult<()> {
    conn.write_text(&value.to_string()).await
}

async fn handle_connection(
    stream: tokio::net::TcpStream,
    password: &str,
    state: Arc<Mutex<MockState>>,
) -> CaptureResult<()> {
    let mut conn = WsConn::accept(stream, Duration::from_secs(5), "obswebsocket.json").await?;
    let mut salt_bytes = [0u8; 16];
    let mut challenge_bytes = [0u8; 16];
    let _ = getrandom::fill(&mut salt_bytes);
    let _ = getrandom::fill(&mut challenge_bytes);
    let salt = base64::engine::general_purpose::STANDARD.encode(salt_bytes);
    let challenge = base64::engine::general_purpose::STANDARD.encode(challenge_bytes);
    let auth_required = !password.is_empty();
    let obs_version = state.lock().unwrap().obs_version.clone();
    let mut hello = json!({
        "op": 0,
        "d": {
            "obsStudioVersion": obs_version,
            "obsWebSocketVersion": "5.7.6",
            "rpcVersion": 1,
        }
    });
    if auth_required {
        hello["d"]["authentication"] = json!({"salt": salt, "challenge": challenge});
    }
    send_json(&mut conn, &hello).await?;

    let identify = match conn.read_message().await? {
        WsMessage::Text(text) => serde_json::from_str::<Value>(&text)
            .map_err(|e| CaptureError::ObsProtocol(e.to_string()))?,
        _ => {
            let _ = conn.write_close(4002, "expected Identify").await;
            return Ok(());
        }
    };
    if identify.get("op").and_then(Value::as_u64) != Some(1) {
        let _ = conn.write_close(4002, "expected Identify").await;
        return Ok(());
    }
    let data = identify.get("d").cloned().unwrap_or_else(|| json!({}));
    if auth_required {
        let expected = obs_auth_string(password, &salt, &challenge);
        let provided = data
            .get("authentication")
            .and_then(Value::as_str)
            .unwrap_or("");
        if provided != expected {
            let _ = conn.write_close(4009, "Authentication failed.").await;
            return Ok(());
        }
    }
    if data.get("rpcVersion").and_then(Value::as_u64) != Some(1) {
        let _ = conn.write_close(4010, "Unsupported RPC version").await;
        return Ok(());
    }
    send_json(
        &mut conn,
        &json!({"op": 2, "d": {"negotiatedRpcVersion": 1}}),
    )
    .await?;
    if state.lock().unwrap().ping_after_identify {
        conn.write_ping(b"gegenschlag-ping").await?;
    }

    loop {
        let message = match conn.read_message().await {
            Ok(msg) => msg,
            Err(err) => {
                state.lock().unwrap().errors.push(err.to_string());
                let _ = conn.write_close(1002, "protocol error").await;
                return Ok(());
            }
        };
        let WsMessage::Text(text) = message else {
            if let WsMessage::Close { .. } = message {
                let _ = conn.write_close(1000, "").await;
            }
            return Ok(());
        };
        let value: Value =
            serde_json::from_str(&text).map_err(|e| CaptureError::ObsProtocol(e.to_string()))?;
        if value.get("op").and_then(Value::as_u64) != Some(6) {
            continue;
        }
        let d = value.get("d").cloned().unwrap_or_else(|| json!({}));
        let request_type = d
            .get("requestType")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let request_id = d
            .get("requestId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let request_data = d.get("requestData").cloned().unwrap_or_else(|| json!({}));
        state.lock().unwrap().requests.push(request_type.clone());
        let response = match handle_request(&state, &request_type, &request_data) {
            Ok(data) => json!({
                "op": 7,
                "d": {
                    "requestType": request_type,
                    "requestId": request_id,
                    "requestStatus": {"result": true, "code": 100},
                    "responseData": data,
                }
            }),
            Err((code, comment)) => json!({
                "op": 7,
                "d": {
                    "requestType": request_type,
                    "requestId": request_id,
                    "requestStatus": {"result": false, "code": code, "comment": comment},
                }
            }),
        };
        if send_json(&mut conn, &response).await.is_err() {
            return Ok(());
        }
    }
}

fn handle_request(
    state: &Arc<Mutex<MockState>>,
    request_type: &str,
    data: &Value,
) -> Result<Value, (i64, String)> {
    let mut state = state.lock().unwrap();
    match request_type {
        "GetVersion" => Ok(json!({
            "obsVersion": state.obs_version,
            "obsWebSocketVersion": "5.7.6",
            "rpcVersion": 1,
            "supportedImageFormats": ["png", "jpg", "jpeg", "bmp"],
            "platform": "mock",
        })),
        "GetInputKindList" => Ok(json!({
            "inputKinds": [
                "monitor_capture",
                "xshm_input_v2",
                "xshm_input",
                "display_capture",
                "screen_capture",
                "pipewire-screen-capture-source"
            ]
        })),
        "GetSceneList" => {
            let scenes: Vec<Value> = state
                .scenes
                .iter()
                .enumerate()
                .map(|(i, name)| json!({"sceneName": name, "sceneIndex": i}))
                .collect();
            Ok(json!({
                "currentProgramSceneName": state.current_program_scene,
                "currentProgramSceneUuid": "mock-program-uuid",
                "scenes": scenes,
            }))
        }
        "CreateScene" => {
            let name = data
                .get("sceneName")
                .and_then(Value::as_str)
                .ok_or((600, "sceneName required".to_string()))?
                .to_string();
            if state.scenes.contains(&name) {
                return Err((600, "scene already exists".to_string()));
            }
            state.scenes.insert(name.clone());
            state.scene_items.entry(name).or_default();
            Ok(json!({"sceneUuid": "mock-scene-uuid"}))
        }
        "GetInputList" => {
            let inputs: Vec<Value> = state
                .inputs
                .iter()
                .map(|(name, input)| {
                    json!({
                        "inputName": name,
                        "inputKind": input.kind,
                        "inputUuid": format!("mock-input-{name}"),
                    })
                })
                .collect();
            Ok(json!({"inputs": inputs}))
        }
        "CreateInput" => {
            let input_name = data
                .get("inputName")
                .and_then(Value::as_str)
                .ok_or((600, "inputName required".to_string()))?
                .to_string();
            let input_kind = data
                .get("inputKind")
                .and_then(Value::as_str)
                .ok_or((600, "inputKind required".to_string()))?
                .to_string();
            if state.inputs.contains_key(&input_name) {
                return Err((601, "resource already exists".to_string()));
            }
            let scene = data
                .get("sceneName")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !state.scenes.contains(&scene) {
                return Err((600, format!("scene not found: {scene}")));
            }
            let settings = data
                .get("inputSettings")
                .cloned()
                .unwrap_or_else(|| json!({}));
            state.inputs.insert(
                input_name.clone(),
                MockInput {
                    kind: input_kind,
                    settings,
                },
            );
            state
                .scene_items
                .entry(scene)
                .or_default()
                .push(input_name.clone());
            Ok(json!({"inputUuid": format!("mock-input-{input_name}"), "sceneItemId": 1}))
        }
        "GetSceneItemList" => {
            let scene = data
                .get("sceneName")
                .and_then(Value::as_str)
                .ok_or((600, "sceneName required".to_string()))?;
            let items: Vec<Value> = state
                .scene_items
                .get(scene)
                .map(|items| {
                    items
                        .iter()
                        .enumerate()
                        .map(|(i, source)| {
                            json!({
                                "sourceName": source,
                                "sceneItemId": i + 1,
                                "sceneItemEnabled": true,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(json!({"sceneItems": items}))
        }
        "CreateSceneItem" => {
            let scene = data
                .get("sceneName")
                .and_then(Value::as_str)
                .ok_or((600, "sceneName required".to_string()))?
                .to_string();
            let source = data
                .get("sourceName")
                .and_then(Value::as_str)
                .ok_or((600, "sourceName required".to_string()))?
                .to_string();
            if !state.inputs.contains_key(&source) {
                return Err((600, format!("source not found: {source}")));
            }
            let items = state.scene_items.entry(scene).or_default();
            if !items.iter().any(|s| s == &source) {
                items.push(source);
            }
            Ok(json!({"sceneItemId": 1}))
        }
        "SetCurrentProgramScene" => {
            let scene = data
                .get("sceneName")
                .and_then(Value::as_str)
                .ok_or((600, "sceneName required".to_string()))?;
            if !state.scenes.contains(scene) {
                return Err((600, format!("scene not found: {scene}")));
            }
            state.current_program_scene = Some(scene.to_string());
            Ok(Value::Null)
        }
        "GetInputPropertiesListPropertyItems" => {
            let input_name = data
                .get("inputName")
                .and_then(Value::as_str)
                .ok_or((600, "inputName required".to_string()))?;
            if !state.inputs.contains_key(input_name) {
                return Err((600, format!("input not found: {input_name}")));
            }
            let property = data
                .get("propertyName")
                .and_then(Value::as_str)
                .ok_or((600, "propertyName required".to_string()))?;
            let items = match property {
                "monitor_id" => json!([
                    {"itemName": "Mock Display 1", "itemValue": r"\\?\DISPLAY#MOCK#1", "itemEnabled": true},
                    {"itemName": "Mock Display 2", "itemValue": r"\\?\DISPLAY#MOCK#2", "itemEnabled": true}
                ]),
                "screen" => json!([
                    {"itemName": "Select a Display", "itemValue": -1, "itemEnabled": false},
                    {"itemName": "Mock Display 1", "itemValue": 0, "itemEnabled": true},
                    {"itemName": "Mock Display 2", "itemValue": 1, "itemEnabled": true}
                ]),
                "display" => json!([
                    {"itemName": "Display 1", "itemValue": 0, "itemEnabled": true},
                    {"itemName": "Display 2", "itemValue": 1, "itemEnabled": true}
                ]),
                _ => return Err((600, format!("unknown property: {property}"))),
            };
            Ok(json!({"propertyItems": items}))
        }
        "SetInputSettings" => {
            let input_name = data
                .get("inputName")
                .and_then(Value::as_str)
                .ok_or((600, "inputName required".to_string()))?;
            let new_settings = data
                .get("inputSettings")
                .and_then(Value::as_object)
                .ok_or((600, "inputSettings object required".to_string()))?;
            let input = state
                .inputs
                .get_mut(input_name)
                .ok_or((600, format!("input not found: {input_name}")))?;
            if !input.settings.is_object() {
                input.settings = json!({});
            }
            if let Some(existing) = input.settings.as_object_mut() {
                for (k, v) in new_settings {
                    existing.insert(k.clone(), v.clone());
                }
            }
            Ok(Value::Null)
        }
        "GetInputSettings" => {
            let input_name = data
                .get("inputName")
                .and_then(Value::as_str)
                .ok_or((600, "inputName required".to_string()))?;
            let input = state
                .inputs
                .get(input_name)
                .ok_or((600, format!("input not found: {input_name}")))?;
            Ok(json!({
                "inputKind": input.kind,
                "inputSettings": input.settings,
            }))
        }
        "GetSourceScreenshot" => {
            let source = data
                .get("sourceName")
                .and_then(Value::as_str)
                .ok_or((600, "sourceName required".to_string()))?;
            if !state.inputs.contains_key(source) {
                return Err((600, format!("source not found: {source}")));
            }
            let format = data
                .get("imageFormat")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_ascii_lowercase();
            let (mime, payload) = match format.as_str() {
                "png" => ("image/png", TINY_PNG_B64),
                "jpg" | "jpeg" => ("image/jpeg", TINY_JPG_B64),
                other => return Err((600, format!("unsupported imageFormat: {other}"))),
            };
            Ok(json!({
                "imageData": format!("data:{mime};base64,{payload}"),
            }))
        }
        other => Err((600, format!("unknown request type: {other}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_tiny_images_decode() {
        let png = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap();
        let jpg = base64::engine::general_purpose::STANDARD
            .decode(TINY_JPG_B64)
            .unwrap();
        assert_eq!(crate::store::image_dimensions("png", &png), Some((1, 1)));
        assert_eq!(crate::store::image_dimensions("jpg", &jpg), Some((1, 1)));
    }

    #[tokio::test]
    async fn mock_server_rejects_bad_ws_auth() {
        let server = MockObsServer::start("secret").await.unwrap();
        let err = crate::ws::ObsWsClient::connect(server.port(), "wrong", Duration::from_secs(2))
            .await
            .err()
            .expect("auth must fail");
        assert!(matches!(err, CaptureError::ObsAuthFailed(_)), "{err:?}");
        let client =
            crate::ws::ObsWsClient::connect(server.port(), "secret", Duration::from_secs(2))
                .await
                .unwrap();
        assert_eq!(client.hello().obs_studio_version, "33.0.3");
        assert_eq!(client.hello().obs_web_socket_version, "5.7.6");
    }
}
