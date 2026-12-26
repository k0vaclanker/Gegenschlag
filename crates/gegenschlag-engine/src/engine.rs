//! Engine state, GSI listener lifecycle, session persistence and request handlers.

use crate::capture_runtime::{
    capture_error_to_protocol, preflight_result, CaptureConfigureParams, CaptureEvent,
    CaptureHandle,
};
use crate::cli::{Cli, ENGINE_NAME, ENGINE_VERSION, PROTOCOL_VERSION};
use crate::derive::{self, LiveTracker};
use crate::economy_runtime::{self, FoundationCache};
use crate::gsi_runtime::{
    resolve_target, restart_warning, validate_config_path, GsiConfigureParams, GsiSettings,
    GsiStatus, ManualGetResult,
};
use crate::protocol::ProtocolError;
use crate::snapshot::{
    build_snapshot, EconomySnapshot, SnapshotFoundation, SnapshotInput, WarningItem,
};
use crate::store::{
    generate_session_id, now_ms, redact_raw_payload, resolve_data_dir, validate_session_id,
    PayloadLogEntry, SessionMeta, SessionStore,
};
use gegenschlag_capture::config::CaptureConfig;
use gegenschlag_capture::obs::ProvisionRequest;
use gegenschlag_capture::store::encode_data_uri;
use gegenschlag_capture::CaptureStore;
use gegenschlag_core::calibration::EconomyModel;
use gegenschlag_core::capture::GsiFrameSample;
use gegenschlag_core::economy_estimation::observations::ObservationLedger;
use gegenschlag_core::economy_estimation::{
    adapt_vision_batch, AdaptivePolicy, EstimateOptions, ForecastOptions, StrategyRegistry,
};
use gegenschlag_core::loadout::{template_slots, TemplateTier};
use gegenschlag_core::overrides::{parse_overrides, validate_overrides_value, ManualOverrides};
use gegenschlag_core::rules::{Side, RULESET_VERSION};
use gegenschlag_gsi::cfg::{check_cfg, remove_our_cfg, validate_sections, CFG_FILE_NAME};
use gegenschlag_gsi::listener::DEFAULT_QUEUE_CAPACITY;
use gegenschlag_gsi::{
    raw_payload_channel, GameStateListener, ListenerStatsSnapshot, RawGsiPayload,
};
use gegenschlag_vision_runtime::{
    analyze_session_with_external, status_value, VisionConfigurePatch, VisionRunOptions,
    VisionRuntimeConfig, VisionRuntimeError,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::sync::mpsc;

/// Connectivity window: last payload within this age means connected.
pub const CONNECTED_WINDOW_MS: u64 = 30_000;
/// Snapshot event emission coalescing window.
pub const SNAPSHOT_THROTTLE_MS: u64 = 200;

/// Pending protocol event queued by a request handler (drained after response).
#[derive(Clone, Debug)]
pub struct PendingEvent {
    /// Event name.
    pub event: String,
    /// Event params JSON.
    pub params: Value,
}

/// Active session runtime state.
pub struct SessionRuntime {
    /// Persisted metadata.
    pub meta: SessionMeta,
    /// Live tracker state.
    pub tracker: LiveTracker,
    /// Raw override document.
    pub overrides_raw: Value,
    /// Parsed override document.
    pub overrides_parsed: ManualOverrides,
    /// Latest built snapshot.
    pub snapshot: Option<EconomySnapshot>,
    /// Cached enemy-economy estimate fingerprint.
    pub enemy_estimate_key: Option<u64>,
    /// Cached enemy-economy estimate.
    pub enemy_estimate: Option<gegenschlag_core::enemy_economy::EnemyTeamEstimate>,
    /// Normalized observation ingestion ledger.
    pub observation_ledger: ObservationLedger,
    /// Adaptive strategy selection policy state.
    pub adaptive_policy: AdaptivePolicy,
    /// Cached generic foundation result for the current fingerprint.
    pub foundation_cache: Option<FoundationCache>,
    /// Seen feedback keys to avoid scoring the same observation twice.
    pub foundation_feedback_seen: std::collections::BTreeSet<String>,
}

fn foundation_from_cache(cache: Option<&FoundationCache>) -> SnapshotFoundation {
    match cache {
        Some(cache) => SnapshotFoundation {
            economy_estimates: cache.estimates.clone(),
            economy_forecasts: cache.forecasts.clone(),
            economy_observations: cache.observation_summary.clone(),
            economy_adaptive: cache.adaptive_summary.clone(),
            behavior_overlay: cache.behavior_overlay_summary.clone(),
        },
        None => SnapshotFoundation::default(),
    }
}

fn strategy_error_to_protocol(
    err: gegenschlag_core::economy_estimation::StrategyError,
) -> ProtocolError {
    ProtocolError::new("STRATEGY_ERROR", err.to_string(), None)
}

/// Main engine object.
pub struct Engine {
    /// Absolute data dir.
    pub data_dir: PathBuf,
    /// Session store.
    pub store: SessionStore,
    /// Persisted GSI settings (including token; never exposed).
    pub settings: GsiSettings,
    /// Whether GSI auth is required this run.
    pub require_auth: bool,
    /// Raw payload channel sender for listener recreation.
    payload_tx: mpsc::Sender<RawGsiPayload>,
    /// Raw payload channel receiver consumed by the main loop.
    pub payload_rx: Option<mpsc::Receiver<RawGsiPayload>>,
    /// Current listener handle.
    pub listener: Option<GameStateListener>,
    /// Last bind error (if any).
    pub bind_error: Option<String>,
    /// Active session runtime, if a payload has started one.
    pub session: Option<SessionRuntime>,
    /// Global event sequence.
    pub event_seq: u64,
    /// Global snapshot revision sequence.
    pub snapshot_seq: u64,
    /// Accepted payload count since engine start.
    pub payload_count: u64,
    /// Last accepted payload epoch ms since engine start.
    pub last_payload_at_ms: Option<u64>,
    /// Last observed connectivity state.
    pub last_connected: bool,
    /// Pending protocol events.
    pub pending_events: Vec<PendingEvent>,
    /// Whether a newer snapshot should be emitted on the throttle timer.
    pub snapshot_dirty: bool,
    /// Last listener stats snapshot for warning notices.
    pub last_stats: ListenerStatsSnapshot,
    /// Active pure economy model (rules/prices/calibration).
    pub model: EconomyModel,
    /// Optional nonfatal calibration load warning.
    pub model_warning: Option<WarningItem>,
    /// Optional retention cap for stored sessions (env seam).
    pub max_sessions: Option<usize>,
    /// Persisted capture configuration (`<dataDir>/capture.json`).
    pub capture_config: CaptureConfig,
    /// Optional nonfatal capture config load warning.
    pub capture_config_warning: Option<WarningItem>,
    /// Capture worker handle (OBS display capture provider seam).
    pub capture: CaptureHandle,
    /// Persisted local vision runtime config (`<dataDir>/vision.json`).
    pub vision_config: VisionRuntimeConfig,
    /// Optional nonfatal vision config load warning.
    pub vision_config_warning: Option<WarningItem>,
}

fn parse_subject_list(
    value: Option<&Value>,
) -> Result<Vec<gegenschlag_core::economy_estimation::EconomySubject>, ProtocolError> {
    use gegenschlag_core::economy_estimation::EconomySubject;
    let default = || vec![EconomySubject::OwnTeam, EconomySubject::EnemyTeam];
    let Some(value) = value else {
        return Ok(default());
    };
    if value.is_null() {
        return Ok(default());
    }
    let Some(array) = value.as_array() else {
        return Err(ProtocolError::invalid_request("subjects must be an array"));
    };
    let mut subjects = Vec::with_capacity(array.len());
    for item in array {
        if let Some(text) = item.as_str() {
            let subject = match text.trim() {
                "ownTeam" | "own_team" | "own" => EconomySubject::OwnTeam,
                "enemyTeam" | "enemy_team" | "enemy" => EconomySubject::EnemyTeam,
                "localPlayer" | "local_player" | "local" => EconomySubject::LocalPlayer,
                other => {
                    return Err(ProtocolError::invalid_request(format!(
                        "invalid subject string: {other}"
                    )))
                }
            };
            subjects.push(subject);
        } else {
            let subject: EconomySubject = serde_json::from_value(item.clone())
                .map_err(|err| ProtocolError::invalid_request(format!("invalid subject: {err}")))?;
            subjects.push(subject);
        }
    }
    Ok(subjects)
}

fn vision_status_for_config(config: &VisionRuntimeConfig) -> Value {
    status_value(config)
        .unwrap_or_else(|_| json!({"available": false, "provider": "stub", "capabilities": []}))
}

fn param_session_id(params: &Value) -> Result<Option<&str>, ProtocolError> {
    match params.get("sessionId") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_str()
            .map(Some)
            .ok_or_else(|| ProtocolError::invalid_request("sessionId must be a string")),
    }
}

