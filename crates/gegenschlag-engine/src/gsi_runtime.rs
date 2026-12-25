//! Persisted GSI settings/status and cfg resolution for the engine.

use crate::snapshot::WarningItem;
use gegenschlag_gsi::cfg::{
    atomic_write, resolve_cfg_dir, resolve_sections, GsiCfg, CFG_FILE_NAME, DEFAULT_PORT,
};
use gegenschlag_gsi::security::generate_token;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};

/// Persisted GSI listener/cfg settings (`<dataDir>/gsi.json`).
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GsiSettings {
    /// Settings format tag.
    #[serde(default)]
    pub format: u32,
    /// Listener port (default 3791).
    #[serde(default = "default_port_value")]
    pub port: u16,
    /// Random auth token written into our cfg; never logged or sent to clients.
    #[serde(default)]
    pub token: String,
    /// Resolved enabled GSI sections.
    #[serde(default)]
    pub sections: Vec<String>,
    /// Observer profile flag.
    #[serde(default)]
    pub observer_mode: bool,
    /// Explicit cfg directory (if known/configured).
    #[serde(default)]
    pub cfg_dir: Option<PathBuf>,
    /// Explicit cfg file path (if CLI `--config` / discovered override).
    #[serde(default)]
    pub config_path: Option<PathBuf>,
    /// Whether a cfg mutation requires a CS2 restart to load.
    #[serde(default)]
    pub requires_cs2_restart: bool,
}

fn default_port_value() -> u16 {
    DEFAULT_PORT
}

impl fmt::Debug for GsiSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GsiSettings")
            .field("format", &self.format)
            .field("port", &self.port)
            .field("token", &"<redacted>")
            .field("sections", &self.sections)
            .field("observer_mode", &self.observer_mode)
            .field("cfg_dir", &self.cfg_dir)
            .field("config_path", &self.config_path)
            .field("requires_cs2_restart", &self.requires_cs2_restart)
            .finish()
    }
}

impl GsiSettings {
    /// Default settings with a freshly generated auth token.
    pub fn generate_default() -> Self {
        let sections = resolve_sections(None, false).unwrap_or_default();
        Self {
            format: 0,
            port: DEFAULT_PORT,
            token: generate_token().unwrap_or_default(),
            sections,
            observer_mode: false,
            cfg_dir: None,
            config_path: None,
            requires_cs2_restart: false,
        }
    }

    /// Path to `<dataDir>/gsi.json`.
    pub fn settings_path(data_dir: &Path) -> PathBuf {
        data_dir.join("gsi.json")
    }

    /// Load settings or create defaults. Ensures token/sections are populated.
    pub fn load_or_create(data_dir: &Path) -> Self {
        let path = Self::settings_path(data_dir);
        let mut settings = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<GsiSettings>(&bytes).ok())
            .unwrap_or_else(Self::generate_default);
        if settings.token.is_empty() {
            settings.token = generate_token().unwrap_or_default();
        }
        if settings.sections.is_empty() {
            settings.sections = resolve_sections(None, settings.observer_mode).unwrap_or_default();
        }
        if settings.format == 0 {
            settings.format = 0;
        }
        let _ = settings.save(data_dir);
        settings
    }

    /// Atomically persist settings (includes token; file stays in local data dir).
    ///
    /// On Unix the `gsi.json` permissions are hardened to `0600` so the auth
    /// token is readable only by the owning user.
    pub fn save(&self, data_dir: &Path) -> Result<(), String> {
        let path = Self::settings_path(data_dir);
        let bytes = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        atomic_write(&path, &bytes).map_err(|e| e.to_string())?;
        harden_private_permissions(&path);
        Ok(())
    }

    /// Effective cfg file path without creating anything.
    pub fn effective_cfg_path(&self) -> Option<PathBuf> {
        if let Some(path) = &self.config_path {
            return Some(path.clone());
        }
        if let Some(dir) = &self.cfg_dir {
            return Some(dir.join(CFG_FILE_NAME));
        }
        gegenschlag_gsi::steam::find_cs2_cfg_dir()
            .ok()
            .map(|dir| dir.join(CFG_FILE_NAME))
    }

    /// Effective cfg directory without creating anything.
    pub fn effective_cfg_dir(&self) -> Option<PathBuf> {
        if let Some(path) = &self.config_path {
            return path.parent().map(Path::to_path_buf);
        }
        if let Some(dir) = &self.cfg_dir {
            return Some(dir.clone());
        }
        gegenschlag_gsi::steam::find_cs2_cfg_dir().ok()
    }

    /// Expected cfg file contents for a given port.
    pub fn render_cfg(&self, port: u16) -> GsiCfg {
        let mut cfg = GsiCfg::for_gegenschlag(port).with_token(self.token.clone());
        if !self.sections.is_empty() {
            if let Ok(with_sections) = cfg.clone().with_sections(&self.sections) {
                cfg = with_sections;
            }
        }
        cfg
    }

    /// Expected cfg file text for a given port.
    pub fn expected_cfg_text(&self, port: u16) -> String {
        self.render_cfg(port).render()
    }
}

