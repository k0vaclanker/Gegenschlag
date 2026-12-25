//! Headless OCR-token segmentation/extraction CLI (`gegenschlag-vision`).
//!
//! Pure, local-only and model-free: consumes raw OCR JSON produced by the
//! external validation probe (`scripts/ocr/probe`) or synthetic fixtures and
//! emits structured killfeed/scoreboard extraction with provenance/warnings.
//! No image decoding, OCR/model runtime or network dependencies exist in the
//! default workspace/engine binary.

use gegenschlag_core::identity::{
    IdentityResolution, IdentityResolver, IdentitySide, MAX_CANDIDATES,
};
use gegenschlag_core::vision::icon::{validate_icon_manifest, IconTemplateManifest};
use gegenschlag_core::vision::killfeed::{extract_killfeed, KillfeedConfig};
use gegenschlag_core::vision::layout::RoiProfile;
use gegenschlag_core::vision::ocr::{OcrBbox, OcrToken};
use gegenschlag_core::vision::scoreboard::{extract_scoreboard_with_resolver, ScoreboardConfig};
use serde_json::{json, Value};
use std::env;
use std::fs;
use std::io::{self, Read};

fn usage() -> ! {
    eprintln!(
        "usage: gegenschlag-vision <command> [options]\n\
commands:\n\
  segment --kind killfeed|scoreboard|auto --ocr <path|-> [options]\n\
  identity --roster <path> --text <text> [--side CT|T]\n\
  roi --width N --height N [--layout <profile>]\n\
  icon-check --manifest <path>\n\
segment options:\n\
  --width N --height N            override frame dimensions\n\
  --ocr-offset X,Y                translate OCR boxes (crop-local OCR input)\n\
  --layout <profile>              default|cs2-16x9-normalized-v1 or JSON file\n\
  --roster <path>                 JSON roster/allplayers for identity resolution\n\
  --min-token-conf F --min-row-conf F\n\
  --no-roi-filter                 keep tokens outside the profile ROI (killfeed)\n\
  --pretty | --compact            output formatting (pretty default)\n\
  --output <path>                 write JSON to file instead of stdout"
    );
    std::process::exit(2);
}

#[derive(Default)]
struct Args {
    kind: Option<String>,
    ocr: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    offset: (f32, f32),
    layout: Option<String>,
    roster: Option<String>,
    min_token_conf: Option<f32>,
    min_row_conf: Option<f32>,
    no_roi_filter: bool,
    pretty: bool,
    output: Option<String>,
    text: Option<String>,
    side: Option<String>,
    manifest: Option<String>,
}

fn parse_args(argv: &[String]) -> Args {
    let mut a = Args {
        pretty: true,
        ..Args::default()
    };
    let mut i = 0;
    while i < argv.len() {
        let arg = argv[i].as_str();
        let next = |i: usize| -> String {
            argv.get(i + 1).cloned().unwrap_or_else(|| {
                eprintln!("missing value for {arg}");
                usage();
            })
        };
        match arg {
            "--kind" => {
                a.kind = Some(next(i));
                i += 2;
            }
            "--ocr" => {
                a.ocr = Some(next(i));
                i += 2;
            }
            "--width" => {
                a.width = Some(parse_u32(&next(i)));
                i += 2;
            }
            "--height" => {
                a.height = Some(parse_u32(&next(i)));
                i += 2;
            }
            "--ocr-offset" => {
                let v = next(i);
                let parts: Vec<&str> = v.split(',').collect();
                if parts.len() != 2 {
                    eprintln!("--ocr-offset expects X,Y");
                    usage();
                }
                a.offset = (parse_f32(parts[0]), parse_f32(parts[1]));
                i += 2;
            }
            "--layout" => {
                a.layout = Some(next(i));
                i += 2;
            }
            "--roster" => {
                a.roster = Some(next(i));
                i += 2;
            }
            "--min-token-conf" => {
                a.min_token_conf = Some(parse_f32(&next(i)));
                i += 2;
            }
            "--min-row-conf" => {
                a.min_row_conf = Some(parse_f32(&next(i)));
                i += 2;
            }
            "--no-roi-filter" => {
                a.no_roi_filter = true;
                i += 1;
            }
            "--pretty" => {
                a.pretty = true;
                i += 1;
            }
            "--compact" => {
                a.pretty = false;
                i += 1;
            }
            "--output" => {
                a.output = Some(next(i));
                i += 2;
            }
            "--text" => {
                a.text = Some(next(i));
                i += 2;
            }
            "--side" => {
                a.side = Some(next(i));
                i += 2;
            }
            "--manifest" => {
                a.manifest = Some(next(i));
                i += 2;
            }
            "--help" | "-h" => usage(),
            other => {
                eprintln!("unknown option: {other}");
                usage();
            }
        }
    }
    a
}