impl Engine {
    /// Initialize directories/settings/listener. Startup bind failure is
    /// nonfatal (reported via status/warnings; configure can retry).
    pub async fn new(cli: Cli) -> Result<Self, String> {
        let data_dir = resolve_data_dir(cli.data_dir.clone());
        std::fs::create_dir_all(&data_dir)
            .map_err(|err| format!("failed to create data dir {}: {err}", data_dir.display()))?;
        let data_dir = std::fs::canonicalize(&data_dir).unwrap_or(data_dir);
        let store = SessionStore::new(&data_dir).map_err(|err| err.to_string())?;
        let mut settings = GsiSettings::load_or_create(&data_dir);
        if settings.token.is_empty() {
            settings.token =
                gegenschlag_gsi::security::generate_token().map_err(|err| err.to_string())?;
        }

        // Apply CLI overrides to settings.
        let mut settings_changed = false;
        if let Some(port) = cli.port {
            if settings.port != port {
                settings.port = port;
                settings_changed = true;
            }
        }
        if let Some(config_path) = &cli.config_path {
            validate_config_path(config_path)?;
            let cfg_dir = config_path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            if settings.config_path.as_ref() != Some(config_path) {
                settings.config_path = Some(config_path.clone());
                settings.cfg_dir = Some(cfg_dir);
                settings_changed = true;
            }
        } else if cli.cs2_dir.is_some() || cli.csgo_dir.is_some() {
            let cfg_dir = gegenschlag_gsi::cfg::resolve_cfg_dir(
                None,
                cli.cs2_dir.as_deref(),
                cli.csgo_dir.as_deref(),
            )
            .map_err(|err| format!("failed to resolve cs2/csgo cfg dir: {err}"))?;
            if settings.cfg_dir.as_ref() != Some(&cfg_dir) || settings.config_path.is_some() {
                settings.cfg_dir = Some(cfg_dir);
                settings.config_path = None;
                settings_changed = true;
            }
        }
        if settings_changed {
            settings.save(&data_dir)?;
        }

        let require_auth = !cli.no_auth;
        let (payload_tx, payload_rx) = raw_payload_channel(DEFAULT_QUEUE_CAPACITY);
        let calibration_path = data_dir.join("calibration.json");
        let (model, model_warning) = match EconomyModel::load_optional_file(&calibration_path) {
            Ok(Some(model)) => (model, None),
            Ok(None) => (EconomyModel::builtin(), None),
            Err(err) => (
                EconomyModel::builtin(),
                Some(WarningItem::new(
                    "CALIBRATION_INVALID",
                    format!("calibration.json ignored, using builtin rules/calibration: {err}"),
                )),
            ),
        };
        let max_sessions = std::env::var("GEGENSCHLAG_MAX_SESSIONS")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .filter(|value| *value > 0);
        let (capture_config, capture_config_warning_text) =
            CaptureConfig::load_or_create(&data_dir);
        let capture_config_warning = capture_config_warning_text
            .map(|message| WarningItem::new("CAPTURE_CONFIG_INVALID", message));
        let capture = CaptureHandle::spawn(data_dir.clone(), capture_config.clone());
        let (vision_config, vision_config_warning_text) = VisionRuntimeConfig::load(&data_dir);
        let vision_config_warning = vision_config_warning_text
            .map(|message| WarningItem::new("VISION_CONFIG_INVALID", message));

        let mut engine = Self {
            data_dir,
            store,
            settings,
            require_auth,
            payload_tx,
            payload_rx: Some(payload_rx),
            listener: None,
            bind_error: None,
            session: None,
            event_seq: 0,
            snapshot_seq: 0,
            payload_count: 0,
            last_payload_at_ms: None,
            last_connected: false,
            pending_events: Vec::new(),
            snapshot_dirty: false,
            last_stats: ListenerStatsSnapshot::default(),
            model,
            model_warning,
            max_sessions,
            capture_config,
            capture_config_warning,
            capture,
            vision_config,
            vision_config_warning,
        };
        engine.start_initial_listener().await;
        Ok(engine)
    }

    async fn start_initial_listener(&mut self) {
        let port = self.settings.port;
        match self.make_listener(port) {
            Ok(listener) => match listener.start().await {
                Ok(()) => {
                    let actual_port = listener.actual_addr().map(|a| a.port()).unwrap_or(port);
                    if port == 0 && actual_port != 0 {
                        self.settings.port = actual_port;
                        let _ = self.settings.save(&self.data_dir);
                    }
                    self.listener = Some(listener);
                    self.bind_error = None;
                }
                Err(err) => {
                    self.bind_error = Some(err.to_string());
                    self.listener = Some(listener);
                }
            },
            Err(err) => {
                self.bind_error = Some(err.to_string());
            }
        }
        self.last_stats = self
            .listener
            .as_ref()
            .map(|l| l.stats())
            .unwrap_or_default();
    }

    /// Take the raw payload receiver for the main loop (once).
    pub fn take_payload_rx(&mut self) -> Option<mpsc::Receiver<RawGsiPayload>> {
        self.payload_rx.take()
    }

    /// Make a loopback listener configured for the current port/token.
    fn make_listener(&self, port: u16) -> Result<GameStateListener, gegenschlag_gsi::Error> {
        let token = if self.settings.token.is_empty() {
            None
        } else {
            Some(self.settings.token.clone())
        };
        GameStateListener::loopback(port, self.require_auth, token, self.payload_tx.clone())
    }

    fn listener_actual_port(&self) -> Option<u16> {
        self.listener.as_ref().and_then(|listener| {
            if listener.is_running() {
                listener.actual_addr().map(|a| a.port())
            } else {
                None
            }
        })
    }

    fn listener_running(&self) -> bool {
        self.listener
            .as_ref()
            .map(|l| l.is_running())
            .unwrap_or(false)
    }

    /// Whether GSI is currently considered connected.
    pub fn is_connected(&self) -> bool {
        self.listener_running()
            && self
                .last_payload_at_ms
                .map(|t| now_ms().saturating_sub(t) <= CONNECTED_WINDOW_MS)
                .unwrap_or(false)
    }

    fn listener_stats(&self) -> ListenerStatsSnapshot {
        self.listener
            .as_ref()
            .map(|l| l.stats())
            .unwrap_or_default()
    }

    fn cfg_check(&self, port: u16) -> (Option<String>, bool, bool) {
        let path = self.settings.effective_cfg_path();
        let Some(path) = path else {
            return (None, false, false);
        };
        let expected = self.settings.expected_cfg_text(port);
        let check = if let Some(parent) = path.parent() {
            check_cfg(parent, &expected)
        } else {
            gegenschlag_gsi::cfg::CfgCheck {
                path: path.clone(),
                installed: false,
                matches: false,
            }
        };
        let installed = check.installed && check.path == path;
        let matches = check.matches && check.path == path;
        (Some(path.to_string_lossy().to_string()), installed, matches)
    }

    fn gsi_warnings_for(&self, port: u16, stats: &ListenerStatsSnapshot) -> Vec<WarningItem> {
        let mut warnings = Vec::new();
        if self.settings.requires_cs2_restart {
            warnings.push(restart_warning());
        }
        if let Some(err) = &self.bind_error {
            warnings.push(WarningItem::new(
                "GSI_BIND_FAILED",
                format!("GSI listener is not bound: {err}"),
            ));
        }
        let (_, installed, matches) = self.cfg_check(port);
        if installed && !matches {
            warnings.push(WarningItem::new(
                "GSI_CFG_STALE",
                "GSI cfg does not match current engine config; call gsi.configure",
            ));
        }
        if stats.auth_rejected > 0 {
            warnings.push(WarningItem::new(
                "GSI_AUTH_REJECTED",
                format!(
                    "Rejected {} GSI payload(s) with missing or invalid auth token",
                    stats.auth_rejected
                ),
            ));
        }
        if stats.queue_dropped > 0 {
            warnings.push(WarningItem::new(
                "GSI_QUEUE_DROPPED",
                format!(
                    "Dropped {} GSI raw payload(s) because the bounded queue was full",
                    stats.queue_dropped
                ),
            ));
        }
        warnings
    }

    /// Build current `GsiStatus`.
    pub fn gsi_status(&self) -> GsiStatus {
        let running = self.listener_running();
        let bound = self
            .listener
            .as_ref()
            .filter(|l| l.is_running())
            .and_then(|l| l.actual_addr());
        let port = bound.map(|a| a.port()).unwrap_or(self.settings.port);
        let (cfg_path, cfg_installed, cfg_matches_current) = self.cfg_check(port);
        let stats = self.listener_stats();
        let warnings = self.gsi_warnings_for(port, &stats);
        GsiStatus {
            running,
            port,
            bound_addr: bound.map(|a| a.to_string()),
            cfg_path,
            cfg_installed,
            cfg_matches_current,
            requires_cs2_restart: self.settings.requires_cs2_restart,
            observer_mode: self.settings.observer_mode,
            local_player_steam_id: self
                .session
                .as_ref()
                .and_then(|s| s.tracker.local_steam_id.clone()),
            last_payload_at_ms: self.last_payload_at_ms,
            payload_count: self.payload_count,
            connected: self.is_connected(),
            session_id: self.session.as_ref().map(|s| s.meta.session_id.clone()),
            warnings,
        }
    }

    fn push_event(&mut self, event: &str, params: Value) {
        self.pending_events.push(PendingEvent {
            event: event.to_string(),
            params,
        });
    }

    fn queue_gsi_status_event(&mut self) {
        let status = self.gsi_status();
        let value = serde_json::to_value(status).unwrap_or(Value::Null);
        self.push_event("gsi.status", value);
    }

    fn queue_warning(&mut self, warning: WarningItem) {
        let value = serde_json::to_value(warning).unwrap_or(Value::Null);
        self.push_event("warning", value);
    }

    /// Handle `hello`.
    pub fn hello_result() -> Value {
        json!({
            "engine": ENGINE_NAME,
            "engineVersion": ENGINE_VERSION,
            "protocol": PROTOCOL_VERSION,
            "rulesetVersion": RULESET_VERSION,
            "features": ["gsi", "sessions", "economy-ledger", "suggestions", "manual-overrides", "vision-stub", "rules-parity", "replay-frames", "enemy-priors", "calibration", "enemy-economy", "obs-capture", "economy-foundation", "economy-forecast", "economy-observations", "economy-adaptive", "economy-smoothing", "vision-local-runtime"],
            "modes": ["live"]
        })
    }