/// Restrict a local secret-bearing file to the owning user (0600 on Unix).
pub fn harden_private_permissions(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
}

/// Validate an explicit cfg file path; only our unique filename is allowed.
pub fn validate_config_path(path: &Path) -> Result<(), String> {
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "cfg path must include a filename".to_string())?;
    if file_name != CFG_FILE_NAME {
        return Err(format!(
            "explicit cfg path must end with {CFG_FILE_NAME}; refusing to manage other service configs"
        ));
    }
    Ok(())
}

/// Resolve cfg directory from configure params or existing settings.
#[derive(Clone, Debug, Default)]
pub struct CfgTarget {
    /// Resolved cfg directory.
    pub cfg_dir: PathBuf,
    /// Resolved cfg file path.
    pub cfg_path: PathBuf,
}

/// Resolve target cfg dir/path.
///
/// Priority: explicit params (`cfgDir`, then `cs2Dir`), explicit existing
/// `config_path`, existing `cfg_dir`, then Steam/CS2 discovery.
pub fn resolve_target(
    settings: &GsiSettings,
    param_cfg_dir: Option<&Path>,
    param_cs2_dir: Option<&Path>,
) -> Result<CfgTarget, String> {
    if let Some(dir) = param_cfg_dir {
        return Ok(CfgTarget {
            cfg_path: dir.join(CFG_FILE_NAME),
            cfg_dir: dir.to_path_buf(),
        });
    }
    if let Some(dir) = param_cs2_dir {
        let cfg_dir = resolve_cfg_dir(None, Some(dir), None).map_err(|e| e.to_string())?;
        return Ok(CfgTarget {
            cfg_path: cfg_dir.join(CFG_FILE_NAME),
            cfg_dir,
        });
    }
    if let Some(path) = &settings.config_path {
        validate_config_path(path)?;
        return Ok(CfgTarget {
            cfg_dir: path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from(".")),
            cfg_path: path.clone(),
        });
    }
    if let Some(dir) = &settings.cfg_dir {
        return Ok(CfgTarget {
            cfg_path: dir.join(CFG_FILE_NAME),
            cfg_dir: dir.clone(),
        });
    }
    let cfg_dir = resolve_cfg_dir(None, None, None)
        .map_err(|e| format!("could not resolve a CS2 cfg directory: {e}"))?;
    Ok(CfgTarget {
        cfg_path: cfg_dir.join(CFG_FILE_NAME),
        cfg_dir,
    })
}

/// Protocol GSI status object.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GsiStatus {
    /// Listener running.
    pub running: bool,
    /// Configured/listening port.
    pub port: u16,
    /// Bound loopback address if running.
    pub bound_addr: Option<String>,
    /// Our cfg file path if resolvable.
    pub cfg_path: Option<String>,
    /// Our cfg exists.
    pub cfg_installed: bool,
    /// Our cfg matches current rendered bytes.
    pub cfg_matches_current: bool,
    /// CS2 restart required to load cfg changes.
    pub requires_cs2_restart: bool,
    /// Persisted observer/heavy-section profile flag.
    pub observer_mode: bool,
    /// Local anchor SteamID.
    pub local_player_steam_id: Option<String>,
    /// Last accepted payload epoch ms.
    pub last_payload_at_ms: Option<u64>,
    /// Accepted payload count since engine start.
    pub payload_count: u64,
    /// Connected (running + recent payload).
    pub connected: bool,
    /// Current/latest session id.
    pub session_id: Option<String>,
    /// Nonfatal warnings.
    pub warnings: Vec<WarningItem>,
}

/// Optional `manual.get`/`manual.get` session-side result.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ManualGetResult {
    /// Session id or null.
    pub session_id: Option<String>,
    /// Raw override document.
    pub overrides: serde_json::Value,
    /// Override update epoch ms.
    pub updated_at_ms: Option<u64>,
}

/// Parameters for `gsi.configure`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GsiConfigureParams {
    /// CS2 install/game directory.
    #[serde(default)]
    pub cs2_dir: Option<PathBuf>,
    /// Explicit cfg directory.
    #[serde(default)]
    pub cfg_dir: Option<PathBuf>,
    /// Listener port (0 = ephemeral for tests).
    #[serde(default)]
    pub port: Option<u16>,
    /// Explicit section list.
    #[serde(default)]
    pub sections: Option<Vec<String>>,
    /// Observer profile flag.
    #[serde(default)]
    pub observer_mode: Option<bool>,
}

