//! Headless local vision runtime CLI (`gegenschlag-vision-runtime`).
//!
//! Model-free build: OCR/models/probe binaries are external and optional,
//! invoked only by explicit `run` calls. `plan` works without any models/probe.

use gegenschlag_core::capture::CaptureTrigger;
use gegenschlag_core::vision::layout::RoiProfile;
use gegenschlag_core::vision::runtime::{FrameSelectionPolicy, VisionRoiMode, VisionRoiTarget};
use gegenschlag_vision_runtime::{
    analyze_fixture_with_external, analyze_session_with_external, plan_fixture_frames,
    plan_session_frames, verify_backend, ModelTier, VisionRunOptions, VisionRuntimeConfig,
};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

fn usage() -> ! {
    eprintln!(
        "usage: gegenschlag-vision-runtime <plan|check|run> [options]\n\
commands:\n\
  plan   select frames and plan ROI/correlation (no probe/models required)\n\
  check  verify configured local probe/models/CLI/roster/layout (sanitized status)\n\
  run    run external ocr-probe + gegeschlag-vision CLI and emit validated batches\n\
common inputs:\n\
  --manifest <fixture_manifest.json>       portable fixture frame manifest\n\
  --data-dir <dir> --session-id <id>       persisted OBS capture session\n\
  --frame-ids 1,2                          select session frame ids\n\
  --frame-keys a,b                         select fixture/session frame keys\n\
  --kind auto|killfeed|scoreboard          ROI mode (default auto)\n\
  --layout <profile.json>                  custom normalized ROI profile\n\
  --max-frames N --min-spacing-ms N --require-within-tolerance\n\
  --triggers timed,manual,transition       selection trigger filter\n\
  --select-kinds killfeed,scoreboard       selection kind-hint filter\n\
run/check local pipeline options:\n\
  --probe-bin <path> --vision-cli-bin <path> --models-dir <dir>\n\
  --tier small|medium                      model tier (default small)\n\
  --model-pins <MODEL_PINS.json>           verify model sizes/SHA-256\n\
  --roster <roster.json>                   conservative identity roster\n\
  --threads N --min-probe-conf F           OCR budgets (defaults 2, 0.15)\n\
  --min-observation-conf F --dedup-window-ms N  observation filter (defaults 0.5, 5000)\n\
run output options:\n\
  --source <label> --round N --moment <label> --include-timings\n\
  --output <report.json> --observe-out <economy_observe.json> [--compact|--pretty]\n\
  --verify-pins                            (check) also hash-verify configured pins"
    );
    std::process::exit(2);
}

#[derive(Default)]
struct Args {
    manifest: Option<String>,
    data_dir: Option<String>,
    session_id: Option<String>,
    frame_ids: Option<Vec<u64>>,
    frame_keys: Option<Vec<String>>,
    kind: Option<String>,
    layout: Option<String>,
    max_frames: Option<usize>,
    min_spacing_ms: Option<u64>,
    require_within_tolerance: bool,
    triggers: Option<Vec<CaptureTrigger>>,
    select_kinds: Option<Vec<VisionRoiTarget>>,
    probe_bin: Option<String>,
    vision_cli_bin: Option<String>,
    models_dir: Option<String>,
    tier: Option<ModelTier>,
    model_pins: Option<String>,
    roster: Option<String>,
    threads: Option<u32>,
    min_probe_conf: Option<f32>,
    min_observation_conf: Option<f32>,
    dedup_window_ms: Option<u64>,
    source: Option<String>,
    round: Option<u32>,
    moment: Option<String>,
    include_timings: bool,
    verify_pins: bool,
    output: Option<String>,
    observe_out: Option<String>,
    pretty: bool,
}

fn next(argv: &[String], i: &mut usize, flag: &str) -> String {
    *i += 1;
    argv.get(*i).cloned().unwrap_or_else(|| {
        eprintln!("missing value for {flag}");
        usage();
    })
}

fn parse_u32(raw: &str, flag: &str) -> u32 {
    raw.parse().unwrap_or_else(|_| {
        eprintln!("invalid integer for {flag}: {raw}");
        usage();
    })
}