    /// Handle `engine.status`.
    pub fn engine_status_result(&self) -> Value {
        let gsi_status = self.gsi_status();
        let gsi_value = serde_json::to_value(&gsi_status).unwrap_or(Value::Null);
        let stats = self.listener_stats();
        let port = gsi_status.port;
        let mut warnings = self.gsi_warnings_for(port, &stats);
        if let Some(warning) = &self.model_warning {
            warnings.push(warning.clone());
        }
        if let Some(warning) = &self.capture_config_warning {
            warnings.push(warning.clone());
        }
        if let Some(warning) = &self.vision_config_warning {
            warnings.push(warning.clone());
        }
        let session = self.session.as_ref().map(|s| s.meta.session_id.clone());
        let capture_status = serde_json::to_value(self.capture.status()).unwrap_or(Value::Null);
        json!({
            "engineVersion": ENGINE_VERSION,
            "protocol": PROTOCOL_VERSION,
            "rulesetVersion": self.model.rules.ruleset_version,
            "dataDir": self.data_dir.to_string_lossy(),
            "calibration": {
                "version": self.model.calibration.version,
                "source": self.model.source,
                "rulesetVersion": self.model.rules.ruleset_version,
                "priceTableVersion": self.model.prices.version,
            },
            "retention": {
                "maxSessions": self.max_sessions,
            },
            "gsi": gsi_value,
            "capture": capture_status,
            "session": {
                "currentSessionId": session,
                "sessionCount": self.store.list_sessions().len(),
            },
            "warnings": warnings,
        })
    }

    /// Handle `gsi.status`.
    pub fn gsi_status_result(&self) -> Value {
        serde_json::to_value(self.gsi_status()).unwrap_or(Value::Null)
    }

    /// Handle `gsi.configure` (async for listener bind/stop).
    pub async fn gsi_configure(&mut self, params: Value) -> Result<Value, ProtocolError> {
        let parsed_params: GsiConfigureParams = if params.is_null() {
            GsiConfigureParams::default()
        } else {
            serde_json::from_value(params).map_err(|err| {
                ProtocolError::invalid_request(format!("invalid gsi.configure params: {err}"))
            })?
        };

        let desired_observer = parsed_params
            .observer_mode
            .unwrap_or(self.settings.observer_mode);
        let sections = if let Some(explicit) = parsed_params.sections.as_ref() {
            validate_sections(explicit)
                .map_err(|err| ProtocolError::invalid_request(err.to_string()))?;
            explicit.clone()
        } else if parsed_params.observer_mode.is_some() {
            gegenschlag_gsi::cfg::resolve_sections(None, desired_observer)
                .map_err(|err| ProtocolError::invalid_request(err.to_string()))?
        } else if self.settings.sections.is_empty() {
            gegenschlag_gsi::cfg::resolve_sections(None, desired_observer)
                .map_err(|err| ProtocolError::invalid_request(err.to_string()))?
        } else {
            self.settings.sections.clone()
        };

        let target = resolve_target(
            &self.settings,
            parsed_params.cfg_dir.as_deref(),
            parsed_params.cs2_dir.as_deref(),
        )
        .map_err(|err| {
            if err.contains(CFG_FILE_NAME) {
                ProtocolError::invalid_request(err)
            } else {
                ProtocolError::new(
                    "GSI_CFG_WRITE_FAILED",
                    format!("could not resolve GSI cfg target: {err}"),
                    None,
                )
            }
        })?;

        let desired_port = parsed_params.port.unwrap_or(self.settings.port);
        let current_port = self.listener_actual_port();
        let current_running = self.listener_running();
        let need_new_listener = if !current_running {
            true
        } else if desired_port == 0 {
            parsed_params.port.is_some() || current_port.is_none()
        } else {
            current_port != Some(desired_port)
        };

        let mut new_listener: Option<GameStateListener> = None;
        let mut listener_changed = false;
        let actual_port = if need_new_listener {
            let bind_port = if desired_port == 0 { 0 } else { desired_port };
            let listener = self.make_listener(bind_port).map_err(|err| {
                ProtocolError::new(
                    "GSI_BIND_FAILED",
                    format!("failed to create GSI listener: {err}"),
                    None,
                )
            })?;
            if let Err(err) = listener.start().await {
                let message = err.to_string();
                if !self.listener_running() {
                    self.bind_error = Some(message.clone());
                }
                return Err(ProtocolError::new(
                    "GSI_BIND_FAILED",
                    format!("failed to bind GSI listener: {message}"),
                    Some(json!({"port": bind_port})),
                ));
            }
            let bound_port = listener
                .actual_addr()
                .map(|a| a.port())
                .unwrap_or(bind_port);
            listener_changed = true;
            new_listener = Some(listener);
            bound_port
        } else {
            current_port.unwrap_or(desired_port)
        };

        let token_changed = self.settings.token.is_empty();
        if self.settings.token.is_empty() {
            self.settings.token = gegenschlag_gsi::security::generate_token().map_err(|err| {
                ProtocolError::internal(format!("failed to generate auth token: {err}"))
            })?;
        }

        let mut candidate = self.settings.clone();
        candidate.port = actual_port;
        candidate.sections = sections;
        candidate.observer_mode = desired_observer;
        candidate.cfg_dir = Some(target.cfg_dir.clone());
        let explicit_target_change =
            parsed_params.cfg_dir.is_some() || parsed_params.cs2_dir.is_some();
        let config_path_mismatch = candidate.config_path.is_some()
            && candidate.config_path != Some(target.cfg_path.clone());
        if explicit_target_change || config_path_mismatch {
            candidate.config_path = None;
        }

        let expected_text = candidate.expected_cfg_text(actual_port);
        let existing = std::fs::read(&target.cfg_path).ok();
        let cfg_changed = existing.as_deref() != Some(expected_text.as_bytes());

        if cfg_changed {
            let cfg = candidate.render_cfg(actual_port);
            if let Err(err) = cfg.write_to_cfg_dir(&target.cfg_dir) {
                if let Some(listener) = new_listener.take() {
                    let _ = listener.stop().await;
                }
                return Err(ProtocolError::new(
                    "GSI_CFG_WRITE_FAILED",
                    format!("failed to write GSI cfg: {err}"),
                    Some(json!({"cfgDir": target.cfg_dir.to_string_lossy()})),
                ));
            }
        }

        // Commit listener swap after cfg write success.
        if let Some(new_listener) = new_listener {
            if let Some(old) = self.listener.take() {
                if old.is_running() {
                    let _ = old.stop().await;
                }
            }
            self.listener = Some(new_listener);
            self.bind_error = None;
            self.last_stats = self.listener_stats();
        } else if self.listener_running() {
            self.bind_error = None;
        }

        let changed = cfg_changed || listener_changed || token_changed;
        if cfg_changed || listener_changed || token_changed {
            candidate.requires_cs2_restart = true;
        }
        candidate.save(&self.data_dir).map_err(|err| {
            ProtocolError::internal(format!("failed to persist GSI settings: {err}"))
        })?;
        self.settings = candidate;

        let status = self.gsi_status();
        let mut result = serde_json::to_value(&status).unwrap_or(Value::Null);
        if let Some(obj) = result.as_object_mut() {
            obj.insert("changed".to_string(), Value::Bool(changed));
        }
        let status_value = serde_json::to_value(&status).unwrap_or(Value::Null);
        self.push_event("gsi.status", status_value);
        if self.settings.requires_cs2_restart {
            self.queue_warning(restart_warning());
        }
        Ok(result)
    }

    /// Handle `gsi.uninstall`.
    pub fn gsi_uninstall(&mut self) -> Result<Value, ProtocolError> {
        let dir = self.settings.effective_cfg_dir();
        let removed = if let Some(dir) = dir {
            remove_our_cfg(&dir).map_err(|err| {
                ProtocolError::new(
                    "GSI_CFG_WRITE_FAILED",
                    format!("failed to remove GSI cfg: {err}"),
                    None,
                )
            })?
        } else {
            false
        };
        if removed {
            self.settings.requires_cs2_restart = true;
            self.settings.save(&self.data_dir).map_err(|err| {
                ProtocolError::internal(format!("failed to persist GSI settings: {err}"))
            })?;
        }
        let status = self.gsi_status();
        let status_value = serde_json::to_value(&status).unwrap_or(Value::Null);
        let mut result = status_value.clone();
        if let Some(obj) = result.as_object_mut() {
            obj.insert("removed".to_string(), Value::Bool(removed));
        }
        self.push_event("gsi.status", status_value);
        if removed {
            self.queue_warning(restart_warning());
        }
        Ok(result)
    }

    fn ensure_session(&mut self, payload: &RawGsiPayload, cleaned_raw: &Value) {
        let boundary = self
            .session
            .as_ref()
            .map(|s| s.tracker.needs_new_session(&payload.state, cleaned_raw))
            .unwrap_or(false);
        if boundary {
            if let Some(mut old) = self.session.take() {
                let ended = payload.received_at_ms;
                old.meta.ended_at_ms = Some(ended);
                old.meta.updated_at_ms = ended;
                let sid = old.meta.session_id.clone();
                let _ = self.store.write_meta(&old.meta);
                let _ = self
                    .store
                    .append_event(&sid, &derive::session_ended_event(&sid, ended));
            }
        }
        if self.session.is_none() {
            let created = payload.received_at_ms;
            let id = generate_session_id(created);
            let meta = SessionMeta::new(id.clone(), created);
            if let Err(err) = self.store.create_session(&meta) {
                self.queue_warning(WarningItem::new(
                    "SESSION_STORE_FAILED",
                    format!("failed to create session directory: {err}"),
                ));
            } else {
                let _ = self
                    .store
                    .append_event(&id, &derive::session_created_event(&id, created));
            }
            if let Some(max_sessions) = self.max_sessions {
                let removed = self.store.prune_sessions(max_sessions, &id);
                if removed > 0 {
                    self.queue_warning(WarningItem::new(
                        "SESSION_RETENTION_PRUNED",
                        format!(
                            "removed {removed} oldest stored session(s) (maxSessions={max_sessions})"
                        ),
                    ));
                }
            }
            let adaptive_policy = economy_runtime::resolved_adaptive_policy(&self.model);
            self.session = Some(SessionRuntime {
                meta,
                tracker: LiveTracker::new(),
                overrides_raw: json!({}),
                overrides_parsed: ManualOverrides::default(),
                snapshot: None,
                enemy_estimate_key: None,
                enemy_estimate: None,
                observation_ledger: ObservationLedger::new(),
                adaptive_policy,
                foundation_cache: None,
                foundation_feedback_seen: std::collections::BTreeSet::new(),
            });
        }
    }

