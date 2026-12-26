//! Local data directory and append-only session store.

use crate::cli::ENGINE_VERSION;
use gegenschlag_core::economy_estimation::observations::EconomyObservationBatch;
use gegenschlag_core::economy_estimation::AdaptivePolicy;
use gegenschlag_core::rules::RULESET_VERSION;
use gegenschlag_gsi::cfg::atomic_write;
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Store format tag (no compatibility promise; bump/reset freely).
pub const STORE_FORMAT: u32 = 0;
/// Max session id length.
pub const MAX_SESSION_ID_LEN: usize = 128;

/// Current epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Resolve the data directory: explicit CLI > env `GEGENSCHLAG_DATA_DIR` >
/// platform user data default.
pub fn resolve_data_dir(explicit: Option<PathBuf>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir;
    }
    if let Ok(value) = std::env::var("GEGENSCHLAG_DATA_DIR") {
        if !value.trim().is_empty() {
            return PathBuf::from(value);
        }
    }
    platform_default_data_dir()
}

fn platform_default_data_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            if !appdata.trim().is_empty() {
                return PathBuf::from(appdata).join("gegenschlag");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            if !profile.trim().is_empty() {
                return PathBuf::from(profile).join("AppData/Roaming/gegenschlag");
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join("Library/Application Support/gegenschlag");
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join("gegenschlag");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            return PathBuf::from(home).join(".local/share/gegenschlag");
        }
    }
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("gegenschlag-data")
}

/// Validate a session id: safe charset `[A-Za-z0-9_-]`, non-empty, bounded.
pub fn validate_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_SESSION_ID_LEN
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Generate a sortable session id: `YYYYMMDDTHHMMSSmmmZ-<6 hex>`.
pub fn generate_session_id(now_ms_value: u64) -> String {
    let (date, time) = format_utc(now_ms_value);
    let mut random = [0u8; 3];
    let _ = getrandom::fill(&mut random);
    format!("{date}T{time}Z-{}", hex::encode(random))
}

fn format_utc(ms: u64) -> (String, String) {
    let secs = (ms / 1000) as i64;
    let millis = ms % 1000;
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;
    (
        format!("{year:04}{m:02}{d:02}"),
        format!("{hour:02}{minute:02}{second:02}{millis:03}"),
    )
}

/// Session metadata persisted in `meta.json` and summarized in protocol.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionMeta {
    /// Store format tag.
    pub format: u32,
    /// Session id.
    pub session_id: String,
    /// Map name observed.
    pub map_name: Option<String>,
    /// Game mode observed.
    pub mode: Option<String>,
    /// Creation timestamp (epoch ms).
    pub created_at_ms: u64,
    /// Last update timestamp (epoch ms).
    pub updated_at_ms: u64,
    /// Last accepted payload timestamp (epoch ms).
    pub last_payload_at_ms: Option<u64>,
    /// Number of payloads appended.
    pub payload_count: u64,
    /// Distinct/max round count seen.
    pub rounds_seen: u32,
    /// Local anchor SteamID.
    pub local_steam_id: Option<String>,
    /// Local anchor side (`CT`/`T`).
    pub side: Option<String>,
    /// Session end timestamp when superseded.
    pub ended_at_ms: Option<u64>,
    /// Ruleset version.
    pub ruleset_version: String,
    /// Engine version.
    pub engine_version: String,
}

impl SessionMeta {
    /// Create a new session metadata record.
    pub fn new(session_id: String, created_at_ms: u64) -> Self {
        Self {
            format: STORE_FORMAT,
            session_id,
            map_name: None,
            mode: None,
            created_at_ms,
            updated_at_ms: created_at_ms,
            last_payload_at_ms: None,
            payload_count: 0,
            rounds_seen: 0,
            local_steam_id: None,
            side: None,
            ended_at_ms: None,
            ruleset_version: RULESET_VERSION.to_string(),
            engine_version: ENGINE_VERSION.to_string(),
        }
    }

