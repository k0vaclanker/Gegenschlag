//! Clean OBS Studio display-capture provider seam.
//!
//! `ObsCaptureProvider` launches OBS as an external process (managed mode) or
//! connects to an existing OBS WebSocket v5 server (existing mode), provisions
//! a private scene + **display capture** source (never game/window capture or
//! any hook/injection source), and captures low-rate screenshots via
//! `GetSourceScreenshot`. OBS is GPL-2.0 and is only invoked externally.

use crate::config::{
    is_display_capture_kind, prepare_managed_config, CaptureConfig, LaunchMode, ObsLaunchPlan,
    ObsTarget,
};
use crate::error::{CaptureError, CaptureResult};
use crate::guard::now_ms;
use crate::ws::ObsWsClient;
use base64::Engine as _;
use serde_json::{json, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// Boxed future type used by the provider seam.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Provision request for a provider.
#[derive(Clone, Debug)]
pub struct ProvisionRequest {
    /// Capture config snapshot.
    pub config: CaptureConfig,
    /// Engine data directory.
    pub data_dir: PathBuf,
}

/// Successful OBS provisioning metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProvisionedObs {
    /// OBS Studio version reported by `GetVersion`.
    pub obs_version: String,
    /// obs-websocket version reported by `GetVersion`.
    pub obs_web_socket_version: String,
    /// Supported screenshot image formats.
    pub supported_image_formats: Vec<String>,
    /// Platform label from `GetVersion` (if provided).
    pub platform: Option<String>,
    /// Scene name used.
    pub scene_name: String,
    /// Source (input) name used.
    pub source_name: String,
    /// Source kind used (display capture only).
    pub source_kind: String,
    /// Selected display label if available.
    pub display_selected: Option<String>,
    /// Whether this provider launched OBS itself.
    pub managed_process: bool,
}

/// Screenshot request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenshotRequest {
    /// Image format (`png`/`jpg`/`jpeg`/`bmp`).
    pub format: String,
    /// Optional scaled width.
    pub width: Option<u32>,
    /// Optional compression quality.
    pub quality: Option<i32>,
}

/// Captured screenshot bytes plus request/response timing.
#[derive(Clone, Debug)]
pub struct CapturedImage {
    /// Image format used.
    pub format: String,
    /// Encoded image bytes.
    pub bytes: Vec<u8>,
    /// Epoch ms before request was sent.
    pub requested_at_ms: u64,
    /// Epoch ms after response was received.
    pub response_at_ms: u64,
}

/// Provider seam for capture backends. The OBS display-capture provider is the
/// baseline; future clean providers (e.g. native WGC/DXGI without OBS) can
/// implement the same contract.
pub trait CaptureProvider: Send + Sync {
    /// Provider identifier exposed in status.
    fn provider_name(&self) -> &'static str;

    /// Launch/connect, verify safety/version and provision the display source.
    fn start<'a>(
        &'a mut self,
        request: &'a ProvisionRequest,
    ) -> BoxFuture<'a, CaptureResult<ProvisionedObs>>;

    /// Capture one screenshot from the provisioned display-capture source.
    fn screenshot<'a>(
        &'a mut self,
        request: &'a ScreenshotRequest,
    ) -> BoxFuture<'a, CaptureResult<CapturedImage>>;

    /// Stop capture, close WebSocket and terminate a managed OBS process.
    fn stop<'a>(&'a mut self) -> BoxFuture<'a, CaptureResult<()>>;
}

struct ManagedChild {
    child: Child,
}

/// OBS Studio display-capture provider (obs-websocket v5).
pub struct ObsCaptureProvider {
    client: Option<ObsWsClient>,
    child: Option<ManagedChild>,
    provisioned: Option<ProvisionedObs>,
    #[allow(dead_code)]
    launch_plan: Option<ObsLaunchPlan>,
    #[allow(dead_code)]
    data_dir: PathBuf,
    request_timeout_ms: u64,
}