    /// Process one accepted raw GSI payload.
    pub fn process_payload(&mut self, payload: RawGsiPayload) {
        self.payload_count = self.payload_count.saturating_add(1);
        self.last_payload_at_ms = Some(payload.received_at_ms);
        let raw_value: Value =
            match serde_json::from_slice(gegenschlag_gsi::strip_utf8_bom(&payload.raw)) {
                Ok(value) => value,
                Err(err) => {
                    self.queue_warning(WarningItem::new(
                        "GSI_MALFORMED_PAYLOAD",
                        format!("failed to parse accepted payload JSON: {err}"),
                    ));
                    return;
                }
            };
        let cleaned_raw = redact_raw_payload(&raw_value);
        self.ensure_session(&payload, &cleaned_raw);

        let mut deferred_warnings: Vec<WarningItem> = Vec::new();
        let mut session_id_for_latest: Option<String> = None;
        let mut capture_sample: Option<(String, GsiFrameSample)> = None;
        let mut capture_transition = false;
        if let Some(session) = self.session.as_mut() {
            let seq = session.meta.payload_count + 1;
            let entry = PayloadLogEntry {
                seq,
                received_at_ms: payload.received_at_ms,
                raw: cleaned_raw.clone(),
            };
            let sid = session.meta.session_id.clone();
            if let Err(err) = self.store.append_payload(&sid, &entry) {
                deferred_warnings.push(WarningItem::new(
                    "SESSION_STORE_FAILED",
                    format!("failed to append raw payload: {err}"),
                ));
            }

            let model_rules = self.model.rules.clone();
            session
                .tracker
                .apply_with_rules(&payload.state, &cleaned_raw, &model_rules);
            let transitions = session.tracker.last_events().to_vec();
            capture_transition = transitions.iter().any(|event| {
                matches!(
                    event.code.as_str(),
                    "round.started"
                        | "round.phase"
                        | "round.over"
                        | "round.recorded"
                        | "bomb.planted"
                        | "bomb.defused"
                        | "half.start"
                )
            });
            let now = now_ms();
            session.meta.payload_count = seq;
            session.meta.updated_at_ms = now;
            session.meta.last_payload_at_ms = Some(payload.received_at_ms);
            if session.tracker.map_name.is_some() {
                session.meta.map_name = session.tracker.map_name.clone();
            }
            if session.tracker.mode.is_some() {
                session.meta.mode = session.tracker.mode.clone();
            }
            if session.tracker.local_steam_id.is_some() {
                session.meta.local_steam_id = session.tracker.local_steam_id.clone();
            }
            if let Some(side) = session.tracker.local_side() {
                session.meta.side = Some(side.as_str().to_string());
            }
            session.meta.rounds_seen = session.tracker.rounds_seen.len() as u32;
            capture_sample = Some((
                session.meta.session_id.clone(),
                GsiFrameSample {
                    seq,
                    received_at_ms: payload.received_at_ms,
                    map: session.tracker.map_name.clone(),
                    round: session.tracker.round_number,
                    round_phase: session.tracker.round_phase.clone(),
                    map_phase: session.tracker.map_phase.clone(),
                },
            ));
            let meta_clone = session.meta.clone();
            if let Err(err) = self.store.write_meta(&meta_clone) {
                deferred_warnings.push(WarningItem::new(
                    "SESSION_STORE_FAILED",
                    format!("failed to write session meta: {err}"),
                ));
            }
            for event in
                derive::payload_events(seq, payload.received_at_ms, &session.tracker, &transitions)
            {
                let _ = self.store.append_event(&sid, &event);
            }
            session_id_for_latest = Some(sid);
        }
        for warning in deferred_warnings {
            self.queue_warning(warning);
        }
        if let Some((session_id, sample)) = capture_sample {
            self.capture.update_gsi_sample(&session_id, sample);
            if capture_transition {
                self.capture.notify_transition();
            }
        }

        // Rebuild snapshot (coalesced emission happens on throttle tick).
        if let Some(snapshot) = self.rebuild_snapshot() {
            if let Some(session_id) = session_id_for_latest.as_deref() {
                let snapshot_value = serde_json::to_value(&snapshot).unwrap_or(Value::Null);
                let _ = self.store.write_latest(session_id, &snapshot_value);
            }
        }
        self.snapshot_dirty = true;

        let now_connected = self.is_connected();
        if now_connected != self.last_connected {
            self.last_connected = now_connected;
            self.queue_gsi_status_event();
        }
    }

    /// Rebuild latest snapshot for the active session; increments revision.
    pub fn rebuild_snapshot(&mut self) -> Option<EconomySnapshot> {
        let session_id = self.session.as_ref()?.meta.session_id.clone();
        let overrides_updated_at_ms = self.store.overrides_updated_at_ms(&session_id);
        let connected = self.is_connected();
        let port = self.listener_actual_port().unwrap_or(self.settings.port);
        let stats = self.listener_stats();
        let mut warnings = self.gsi_warnings_for(port, &stats);
        if let Some(warning) = &self.model_warning {
            warnings.push(warning.clone());
        }
        self.snapshot_seq = self.snapshot_seq.saturating_add(1);
        let seq = self.snapshot_seq;
        let at_ms = now_ms();
        let model = &self.model;
        let session = self.session.as_mut()?;
        let fingerprint = crate::enemy_runtime::enemy_estimate_fingerprint(
            &session.tracker,
            &session.overrides_raw,
            model,
        );
        if session.enemy_estimate_key != Some(fingerprint) {
            session.enemy_estimate = crate::enemy_runtime::estimate_enemy_economy(
                &session.tracker,
                model,
                &session.overrides_parsed,
            );
            session.enemy_estimate_key = Some(fingerprint);
        }
        let foundation_fingerprint = economy_runtime::foundation_fingerprint(
            &session.tracker,
            &session.overrides_raw,
            model,
            session.observation_ledger.revision(),
            session.adaptive_policy.updates,
        );
        if session
            .foundation_cache
            .as_ref()
            .map(|cache| cache.fingerprint)
            != Some(foundation_fingerprint)
        {
            let mut computed = economy_runtime::compute_foundation(
                &session.tracker,
                model,
                &session.overrides_parsed,
                &session.observation_ledger,
                &session.adaptive_policy,
            );
            if let Some(cache) = computed.as_mut() {
                cache.fingerprint = foundation_fingerprint;
            }
            session.foundation_cache = computed;
        }
        let enemy_economy = session.enemy_estimate.clone();
        let foundation = foundation_from_cache(session.foundation_cache.as_ref());
        let snapshot = build_snapshot(SnapshotInput {
            session_id: &session.meta.session_id,
            seq,
            at_ms,
            connected,
            last_payload_at_ms: session.meta.last_payload_at_ms,
            payload_count: session.meta.payload_count,
            tracker: &session.tracker,
            overrides_raw: &session.overrides_raw,
            overrides: &session.overrides_parsed,
            overrides_updated_at_ms,
            warnings,
            model,
            enemy_economy,
            foundation,
        });
        session.snapshot = Some(snapshot.clone());
        Some(snapshot)
    }

    /// Latest cached snapshot for `economy.getState` (refreshes connection fields).
    pub fn current_snapshot(&self) -> Option<EconomySnapshot> {
        let mut snapshot = self.session.as_ref()?.snapshot.clone()?;
        let now = now_ms();
        snapshot.gsi.connected = self.is_connected();
        snapshot.gsi.payload_age_ms = self.last_payload_at_ms.map(|t| now.saturating_sub(t));
        Some(snapshot)
    }

    /// Handle `economy.getState`.
    pub fn economy_get_state(&mut self, session_id: Option<&str>) -> Result<Value, ProtocolError> {
        match session_id {
            None => Ok(self
                .current_snapshot()
                .map(|s| serde_json::to_value(s).unwrap_or(Value::Null))
                .unwrap_or(Value::Null)),
            Some(id) => {
                let replay = self.session_replay(id)?;
                Ok(replay.get("snapshot").cloned().unwrap_or(Value::Null))
            }
        }
    }

    /// Resolve current session for manual operations.
    fn current_session_id(&self) -> Option<String> {
        self.session.as_ref().map(|s| s.meta.session_id.clone())
    }

    fn resolve_active_session_id(&self, session_id: Option<&str>) -> Result<String, ProtocolError> {
        let current = self.current_session_id().ok_or_else(|| {
            ProtocolError::invalid_request("no active session; wait for a GSI payload first")
        })?;
        if let Some(id) = session_id {
            if !validate_session_id(id) {
                return Err(ProtocolError::new(
                    "SESSION_ID_INVALID",
                    format!("invalid session id: {id}"),
                    None,
                ));
            }
            if id != current {
                return Err(ProtocolError::new(
                    "SESSION_NOT_FOUND",
                    format!("active session is {current}; historical sessions are read-only"),
                    None,
                ));
            }
        }
        Ok(current)
    }