fn parse_u64(raw: &str, flag: &str) -> u64 {
    raw.parse().unwrap_or_else(|_| {
        eprintln!("invalid unsigned integer for {flag}: {raw}");
        usage();
    })
}

fn parse_f32(raw: &str, flag: &str) -> f32 {
    raw.parse().unwrap_or_else(|_| {
        eprintln!("invalid number for {flag}: {raw}");
        usage();
    })
}

fn parse_args(argv: &[String]) -> Args {
    let mut args = Args {
        pretty: true,
        ..Default::default()
    };
    let mut i = 0;
    while i < argv.len() {
        let flag = argv[i].as_str();
        match flag {
            "--manifest" => args.manifest = Some(next(argv, &mut i, flag)),
            "--data-dir" => args.data_dir = Some(next(argv, &mut i, flag)),
            "--session-id" => args.session_id = Some(next(argv, &mut i, flag)),
            "--frame-ids" => {
                let raw = next(argv, &mut i, flag);
                let values = raw
                    .split(',')
                    .filter(|s| !s.trim().is_empty())
                    .map(|s| parse_u64(s.trim(), flag))
                    .collect();
                args.frame_ids = Some(values);
            }
            "--frame-keys" => {
                let raw = next(argv, &mut i, flag);
                args.frame_keys = Some(
                    raw.split(',')
                        .filter(|s| !s.trim().is_empty())
                        .map(|s| s.trim().to_string())
                        .collect(),
                );
            }
            "--kind" => args.kind = Some(next(argv, &mut i, flag)),
            "--layout" => args.layout = Some(next(argv, &mut i, flag)),
            "--max-frames" => {
                args.max_frames = Some(parse_u64(&next(argv, &mut i, flag), flag) as usize)
            }
            "--min-spacing-ms" => {
                args.min_spacing_ms = Some(parse_u64(&next(argv, &mut i, flag), flag))
            }
            "--require-within-tolerance" => args.require_within_tolerance = true,
            "--triggers" => {
                let raw = next(argv, &mut i, flag);
                let mut triggers = Vec::new();
                for part in raw.split(',').filter(|s| !s.trim().is_empty()) {
                    let trigger = match part.trim().to_ascii_lowercase().as_str() {
                        "timed" => CaptureTrigger::Timed,
                        "manual" => CaptureTrigger::Manual,
                        "transition" => CaptureTrigger::Transition,
                        other => {
                            eprintln!("unknown trigger: {other}");
                            usage();
                        }
                    };
                    triggers.push(trigger);
                }
                args.triggers = Some(triggers);
            }
            "--select-kinds" => {
                let raw = next(argv, &mut i, flag);
                let mut kinds = Vec::new();
                for part in raw.split(',').filter(|s| !s.trim().is_empty()) {
                    let kind = VisionRoiTarget::parse(part).unwrap_or_else(|| {
                        eprintln!("unknown select kind: {part}");
                        usage();
                    });
                    kinds.push(kind);
                }
                args.select_kinds = Some(kinds);
            }
            "--probe-bin" => args.probe_bin = Some(next(argv, &mut i, flag)),
            "--vision-cli-bin" => args.vision_cli_bin = Some(next(argv, &mut i, flag)),
            "--models-dir" => args.models_dir = Some(next(argv, &mut i, flag)),
            "--tier" => {
                let raw = next(argv, &mut i, flag);
                args.tier = Some(ModelTier::parse(&raw).unwrap_or_else(|| {
                    eprintln!("invalid tier: {raw}");
                    usage();
                }));
            }
            "--model-pins" => args.model_pins = Some(next(argv, &mut i, flag)),
            "--roster" => args.roster = Some(next(argv, &mut i, flag)),
            "--threads" => args.threads = Some(parse_u32(&next(argv, &mut i, flag), flag)),
            "--min-probe-conf" => {
                args.min_probe_conf = Some(parse_f32(&next(argv, &mut i, flag), flag))
            }
            "--min-observation-conf" => {
                args.min_observation_conf = Some(parse_f32(&next(argv, &mut i, flag), flag))
            }
            "--dedup-window-ms" => {
                args.dedup_window_ms = Some(parse_u64(&next(argv, &mut i, flag), flag))
            }
            "--source" => args.source = Some(next(argv, &mut i, flag)),
            "--round" => args.round = Some(parse_u32(&next(argv, &mut i, flag), flag)),
            "--moment" => args.moment = Some(next(argv, &mut i, flag)),
            "--include-timings" => args.include_timings = true,
            "--verify-pins" => args.verify_pins = true,
            "--output" => args.output = Some(next(argv, &mut i, flag)),
            "--observe-out" => args.observe_out = Some(next(argv, &mut i, flag)),
            "--compact" => args.pretty = false,
            "--pretty" => args.pretty = true,
            "--help" | "-h" => usage(),
            other => {
                eprintln!("unknown option: {other}");
                usage();
            }
        }
        i += 1;
    }
    args
}