/// Default warnings helper for cfg restart.
pub fn restart_warning() -> WarningItem {
    WarningItem::new(
        "GSI_CFG_RESTART_NEEDED",
        "Restart CS2 to load the GSI config",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_redacts_token_in_debug_and_validates_cfg_path() {
        let tmp = tempfile::tempdir().unwrap();
        let settings = GsiSettings::generate_default();
        assert_eq!(settings.port, 3791);
        assert_eq!(settings.token.len(), 32);
        assert!(settings.sections.contains(&"player_state".to_string()));
        assert!(!settings.sections.contains(&"allplayers_state".to_string()));
        let debug = format!("{settings:?}");
        assert!(!debug.contains(&settings.token));
        assert!(debug.contains("<redacted>"));
        settings.save(tmp.path()).unwrap();
        let loaded = GsiSettings::load_or_create(tmp.path());
        assert_eq!(loaded.token, settings.token);
        assert_eq!(loaded.port, 3791);
        assert_eq!(loaded.sections, settings.sections);
        let raw = std::fs::read_to_string(GsiSettings::settings_path(tmp.path())).unwrap();
        assert!(
            raw.contains(&settings.token),
            "token stays only in local gsi.json"
        );
        assert!(validate_config_path(Path::new(
            "/x/game/csgo/cfg/gamestate_integration_Gegenschlag.cfg"
        ))
        .is_ok());
        assert!(validate_config_path(Path::new(
            "/x/game/csgo/cfg/gamestate_integration_demolab.cfg"
        ))
        .is_err());
    }

    #[cfg(unix)]
    #[test]
    fn gsi_json_permissions_are_hardened_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let settings = GsiSettings::generate_default();
        settings.save(tmp.path()).unwrap();
        let path = GsiSettings::settings_path(tmp.path());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "gsi.json must be owner-only");
        // Existing loose file is hardened on load/save.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let _ = GsiSettings::load_or_create(tmp.path());
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn empty_token_is_regenerated_on_load() {
        let tmp = tempfile::tempdir().unwrap();
        let mut settings = GsiSettings::generate_default();
        settings.token.clear();
        settings.save(tmp.path()).unwrap();
        let loaded = GsiSettings::load_or_create(tmp.path());
        assert_eq!(loaded.token.len(), 32);
    }

    #[test]
    fn render_cfg_matches_minimal_defaults_and_observer_mode() {
        let mut settings = GsiSettings::generate_default();
        settings.token = "tok".to_string();
        let text = settings.expected_cfg_text(3791);
        assert!(text.contains("\"uri\"          \"http://127.0.0.1:3791/\""));
        assert!(text.contains("\"token\"        \"tok\""));
        assert!(text.contains("\"player_state\""));
        assert!(!text.contains("\"allplayers_state\""));
        settings.observer_mode = true;
        settings.sections = resolve_sections(None, true).unwrap();
        let observer_text = settings.expected_cfg_text(4000);
        assert!(observer_text.contains("\"allplayers_state\""));
        assert!(observer_text.contains("\"bomb\""));
    }

    #[test]
    fn resolve_target_prefers_explicit_then_existing_then_discovery() {
        let mut settings = GsiSettings::generate_default();
        settings.token = "tok".to_string();
        settings.cfg_dir = Some(PathBuf::from("/saved/cfg"));
        let target = resolve_target(&settings, Some(Path::new("/param/cfg")), None).unwrap();
        assert_eq!(
            target.cfg_path,
            PathBuf::from("/param/cfg").join(CFG_FILE_NAME)
        );
        let target = resolve_target(&settings, None, None).unwrap();
        assert_eq!(
            target.cfg_path,
            PathBuf::from("/saved/cfg").join(CFG_FILE_NAME)
        );
        // cs2Dir variant resolves install root layout.
        let target = resolve_target(
            &settings,
            None,
            Some(Path::new("/games/Counter-Strike Global Offensive")),
        )
        .unwrap();
        assert_eq!(
            target.cfg_dir,
            Path::new("/games/Counter-Strike Global Offensive/game/csgo/cfg")
        );
        settings.config_path = Some(PathBuf::from("/explicit/cfg").join(CFG_FILE_NAME));
        let target = resolve_target(&settings, None, None).unwrap();
        assert_eq!(target.cfg_path, settings.config_path.clone().unwrap());
        let _ = restart_warning();
    }
}