    /// Protocol summary shape (same fields without internal `format`).
    pub fn to_summary(&self) -> SessionSummary {
        SessionSummary {
            session_id: self.session_id.clone(),
            map_name: self.map_name.clone(),
            mode: self.mode.clone(),
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            last_payload_at_ms: self.last_payload_at_ms,
            payload_count: self.payload_count,
            rounds_seen: self.rounds_seen,
            local_steam_id: self.local_steam_id.clone(),
            side: self.side.clone(),
            ended_at_ms: self.ended_at_ms,
            ruleset_version: self.ruleset_version.clone(),
            engine_version: self.engine_version.clone(),
        }
    }
}

/// Protocol session summary shape.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummary {
    /// Session id.
    pub session_id: String,
    /// Map name.
    pub map_name: Option<String>,
    /// Mode.
    pub mode: Option<String>,
    /// Creation epoch ms.
    pub created_at_ms: u64,
    /// Update epoch ms.
    pub updated_at_ms: u64,
    /// Last payload epoch ms.
    pub last_payload_at_ms: Option<u64>,
    /// Payload count.
    pub payload_count: u64,
    /// Rounds seen.
    pub rounds_seen: u32,
    /// Local anchor SteamID.
    pub local_steam_id: Option<String>,
    /// Local side.
    pub side: Option<String>,
    /// Ended epoch ms.
    pub ended_at_ms: Option<u64>,
    /// Ruleset version.
    pub ruleset_version: String,
    /// Engine version.
    pub engine_version: String,
}

/// One raw payload log line (`payloads.ndjson`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PayloadLogEntry {
    /// 1-based payload sequence within the session.
    pub seq: u64,
    /// Listener received timestamp (epoch ms).
    pub received_at_ms: u64,
    /// Raw JSON payload (with `auth` stripped).
    pub raw: serde_json::Value,
}

/// Session store rooted at `<dataDir>/sessions`.
pub struct SessionStore {
    data_dir: PathBuf,
}

impl SessionStore {
    /// Open/create the store under `data_dir`.
    pub fn new(data_dir: &Path) -> std::io::Result<Self> {
        std::fs::create_dir_all(data_dir.join("sessions"))?;
        Ok(Self {
            data_dir: data_dir.to_path_buf(),
        })
    }

    /// Sessions root dir.
    pub fn sessions_root(&self) -> PathBuf {
        self.data_dir.join("sessions")
    }

    fn checked_session_dir(&self, session_id: &str) -> Result<PathBuf, StoreError> {
        if !validate_session_id(session_id) {
            return Err(StoreError::InvalidSessionId(session_id.to_string()));
        }
        Ok(self.sessions_root().join(session_id))
    }

    /// Create a new session directory with `meta.json`.
    pub fn create_session(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(&meta.session_id)?;
        std::fs::create_dir_all(&dir).map_err(StoreError::Io)?;
        self.write_meta(meta)
    }

