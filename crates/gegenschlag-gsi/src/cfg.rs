//! Generates and manages Gegenschlag's unique `gamestate_integration_Gegenschlag.cfg`.
//!
//! Adapted from `cs2-gsi` (MIT OR Apache-2.0) with Gegenschlag changes:
//! unique service/filename, loopback `127.0.0.1` URI, minimal live-player
//! default sections, no BOM, explicit cfg-dir resolution fallback, and
//! install/check/uninstall helpers that never touch other service configs.

use crate::error::{Error, Result};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// Unique service name; produces `gamestate_integration_Gegenschlag.cfg`.
pub const SERVICE_NAME: &str = "Gegenschlag";
/// Default GSI listener port for Gegenschlag (DemoLab training uses 3790).
pub const DEFAULT_PORT: u16 = 3791;
/// Exact managed cfg filename.
pub const CFG_FILE_NAME: &str = "gamestate_integration_Gegenschlag.cfg";

/// Minimal live-player sections requested by default. Observer-only/high-traffic
/// sections are opt-in.
pub const DEFAULT_LIVE_SECTIONS: &[&str] = &[
    "provider",
    "map",
    "map_round_wins",
    "round",
    "player_id",
    "player_state",
    "player_match_stats",
    "player_weapons",
];

/// Additional sections only valid/useful for spectators/GOTV/observers.
pub const OBSERVER_SECTIONS: &[&str] = &[
    "allplayers_id",
    "allplayers_state",
    "allplayers_match_stats",
    "allplayers_weapons",
    "allplayers_position",
    "phase_countdowns",
    "allgrenades",
    "bomb",
    "player_position",
];

/// Every known GSI data section.
pub const ALL_SECTIONS: &[&str] = &[
    "provider",
    "map",
    "map_round_wins",
    "round",
    "player_id",
    "player_state",
    "player_match_stats",
    "player_weapons",
    "player_position",
    "phase_countdowns",
    "allplayers_id",
    "allplayers_state",
    "allplayers_match_stats",
    "allplayers_weapons",
    "allplayers_position",
    "allgrenades",
    "bomb",
    "tournamentdraft",
];

/// Builder for a single `gamestate_integration_*.cfg` file.
#[derive(Debug, Clone)]
pub struct GsiCfg {
    /// User-visible service name (filename slug + top-level KeyValues key).
    pub service_name: String,
    /// Endpoint URI, always `http://127.0.0.1:<port>/`.
    pub uri: String,
    /// Network timeout in seconds.
    pub timeout: f32,
    /// Coalesce window in seconds.
    pub buffer: f32,
    /// Minimum seconds between payloads.
    pub throttle: f32,
    /// Liveness heartbeat in seconds.
    pub heartbeat: f32,
    /// Optional `auth { ... }` block echoed back by CS2.
    pub auth: BTreeMap<String, String>,
    /// Subscribed data sections (`name -> "1"`).
    pub data: BTreeMap<String, String>,
}

impl GsiCfg {
    /// Create a Gegenschlag cfg for `port` with minimal live-player sections.
    pub fn for_gegenschlag(port: u16) -> Self {
        let mut data = BTreeMap::new();
        for section in DEFAULT_LIVE_SECTIONS {
            data.insert((*section).to_string(), "1".to_string());
        }
        Self {
            service_name: SERVICE_NAME.to_string(),
            uri: format!("http://127.0.0.1:{port}/"),
            timeout: 5.0,
            buffer: 0.1,
            throttle: 0.1,
            heartbeat: 15.0,
            auth: BTreeMap::new(),
            data,
        }
    }