impl ObsCaptureProvider {
    /// Create an unconnected provider rooted at `data_dir`.
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            client: None,
            child: None,
            provisioned: None,
            launch_plan: None,
            data_dir,
            request_timeout_ms: crate::config::DEFAULT_REQUEST_TIMEOUT_MS,
        }
    }

    fn display_property_name(kind: &str) -> &'static str {
        match kind {
            "monitor_capture" => "monitor_id",
            "xshm_input" | "xshm_input_v2" => "screen",
            "display_capture" | "screen_capture" => "display",
            _ => "monitor_id",
        }
    }

    async fn provision(&mut self, request: &ProvisionRequest) -> CaptureResult<ProvisionedObs> {
        let config = &request.config;
        let timeout = Duration::from_millis(config.request_timeout_ms);
        let deadline = tokio::time::Instant::now()
            + Duration::from_millis(config.start_timeout_ms.max(config.request_timeout_ms));
        let target = ObsTarget::host();
        let source_kind_expected = config.effective_source_kind(target);
        if !is_display_capture_kind(&source_kind_expected) {
            return Err(CaptureError::UnsafeSource {
                name: config.source_name.clone(),
                kind: source_kind_expected,
            });
        }
        let client = self.client.as_mut().ok_or_else(|| {
            CaptureError::ObsConnectFailed("OBS WebSocket is not connected".to_string())
        })?;

        let version_data =
            request_ready(client, "GetVersion", json!({}), timeout, deadline).await?;
        let obs_version = version_data
            .get("obsVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let obs_web_socket_version = version_data
            .get("obsWebSocketVersion")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let platform = version_data
            .get("platform")
            .and_then(Value::as_str)
            .map(str::to_string);
        let supported_image_formats: Vec<String> = version_data
            .get("supportedImageFormats")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(|s| s.to_ascii_lowercase())
                    .collect()
            })
            .unwrap_or_default();
        if supported_image_formats.is_empty() {
            return Err(CaptureError::ObsProtocol(
                "OBS GetVersion response missing supportedImageFormats".to_string(),
            ));
        }
        let format = config.image_format.to_ascii_lowercase();
        let format_supported = supported_image_formats.iter().any(|f| {
            *f == format || (format == "jpg" && f == "jpeg") || (format == "jpeg" && f == "jpg")
        });
        if !format_supported {
            return Err(CaptureError::UnsupportedFormat(format!(
                "{format} (OBS supports: {})",
                supported_image_formats.join(", ")
            )));
        }

        // Scene provisioning.
        let scenes_data =
            request_ready(client, "GetSceneList", json!({}), timeout, deadline).await?;
        let scene_exists = scenes_data
            .get("scenes")
            .and_then(Value::as_array)
            .map(|scenes| {
                scenes.iter().any(|s| {
                    s.get("sceneName").and_then(Value::as_str) == Some(config.scene_name.as_str())
                })
            })
            .unwrap_or(false);
        if !scene_exists {
            request_ready(
                client,
                "CreateScene",
                json!({"sceneName": config.scene_name}),
                timeout,
                deadline,
            )
            .await?;
        }

        // Verify the display-capture input kind is actually available in this
        // OBS build (OBS 32+ lists xshm_input_v2 and rejects obsolete kinds).
        let kinds_data = request_ready(
            client,
            "GetInputKindList",
            json!({"unversioned": false}),
            timeout,
            deadline,
        )
        .await?;
        let obs_input_kinds: Vec<String> = kinds_data
            .get("inputKinds")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let available_display_kinds: Vec<String> = obs_input_kinds
            .iter()
            .filter(|kind| is_display_capture_kind(kind))
            .cloned()
            .collect();
        let preferred_kind = if let Some(explicit) = &config.source_kind {
            explicit.clone()
        } else {
            let candidates: &[&str] = match target {
                ObsTarget::Windows => &["monitor_capture"],
                ObsTarget::Linux => &["xshm_input_v2", "xshm_input"],
                ObsTarget::MacOs => &["display_capture", "screen_capture"],
            };
            candidates
                .iter()
                .find(|candidate| obs_input_kinds.iter().any(|k| k == *candidate))
                .map(|s| (*s).to_string())
                .unwrap_or_else(|| source_kind_expected.clone())
        };
        if !obs_input_kinds.contains(&preferred_kind) {
            return Err(CaptureError::SourceKindUnsupported {
                kind: preferred_kind,
                available: available_display_kinds,
            });
        }
        tracing::debug!(
            source_kind = preferred_kind.as_str(),
            "obs display capture input kind selected"
        );

        // Input provisioning and display-capture kind validation.
        let inputs_data =
            request_ready(client, "GetInputList", json!({}), timeout, deadline).await?;
        let existing_input = inputs_data
            .get("inputs")
            .and_then(Value::as_array)
            .and_then(|inputs| {
                inputs.iter().find(|i| {
                    i.get("inputName").and_then(Value::as_str) == Some(config.source_name.as_str())
                })
            })
            .cloned();
        let source_kind = if let Some(input) = existing_input {
            let kind = input
                .get("inputKind")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if !is_display_capture_kind(&kind) {
                return Err(CaptureError::UnsafeSource {
                    name: config.source_name.clone(),
                    kind,
                });
            }
            kind
        } else {
            let kind = preferred_kind.clone();
            request_ready(
                client,
                "CreateInput",
                json!({
                    "sceneName": config.scene_name,
                    "inputName": config.source_name,
                    "inputKind": kind,
                    "inputSettings": {},
                    "sceneItemEnabled": true,
                }),
                timeout,
                deadline,
            )
            .await?;
            kind
        };

        // Ensure the display source is part of our scene, then make it the program scene.
        let items_data = request_ready(
            client,
            "GetSceneItemList",
            json!({"sceneName": config.scene_name}),
            timeout,
            deadline,
        )
        .await?;
        let in_scene = items_data
            .get("sceneItems")
            .and_then(Value::as_array)
            .map(|items| {
                items.iter().any(|item| {
                    item.get("sourceName").and_then(Value::as_str)
                        == Some(config.source_name.as_str())
                })
            })
            .unwrap_or(false);
        if !in_scene {
            request_ready(
                client,
                "CreateSceneItem",
                json!({
                    "sceneName": config.scene_name,
                    "sourceName": config.source_name,
                    "sceneItemEnabled": true,
                }),
                timeout,
                deadline,
            )
            .await?;
        }
        request_ready(
            client,
            "SetCurrentProgramScene",
            json!({"sceneName": config.scene_name}),
            timeout,
            deadline,
        )
        .await?;

        // Select the target display via OBS properties list (display index) and
        // disable cursor capture where supported.
        let mut display_selected = None;
        let settings = if source_kind == "pipewire-screen-capture-source" {
            // Wayland portal prompts the user for a display; no unattended selection.
            json!({})
        } else {
            let property = Self::display_property_name(&source_kind);
            let prop_result = request_ready(
                client,
                "GetInputPropertiesListPropertyItems",
                json!({
                    "inputName": config.source_name,
                    "propertyName": property,
                }),
                timeout,
                deadline,
            )
            .await;
            let selected_value: Option<Value> = match prop_result {
                Ok(data) => {
                    let items = data
                        .get("propertyItems")
                        .and_then(Value::as_array)
                        .cloned()
                        .unwrap_or_default();
                    // OBS XSHM v2 prepends a disabled "Select a Display" placeholder
                    // (value -1) while the source still uses its default; ignore
                    // disabled entries when mapping displayIndex to a real display.
                    let enabled_items: Vec<&Value> = items
                        .iter()
                        .filter(|item| {
                            item.get("itemEnabled").and_then(Value::as_bool) != Some(false)
                        })
                        .collect();
                    let numeric_value = |item: &Value| -> Option<i64> {
                        let value = item.get("itemValue")?;
                        value
                            .as_i64()
                            .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
                            .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
                    };
                    let chosen = if matches!(
                        source_kind.as_str(),
                        "xshm_input" | "xshm_input_v2" | "display_capture" | "screen_capture"
                    ) {
                        enabled_items
                            .iter()
                            .find(|item| {
                                numeric_value(item) == Some(i64::from(config.display_index))
                            })
                            .copied()
                            .or_else(|| enabled_items.get(config.display_index as usize).copied())
                    } else {
                        enabled_items.get(config.display_index as usize).copied()
                    };
                    if let Some(item) = chosen {
                        display_selected = item
                            .get("itemName")
                            .and_then(Value::as_str)
                            .map(str::to_string);
                        item.get("itemValue").cloned()
                    } else if (source_kind == "xshm_input" || source_kind == "xshm_input_v2")
                        && enabled_items.is_empty()
                    {
                        // X11 screen index is directly usable if the property list is empty.
                        Some(json!(config.display_index))
                    } else {
                        return Err(CaptureError::DisplayNotFound(format!(
                            "displayIndex {} not available ({} enabled of {} listed)",
                            config.display_index,
                            enabled_items.len(),
                            items.len()
                        )));
                    }
                }
                Err(err) => {
                    if source_kind == "xshm_input"
                        || source_kind == "xshm_input_v2"
                        || source_kind == "display_capture"
                        || source_kind == "screen_capture"
                    {
                        Some(json!(config.display_index))
                    } else {
                        return Err(err);
                    }
                }
            };
            let value = selected_value.unwrap_or(Value::Null);
            match source_kind.as_str() {
                "monitor_capture" => {
                    json!({"monitor_id": value, "capture_cursor": false})
                }
                "xshm_input" | "xshm_input_v2" => {
                    let screen = value
                        .as_i64()
                        .or_else(|| value.as_str().and_then(|s| s.parse::<i64>().ok()))
                        .unwrap_or(config.display_index as i64);
                    json!({"screen": screen, "show_cursor": false, "advanced": false})
                }
                "display_capture" | "screen_capture" => {
                    json!({"display": value, "show_cursor": false})
                }
                _ => json!({}),
            }
        };
        request_ready(
            client,
            "SetInputSettings",
            json!({
                "inputName": config.source_name,
                "inputSettings": settings,
                "overlay": true,
            }),
            timeout,
            deadline,
        )
        .await?;

        Ok(ProvisionedObs {
            obs_version,
            obs_web_socket_version,
            supported_image_formats,
            platform,
            scene_name: config.scene_name.clone(),
            source_name: config.source_name.clone(),
            source_kind,
            display_selected,
            managed_process: self.child.is_some(),
        })
    }

    async fn cleanup(&mut self) -> CaptureResult<()> {
        if let Some(client) = self.client.take() {
            client.close().await;
        }
        if let Some(mut managed) = self.child.take() {
            terminate_child(&mut managed.child).await;
        }
        self.provisioned = None;
        Ok(())
    }
}

