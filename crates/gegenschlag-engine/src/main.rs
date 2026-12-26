//! `gegenschlag-engine` binary entry point.

mod capture_runtime;
mod cli;
#[cfg(test)]
mod contract_tests;
mod derive;
mod economy_runtime;
mod enemy_runtime;
mod engine;
mod gsi_runtime;
mod protocol;
mod smoothing_runtime;
mod snapshot;
mod store;

use cli::{parse_args, Cli};
use engine::Engine;
use std::process::ExitCode;

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .try_init();
}

fn selftest() -> Result<(), String> {
    let cfg = gegenschlag_gsi::cfg::GsiCfg::for_gegenschlag(3791).with_token("selftest");
    let text = cfg.render();
    if text.as_bytes().starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Err("cfg contains BOM".to_string());
    }
    if !text.contains("http://127.0.0.1:3791/") {
        return Err("cfg URI not loopback".to_string());
    }
    if text.contains("allplayers_") {
        return Err("cfg default sections not minimal".to_string());
    }
    let token = gegenschlag_gsi::security::generate_token().map_err(|e| e.to_string())?;
    if token.len() != 32 {
        return Err("token generation failed".to_string());
    }
    let hello = Engine::hello_result();
    if hello["protocol"] != 0 || hello["engine"] != "gegenschlag-engine" {
        return Err("hello contract mismatch".to_string());
    }
    let fixture_count = protocol::validate_protocol_fixture()?;
    if fixture_count == 0 {
        return Err("protocol fixture empty".to_string());
    }
    let slice2_count = protocol::validate_protocol_fixture_slice2()?;
    if slice2_count == 0 {
        return Err("slice2 protocol fixture empty".to_string());
    }
    let slice3_count = protocol::validate_protocol_fixture_slice3()?;
    if slice3_count == 0 {
        return Err("slice3 protocol fixture empty".to_string());
    }
    let slice4_count = protocol::validate_protocol_fixture_slice4()?;
    if slice4_count == 0 {
        return Err("slice4 protocol fixture empty".to_string());
    }
    let slice5_count = protocol::validate_protocol_fixture_slice5()?;
    if slice5_count == 0 {
        return Err("slice5 protocol fixture empty".to_string());
    }
    let slice6_count = protocol::validate_protocol_fixture_slice6()?;
    if slice6_count == 0 {
        return Err("slice6 protocol fixture empty".to_string());
    }
    let slice7_count = protocol::validate_protocol_fixture_slice7()?;
    if slice7_count == 0 {
        return Err("slice7 protocol fixture empty".to_string());
    }
    let parity_text = include_str!("../../../fixtures/parity/cs2-2025.12.json");
    let parity = gegenschlag_core::calibration::parse_parity_fixture(parity_text)
        .map_err(|err| format!("parity fixture invalid: {err}"))?;
    let report = gegenschlag_core::calibration::run_parity(
        &parity,
        &gegenschlag_core::calibration::EconomyModel::builtin(),
    )
    .map_err(|err| format!("parity fixture failed: {err}"))?;
    if report.total_checks == 0 {
        return Err("parity fixture has no checks".to_string());
    }
    Ok(())
}

async fn listen_only(mut engine: Engine) -> Result<(), String> {
    eprintln!(
        "listen-only: GSI listener configured on port {} (data dir {})",
        engine.settings.port,
        engine.data_dir.display()
    );
    let mut ticker = tokio::time::interval(Engine::throttle_interval());
    let mut payload_rx = engine
        .take_payload_rx()
        .ok_or_else(|| "payload receiver unavailable".to_string())?;
    loop {
        tokio::select! {
            payload = payload_rx.recv() => {
                match payload {
                    Some(payload) => {
                        engine.process_payload(payload);
                        eprintln!("listen-only: processed GSI payload");
                    }
                    None => break,
                }
            }
            _ = ticker.tick() => {
                engine.tick();
            }
            _ = tokio::signal::ctrl_c() => break,
        }
    }
    engine.shutdown().await;
    Ok(())
}

async fn run(cli: Cli) -> Result<i32, String> {
    if cli.listen_only {
        let engine = Engine::new(cli).await?;
        listen_only(engine).await?;
        return Ok(0);
    }
    let mut engine = Engine::new(cli).await?;
    let code = protocol::run_stdio(&mut engine).await;
    Ok(code)
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = match parse_args(std::env::args_os().skip(1)) {
        Ok(cli) => cli,
        Err(err) => {
            eprintln!("gegenschlag-engine: {err}");
            eprintln!("Try 'gegenschlag-engine --help'.");
            return ExitCode::from(2);
        }
    };
    if cli.help {
        print!("{}", cli::help_text());
        return ExitCode::SUCCESS;
    }
    if cli.version {
        println!("{} {}", cli::ENGINE_NAME, cli::ENGINE_VERSION);
        return ExitCode::SUCCESS;
    }
    init_logging();
    if cli.selftest {
        return match selftest() {
            Ok(()) => {
                println!("selftest ok");
                ExitCode::SUCCESS
            }
            Err(err) => {
                eprintln!("selftest failed: {err}");
                ExitCode::from(1)
            }
        };
    }
    match run(cli).await {
        Ok(code) => ExitCode::from(code as u8),
        Err(err) => {
            eprintln!("gegenschlag-engine: {err}");
            ExitCode::from(1)
        }
    }
}