fn roi_mode(raw: Option<&str>) -> Result<VisionRoiMode, String> {
    match raw {
        None => Ok(VisionRoiMode::Auto),
        Some(value) => {
            VisionRoiMode::parse(value).ok_or_else(|| format!("invalid kind/ROI mode: {value}"))
        }
    }
}

fn selection_policy(args: &Args) -> FrameSelectionPolicy {
    FrameSelectionPolicy {
        triggers: args.triggers.clone().unwrap_or_default(),
        kinds: args.select_kinds.clone().unwrap_or_default(),
        max_frames: args.max_frames,
        min_capture_spacing_ms: args.min_spacing_ms.unwrap_or(0),
        require_within_tolerance: args.require_within_tolerance,
        ..FrameSelectionPolicy::default()
    }
}

fn build_config(args: &Args, enabled: bool) -> Result<VisionRuntimeConfig, String> {
    let mut config = VisionRuntimeConfig {
        enabled,
        probe_executable: args.probe_bin.as_ref().map(PathBuf::from),
        vision_cli_executable: args.vision_cli_bin.as_ref().map(PathBuf::from),
        models_dir: args.models_dir.as_ref().map(PathBuf::from),
        model_tier: args.tier.unwrap_or(ModelTier::Small),
        model_pins_path: args.model_pins.as_ref().map(PathBuf::from),
        layout_profile_path: args.layout.as_ref().map(PathBuf::from),
        roster_path: args.roster.as_ref().map(PathBuf::from),
        frame_selection: selection_policy(args),
        ..VisionRuntimeConfig::default()
    };
    if let Some(threads) = args.threads {
        config.threads = threads;
    }
    if let Some(min_conf) = args.min_probe_conf {
        config.min_probe_confidence = min_conf;
    }
    if let Some(min_conf) = args.min_observation_conf {
        config.filters.min_confidence = min_conf;
    }
    if let Some(window) = args.dedup_window_ms {
        config.filters.dedup_window_ms = window;
    }
    config.validate().map_err(|err| err.to_string())?;
    Ok(config)
}

fn load_layout_arg(args: &Args) -> Result<RoiProfile, String> {
    match &args.layout {
        None => Ok(RoiProfile::cs2_default()),
        Some(path) => {
            let text = fs::read_to_string(path)
                .map_err(|_| "layout profile file could not be read".to_string())?;
            let profile: RoiProfile = serde_json::from_str(&text)
                .map_err(|err| format!("invalid layout profile JSON: {err}"))?;
            profile.validate()?;
            Ok(profile)
        }
    }
}

fn options_from_args(args: &Args) -> Result<VisionRunOptions, String> {
    Ok(VisionRunOptions {
        kind: roi_mode(args.kind.as_deref())?,
        round: args.round,
        moment: args.moment.clone(),
        min_observation_confidence: args.min_observation_conf,
        dedup_window_ms: args.dedup_window_ms,
        max_frames: args.max_frames,
        source: args
            .source
            .clone()
            .unwrap_or_else(|| "local-ocr".to_string()),
        include_timings: args.include_timings,
        frame_keys: args.frame_keys.clone(),
    })
}

fn require_session_inputs(args: &Args) -> Result<(PathBuf, String), String> {
    let data_dir = args
        .data_dir
        .as_ref()
        .ok_or_else(|| "--data-dir is required with --session-id".to_string())?;
    let session_id = args
        .session_id
        .as_ref()
        .ok_or_else(|| "--session-id is required with --data-dir".to_string())?;
    Ok((PathBuf::from(data_dir), session_id.clone()))
}