    /// Atomically write `meta.json`.
    pub fn write_meta(&self, meta: &SessionMeta) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(&meta.session_id)?;
        let bytes = serde_json::to_vec_pretty(meta).map_err(StoreError::Json)?;
        atomic_write(&dir.join("meta.json"), &bytes).map_err(StoreError::Io)
    }

    /// Read `meta.json` for a session.
    pub fn read_meta(&self, session_id: &str) -> Result<SessionMeta, StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let path = dir.join("meta.json");
        if !path.is_file() {
            return Err(StoreError::SessionNotFound(session_id.to_string()));
        }
        let bytes = std::fs::read(&path).map_err(StoreError::Io)?;
        serde_json::from_slice(&bytes).map_err(StoreError::Json)
    }

    /// List all valid sessions, newest first.
    pub fn list_sessions(&self) -> Vec<SessionMeta> {
        let root = self.sessions_root();
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&root) else {
            return out;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !validate_session_id(&name) {
                continue;
            }
            if let Ok(meta) = self.read_meta(&name) {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| {
            b.created_at_ms
                .cmp(&a.created_at_ms)
                .then_with(|| b.session_id.cmp(&a.session_id))
        });
        out
    }

    /// Remove oldest stored sessions beyond `max_sessions`, always keeping
    /// `keep_session_id`. Returns the number of removed session directories.
    pub fn prune_sessions(&self, max_sessions: usize, keep_session_id: &str) -> usize {
        if max_sessions == 0 {
            return 0;
        }
        let sessions = self.list_sessions();
        let mut kept = 0usize;
        let mut removed = 0usize;
        for meta in sessions {
            if meta.session_id != keep_session_id && kept >= max_sessions {
                let dir = self.sessions_root().join(&meta.session_id);
                if std::fs::remove_dir_all(&dir).is_ok() {
                    removed += 1;
                }
                continue;
            }
            kept += 1;
        }
        removed
    }

    /// Append a raw payload line to `payloads.ndjson` and flush.
    pub fn append_payload(
        &self,
        session_id: &str,
        entry: &PayloadLogEntry,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        std::fs::create_dir_all(&dir).map_err(StoreError::Io)?;
        let path = dir.join("payloads.ndjson");
        let mut line = serde_json::to_vec(entry).map_err(StoreError::Json)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(StoreError::Io)?;
        file.write_all(&line).map_err(StoreError::Io)?;
        file.flush().map_err(StoreError::Io)?;
        Ok(())
    }

    /// Read all raw payload entries for a session.
    pub fn read_payloads(&self, session_id: &str) -> Result<Vec<PayloadLogEntry>, StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let path = dir.join("payloads.ndjson");
        if !path.is_file() {
            return Err(StoreError::SessionNotFound(session_id.to_string()));
        }
        let file = std::fs::File::open(&path).map_err(StoreError::Io)?;
        let reader = BufReader::new(file);
        let mut entries = Vec::new();
        for line in reader.lines() {
            let line = line.map_err(StoreError::Io)?;
            if line.trim().is_empty() {
                continue;
            }
            let entry: PayloadLogEntry = serde_json::from_str(&line).map_err(StoreError::Json)?;
            entries.push(entry);
        }
        Ok(entries)
    }

    /// Atomically write `overrides.json` with a raw override object.
    pub fn write_overrides(
        &self,
        session_id: &str,
        value: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let bytes = serde_json::to_vec_pretty(value).map_err(StoreError::Json)?;
        atomic_write(&dir.join("overrides.json"), &bytes).map_err(StoreError::Io)
    }

    /// Read `overrides.json`; missing file returns `{}`.
    pub fn read_overrides(&self, session_id: &str) -> Result<serde_json::Value, StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let path = dir.join("overrides.json");
        if !path.is_file() {
            return Ok(serde_json::json!({}));
        }
        let bytes = std::fs::read(&path).map_err(StoreError::Io)?;
        let value: serde_json::Value = serde_json::from_slice(&bytes).map_err(StoreError::Json)?;
        if value.is_object() {
            Ok(value)
        } else {
            Ok(serde_json::json!({}))
        }
    }

    /// Last modified time of `overrides.json` in epoch ms, if present.
    pub fn overrides_updated_at_ms(&self, session_id: &str) -> Option<u64> {
        let dir = self.checked_session_dir(session_id).ok()?;
        let path = dir.join("overrides.json");
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok()?;
        modified
            .duration_since(UNIX_EPOCH)
            .ok()
            .map(|d| d.as_millis() as u64)
    }

    /// Append one derived event line to `events.ndjson` (best effort).
    pub fn append_event(
        &self,
        session_id: &str,
        value: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        std::fs::create_dir_all(&dir).map_err(StoreError::Io)?;
        let path = dir.join("events.ndjson");
        let mut line = serde_json::to_vec(value).map_err(StoreError::Json)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(StoreError::Io)?;
        file.write_all(&line).map_err(StoreError::Io)?;
        file.flush().map_err(StoreError::Io)?;
        Ok(())
    }

    /// Append one normalized observation batch line to `observations.ndjson`.
    pub fn append_observation_batch(
        &self,
        session_id: &str,
        batch: &EconomyObservationBatch,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        std::fs::create_dir_all(&dir).map_err(StoreError::Io)?;
        let path = dir.join("observations.ndjson");
        let mut line = serde_json::to_vec(batch).map_err(StoreError::Json)?;
        line.push(b'\n');
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(StoreError::Io)?;
        file.write_all(&line).map_err(StoreError::Io)?;
        file.flush().map_err(StoreError::Io)?;
        Ok(())
    }

    /// Read all persisted observation batches for a session (empty if absent).
    pub fn read_observation_batches(
        &self,
        session_id: &str,
    ) -> Result<Vec<EconomyObservationBatch>, StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let path = dir.join("observations.ndjson");
        if !path.is_file() {
            return Ok(Vec::new());
        }
        let file = std::fs::File::open(&path).map_err(StoreError::Io)?;
        let reader = BufReader::new(file);
        let mut batches = Vec::new();
        for line in reader.lines() {
            let line = line.map_err(StoreError::Io)?;
            if line.trim().is_empty() {
                continue;
            }
            let batch: EconomyObservationBatch =
                serde_json::from_str(&line).map_err(StoreError::Json)?;
            batches.push(batch);
        }
        Ok(batches)
    }

    /// Atomically persist adaptive policy state (`adaptive_policy.json`).
    pub fn write_adaptive_policy(
        &self,
        session_id: &str,
        policy: &AdaptivePolicy,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let bytes = serde_json::to_vec_pretty(policy).map_err(StoreError::Json)?;
        atomic_write(&dir.join("adaptive_policy.json"), &bytes).map_err(StoreError::Io)
    }

    /// Read persisted adaptive policy state if present.
    pub fn read_adaptive_policy(
        &self,
        session_id: &str,
    ) -> Result<Option<AdaptivePolicy>, StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let path = dir.join("adaptive_policy.json");
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = std::fs::read(&path).map_err(StoreError::Io)?;
        let policy: AdaptivePolicy = serde_json::from_slice(&bytes).map_err(StoreError::Json)?;
        Ok(Some(policy))
    }

    /// Atomically write optional `latest.json` snapshot (best effort).
    pub fn write_latest(
        &self,
        session_id: &str,
        snapshot: &serde_json::Value,
    ) -> Result<(), StoreError> {
        let dir = self.checked_session_dir(session_id)?;
        let bytes = serde_json::to_vec(snapshot).map_err(StoreError::Json)?;
        atomic_write(&dir.join("latest.json"), &bytes).map_err(StoreError::Io)
    }
}