    /// Handle `economy.observe`: ingest normalized/vision observation batches
    /// into the active session ledger, score online bandit feedback, persist
    /// observations/adaptive state and rebuild the snapshot.
    pub fn economy_observe(
        &mut self,
        session_id: Option<&str>,
        params: &Value,
    ) -> Result<Value, ProtocolError> {
        let target_id = self.resolve_active_session_id(session_id)?;
        let mut batches: Vec<gegenschlag_core::economy_estimation::EconomyObservationBatch> =
            match params.get("batches") {
                None | Some(Value::Null) => Vec::new(),
                Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                    ProtocolError::invalid_request(format!("invalid batches: {err}"))
                })?,
            };
        let vision_batches: Vec<economy_runtime::VisionObserveParams> =
            match params.get("visionBatches") {
                None | Some(Value::Null) => Vec::new(),
                Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                    ProtocolError::invalid_request(format!("invalid visionBatches: {err}"))
                })?,
            };
        for vision in vision_batches {
            let moment = vision.moment.as_deref().unwrap_or("freeze_end");
            let adapted = adapt_vision_batch(&vision.batch, vision.round, moment)
                .map_err(|err| ProtocolError::invalid_request(err.to_string()))?;
            batches.push(adapted);
        }
        if batches.is_empty() {
            return Err(ProtocolError::invalid_request(
                "batches or visionBatches must supply at least one observation batch",
            ));
        }
        if batches.len() > 64 {
            return Err(ProtocolError::invalid_request(
                "at most 64 observation batches per request",
            ));
        }
        let pending = self
            .session
            .as_ref()
            .and_then(|session| session.foundation_cache.as_ref())
            .map(|cache| cache.pending.clone())
            .unwrap_or_default();
        let mut reports = Vec::new();
        let mut to_persist = Vec::new();
        let mut policy_to_persist: Option<AdaptivePolicy> = None;
        let updates_scored;
        {
            let session = self.session.as_mut().ok_or_else(|| {
                ProtocolError::invalid_request("no active session; wait for a GSI payload first")
            })?;
            updates_scored = economy_runtime::score_feedback_from_batches(
                &mut session.adaptive_policy,
                &pending,
                &batches,
                &mut session.foundation_feedback_seen,
            );
            if updates_scored > 0 {
                policy_to_persist = Some(session.adaptive_policy.clone());
            }
            for batch in &batches {
                let valid = batch.validate().is_ok();
                let report = session.observation_ledger.ingest_batch(batch);
                if valid && report.accepted > 0 {
                    to_persist.push(batch.clone());
                }
                reports.push(report);
            }
        }
        if let Some(policy) = policy_to_persist {
            let _ = self.store.write_adaptive_policy(&target_id, &policy);
        }
        for batch in &to_persist {
            let _ = self.store.append_observation_batch(&target_id, batch);
        }
        let snapshot = self.rebuild_snapshot().ok_or_else(|| {
            ProtocolError::invalid_request("no active session after observation ingestion")
        })?;
        let snapshot_value = serde_json::to_value(&snapshot).unwrap_or(Value::Null);
        let summary = self
            .session
            .as_ref()
            .map(|session| session.observation_ledger.summary())
            .unwrap_or_default();
        let adaptive_summary = self
            .session
            .as_ref()
            .and_then(|session| session.foundation_cache.as_ref())
            .and_then(|cache| cache.adaptive_summary.clone());
        let overlay_summary = self
            .session
            .as_ref()
            .and_then(|session| session.foundation_cache.as_ref())
            .and_then(|cache| cache.behavior_overlay_summary.clone());
        self.push_event(
            "economy.observation",
            json!({
                "sessionId": target_id,
                "reports": reports,
                "summary": summary,
                "updatesScored": updates_scored,
            }),
        );
        self.push_event("economy.snapshot", snapshot_value.clone());
        self.snapshot_dirty = false;
        Ok(json!({
            "sessionId": target_id,
            "reports": reports,
            "summary": summary,
            "adaptivePolicy": adaptive_summary,
            "behaviorOverlay": overlay_summary,
            "updatesScored": updates_scored,
            "snapshot": snapshot_value,
        }))
    }

    /// Handle `economy.estimate` for arbitrary subjects/strategies.
    pub fn economy_estimate(&mut self, params: &Value) -> Result<Value, ProtocolError> {
        let session_id = self.resolve_active_session_id(param_session_id(params)?)?;
        let subjects = parse_subject_list(params.get("subjects"))?;
        let explicit_strategy = params
            .get("strategy")
            .and_then(Value::as_str)
            .map(str::to_string);
        let options: EstimateOptions = match params.get("options") {
            None | Some(Value::Null) => EstimateOptions::default(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                ProtocolError::invalid_request(format!("invalid estimate options: {err}"))
            })?,
        };
        let (response, round) = {
            let session = self.session.as_ref().ok_or_else(|| {
                ProtocolError::invalid_request("no active session; wait for a GSI payload first")
            })?;
            let response = economy_runtime::estimate_subjects(
                &session.tracker,
                &self.model,
                &session.overrides_parsed,
                &session.observation_ledger,
                &session.adaptive_policy,
                subjects,
                explicit_strategy.as_deref(),
                options,
            )
            .map_err(strategy_error_to_protocol)?;
            (response, session.tracker.round_number.unwrap_or(0))
        };
        Ok(json!({
            "sessionId": session_id,
            "round": round,
            "estimates": response.estimates,
            "evidence": response.evidence,
            "assumptions": response.assumptions,
            "unknowns": response.unknowns,
            "versions": response.versions,
        }))
    }

    /// Handle `economy.forecast` for arbitrary subjects/scenarios/horizon.
    pub fn economy_forecast(&mut self, params: &Value) -> Result<Value, ProtocolError> {
        let session_id = self.resolve_active_session_id(param_session_id(params)?)?;
        let subjects = parse_subject_list(params.get("subjects"))?;
        let explicit_strategy = params
            .get("strategy")
            .and_then(Value::as_str)
            .map(str::to_string);
        let estimate_options: EstimateOptions = match params.get("estimateOptions") {
            None | Some(Value::Null) => EstimateOptions::default(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                ProtocolError::invalid_request(format!("invalid estimateOptions: {err}"))
            })?,
        };
        let forecast_options: ForecastOptions = match params.get("options") {
            None | Some(Value::Null) => ForecastOptions::default(),
            Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                ProtocolError::invalid_request(format!("invalid forecast options: {err}"))
            })?,
        };
        let (response, from_round) = {
            let session = self.session.as_ref().ok_or_else(|| {
                ProtocolError::invalid_request("no active session; wait for a GSI payload first")
            })?;
            let response = economy_runtime::forecast_subjects(
                &session.tracker,
                &self.model,
                &session.overrides_parsed,
                &session.observation_ledger,
                &session.adaptive_policy,
                subjects,
                explicit_strategy.as_deref(),
                estimate_options,
                forecast_options,
            )
            .map_err(strategy_error_to_protocol)?;
            (response, session.tracker.round_number.unwrap_or(0))
        };
        Ok(json!({
            "sessionId": session_id,
            "fromRound": from_round,
            "forecasts": response.forecasts,
            "evidence": response.evidence,
            "assumptions": response.assumptions,
            "unknowns": response.unknowns,
            "versions": response.versions,
        }))
    }

    /// Handle `economy.smooth`: deterministic post-match (non-causal) team
    /// economy smoothing over caller-supplied round inputs. Pure/stateless:
    /// does not mutate live causal session state.
    pub fn economy_smooth(&self, params: &Value) -> Result<Value, ProtocolError> {
        let inputs: Vec<gegenschlag_core::economy_estimation::SmoothingRoundInput> =
            match params.get("rounds") {
                None | Some(Value::Null) => {
                    return Err(ProtocolError::invalid_request(
                        "rounds must supply at least one smoothing round input",
                    ));
                }
                Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                    ProtocolError::invalid_request(format!("invalid smoothing rounds: {err}"))
                })?,
            };
        let config: gegenschlag_core::economy_estimation::TeamSmoothingConfig =
            match params.get("config") {
                None | Some(Value::Null) => Default::default(),
                Some(value) => serde_json::from_value(value.clone()).map_err(|err| {
                    ProtocolError::invalid_request(format!("invalid smoothing config: {err}"))
                })?,
            };
        let rounds = gegenschlag_core::economy_estimation::smooth_team_rounds(&inputs, &config)
            .map_err(|err| ProtocolError::invalid_request(err.to_string()))?;
        let method = rounds
            .first()
            .map(|round| round.method.clone())
            .unwrap_or_else(|| gegenschlag_core::economy_estimation::SMOOTHING_METHOD.to_string());
        let version = rounds
            .first()
            .map(|round| round.version.clone())
            .unwrap_or_else(|| gegenschlag_core::economy_estimation::SMOOTHING_VERSION.to_string());
        let player_mode = rounds.iter().any(|round| !round.players.is_empty());
        let exact_player_caps = rounds.iter().any(|round| round.exact_player_caps);
        Ok(json!({
            "postMatch": true,
            "causal": false,
            "method": method,
            "version": version,
            "playerMode": player_mode,
            "exactPlayerCaps": exact_player_caps,
            "rounds": rounds,
        }))
    }

    /// Handle `economy.strategy` (registry/adaptive policy/overlay info).
    pub fn economy_strategy(&self) -> Value {
        let policy = self
            .session
            .as_ref()
            .map(|session| session.adaptive_policy.clone())
            .unwrap_or_else(|| economy_runtime::resolved_adaptive_policy(&self.model));
        let registry = StrategyRegistry::builtin();
        let overlay_summary = self
            .session
            .as_ref()
            .and_then(|session| session.foundation_cache.as_ref())
            .and_then(|cache| cache.behavior_overlay_summary.clone());
        let observation_summary = self
            .session
            .as_ref()
            .map(|session| session.observation_ledger.summary());
        let selected_arms = self
            .session
            .as_ref()
            .and_then(|session| session.foundation_cache.as_ref())
            .map(|cache| cache.selected_arms.clone())
            .unwrap_or_default();
        json!({
            "defaultEstimator": registry.default_estimator(),
            "defaultForecaster": registry.default_forecaster(),
            "estimators": registry.estimator_descriptors(),
            "forecasters": registry.forecaster_descriptors(),
            "adaptivePolicy": policy.summary(),
            "behaviorOverlay": overlay_summary,
            "observationSummary": observation_summary,
            "selectedArms": selected_arms,
        })
    }

    /// Handle `manual.get`.
    pub fn manual_get(&self, session_id: Option<&str>) -> Result<Value, ProtocolError> {
        let target_id = match session_id {
            Some(id) => {
                if !validate_session_id(id) {
                    return Err(ProtocolError::new(
                        "SESSION_ID_INVALID",
                        format!("invalid session id: {id}"),
                        None,
                    ));
                }
                if self.current_session_id().as_deref() == Some(id) {
                    id.to_string()
                } else {
                    // Ensure stored session exists.
                    self.store.read_meta(id).map_err(|err| match err {
                        crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                            "SESSION_NOT_FOUND",
                            format!("session not found: {id}"),
                            None,
                        ),
                        _ => ProtocolError::internal(err.to_string()),
                    })?;
                    id.to_string()
                }
            }
            None => match self.current_session_id() {
                Some(id) => id,
                None => {
                    let result = ManualGetResult {
                        session_id: None,
                        overrides: json!({}),
                        updated_at_ms: None,
                    };
                    return Ok(serde_json::to_value(result).unwrap_or(Value::Null));
                }
            },
        };

        let (overrides, updated_at_ms) =
            if self.current_session_id().as_deref() == Some(target_id.as_str()) {
                let session = self.session.as_ref().unwrap();
                (
                    session.overrides_raw.clone(),
                    self.store.overrides_updated_at_ms(&target_id),
                )
            } else {
                let overrides = self
                    .store
                    .read_overrides(&target_id)
                    .map_err(|err| match err {
                        crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                            "SESSION_NOT_FOUND",
                            format!("session not found: {target_id}"),
                            None,
                        ),
                        _ => ProtocolError::internal(err.to_string()),
                    })?;
                (overrides, self.store.overrides_updated_at_ms(&target_id))
            };
        let result = ManualGetResult {
            session_id: Some(target_id),
            overrides,
            updated_at_ms,
        };
        Ok(serde_json::to_value(result).unwrap_or(Value::Null))
    }

    /// Handle `manual.set` (replace semantics) / `manual.clear` (`overrides = {}`).
    pub fn manual_set(
        &mut self,
        session_id: Option<&str>,
        overrides: Value,
    ) -> Result<Value, ProtocolError> {
        validate_overrides_value(&overrides).map_err(ProtocolError::invalid_request)?;
        let current_id = self.current_session_id().ok_or_else(|| {
            ProtocolError::invalid_request("no active session; wait for a GSI payload first")
        })?;
        if let Some(id) = session_id {
            if !validate_session_id(id) {
                return Err(ProtocolError::new(
                    "SESSION_ID_INVALID",
                    format!("invalid session id: {id}"),
                    None,
                ));
            }
            if id != current_id {
                return Err(ProtocolError::new(
                    "SESSION_NOT_FOUND",
                    format!("active session is {current_id}; historical sessions are read-only"),
                    None,
                ));
            }
        }
        let parsed = parse_overrides(&overrides).map_err(ProtocolError::invalid_request)?;
        self.store
            .write_overrides(&current_id, &overrides)
            .map_err(|err| {
                ProtocolError::internal(format!("failed to persist overrides: {err}"))
            })?;
        if let Some(session) = self.session.as_mut() {
            session.overrides_raw = overrides;
            session.overrides_parsed = parsed;
        }
        let snapshot = self.rebuild_snapshot().ok_or_else(|| {
            ProtocolError::internal("failed to rebuild snapshot after manual override")
        })?;
        let snapshot_value = serde_json::to_value(&snapshot).unwrap_or(Value::Null);
        self.push_event("economy.snapshot", snapshot_value.clone());
        self.snapshot_dirty = false;
        Ok(snapshot_value)
    }

    /// Handle `session.list`.
    pub fn session_list(&self) -> Value {
        let sessions: Vec<_> = self
            .store
            .list_sessions()
            .iter()
            .map(|meta| meta.to_summary())
            .collect();
        json!({"sessions": sessions})
    }

    /// Handle `session.smooth`: deterministic persisted-session post-match
    /// smoothing (raw GSI rounds + ledger/observations + manual/caller
    /// evidence + optional causal prefix priors). Read-only/non-causal.
    pub fn session_smooth(&self, params: &Value) -> Result<Value, ProtocolError> {
        let session_id = match param_session_id(params)? {
            Some(id) => id.to_string(),
            None => self.current_session_id().ok_or_else(|| {
                ProtocolError::invalid_request(
                    "sessionId is required when there is no active session",
                )
            })?,
        };
        if !validate_session_id(&session_id) {
            return Err(ProtocolError::new(
                "SESSION_ID_INVALID",
                format!("invalid session id: {session_id}"),
                None,
            ));
        }
        let meta = self.store.read_meta(&session_id).map_err(|err| match err {
            crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                "SESSION_NOT_FOUND",
                format!("session not found: {session_id}"),
                None,
            ),
            _ => ProtocolError::internal(err.to_string()),
        })?;
        let entries = self
            .store
            .read_payloads(&session_id)
            .map_err(|err| match err {
                crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                    "SESSION_NOT_FOUND",
                    format!("session not found: {session_id}"),
                    None,
                ),
                _ => ProtocolError::internal(err.to_string()),
            })?;
        let overrides_raw = self
            .store
            .read_overrides(&session_id)
            .unwrap_or_else(|_| json!({}));
        let overrides_parsed = parse_overrides(&overrides_raw).unwrap_or_default();
        let batches = self
            .store
            .read_observation_batches(&session_id)
            .unwrap_or_default();
        let mut ledger = ObservationLedger::new();
        for batch in &batches {
            let _ = ledger.ingest_batch(batch);
        }
        let derivation = derive::derive_session_with_rules(
            &meta.session_id,
            meta.created_at_ms,
            meta.ended_at_ms,
            &entries,
            &self.model.rules,
        );
        let parts = crate::smoothing_runtime::SessionSmoothingParts {
            session_id: &meta.session_id,
            tracker: &derivation.tracker,
            entries: &entries,
            overrides: &overrides_parsed,
            batches: &batches,
            ledger: &ledger,
            model: &self.model,
        };
        crate::smoothing_runtime::smooth_session(&parts, params)
    }

    /// Handle `session.replay`.
    pub fn session_replay(&self, session_id: &str) -> Result<Value, ProtocolError> {
        if !validate_session_id(session_id) {
            return Err(ProtocolError::new(
                "SESSION_ID_INVALID",
                format!("invalid session id: {session_id}"),
                None,
            ));
        }
        let meta = self.store.read_meta(session_id).map_err(|err| match err {
            crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                "SESSION_NOT_FOUND",
                format!("session not found: {session_id}"),
                None,
            ),
            _ => ProtocolError::internal(err.to_string()),
        })?;
        let entries = self
            .store
            .read_payloads(session_id)
            .map_err(|err| match err {
                crate::store::StoreError::SessionNotFound(_) => ProtocolError::new(
                    "SESSION_NOT_FOUND",
                    format!("session not found: {session_id}"),
                    None,
                ),
                _ => ProtocolError::internal(err.to_string()),
            })?;
        let overrides_raw = self
            .store
            .read_overrides(session_id)
            .unwrap_or_else(|_| json!({}));
        let overrides_parsed = parse_overrides(&overrides_raw).unwrap_or_default();
        let derivation = derive::derive_session_with_rules(
            &meta.session_id,
            meta.created_at_ms,
            meta.ended_at_ms,
            &entries,
            &self.model.rules,
        );
        let mut warnings: Vec<WarningItem> = derivation
            .skipped
            .iter()
            .map(|(seq, err)| {
                WarningItem::new(
                    "REPLAY_PAYLOAD_SKIPPED",
                    format!("skipped payload seq {seq}: {err}"),
                )
            })
            .collect();
        if let Some(warning) = &self.model_warning {
            warnings.push(warning.clone());
        }
        let capture_store = CaptureStore::new(self.data_dir.clone());
        let capture_frames = match capture_store.list_frames(session_id) {
            Ok(frames) => frames,
            Err(err) => {
                warnings.push(WarningItem::new(
                    "CAPTURE_MANIFEST_INVALID",
                    format!("capture frames unavailable for replay: {err}"),
                ));
                Vec::new()
            }
        };
        let at_ms = meta.last_payload_at_ms.unwrap_or(meta.updated_at_ms);
        let enemy_economy = crate::enemy_runtime::estimate_enemy_economy(
            &derivation.tracker,
            &self.model,
            &overrides_parsed,
        );
        let mut replay_ledger = ObservationLedger::new();
        let replay_batches = self
            .store
            .read_observation_batches(session_id)
            .unwrap_or_default();
        for batch in &replay_batches {
            let _ = replay_ledger.ingest_batch(batch);
        }
        let replay_policy = self
            .store
            .read_adaptive_policy(session_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| economy_runtime::resolved_adaptive_policy(&self.model));
        let replay_cache = economy_runtime::compute_foundation(
            &derivation.tracker,
            &self.model,
            &overrides_parsed,
            &replay_ledger,
            &replay_policy,
        );
        let foundation = foundation_from_cache(replay_cache.as_ref());
        let smoothing_parts = crate::smoothing_runtime::SessionSmoothingParts {
            session_id: &meta.session_id,
            tracker: &derivation.tracker,
            entries: &entries,
            overrides: &overrides_parsed,
            batches: &replay_batches,
            ledger: &replay_ledger,
            model: &self.model,
        };
        let post_match_smoothing =
            crate::smoothing_runtime::replay_smoothing_summary(&smoothing_parts);
        let snapshot = build_snapshot(SnapshotInput {
            session_id: &meta.session_id,
            seq: entries.len() as u64,
            at_ms,
            connected: false,
            last_payload_at_ms: meta.last_payload_at_ms,
            payload_count: meta.payload_count,
            tracker: &derivation.tracker,
            overrides_raw: &overrides_raw,
            overrides: &overrides_parsed,
            overrides_updated_at_ms: self.store.overrides_updated_at_ms(session_id),
            warnings,
            model: &self.model,
            enemy_economy,
            foundation,
        });
        let rounds = serde_json::to_value(&snapshot.projection.ledger).unwrap_or(json!([]));
        let summary = snapshot
            .projection
            .summary
            .as_ref()
            .map(|s| {
                json!({
                    "roundsObserved": s.rounds_recorded.value,
                    "wins": s.wins.value,
                    "losses": s.losses.value,
                    "totalEstimatedIncome": s.total_estimated_income,
                    "totalObservedMoneyDelta": s.total_observed_money_delta,
                })
            })
            .unwrap_or(Value::Null);
        let summary = json!({
            "sessionId": meta.session_id,
            "mapName": meta.map_name,
            "mode": meta.mode,
            "payloadCount": entries.len(),
            "frames": derivation.frames.len(),
            "events": derivation.events.len(),
            "localSide": snapshot.local_player.side.value,
            "rulesetVersion": snapshot.ruleset_version,
            "calibrationVersion": snapshot.calibration_version,
            "rounds": summary,
        });
        Ok(json!({
            "sessionId": meta.session_id,
            "meta": meta.to_summary(),
            "payloadCount": entries.len(),
            "snapshot": snapshot,
            "summary": summary,
            "frames": derivation.frames,
            "events": derivation.events,
            "rounds": rounds,
            "captureFrames": capture_frames,
            "postMatchSmoothing": post_match_smoothing,
        }))
    }

    /// Handle `vision.status`: exact legacy stub when disabled; sanitized
    /// path-free local provider status when explicitly enabled/configured.
    pub fn vision_status_result(&self) -> Value {
        vision_status_for_config(&self.vision_config)
    }

    fn vision_error_to_protocol(err: VisionRuntimeError) -> ProtocolError {
        ProtocolError::new(err.code(), err.to_string(), None)
    }

    /// Handle `vision.configure`: persist local provider settings (explicit
    /// opt-in; no background OCR is started).
    pub fn vision_configure(&mut self, params: Value) -> Result<Value, ProtocolError> {
        let patch: VisionConfigurePatch = serde_json::from_value(params).map_err(|err| {
            ProtocolError::new(
                "VISION_CONFIG_INVALID",
                format!("invalid vision.configure params: {err}"),
                None,
            )
        })?;
        let candidate = self
            .vision_config
            .apply_patch(patch)
            .map_err(Self::vision_error_to_protocol)?;
        candidate
            .save(&self.data_dir)
            .map_err(Self::vision_error_to_protocol)?;
        let changed = candidate != self.vision_config;
        self.vision_config = candidate;
        self.vision_config_warning = None;
        let mut status = vision_status_for_config(&self.vision_config);
        if let Some(obj) = status.as_object_mut() {
            obj.insert("changed".to_string(), Value::Bool(changed));
            obj.insert("config".to_string(), self.vision_config.sanitized_summary());
        }
        Ok(status)
    }

    /// Handle `vision.analyze`: explicitly run the optional local probe + CLI
    /// pipeline on captured session frames, optionally ingesting the resulting
    /// validated vision batches through `economy.observe` (`ingest: true`).
    pub async fn vision_analyze(&mut self, params: Value) -> Result<Value, ProtocolError> {
        #[derive(Default, Deserialize)]
        #[serde(rename_all = "camelCase", default)]
        struct VisionAnalyzeParams {
            session_id: Option<String>,
            frame_ids: Option<Vec<u64>>,
            kind: Option<gegenschlag_core::vision::runtime::VisionRoiMode>,
            round: Option<u32>,
            moment: Option<String>,
            ingest: bool,
            max_frames: Option<usize>,
            min_observation_confidence: Option<f32>,
            dedup_window_ms: Option<u64>,
            source: Option<String>,
            include_timings: bool,
        }
        let parsed: VisionAnalyzeParams = serde_json::from_value(params).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid vision.analyze params: {err}"))
        })?;
        if !self.vision_config.enabled {
            return Err(Self::vision_error_to_protocol(VisionRuntimeError::Disabled));
        }
        let sid = self.resolve_capture_session(parsed.session_id.as_deref())?;
        if parsed.ingest {
            self.resolve_active_session_id(Some(&sid))?;
        }
        let options = VisionRunOptions {
            kind: parsed.kind.unwrap_or_default(),
            round: parsed.round,
            moment: parsed.moment,
            min_observation_confidence: parsed.min_observation_confidence,
            dedup_window_ms: parsed.dedup_window_ms,
            max_frames: parsed.max_frames,
            source: parsed
                .source
                .unwrap_or_else(|| gegenschlag_vision_runtime::DEFAULT_VISION_SOURCE.to_string()),
            include_timings: parsed.include_timings,
            frame_keys: None,
        };
        let config = self.vision_config.clone();
        let data_dir = self.data_dir.clone();
        let frame_ids = parsed.frame_ids;
        let session_id = sid.clone();
        let report = tokio::task::spawn_blocking(move || {
            analyze_session_with_external(
                &config,
                &data_dir,
                &session_id,
                frame_ids.as_deref(),
                &options,
            )
        })
        .await
        .map_err(|err| ProtocolError::internal(format!("vision analysis task failed: {err}")))?
        .map_err(Self::vision_error_to_protocol)?;
        let mut result = serde_json::to_value(&report)
            .map_err(|err| ProtocolError::internal(err.to_string()))?;
        if parsed.ingest && !report.vision_batches.is_empty() {
            let payload = report.economy_observe_payload();
            let observed = self.economy_observe(Some(&sid), &payload)?;
            if let Some(obj) = result.as_object_mut() {
                obj.insert("ingested".to_string(), Value::Bool(true));
                obj.insert(
                    "ingestion".to_string(),
                    json!({
                        "reports": observed.get("reports").cloned().unwrap_or(Value::Null),
                        "summary": observed.get("summary").cloned().unwrap_or(Value::Null),
                    }),
                );
            }
        } else if let Some(obj) = result.as_object_mut() {
            obj.insert("ingested".to_string(), Value::Bool(false));
        }
        Ok(result)
    }

    /// Handle `rules.get` using the active calibrated model.
    pub fn rules_get_result(&self) -> Value {
        Self::rules_get_for_model(&self.model)
    }

    fn rules_get_for_model(model: &EconomyModel) -> Value {
        let rules = &model.rules;
        let template_json = |side: Side, tier: TemplateTier| -> Value {
            let slots = template_slots(side, tier);
            serde_json::to_value(slots).unwrap_or(Value::Null)
        };
        json!({
            "rulesetVersion": rules.ruleset_version,
            "priceTableVersion": model.prices.version,
            "calibrationVersion": model.calibration.version,
            "calibrationSource": model.source,
            "sources": [
                "clean-room validation against 12 local CS2 demos (raw demos not committed)",
                "compact anonymized parity fixture fixtures/parity/cs2-2025.12.json",
                "public Valve GSI docs / community field schemas",
                "CS2 buy-menu integer USD prices (affordability estimates only)"
            ],
            "constants": {
                "startMoneyRegulation": rules.start_money_regulation,
                "startMoneyOvertime": rules.start_money_overtime,
                "moneyCap": rules.money_cap,
                "winRewardElimination": rules.win_reward_elimination,
                "winRewardObjective": rules.win_reward_objective,
                "defuserBonus": rules.defuser_bonus,
                "planterBonus": rules.planter_bonus,
                "tDefusedBonus": rules.t_defused_bonus,
                "ctTeamKillBonusPerDeath": rules.ct_team_kill_bonus_per_death,
                "teamkillPenalty": rules.teamkill_penalty,
                "lossLadder": rules.loss_ladder,
                "pistolLossOverride": rules.pistol_loss_override,
                "halfStartRounds": "1, 13, and 25+ every 3 (OT)",
                "killAwards": {
                    "pistolRifleLmgGrenade": 300,
                    "smg": 600,
                    "p90": 300,
                    "shotgun": 900,
                    "xm1014": 300,
                    "awpZeus": 100,
                    "knife": 1500,
                    "teamkill": rules.teamkill_penalty,
                    "world": 0
                },
                "killAwardOverrides": rules.kill_award_overrides,
            },
            "prices": model.prices.to_json_map(),
            "templates": {
                "ct": {
                    "full": template_json(Side::CT, TemplateTier::Full),
                    "gun": template_json(Side::CT, TemplateTier::Gun),
                    "force": template_json(Side::CT, TemplateTier::Force)
                },
                "t": {
                    "full": template_json(Side::T, TemplateTier::Full),
                    "gun": template_json(Side::T, TemplateTier::Gun),
                    "force": template_json(Side::T, TemplateTier::Force)
                }
            },
            "calibration": model.calibration,
            "parityFixture": {
                "path": "fixtures/parity/cs2-2025.12.json",
                "rulesetVersion": rules.ruleset_version,
            },
            "ruleTable": rules,
        })
    }

    /// Tick handler for throttled snapshot emission and warnings/staleness.
    pub fn tick(&mut self) {
        // Detection of payloads/timing warnings from listener stats.
        let stats = self.listener_stats();
        if stats.auth_rejected > self.last_stats.auth_rejected {
            let delta = stats.auth_rejected - self.last_stats.auth_rejected;
            self.queue_warning(WarningItem::new(
                "GSI_AUTH_REJECTED",
                format!("Rejected {delta} GSI payload(s) with missing or invalid auth token"),
            ));
        }
        if stats.malformed > self.last_stats.malformed {
            let delta = stats.malformed - self.last_stats.malformed;
            self.queue_warning(WarningItem::new(
                "GSI_MALFORMED_PAYLOAD",
                format!("Rejected {delta} malformed GSI payload(s)"),
            ));
        }
        if stats.payload_too_large > self.last_stats.payload_too_large {
            let delta = stats.payload_too_large - self.last_stats.payload_too_large;
            self.queue_warning(WarningItem::new(
                "GSI_PAYLOAD_TOO_LARGE",
                format!("Rejected {delta} oversized GSI payload(s)"),
            ));
        }
        if stats.queue_dropped > self.last_stats.queue_dropped {
            let delta = stats.queue_dropped - self.last_stats.queue_dropped;
            self.queue_warning(WarningItem::new(
                "GSI_QUEUE_DROPPED",
                format!("Dropped {delta} GSI payload(s): bounded queue full"),
            ));
        }
        self.last_stats = stats;

        let connected = self.is_connected();
        if self.last_connected && !connected {
            self.last_connected = false;
            let snapshot = self.rebuild_snapshot();
            if let Some(snapshot) = snapshot {
                self.snapshot_dirty = true;
                let _ = self.store.write_latest(
                    &snapshot.session_id,
                    &serde_json::to_value(&snapshot).unwrap_or(Value::Null),
                );
            }
            self.queue_gsi_status_event();
        } else if !self.last_connected && connected {
            self.last_connected = true;
            self.queue_gsi_status_event();
        }

        self.maybe_queue_snapshot_event();
    }

    /// Drain `snapshot_dirty` into pending economy.snapshot event (if any).
    pub fn maybe_queue_snapshot_event(&mut self) {
        if self.snapshot_dirty {
            self.snapshot_dirty = false;
            if let Some(snapshot) = self.current_snapshot() {
                let value = serde_json::to_value(snapshot).unwrap_or(Value::Null);
                self.push_event("economy.snapshot", value);
            }
        }
    }

    /// Take the capture event receiver (once) for forwarding into the protocol loop.
    pub fn take_capture_event_rx(&mut self) -> Option<tokio::sync::mpsc::Receiver<CaptureEvent>> {
        self.capture.take_event_rx()
    }

    /// Process one capture worker event into pending protocol events.
    pub fn handle_capture_event(&mut self, event: CaptureEvent) {
        match event {
            CaptureEvent::Status(status) => {
                let value = serde_json::to_value(status.as_ref()).unwrap_or(Value::Null);
                self.push_event("capture.status", value);
            }
            CaptureEvent::Frame(frame) => {
                let value = serde_json::to_value(frame.as_ref()).unwrap_or(Value::Null);
                self.push_event("capture.frame", value);
            }
            CaptureEvent::Warning { code, message } => {
                self.queue_warning(WarningItem::new(code, message));
            }
        }
    }

    /// Handle `capture.status`.
    pub fn capture_status_result(&self) -> Value {
        serde_json::to_value(self.capture.status()).unwrap_or(Value::Null)
    }

    /// Handle `capture.preflight` (best-effort guard + launch plan info).
    pub fn capture_preflight_result(&self) -> Value {
        preflight_result(&self.capture_config, &self.data_dir)
    }

    /// Handle `capture.configure` (requires stopped capture).
    pub async fn capture_configure(&mut self, params: Value) -> Result<Value, ProtocolError> {
        let status = self.capture.status();
        if status.running || status.connected {
            return Err(ProtocolError::new(
                "CAPTURE_ALREADY_RUNNING",
                "stop capture before changing configuration",
                None,
            ));
        }
        let parsed: CaptureConfigureParams = serde_json::from_value(params).map_err(|err| {
            ProtocolError::invalid_request(format!("invalid capture.configure params: {err}"))
        })?;
        let candidate = parsed
            .apply(self.capture_config.clone())
            .map_err(|err| capture_error_to_protocol(&err))?;
        candidate
            .validate()
            .map_err(|err| capture_error_to_protocol(&err))?;
        candidate
            .save(&self.data_dir)
            .map_err(|err| capture_error_to_protocol(&err))?;
        let changed = candidate != self.capture_config;
        let status = self
            .capture
            .configure(candidate.clone())
            .await
            .map_err(|err| capture_error_to_protocol(&err))?;
        self.capture_config = candidate;
        let mut result = serde_json::to_value(&status).unwrap_or(Value::Null);
        if let Some(obj) = result.as_object_mut() {
            obj.insert("changed".to_string(), Value::Bool(changed));
        }
        Ok(result)
    }

    /// Handle `capture.start`.
    pub async fn capture_start(&mut self) -> Result<Value, ProtocolError> {
        let status = self.capture.status();
        if status.running || status.connected {
            return Err(ProtocolError::new(
                "CAPTURE_ALREADY_RUNNING",
                "capture is already running; stop capture before starting again",
                None,
            ));
        }
        let request = ProvisionRequest {
            config: self.capture_config.clone(),
            data_dir: self.data_dir.clone(),
        };
        let status = self
            .capture
            .start(request)
            .await
            .map_err(|err| capture_error_to_protocol(&err))?;
        serde_json::to_value(&status).map_err(|err| ProtocolError::internal(err.to_string()))
    }

    /// Handle `capture.stop`.
    pub async fn capture_stop(&mut self) -> Result<Value, ProtocolError> {
        let status = self
            .capture
            .stop()
            .await
            .map_err(|err| capture_error_to_protocol(&err))?;
        serde_json::to_value(&status).map_err(|err| ProtocolError::internal(err.to_string()))
    }

    /// Handle `capture.screenshot` (on-demand frame).
    pub async fn capture_screenshot(&mut self) -> Result<Value, ProtocolError> {
        let frame = self
            .capture
            .screenshot()
            .await
            .map_err(|err| capture_error_to_protocol(&err))?;
        serde_json::to_value(&frame).map_err(|err| ProtocolError::internal(err.to_string()))
    }

    fn resolve_capture_session(&self, session_id: Option<&str>) -> Result<String, ProtocolError> {
        match session_id {
            Some(id) => {
                if !validate_session_id(id) {
                    return Err(ProtocolError::new(
                        "SESSION_ID_INVALID",
                        format!("invalid session id: {id}"),
                        None,
                    ));
                }
                match self.store.read_meta(id) {
                    Ok(_) => Ok(id.to_string()),
                    Err(crate::store::StoreError::SessionNotFound(_)) => Err(ProtocolError::new(
                        "SESSION_NOT_FOUND",
                        format!("session not found: {id}"),
                        None,
                    )),
                    Err(err) => Err(ProtocolError::internal(err.to_string())),
                }
            }
            None => self.current_session_id().ok_or_else(|| {
                ProtocolError::new(
                    "NO_ACTIVE_SESSION",
                    "no active GSI session; wait for a GSI payload first",
                    None,
                )
            }),
        }
    }

    /// Handle `capture.frames`.
    pub fn capture_frames(&self, session_id: Option<&str>) -> Result<Value, ProtocolError> {
        let sid = self.resolve_capture_session(session_id)?;
        let store = CaptureStore::new(self.data_dir.clone());
        let frames = store
            .list_frames(&sid)
            .map_err(|err| capture_error_to_protocol(&err))?;
        Ok(json!({
            "sessionId": sid,
            "count": frames.len(),
            "frames": frames,
        }))
    }

    /// Handle `capture.frame.get`.
    pub fn capture_frame_get(&self, params: &Value) -> Result<Value, ProtocolError> {
        let frame_id = match params.get("frameId") {
            Some(Value::Number(n)) => n.as_u64().ok_or_else(|| {
                ProtocolError::invalid_request("frameId must be a non-negative integer")
            })?,
            Some(Value::String(s)) => s.parse::<u64>().map_err(|_| {
                ProtocolError::invalid_request("frameId must be a non-negative integer")
            })?,
            _ => return Err(ProtocolError::invalid_request("frameId is required")),
        };
        let session_id = match params.get("sessionId") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.as_str()),
            Some(_) => return Err(ProtocolError::invalid_request("sessionId must be a string")),
        };
        let include_image = match params.get("includeImage") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => {
                return Err(ProtocolError::invalid_request(
                    "includeImage must be a boolean",
                ))
            }
        };
        let sid = self.resolve_capture_session(session_id)?;
        let store = CaptureStore::new(self.data_dir.clone());
        let (record, bytes_opt) = if include_image {
            let (record, bytes) = store
                .get_frame_with_bytes(&sid, frame_id)
                .map_err(|err| capture_error_to_protocol(&err))?;
            (record, Some(bytes))
        } else {
            let record = store
                .get_frame(&sid, frame_id)
                .map_err(|err| capture_error_to_protocol(&err))?;
            (record, None)
        };
        let mut value = serde_json::to_value(&record).unwrap_or(Value::Null);
        if let (Some(bytes), Some(obj)) = (bytes_opt, value.as_object_mut()) {
            obj.insert(
                "imageData".to_string(),
                Value::String(encode_data_uri(&record.format, &bytes)),
            );
        }
        Ok(value)
    }

    /// Stop listener cleanly.
    pub async fn shutdown(&mut self) {
        if let Some(listener) = self.listener.take() {
            if listener.is_running() {
                let _ = listener.stop().await;
            }
        }
        self.capture.shutdown().await;
    }

    /// Snapshot throttle tick interval.
    pub fn throttle_interval() -> Duration {
        Duration::from_millis(SNAPSHOT_THROTTLE_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_status_helpers_and_vision_stub() {
        let vision = vision_status_for_config(&VisionRuntimeConfig::default());
        assert_eq!(vision["available"], false);
        assert_eq!(vision["provider"], "stub");
        assert_eq!(vision["capabilities"], json!([]));
        let rules = Engine::rules_get_for_model(&EconomyModel::builtin());
        assert_eq!(rules["rulesetVersion"], "cs2-2025.12");
        assert_eq!(rules["prices"]["AK-47"], 2700);
        assert_eq!(rules["constants"]["lossLadder"][1], 1900);
        let hello = Engine::hello_result();
        assert_eq!(hello["engine"], "gegenschlag-engine");
        assert_eq!(hello["protocol"], 0);
    }
}