fn handle_plan(args: &Args) -> Result<Value, String> {
    let layout = load_layout_arg(args)?;
    let policy = selection_policy(args);
    let options = options_from_args(args)?;
    let report = match (&args.manifest, &args.data_dir, &args.session_id) {
        (Some(manifest), None, None) => {
            plan_fixture_frames(Path::new(manifest), &layout, &policy, &options)
        }
        (None, Some(_), Some(_)) => {
            let (data_dir, session_id) = require_session_inputs(args)?;
            plan_session_frames(
                &data_dir,
                &session_id,
                args.frame_ids.as_deref(),
                &layout,
                &policy,
                &options,
            )
        }
        _ => return Err(
            "provide either --manifest <fixture_manifest.json> or both --data-dir and --session-id"
                .to_string(),
        ),
    }
    .map_err(|err| format!("error[{}]: {err}", err.code()))?;
    serde_json::to_value(report).map_err(|err| err.to_string())
}

fn handle_check(args: &Args) -> Result<Value, String> {
    let config = build_config(args, true)?;
    if args.verify_pins {
        let status =
            verify_backend(&config).map_err(|err| format!("error[{}]: {err}", err.code()))?;
        return serde_json::to_value(status).map_err(|err| err.to_string());
    }
    let check = gegenschlag_vision_runtime::backend::status_value(&config)
        .map_err(|err| format!("error[{}]: {err}", err.code()))?;
    let status_obj = if check.get("provider") == Some(&json!("stub")) {
        // Disabled never happens here; enabled status is always rich.
        check
    } else {
        let available = check
            .get("available")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !available {
            let warnings = check
                .get("warnings")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_else(|| "required local vision assets are unavailable".to_string());
            return Err(format!("error[VISION_BACKEND_UNAVAILABLE]: {warnings}"));
        }
        check
    };
    Ok(status_obj)
}

fn handle_run(args: &Args) -> Result<Value, String> {
    let config = build_config(args, true)?;
    let options = options_from_args(args)?;
    let report = match (&args.manifest, &args.data_dir, &args.session_id) {
        (Some(manifest), None, None) => {
            analyze_fixture_with_external(&config, Path::new(manifest), &options)
        }
        (None, Some(_), Some(_)) => {
            let (data_dir, session_id) = require_session_inputs(args)?;
            analyze_session_with_external(
                &config,
                &data_dir,
                &session_id,
                args.frame_ids.as_deref(),
                &options,
            )
        }
        _ => return Err(
            "provide either --manifest <fixture_manifest.json> or both --data-dir and --session-id"
                .to_string(),
        ),
    }
    .map_err(|err| format!("error[{}]: {err}", err.code()))?;
    if let Some(path) = &args.observe_out {
        let payload = report.economy_observe_payload();
        let text = serde_json::to_string_pretty(&payload).map_err(|err| err.to_string())?;
        if let Some(parent) = Path::new(path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, format!("{text}\n"))
            .map_err(|_| "failed to write observe payload".to_string())?;
    }
    serde_json::to_value(report).map_err(|err| err.to_string())
}

fn write_output(value: &Value, args: &Args) -> Result<(), String> {
    let text = if args.pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|err| err.to_string())?;
    if let Some(path) = &args.output {
        if let Some(parent) = Path::new(path).parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(path, format!("{text}\n")).map_err(|_| "failed to write output".to_string())
    } else {
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "{text}").map_err(|err| err.to_string())
    }
}

fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    let command = argv[0].as_str();
    if matches!(command, "--help" | "-h" | "help") {
        usage();
    }
    if !matches!(command, "plan" | "check" | "run") {
        eprintln!("unknown command: {command}");
        usage();
    }
    let args = parse_args(&argv[1..]);
    let result = match command {
        "plan" => handle_plan(&args),
        "check" => handle_check(&args),
        "run" => handle_run(&args),
        _ => unreachable!(),
    };
    match result {
        Ok(value) => {
            if let Err(err) = write_output(&value, &args) {
                eprintln!("{err}");
                std::process::exit(1);
            }
        }
        Err(err) => {
            eprintln!("{err}");
            std::process::exit(1);
        }
    }
}