/// Store errors.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// I/O failure.
    #[error("session store I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON failure.
    #[error("session store JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// Invalid session id (path traversal/unsafe chars).
    #[error("invalid session id: {0}")]
    InvalidSessionId(String),
    /// Session not found.
    #[error("session not found: {0}")]
    SessionNotFound(String),
}

/// Strip the GSI `auth` block from a raw payload JSON value before persistence
/// and derivation so tokens are never written to session files.
pub fn redact_raw_payload(raw: &serde_json::Value) -> serde_json::Value {
    let mut cloned = raw.clone();
    if let Some(object) = cloned.as_object_mut() {
        object.remove("auth");
    }
    cloned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_generation_is_safe_sortable_and_unique() {
        let id1 = generate_session_id(1_766_657_699_500);
        let id2 = generate_session_id(1_766_657_699_501);
        assert!(validate_session_id(&id1));
        assert!(id1.len() <= MAX_SESSION_ID_LEN);
        assert!(id1.starts_with("20251225T101459500Z-"), "id={id1}");
        assert!(id2 > id1, "sortable: {id1} < {id2}");
        assert_ne!(id1, id2);
        assert!(validate_session_id(&generate_session_id(now_ms())));
    }

    #[test]
    fn rejects_unsafe_session_ids() {
        assert!(!validate_session_id(""));
        assert!(!validate_session_id("../etc"));
        assert!(!validate_session_id("a/b"));
        assert!(!validate_session_id("a\\b"));
        assert!(!validate_session_id("space here"));
        assert!(!validate_session_id(&"a".repeat(MAX_SESSION_ID_LEN + 1)));
        assert!(validate_session_id("20261225T101500000Z-ab12cd"));
    }

    #[test]
    fn redacts_auth_block_without_touching_other_fields() {
        let raw = serde_json::json!({
            "auth": {"token": "super-secret"},
            "provider": {"steamid": "765"},
            "player": {"state": {"money": "3500"}}
        });
        let redacted = redact_raw_payload(&raw);
        assert!(redacted.get("auth").is_none());
        assert_eq!(redacted["provider"]["steamid"], "765");
        assert!(!redacted.to_string().contains("super-secret"));
    }

    #[test]
    fn session_store_round_trip_append_overrides_atomic() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path()).unwrap();
        let id = generate_session_id(1_766_657_699_500);
        let mut meta = SessionMeta::new(id.clone(), 1_766_657_699_500);
        store.create_session(&meta).unwrap();
        assert!(tmp
            .path()
            .join("sessions")
            .join(&id)
            .join("meta.json")
            .is_file());

        let entry1 = PayloadLogEntry {
            seq: 1,
            received_at_ms: 1000,
            raw: serde_json::json!({"provider": {"steamid": "765"}}),
        };
        let entry2 = PayloadLogEntry {
            seq: 2,
            received_at_ms: 1100,
            raw: serde_json::json!({"round": {"phase": "live"}}),
        };
        store.append_payload(&id, &entry1).unwrap();
        store.append_payload(&id, &entry2).unwrap();
        let payloads = store.read_payloads(&id).unwrap();
        assert_eq!(payloads, vec![entry1, entry2]);

        meta.payload_count = 2;
        store.write_meta(&meta).unwrap();
        let read_meta = store.read_meta(&id).unwrap();
        assert_eq!(read_meta, meta);
        assert_eq!(store.list_sessions().len(), 1);
        assert_eq!(store.list_sessions()[0].session_id, id);
        assert_eq!(read_meta.to_summary().payload_count, 2);

        assert_eq!(store.read_overrides(&id).unwrap(), serde_json::json!({}));
        assert_eq!(store.overrides_updated_at_ms(&id), None);
        let overrides = serde_json::json!({"localPlayer": {"money": 4200}});
        store.write_overrides(&id, &overrides).unwrap();
        assert_eq!(store.read_overrides(&id).unwrap(), overrides);
        assert!(store.overrides_updated_at_ms(&id).is_some());

        store
            .append_event(&id, &serde_json::json!({"type": "session.created"}))
            .unwrap();
        assert!(tmp
            .path()
            .join("sessions")
            .join(&id)
            .join("events.ndjson")
            .is_file());
        store
            .write_latest(&id, &serde_json::json!({"seq": 1}))
            .unwrap();
        assert!(tmp
            .path()
            .join("sessions")
            .join(&id)
            .join("latest.json")
            .is_file());
    }

    #[test]
    fn retention_prunes_oldest_sessions_and_keeps_current() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path()).unwrap();
        let ids = ["s1", "s2", "s3", "s4"];
        for (idx, id) in ids.iter().enumerate() {
            let mut meta = SessionMeta::new((*id).to_string(), 1_000 + idx as u64);
            meta.ended_at_ms = Some(2_000 + idx as u64);
            store.create_session(&meta).unwrap();
        }
        assert_eq!(store.list_sessions().len(), 4);
        let removed = store.prune_sessions(2, "s4");
        assert_eq!(removed, 2);
        let remaining: Vec<String> = store
            .list_sessions()
            .iter()
            .map(|m| m.session_id.clone())
            .collect();
        assert!(remaining.contains(&"s4".to_string()));
        assert!(remaining.contains(&"s3".to_string()));
        assert_eq!(remaining.len(), 2);
        assert!(!tmp.path().join("sessions/s1").exists());
        assert!(tmp.path().join("sessions/s4/meta.json").is_file());
        assert_eq!(store.prune_sessions(0, "s4"), 0);
    }

    #[test]
    fn store_rejects_path_traversal_and_missing_session() {
        let tmp = tempfile::tempdir().unwrap();
        let store = SessionStore::new(tmp.path()).unwrap();
        assert!(matches!(
            store.read_meta("../evil"),
            Err(StoreError::InvalidSessionId(_))
        ));
        assert!(matches!(
            store.read_meta("missing-session"),
            Err(StoreError::SessionNotFound(_))
        ));
        assert!(matches!(
            store.read_payloads("missing-session"),
            Err(StoreError::SessionNotFound(_))
        ));
    }

    #[test]
    fn formats_utc_dates() {
        let (d, t) = format_utc(0);
        assert_eq!(d, "19700101");
        assert_eq!(t, "000000000");
        let (d, t) = format_utc(0);
        assert!(d.starts_with("1970"));
        assert!(t.starts_with("000000"));
    }
}
