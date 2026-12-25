//! Command-line parsing for `gegenschlag-engine` (no external arg parser).

use std::ffi::OsString;
use std::path::PathBuf;

/// Version reported by `--version` and protocol responses.
pub const ENGINE_VERSION: &str = env!("CARGO_PKG_VERSION");
/// Protocol version.
pub const PROTOCOL_VERSION: u32 = 0;
/// Engine identifier.
pub const ENGINE_NAME: &str = "gegenschlag-engine";

/// Parsed CLI options.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Cli {
    /// `--stdio` is the default transport; accepted for explicitness.
    pub stdio: bool,
    /// Explicit data directory.
    pub data_dir: Option<PathBuf>,
    /// CS2 install/game directory for cfg resolution.
    pub cs2_dir: Option<PathBuf>,
    /// Explicit csgo/cfg directory alias.
    pub csgo_dir: Option<PathBuf>,
    /// Explicit cfg file path (must be `.../gamestate_integration_Gegenschlag.cfg`).
    pub config_path: Option<PathBuf>,
    /// Listener port override (0 = ephemeral, for tests).
    pub port: Option<u16>,
    /// Test/fixture mode: accept GSI payloads without auth token.
    pub no_auth: bool,
    /// Dev diagnostics: only run the GSI listener (no stdio protocol).
    pub listen_only: bool,
    /// Run internal checks and exit.
    pub selftest: bool,
    /// Print help and exit.
    pub help: bool,
    /// Print version and exit.
    pub version: bool,
}

/// Parse arguments (excluding argv[0]). Supports `--key value` and `--key=value`.
pub fn parse_args<I>(args: I) -> Result<Cli, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut cli = Cli::default();
    let mut iter = args.into_iter().peekable();
    while let Some(raw) = iter.next() {
        let arg = raw
            .to_str()
            .ok_or_else(|| "non-UTF-8 command-line argument is not supported".to_string())?
            .to_string();
        let (name, inline_value) = match arg.split_once('=') {
            Some((name, value)) => (name.to_string(), Some(value.to_string())),
            None => (arg.clone(), None),
        };
        let take_value = |inline: Option<String>,
                          iter: &mut std::iter::Peekable<I::IntoIter>|
         -> Result<String, String> {
            if let Some(value) = inline {
                return Ok(value);
            }
            match iter.next() {
                Some(v) => v
                    .to_str()
                    .map(|s| s.to_string())
                    .ok_or_else(|| format!("invalid non-UTF-8 value for {name}")),
                None => Err(format!("missing value for {name}")),
            }
        };
        match name.as_str() {
            "--help" | "-h" => cli.help = true,
            "--version" | "-V" => cli.version = true,
            "--stdio" => cli.stdio = true,
            "--no-auth" => cli.no_auth = true,
            "--listen-only" => cli.listen_only = true,
            "--selftest" => cli.selftest = true,
            "--data-dir" => {
                let value = take_value(inline_value, &mut iter)?;
                if value.is_empty() {
                    return Err("--data-dir must not be empty".to_string());
                }
                cli.data_dir = Some(PathBuf::from(value));
            }
            "--cs2-dir" => {
                let value = take_value(inline_value, &mut iter)?;
                cli.cs2_dir = Some(PathBuf::from(value));
            }
            "--csgo-dir" => {
                let value = take_value(inline_value, &mut iter)?;
                cli.csgo_dir = Some(PathBuf::from(value));
            }
            "--config" => {
                let value = take_value(inline_value, &mut iter)?;
                cli.config_path = Some(PathBuf::from(value));
            }
            "--port" => {
                let value = take_value(inline_value, &mut iter)?;
                let port: u16 = value
                    .parse()
                    .map_err(|_| format!("invalid --port value: {value}"))?;
                cli.port = Some(port);
            }
            other => return Err(format!("unknown option: {other}")),
        }
    }
    Ok(cli)
}

/// Help text for `--help`.
pub fn help_text() -> String {
    format!(
        "{ENGINE_NAME} {ENGINE_VERSION} — local live CS2 economy companion sidecar\n\n\
USAGE:\n  {ENGINE_NAME} [OPTIONS]\n\n\
OPTIONS:\n\
  --help, -h              Print help and exit\n\
  --version, -V           Print version and exit\n\
  --stdio                 Speak NDJSON protocol on stdin/stdout (default)\n\
  --data-dir <dir>        Data directory (default: env GEGENSCHLAG_DATA_DIR or platform user data)\n\
  --cs2-dir <dir>         CS2 install/game dir used to resolve the cfg directory\n\
  --csgo-dir <dir>        Explicit csgo/cfg directory (cfg resolution)\n\
  --config <path>         Explicit cfg path (.../gamestate_integration_Gegenschlag.cfg)\n\
  --port <u16>            GSI listener port (default 3791; 0 = ephemeral, tests)\n\
  --no-auth               Test/fixture mode: accept GSI payloads without auth token\n\
  --listen-only           Run only the GSI listener (dev diagnostics)\n\
  --selftest              Run internal self-test and exit\n\n\
Protocol docs: docs/protocol.md. stdout is protocol only; logs go to stderr.\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, String> {
        parse_args(args.iter().map(OsString::from))
    }

    #[test]
    fn parses_basic_flags_and_values() {
        let cli = parse(&[
            "--stdio",
            "--data-dir",
            "/tmp/data",
            "--port=3800",
            "--no-auth",
            "--cs2-dir",
            "/games/cs2",
        ])
        .unwrap();
        assert!(cli.stdio);
        assert_eq!(cli.data_dir, Some(PathBuf::from("/tmp/data")));
        assert_eq!(cli.port, Some(3800));
        assert!(cli.no_auth);
        assert_eq!(cli.cs2_dir, Some(PathBuf::from("/games/cs2")));
        assert!(!cli.help && !cli.version);
    }

    #[test]
    fn rejects_unknown_and_missing_values() {
        assert!(parse(&["--bogus"]).is_err());
        assert!(parse(&["--port"]).is_err());
        assert!(parse(&["--port", "abc"]).is_err());
        assert!(parse(&["--port", "70000"]).is_err());
        assert!(parse(&["--data-dir", ""]).is_err());
    }

    #[test]
    fn help_and_version_flags() {
        assert!(parse(&["--help"]).unwrap().help);
        assert!(parse(&["-V"]).unwrap().version);
        assert!(help_text().contains("--data-dir"));
        assert!(help_text().contains("--no-auth"));
    }
}