    /// Set the auth `token` field written into the cfg.
    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        self.auth.insert("token".to_string(), token.into());
        self
    }

    /// Replace the subscribed sections with an explicit validated list.
    pub fn with_sections(mut self, sections: &[String]) -> Result<Self> {
        validate_sections(sections)?;
        let mut data = BTreeMap::new();
        for section in sections {
            data.insert(section.clone(), "1".to_string());
        }
        self.data = data;
        Ok(self)
    }

    /// Add a section if it is a known section name.
    pub fn enable_section(&mut self, section: &str) -> Result<()> {
        if !ALL_SECTIONS.contains(&section) {
            return Err(Error::InvalidSection(section.to_string()));
        }
        self.data.insert(section.to_string(), "1".to_string());
        Ok(())
    }

    /// Render the cfg file content (UTF-8, **no BOM**, LF endings).
    pub fn render(&self) -> String {
        let mut out = String::with_capacity(640);
        let _ = writeln!(out, "\"{SERVICE_NAME} Integration Configuration\"");
        let _ = writeln!(out, "{{");
        let _ = writeln!(out, "    \"uri\"          \"{}\"", self.uri);
        let _ = writeln!(out, "    \"timeout\"      \"{:.1}\"", self.timeout);
        let _ = writeln!(out, "    \"buffer\"       \"{:.1}\"", self.buffer);
        let _ = writeln!(out, "    \"throttle\"     \"{:.1}\"", self.throttle);
        let _ = writeln!(out, "    \"heartbeat\"    \"{:.1}\"", self.heartbeat);
        if !self.auth.is_empty() {
            let _ = writeln!(out, "    \"auth\"");
            let _ = writeln!(out, "    {{");
            for (k, v) in &self.auth {
                let _ = writeln!(
                    out,
                    "        \"{}\"        \"{}\"",
                    escape_kv(k),
                    escape_kv(v)
                );
            }
            let _ = writeln!(out, "    }}");
        }
        let _ = writeln!(out, "    \"data\"");
        let _ = writeln!(out, "    {{");
        for (k, v) in &self.data {
            // Padding must sit outside the quoted key: CS2/KeyValues silently
            // ignores keys with whitespace inside the quotes.
            let quoted = format!("\"{}\"", escape_kv(k));
            let _ = writeln!(out, "        {quoted:<26}        \"{}\"", escape_kv(v));
        }
        let _ = writeln!(out, "    }}");
        let _ = writeln!(out, "}}");
        out
    }

    /// Filename-safe cfg name (`gamestate_integration_<slug>.cfg`).
    pub fn file_name(&self) -> PathBuf {
        if self.service_name == SERVICE_NAME {
            return PathBuf::from(CFG_FILE_NAME);
        }
        let slug: String = self
            .service_name
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        PathBuf::from(format!("gamestate_integration_{slug}.cfg"))
    }

    /// Write the cfg into `cfg_dir` atomically (tmp + rename), no BOM.
    pub fn write_to_cfg_dir(&self, cfg_dir: &Path) -> Result<PathBuf> {
        std::fs::create_dir_all(cfg_dir).map_err(|source| Error::CfgWrite {
            path: cfg_dir.to_path_buf(),
            source,
        })?;
        let path = cfg_dir.join(self.file_name());
        atomic_write(&path, self.render().as_bytes()).map_err(|source| Error::CfgWrite {
            path: path.clone(),
            source,
        })?;
        Ok(path)
    }
}

fn escape_kv(value: &str) -> String {
    value.replace('"', "'").replace(['\r', '\n'], " ")
}

/// Validate section names against [`ALL_SECTIONS`].
pub fn validate_sections(sections: &[String]) -> Result<()> {
    if sections.is_empty() {
        return Err(Error::InvalidSection("empty sections list".to_string()));
    }
    for section in sections {
        if !ALL_SECTIONS.contains(&section.as_str()) {
            return Err(Error::InvalidSection(section.clone()));
        }
    }
    Ok(())
}

/// Build the section list from optional explicit sections + observer mode.
pub fn resolve_sections(sections: Option<&[String]>, observer_mode: bool) -> Result<Vec<String>> {
    if let Some(explicit) = sections {
        validate_sections(explicit)?;
        let mut out: Vec<String> = explicit.to_vec();
        // Explicit `sections` wins exactly (no implicit observer additions).
        out.dedup();
        return Ok(out);
    }
    let mut out: Vec<String> = DEFAULT_LIVE_SECTIONS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if observer_mode {
        for section in OBSERVER_SECTIONS {
            if !out.iter().any(|s| s == section) {
                out.push((*section).to_string());
            }
        }
    }
    Ok(out)
}