fn parse_u32(s: &str) -> u32 {
    s.parse().unwrap_or_else(|_| {
        eprintln!("invalid integer: {s}");
        usage();
    })
}

fn parse_f32(s: &str) -> f32 {
    s.parse().unwrap_or_else(|_| {
        eprintln!("invalid number: {s}");
        usage();
    })
}

struct OcrInput {
    tokens: Vec<OcrToken>,
    frame_width: u32,
    frame_height: u32,
    source: String,
}

fn read_text(path: &str) -> Result<String, String> {
    if path == "-" {
        let mut s = String::new();
        io::stdin()
            .read_to_string(&mut s)
            .map_err(|e| format!("stdin read failed: {e}"))?;
        Ok(s)
    } else {
        fs::read_to_string(path).map_err(|e| format!("failed to read {path}: {e}"))
    }
}

fn parse_ocr_json(text: &str, offset: (f32, f32)) -> Result<OcrInput, String> {
    let value: Value = serde_json::from_str(text).map_err(|e| format!("invalid OCR JSON: {e}"))?;
    let results = if let Some(arr) = value.as_array() {
        arr.as_slice()
    } else if let Some(arr) = value.get("results").and_then(Value::as_array) {
        arr.as_slice()
    } else if let Some(arr) = value.get("tokens").and_then(Value::as_array) {
        arr.as_slice()
    } else if let Some(obj) = value.get("observations").and_then(Value::as_array) {
        obj.as_slice()
    } else {
        return Err("OCR JSON must have `results` array (probe output) or be an array".to_string());
    };
    let mut tokens = Vec::new();
    for (idx, item) in results.iter().enumerate() {
        let text = item
            .get("text")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("result[{idx}] missing text"))?
            .to_string();
        let confidence = item
            .get("confidence")
            .or_else(|| item.get("score"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let bbox_val = item
            .get("bbox")
            .or_else(|| item.get("box"))
            .ok_or_else(|| format!("result[{idx}] missing bbox"))?;
        let bbox = if let Some(obj) = bbox_val.as_object() {
            let x = obj.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let y = obj.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32;
            let w = obj
                .get("w")
                .or_else(|| obj.get("width"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let h = obj
                .get("h")
                .or_else(|| obj.get("height"))
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            OcrBbox::new(x + offset.0, y + offset.1, w, h)
        } else if let Some(arr) = bbox_val.as_array() {
            if arr.len() == 4 {
                OcrBbox::new(
                    arr[0].as_f64().unwrap_or(0.0) as f32 + offset.0,
                    arr[1].as_f64().unwrap_or(0.0) as f32 + offset.1,
                    arr[2].as_f64().unwrap_or(0.0) as f32,
                    arr[3].as_f64().unwrap_or(0.0) as f32,
                )
            } else {
                return Err(format!("result[{idx}] bbox array must be [x,y,w,h]"));
            }
        } else {
            return Err(format!("result[{idx}] bbox must be object/array"));
        };
        if !confidence.is_finite() || confidence < 0.0 || confidence > 1.0001 {
            return Err(format!(
                "result[{idx}] confidence out of range: {confidence}"
            ));
        }
        tokens.push(OcrToken::new(text, confidence.clamp(0.0, 1.0), bbox));
    }
    // Metadata may be at top-level or nested under `image`/`frame`.
    let get_u32 = |names: &[&str]| -> Option<u32> {
        for container in [
            &value,
            value.get("image").unwrap_or(&Value::Null),
            value.get("frame").unwrap_or(&Value::Null),
        ] {
            for name in names {
                if let Some(n) = container.get(*name).and_then(Value::as_u64) {
                    return Some(n as u32);
                }
            }
        }
        None
    };
    let frame_width = get_u32(&[
        "frame_width",
        "frameWidth",
        "image_width",
        "imageWidth",
        "width",
    ])
    .unwrap_or(0);
    let frame_height = get_u32(&[
        "frame_height",
        "frameHeight",
        "image_height",
        "imageHeight",
        "height",
    ])
    .unwrap_or(0);
    let source = value
        .get("source")
        .and_then(Value::as_str)
        .unwrap_or("ocr-json")
        .to_string();
    Ok(OcrInput {
        tokens,
        frame_width,
        frame_height,
        source,
    })
}

fn parse_side(raw: &str) -> Option<IdentitySide> {
    match raw.trim().to_ascii_uppercase().as_str() {
        "CT" | "COUNTER-TERRORIST" | "COUNTERTERRORIST" | "COUNTER_TERRORIST" => {
            Some(IdentitySide::CT)
        }
        "T" | "TERRORIST" | "TERRORISTS" => Some(IdentitySide::T),
        _ => None,
    }
}

fn load_roster(path: &str) -> Result<IdentityResolver, String> {
    let text = read_text(path)?;
    let value: Value =
        serde_json::from_str(&text).map_err(|e| format!("invalid roster JSON: {e}"))?;
    let mut resolver = IdentityResolver::new();
    let add_entry = |resolver: &mut IdentityResolver,
                     key: &str,
                     name: &str,
                     side: Option<IdentitySide>,
                     aliases: &[String]| {
        if name.trim().is_empty() {
            return;
        }
        let mut profile = if key.trim().is_empty() {
            gegenschlag_core::identity::PlayerProfile::new(name, name)
        } else {
            gegenschlag_core::identity::PlayerProfile::gsi(key, name)
        };
        profile.side_hint = side;
        for alias in aliases {
            profile.add_alias(alias);
        }
        resolver.add_profile(profile);
    };
    if let Some(arr) = value.as_array() {
        for item in arr {
            let key = item
                .get("steamId")
                .or_else(|| item.get("steam_id"))
                .or_else(|| item.get("key"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = item
                .get("name")
                .or_else(|| item.get("displayName"))
                .or_else(|| item.get("canonicalName"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let side = item
                .get("side")
                .and_then(Value::as_str)
                .and_then(parse_side);
            let aliases: Vec<String> = item
                .get("aliases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            add_entry(&mut resolver, key, name, side, &aliases);
        }
    } else if let Some(players) = value.get("players").and_then(Value::as_array) {
        for item in players {
            let key = item
                .get("steamId")
                .or_else(|| item.get("steam_id"))
                .or_else(|| item.get("key"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = item
                .get("name")
                .or_else(|| item.get("displayName"))
                .or_else(|| item.get("canonicalName"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let side = item
                .get("side")
                .and_then(Value::as_str)
                .and_then(parse_side);
            let aliases: Vec<String> = item
                .get("aliases")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            add_entry(&mut resolver, key, name, side, &aliases);
        }
    } else if let Some(allplayers) = value.get("allplayers").and_then(Value::as_object) {
        for (steam_id, player) in allplayers {
            let name = player.get("name").and_then(Value::as_str).unwrap_or("");
            let side = player
                .get("team")
                .and_then(Value::as_str)
                .and_then(parse_side);
            add_entry(&mut resolver, steam_id, name, side, &[]);
        }
    } else {
        return Err(
            "roster JSON must be array, `{players:[...]}` or GSI `{allplayers:{...}}`".to_string(),
        );
    }
    if resolver.profiles.is_empty() {
        return Err("roster contained no usable players".to_string());
    }
    Ok(resolver)
}

fn load_profile(layout: Option<&str>) -> Result<RoiProfile, String> {
    match layout {
        None | Some("default") | Some("cs2-16x9-normalized-v1") => Ok(RoiProfile::cs2_default()),
        Some(path) => {
            let text = read_text(path)?;
            let profile: RoiProfile = serde_json::from_str(&text)
                .map_err(|e| format!("invalid layout profile JSON: {e}"))?;
            profile.validate()?;
            Ok(profile)
        }
    }
}

fn frame_dims(input: &OcrInput, args: &Args) -> Result<(u32, u32), String> {
    let width = args.width.unwrap_or(input.frame_width);
    let height = args.height.unwrap_or(input.frame_height);
    if width == 0 || height == 0 {
        return Err(
            "frame width/height must be provided via OCR metadata or --width/--height".to_string(),
        );
    }
    Ok((width, height))
}

fn handle_segment(args: &Args) -> Result<Value, String> {
    let kind = args.kind.as_deref().unwrap_or("auto");
    let ocr_path = args
        .ocr
        .as_deref()
        .ok_or_else(|| "segment requires --ocr <path|->".to_string())?;
    let text = read_text(ocr_path)?;
    let input = parse_ocr_json(&text, args.offset)?;
    let (frame_width, frame_height) = frame_dims(&input, args)?;
    let profile = load_profile(args.layout.as_deref())?;
    let resolver = match args.roster.as_deref() {
        Some(path) => Some(load_roster(path)?),
        None => None,
    };
    let mut out = json!({
        "frameWidth": frame_width,
        "frameHeight": frame_height,
        "layoutProfile": profile.id,
        "source": input.source,
        "inputTokens": input.tokens.len(),
    });
    if kind == "killfeed" || kind == "auto" {
        let mut config = KillfeedConfig::default();
        if let Some(v) = args.min_token_conf {
            config.min_token_confidence = v;
        }
        if let Some(v) = args.min_row_conf {
            config.min_row_confidence = v;
        }
        let roi = profile.killfeed.expanded(1.02);
        let tokens: Vec<OcrToken> = if args.no_roi_filter {
            input.tokens.clone()
        } else {
            let pixel = roi.to_pixels(frame_width, frame_height);
            input
                .tokens
                .iter()
                .filter(|t| pixel.contains(t.bbox.center_x(), t.bbox.center_y()))
                .cloned()
                .collect()
        };
        let extraction = extract_killfeed(
            &tokens,
            frame_width,
            frame_height,
            &config,
            &[],
            resolver.as_ref(),
            Some(&profile),
        );
        let observations = extraction.to_observations();
        out["killfeed"] = serde_json::to_value(&extraction).map_err(|e| e.to_string())?;
        out["observations"] = serde_json::to_value(&observations).map_err(|e| e.to_string())?;
        out["killfeedTokens"] = json!(tokens.len());
    }
    if kind == "scoreboard" || kind == "auto" {
        let mut config = ScoreboardConfig::default();
        if let Some(v) = args.min_token_conf {
            config.min_token_confidence = v;
        }
        let _ = args.min_row_conf;
        let extraction = extract_scoreboard_with_resolver(
            &input.tokens,
            frame_width,
            frame_height,
            &profile,
            &config,
            resolver.as_ref(),
        );
        let observations = extraction.to_observations();
        out["scoreboard"] = serde_json::to_value(&extraction).map_err(|e| e.to_string())?;
        if kind == "scoreboard" {
            out["observations"] = serde_json::to_value(&observations).map_err(|e| e.to_string())?;
        }
    }
    Ok(out)
}

fn handle_identity(args: &Args) -> Result<Value, String> {
    let roster = args
        .roster
        .as_deref()
        .ok_or_else(|| "identity requires --roster <path>".to_string())?;
    let text = args
        .text
        .as_deref()
        .ok_or_else(|| "identity requires --text <text>".to_string())?;
    let resolver = load_roster(roster)?;
    let side = args.side.as_deref().and_then(parse_side);
    if text.contains('+') {
        let names = gegenschlag_core::identity::split_assisted_names(text);
        let resolutions: Vec<IdentityResolution> = names
            .iter()
            .map(|name| resolver.resolve_with_tag_fallback(name, side))
            .collect();
        return Ok(json!({
            "kind": "assisted-split",
            "text": text,
            "names": names,
            "resolutions": resolutions,
        }));
    }
    let resolution = resolver.resolve_with_tag_fallback(text, side);
    let mut value = serde_json::to_value(&resolution).map_err(|e| e.to_string())?;
    value["maxCandidates"] = json!(MAX_CANDIDATES);
    Ok(value)
}

fn handle_roi(args: &Args) -> Result<Value, String> {
    let width = args
        .width
        .ok_or_else(|| "roi requires --width".to_string())?;
    let height = args
        .height
        .ok_or_else(|| "roi requires --height".to_string())?;
    if width == 0 || height == 0 {
        return Err("roi width/height must be positive".to_string());
    }
    let profile = load_profile(args.layout.as_deref())?;
    let killfeed = profile.killfeed.to_pixels(width, height);
    let scoreboard = profile.scoreboard.to_pixels(width, height);
    Ok(json!({
        "layoutProfile": profile.id,
        "frameWidth": width,
        "frameHeight": height,
        "killfeed": {"x": killfeed.x, "y": killfeed.y, "w": killfeed.w, "h": killfeed.h},
        "scoreboard": {"x": scoreboard.x, "y": scoreboard.y, "w": scoreboard.w, "h": scoreboard.h},
        "normalized": {
            "killfeed": profile.killfeed,
            "scoreboard": profile.scoreboard
        }
    }))
}

fn handle_icon_check(args: &Args) -> Result<Value, String> {
    let path = args
        .manifest
        .as_deref()
        .ok_or_else(|| "icon-check requires --manifest <path>".to_string())?;
    let text = read_text(path)?;
    let manifest: IconTemplateManifest =
        serde_json::from_str(&text).map_err(|e| format!("invalid icon manifest JSON: {e}"))?;
    validate_icon_manifest(&manifest).map_err(|e| e.to_string())?;
    Ok(json!({
        "format": manifest.format,
        "game": manifest.game,
        "templates": manifest.templates.len(),
        "weapons": manifest.templates.iter().map(|t| t.weapon.clone()).collect::<Vec<_>>(),
        "licenseNote": manifest.license_note,
        "valid": true
    }))
}

fn main() {
    let argv: Vec<String> = env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
    }
    let command = argv[0].clone();
    if matches!(command.as_str(), "--help" | "-h" | "help") {
        usage();
    }
    let args = parse_args(&argv[1..]);
    let result = match command.as_str() {
        "segment" => handle_segment(&args),
        "identity" => handle_identity(&args),
        "roi" => handle_roi(&args),
        "icon-check" => handle_icon_check(&args),
        other => Err(format!("unknown command: {other}")),
    };
    match result {
        Ok(value) => {
            let text = if args.pretty {
                serde_json::to_string_pretty(&value)
            } else {
                serde_json::to_string(&value)
            }
            .expect("serialize JSON");
            if let Some(path) = args.output.as_deref() {
                if let Some(parent) = std::path::Path::new(path).parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if let Err(e) = fs::write(path, format!("{text}\n")) {
                    eprintln!("failed to write {path}: {e}");
                    std::process::exit(1);
                }
            } else {
                println!("{text}");
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(1);
        }
    }
}