async fn terminate_child(child: &mut Child) {
    if matches!(child.try_wait(), Ok(Some(_))) {
        return;
    }
    let pid = child.id();
    #[cfg(unix)]
    {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        // taskkill without /F asks the GUI process to close (WM_CLOSE).
        let _ = Command::new("taskkill")
            .arg("/PID")
            .arg(pid.to_string())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) => {}
            Err(_) => break,
        }
        if tokio::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Send a request, retrying while OBS reports `NotReady` (status 207 during
/// frontend startup/scene-collection loading) until `deadline`.
async fn request_ready(
    client: &mut ObsWsClient,
    request_type: &str,
    request_data: Value,
    timeout: Duration,
    deadline: tokio::time::Instant,
) -> CaptureResult<Value> {
    loop {
        match client
            .request(request_type, request_data.clone(), timeout)
            .await
        {
            Err(CaptureError::ObsRequestFailed { code: 207, .. }) => {
                let now = tokio::time::Instant::now();
                if now >= deadline {
                    return Err(CaptureError::ObsConnectFailed(format!(
                        "OBS was not ready for {request_type} before start timeout"
                    )));
                }
                tokio::time::sleep((deadline - now).min(Duration::from_millis(100))).await;
            }
            other => return other,
        }
    }
}

impl Drop for ObsCaptureProvider {
    fn drop(&mut self) {
        if let Some(mut managed) = self.child.take() {
            let _ = managed.child.kill();
            let _ = managed.child.wait();
        }
    }
}

impl CaptureProvider for ObsCaptureProvider {
    fn provider_name(&self) -> &'static str {
        "obs-websocket-v5"
    }

    fn start<'a>(
        &'a mut self,
        request: &'a ProvisionRequest,
    ) -> BoxFuture<'a, CaptureResult<ProvisionedObs>> {
        Box::pin(async move {
            request.config.validate()?;
            self.cleanup().await?;
            self.data_dir = request.data_dir.clone();
            self.request_timeout_ms = request.config.request_timeout_ms;
            match request.config.launch_mode {
                LaunchMode::Managed => {
                    let plan = prepare_managed_config(&request.config, &request.data_dir)?;
                    let executable = plan.executable.clone();
                    let mut cmd = Command::new(&executable);
                    cmd.args(&plan.args);
                    for (key, value) in &plan.env {
                        cmd.env(key, value);
                    }
                    cmd.current_dir(&plan.working_dir)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null());
                    let child = cmd.spawn().map_err(|err| {
                        CaptureError::ObsLaunchFailed(format!(
                            "spawn {}: {err}",
                            executable.display()
                        ))
                    })?;
                    self.child = Some(ManagedChild { child });
                    self.launch_plan = Some(plan);

                    let port = request.config.obs_web_socket_port;
                    let password = request.config.web_socket_password.clone();
                    let start_timeout = Duration::from_millis(request.config.start_timeout_ms);
                    let deadline = tokio::time::Instant::now() + start_timeout;
                    let mut last_error: Option<CaptureError> = None;
                    while tokio::time::Instant::now() < deadline {
                        let remaining =
                            deadline.saturating_duration_since(tokio::time::Instant::now());
                        let attempt_timeout = remaining.min(Duration::from_millis(2_000));
                        match ObsWsClient::connect(port, &password, attempt_timeout).await {
                            Ok(client) => {
                                self.client = Some(client);
                                break;
                            }
                            Err(err) => {
                                let auth_failed = matches!(err, CaptureError::ObsAuthFailed(_));
                                last_error = Some(err);
                                if auth_failed {
                                    let message =
                                        last_error.as_ref().map(|e| e.to_string()).unwrap_or_else(
                                            || "OBS WebSocket authentication failed".to_string(),
                                        );
                                    self.cleanup().await?;
                                    return Err(CaptureError::ObsAuthFailed(message));
                                }
                                if let Some(managed) = self.child.as_mut() {
                                    if let Ok(Some(status)) = managed.child.try_wait() {
                                        self.cleanup().await?;
                                        return Err(CaptureError::ObsLaunchFailed(format!(
                                            "OBS ({}) exited during startup ({status}); check OBS Studio {} and isolated config directory writability",
                                            executable.display(),
                                            crate::config::EXPECTED_OBS_VERSION,
                                        )));
                                    }
                                }
                                let remaining =
                                    deadline.saturating_duration_since(tokio::time::Instant::now());
                                if remaining.is_zero() {
                                    break;
                                }
                                tokio::time::sleep(remaining.min(Duration::from_millis(250))).await;
                            }
                        }
                    }
                    if self.client.is_none() {
                        let message = last_error
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "timed out waiting for OBS WebSocket".to_string());
                        self.cleanup().await?;
                        return Err(CaptureError::ObsConnectFailed(message));
                    }
                }
                LaunchMode::Existing => {
                    let timeout =
                        Duration::from_millis(request.config.request_timeout_ms.max(2_000));
                    let client = ObsWsClient::connect(
                        request.config.obs_web_socket_port,
                        &request.config.web_socket_password,
                        timeout,
                    )
                    .await?;
                    self.client = Some(client);
                }
            }
            match self.provision(request).await {
                Ok(provisioned) => {
                    self.provisioned = Some(provisioned.clone());
                    Ok(provisioned)
                }
                Err(err) => {
                    let _ = self.cleanup().await;
                    Err(err)
                }
            }
        })
    }

    fn screenshot<'a>(
        &'a mut self,
        request: &'a ScreenshotRequest,
    ) -> BoxFuture<'a, CaptureResult<CapturedImage>> {
        Box::pin(async move {
            let provisioned = self.provisioned.clone().ok_or(CaptureError::NotRunning)?;
            let timeout = Duration::from_millis(self.request_timeout_ms);
            let client = self.client.as_mut().ok_or(CaptureError::NotRunning)?;
            let mut data = json!({
                "sourceName": provisioned.source_name,
                "imageFormat": request.format,
            });
            if let Some(width) = request.width {
                data["imageWidth"] = json!(width);
            }
            if let Some(quality) = request.quality {
                data["imageCompressionQuality"] = json!(quality);
            }
            let requested_at_ms = now_ms();
            let response = client.request("GetSourceScreenshot", data, timeout).await?;
            let response_at_ms = now_ms();
            let image_data = response
                .get("imageData")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    CaptureError::ScreenshotFailed(
                        "GetSourceScreenshot missing imageData".to_string(),
                    )
                })?;
            let base64_payload = image_data
                .split_once("base64,")
                .map(|(_, rest)| rest)
                .unwrap_or(image_data);
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(base64_payload)
                .map_err(|err| CaptureError::ImageInvalid(format!("base64 decode: {err}")))?;
            if bytes.is_empty() {
                return Err(CaptureError::ImageInvalid(
                    "OBS returned an empty screenshot".to_string(),
                ));
            }
            Ok(CapturedImage {
                format: request.format.clone(),
                bytes,
                requested_at_ms,
                response_at_ms,
            })
        })
    }

    fn stop<'a>(&'a mut self) -> BoxFuture<'a, CaptureResult<()>> {
        Box::pin(async move { self.cleanup().await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_name_is_stable() {
        let provider = ObsCaptureProvider::new(PathBuf::from("/tmp"));
        assert_eq!(provider.provider_name(), "obs-websocket-v5");
    }

    #[test]
    fn display_property_mapping_is_display_only() {
        assert_eq!(
            ObsCaptureProvider::display_property_name("monitor_capture"),
            "monitor_id"
        );
        assert_eq!(
            ObsCaptureProvider::display_property_name("xshm_input"),
            "screen"
        );
        assert!(!is_display_capture_kind("game_capture"));
        assert!(!is_display_capture_kind("window_capture"));
        assert!(is_display_capture_kind("monitor_capture"));
    }

    fn existing_config(port: u16, password: &str) -> CaptureConfig {
        CaptureConfig {
            launch_mode: LaunchMode::Existing,
            obs_web_socket_port: port,
            web_socket_password: password.to_string(),
            request_timeout_ms: 2_000,
            start_timeout_ms: 2_000,
            ..CaptureConfig::default()
        }
    }

    #[tokio::test]
    async fn provider_provisions_display_source_and_captures_from_mock_obs() {
        let server = crate::mock::MockObsServer::start("pw").await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let config = existing_config(server.port(), "pw");
        let mut provider = ObsCaptureProvider::new(tmp.path().to_path_buf());
        let request = ProvisionRequest {
            config: config.clone(),
            data_dir: tmp.path().to_path_buf(),
        };
        let provisioned = provider.start(&request).await.unwrap();
        assert_eq!(provisioned.obs_version, "33.0.3");
        assert_eq!(provisioned.obs_web_socket_version, "5.7.6");
        assert_eq!(provisioned.scene_name, config.scene_name);
        assert_eq!(provisioned.source_name, config.source_name);
        assert_eq!(
            provisioned.source_kind,
            ObsTarget::host().default_display_capture_kind()
        );
        assert!(!provisioned.managed_process);
        assert_eq!(
            provisioned.display_selected.as_deref(),
            Some("Mock Display 1")
        );
        assert_eq!(
            server.current_program_scene().as_deref(),
            Some(config.scene_name.as_str())
        );
        let settings = server.input_settings(&config.source_name).unwrap();
        if ObsTarget::host() == ObsTarget::Windows {
            assert_eq!(settings["capture_cursor"], false);
            assert_eq!(settings["monitor_id"], r"\\?\DISPLAY#MOCK#1");
        } else {
            assert_eq!(settings["show_cursor"], false);
            assert_eq!(settings["screen"], 0);
        }
        let image = provider
            .screenshot(&ScreenshotRequest {
                format: "png".to_string(),
                width: Some(64),
                quality: Some(80),
            })
            .await
            .unwrap();
        assert_eq!(
            crate::store::image_dimensions("png", &image.bytes),
            Some((1, 1))
        );
        assert!(image.response_at_ms >= image.requested_at_ms);
        provider.stop().await.unwrap();
        let requests = server.requests();
        for expected in [
            "GetVersion",
            "GetSceneList",
            "CreateScene",
            "GetInputList",
            "CreateInput",
            "GetSceneItemList",
            "SetCurrentProgramScene",
            "GetInputPropertiesListPropertyItems",
            "SetInputSettings",
            "GetSourceScreenshot",
        ] {
            assert!(
                requests.iter().any(|r| r == expected),
                "missing request {expected}; got {requests:?}"
            );
        }
    }

    #[tokio::test]
    async fn provider_refuses_unsafe_existing_game_capture_source() {
        let server = crate::mock::MockObsServer::start("pw").await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let config = existing_config(server.port(), "pw");
        server.add_input(&config.source_name, "game_capture", &config.scene_name);
        let mut provider = ObsCaptureProvider::new(tmp.path().to_path_buf());
        let request = ProvisionRequest {
            config: config.clone(),
            data_dir: tmp.path().to_path_buf(),
        };
        let err = provider.start(&request).await.expect_err("must refuse");
        match err {
            CaptureError::UnsafeSource { name, kind } => {
                assert_eq!(name, config.source_name);
                assert_eq!(kind, "game_capture");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn provider_surfaces_wrong_password_auth_failure() {
        let server = crate::mock::MockObsServer::start("right").await.unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let config = existing_config(server.port(), "wrong");
        let mut provider = ObsCaptureProvider::new(tmp.path().to_path_buf());
        let request = ProvisionRequest {
            config,
            data_dir: tmp.path().to_path_buf(),
        };
        let err = provider.start(&request).await.expect_err("must fail");
        assert!(matches!(err, CaptureError::ObsAuthFailed(_)), "{err:?}");
        assert!(!err.to_string().contains("wrong"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn managed_start_prepares_isolated_config_and_reports_early_exit() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let exe = tmp.path().join("bin").join("obs");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, b"#!/bin/sh\nexit 1\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        let data_dir = tmp.path().join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let config = CaptureConfig {
            launch_mode: LaunchMode::Managed,
            obs_executable: Some(exe),
            web_socket_password: "managed-test-secret".to_string(),
            request_timeout_ms: 500,
            start_timeout_ms: 1_000,
            ..CaptureConfig::default()
        };
        let mut provider = ObsCaptureProvider::new(data_dir.clone());
        let request = ProvisionRequest {
            config,
            data_dir: data_dir.clone(),
        };
        let err = provider.start(&request).await.expect_err("fake obs exits");
        assert!(
            matches!(
                err,
                CaptureError::ObsLaunchFailed(_) | CaptureError::ObsConnectFailed(_)
            ),
            "unexpected error: {err:?}"
        );
        assert!(!err.to_string().contains("managed-test-secret"));
        let app_config = data_dir.join("obs/config/obs-studio");
        assert!(app_config.join("user.ini").is_file());
        let ws_path = app_config.join("plugin_config/obs-websocket/config.json");
        let ws: Value = serde_json::from_slice(&std::fs::read(&ws_path).unwrap()).unwrap();
        assert_eq!(ws["server_enabled"], true);
        assert_eq!(ws["auth_required"], true);
        assert_eq!(ws["server_password"], "managed-test-secret");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&ws_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }
}