/// Resolve the cfg directory from explicit CLI/protocol paths, falling back
/// to Steam/CS2 discovery.
///
/// - `cfg_dir`: explicit directory that directly holds cfg files.
/// - `csgo_dir`: `.../game/csgo`, or a cfg directory.
/// - `cs2_dir`: CS2 install dir (`.../Counter-Strike Global Offensive`),
///   `.../game/csgo`, `.../csgo`, or a cfg directory.
pub fn resolve_cfg_dir(
    cfg_dir: Option<&Path>,
    cs2_dir: Option<&Path>,
    csgo_dir: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(dir) = cfg_dir {
        return Ok(dir.to_path_buf());
    }
    if let Some(dir) = csgo_dir {
        return Ok(resolve_csgo_like(dir));
    }
    if let Some(dir) = cs2_dir {
        return Ok(resolve_cs2_like(dir));
    }
    crate::steam::find_cs2_cfg_dir()
}

fn resolve_csgo_like(dir: &Path) -> PathBuf {
    if is_cfg_name(dir) {
        dir.to_path_buf()
    } else {
        dir.join("cfg")
    }
}

fn resolve_cs2_like(dir: &Path) -> PathBuf {
    if is_cfg_name(dir) {
        return dir.to_path_buf();
    }
    if dir.file_name().and_then(|n| n.to_str()) == Some("csgo") {
        return dir.join("cfg");
    }
    let game_csgo = dir.join("game").join("csgo");
    if game_csgo.is_dir() || game_csgo.join("cfg").is_dir() {
        return game_csgo.join("cfg");
    }
    let csgo = dir.join("csgo");
    if csgo.is_dir() || csgo.join("cfg").is_dir() {
        return csgo.join("cfg");
    }
    // Assume CS2 install root layout.
    game_csgo.join("cfg")
}

fn is_cfg_name(dir: &Path) -> bool {
    dir.file_name().and_then(|n| n.to_str()) == Some("cfg")
}

/// Atomic write helper: write sibling temp file then rename into place.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp-{}-{}", std::process::id(), unique_suffix()));
    std::fs::write(&tmp, bytes)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            let _ = std::fs::remove_file(&tmp);
            Err(err)
        }
    }
}

fn unique_suffix() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0);
    nanos ^ ((std::process::id() as u64) << 32)
}

/// Status of the managed cfg file relative to `cfg_dir`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CfgCheck {
    /// Full path of our cfg file.
    pub path: PathBuf,
    /// True if our cfg file exists.
    pub installed: bool,
    /// True if the file bytes equal `expected`.
    pub matches: bool,
}

/// Check whether our cfg exists in `cfg_dir` and matches `expected`.
pub fn check_cfg(cfg_dir: &Path, expected: &str) -> CfgCheck {
    let path = cfg_dir.join(CFG_FILE_NAME);
    match std::fs::read(&path) {
        Ok(bytes) => CfgCheck {
            path,
            installed: true,
            matches: bytes == expected.as_bytes(),
        },
        Err(_) => CfgCheck {
            path,
            installed: false,
            matches: false,
        },
    }
}

/// Remove only our cfg file from `cfg_dir`; returns whether a file was removed.
/// Never touches any other `gamestate_integration_*.cfg`.
pub fn remove_our_cfg(cfg_dir: &Path) -> Result<bool> {
    let path = cfg_dir.join(CFG_FILE_NAME);
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(Error::CfgWrite { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_cfg_is_minimal_live_and_no_bom() {
        let rendered = GsiCfg::for_gegenschlag(DEFAULT_PORT).render();
        assert!(!rendered.starts_with('\u{feff}'));
        assert!(!rendered.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(rendered.starts_with("\"Gegenschlag Integration Configuration\""));
        assert!(rendered.contains("\"uri\"          \"http://127.0.0.1:3791/\""));
        assert!(!rendered.contains("localhost"));
        assert!(rendered.contains("\"timeout\"      \"5.0\""));
        assert!(rendered.contains("\"buffer\"       \"0.1\""));
        assert!(rendered.contains("\"throttle\"     \"0.1\""));
        assert!(rendered.contains("\"heartbeat\"    \"15.0\""));
        for section in DEFAULT_LIVE_SECTIONS {
            assert!(
                rendered.contains(&format!("\"{section}\"")),
                "missing {section}"
            );
        }
        for section in ["allplayers_id", "allgrenades", "bomb", "phase_countdowns"] {
            assert!(
                !rendered.contains(&format!("\"{section}\"")),
                "unexpected {section}"
            );
        }
        assert_eq!(
            GsiCfg::for_gegenschlag(3791).file_name(),
            PathBuf::from(CFG_FILE_NAME)
        );
    }

    #[test]
    fn data_keys_have_no_trailing_whitespace_inside_quotes() {
        let rendered = GsiCfg::for_gegenschlag(3791).render();
        for section in DEFAULT_LIVE_SECTIONS {
            assert!(rendered.contains(&format!("\"{section}\"")));
            assert!(!rendered.contains(&format!("\"{section} ")));
            let line = rendered
                .lines()
                .find(|line| line.trim_start().starts_with(&format!("\"{section}\"")))
                .expect("section line present");
            assert!(line.trim_end().ends_with("\"1\""), "line: {line}");
        }
    }

    #[test]
    fn auth_block_and_observer_sections() {
        let mut sections = DEFAULT_LIVE_SECTIONS
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        sections.extend(OBSERVER_SECTIONS.iter().map(|s| s.to_string()));
        let cfg = GsiCfg::for_gegenschlag(4000)
            .with_token("abc123")
            .with_sections(&sections)
            .unwrap();
        let rendered = cfg.render();
        assert!(rendered.contains("\"auth\""));
        assert!(rendered.contains("\"token\"        \"abc123\""));
        assert!(rendered.contains("\"allplayers_id\""));
        assert!(rendered.contains("\"bomb\""));
    }

    #[test]
    fn resolve_sections_defaults_and_observer_mode() {
        let live = resolve_sections(None, false).unwrap();
        assert_eq!(live, DEFAULT_LIVE_SECTIONS);
        let observer = resolve_sections(None, true).unwrap();
        assert!(observer.contains(&"bomb".to_string()));
        assert!(observer.contains(&"allplayers_state".to_string()));
        let explicit = vec!["provider".to_string(), "map".to_string()];
        assert_eq!(resolve_sections(Some(&explicit), true).unwrap(), explicit);
        assert!(resolve_sections(Some(&["nope".to_string()]), false).is_err());
    }

    #[test]
    fn unique_filename_and_never_overwrites_training_cfg() {
        let dir = tempfile::tempdir().unwrap();
        let training = dir.path().join("gamestate_integration_demolab.cfg");
        std::fs::write(&training, "training-cfg").unwrap();
        let cfg = GsiCfg::for_gegenschlag(3791).with_token("tok");
        let path = cfg.write_to_cfg_dir(dir.path()).unwrap();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), CFG_FILE_NAME);
        assert_eq!(std::fs::read_to_string(&training).unwrap(), "training-cfg");
        let check = check_cfg(dir.path(), &cfg.render());
        assert!(check.installed && check.matches);
        assert!(!check.path.to_string_lossy().contains("demolab"));
        assert!(remove_our_cfg(dir.path()).unwrap());
        assert!(!remove_our_cfg(dir.path()).unwrap());
        assert!(training.exists());
        assert!(!check_cfg(dir.path(), &cfg.render()).installed);
    }

    #[test]
    fn resolve_cfg_dir_variants() {
        let base = Path::new("/games/Counter-Strike Global Offensive");
        assert_eq!(
            resolve_cfg_dir(None, Some(base), None).unwrap(),
            base.join("game/csgo/cfg")
        );
        assert_eq!(
            resolve_cfg_dir(None, Some(&base.join("game/csgo")), None).unwrap(),
            base.join("game/csgo/cfg")
        );
        assert_eq!(
            resolve_cfg_dir(None, None, Some(&base.join("game/csgo"))).unwrap(),
            base.join("game/csgo/cfg")
        );
        assert_eq!(
            resolve_cfg_dir(Some(Path::new("/explicit/cfg")), Some(base), None).unwrap(),
            Path::new("/explicit/cfg")
        );
    }
}
