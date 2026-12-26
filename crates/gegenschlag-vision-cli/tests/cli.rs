use serde_json::Value;
use std::path::PathBuf;
use std::process::Command;

fn bin() -> &'static str {
    env!("CARGO_BIN_EXE_gegenschlag-vision")
}

fn fixture(rel: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    root.join(rel).to_string_lossy().into_owned()
}

fn run(args: &[&str]) -> Value {
    let output = Command::new(bin())
        .args(args)
        .output()
        .expect("run gegenschlag-vision");
    assert!(
        output.status.success(),
        "command failed: {:?}\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("valid JSON output")
}

#[test]
fn killfeed_synthetic_tokens_fixture_extracts_and_resolves_entities() {
    let value = run(&[
        "segment",
        "--kind",
        "killfeed",
        "--ocr",
        fixture("fixtures/vision/tokens/killfeed_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--compact",
    ]);
    let rows = value["killfeed"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{value:#}");
    assert_eq!(rows[0]["killerText"], "alpha_one");
    assert_eq!(rows[0]["assistsText"], serde_json::json!(["bravo_two"]));
    assert_eq!(rows[0]["victimText"], "charlie_3");
    assert_eq!(rows[0]["weaponCanonical"], "ak47");
    assert_eq!(rows[0]["markers"]["headshot"], true);
    assert_eq!(rows[0]["killerIdentity"]["status"], "resolved");
    assert_eq!(rows[0]["killerIdentity"]["key"], "76561198000000101");
    assert_eq!(rows[0]["victimIdentity"]["key"], "76561198000000103");

    // Merged single-token row is split through roster mention matching.
    assert_eq!(rows[1]["killerText"], "delta_4");
    assert_eq!(rows[1]["victimText"], "echo_five");
    assert_eq!(rows[1]["killerIdentity"]["key"], "76561198000000104");

    // Weapon-gap row + second observation shape.
    assert_eq!(rows[2]["killerText"], "foxtrot_six");
    assert_eq!(rows[2]["victimText"], "alpha_one");
    assert_eq!(rows[2]["weaponCanonical"], "usp_s");
    let observations = value["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 3);
    assert_eq!(
        observations[0]["killfeedKill"]["killerIdentityKey"],
        "76561198000000101"
    );
    assert_eq!(observations[0]["killfeedKill"]["assists"][0], "bravo_two");
    assert_eq!(
        observations[1]["killfeedKill"]["victimIdentityKey"],
        "76561198000000105"
    );
    // Low-confidence noise token was filtered.
    assert!(!value["killfeed"]["rows"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["rawText"]
            .as_str()
            .map(|t| t.contains("noise"))
            .unwrap_or(false)));
}

#[test]
fn scoreboard_synthetic_tokens_fixture_parses_full_table() {
    let value = run(&[
        "segment",
        "--kind",
        "scoreboard",
        "--ocr",
        fixture("fixtures/vision/tokens/scoreboard_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/scoreboard_roster.json").as_str(),
        "--compact",
    ]);
    let sb = &value["scoreboard"];
    assert_eq!(sb["detection"]["detected"], true);
    assert_eq!(sb["header"]["mode"], "Competitive");
    assert_eq!(sb["header"]["map"], "Dust II");
    assert_eq!(sb["header"]["timer"], "13:04");
    assert_eq!(sb["header"]["lossBonus"], "Loss Bonus");
    assert_eq!(
        sb["header"]["halfWins"]["labels"],
        serde_json::json!(["1st", "2nd"])
    );
    assert_eq!(sb["header"]["halfWins"]["top"], serde_json::json!([3, 0]));
    assert_eq!(
        sb["header"]["halfWins"]["bottom"],
        serde_json::json!([2, 1])
    );
    let teams = sb["teams"].as_array().unwrap();
    assert_eq!(teams.len(), 2);
    assert_eq!(teams[0]["side"], "CT");
    assert_eq!(teams[0]["name"], "team_ALPHA");
    assert_eq!(teams[0]["score"], 3);
    assert_eq!(teams[0]["alive"], 4);
    assert_eq!(teams[0]["players"].as_array().unwrap().len(), 5);
    assert_eq!(teams[1]["side"], "T");
    assert_eq!(teams[1]["name"], "team_BETA");
    // Big bottom score token omitted -> recovered from half wins [2, 1].
    assert_eq!(teams[1]["score"], 3);
    assert!(teams[1]["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|w| w.as_str().unwrap().contains("derived from round-history")));
    assert!(sb["assumptions"]
        .as_array()
        .unwrap()
        .iter()
        .any(|a| a.as_str().unwrap().contains("top block=CT")));
    let p = &teams[0]["players"][0];
    assert_eq!(p["nameText"], "alpha_one");
    assert_eq!(p["identity"]["key"], "76561198000000201");
    assert_eq!(p["money"], 2500);
    assert_eq!(p["kills"], 10);
    assert_eq!(p["deaths"], 6);
    assert_eq!(p["assists"], 3);
    assert_eq!(p["hsPercent"].as_f64(), Some(60.0));
    assert_eq!(p["damage"], 858);
    let bottom_last = &teams[1]["players"][4];
    assert_eq!(bottom_last["nameText"], "juliet_ten");
    assert_eq!(bottom_last["money"], 4300);
    assert_eq!(bottom_last["damage"], 332);
    let observations = value["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 10);
    assert_eq!(
        observations[0]["scoreboardRow"]["steamidOrName"],
        "76561198000000201"
    );
    assert_eq!(observations[0]["scoreboardRow"]["side"], "CT");
    assert_eq!(
        observations[0]["scoreboardRow"]["hsPercent"].as_f64(),
        Some(60.0)
    );
}

#[test]
fn roi_profile_scales_and_identity_cli_cases() {
    let r768 = run(&["roi", "--width", "1366", "--height", "768", "--compact"]);
    let r1080 = run(&["roi", "--width", "1920", "--height", "1080", "--compact"]);
    let r1440 = run(&["roi", "--width", "2560", "--height", "1440", "--compact"]);
    assert_eq!(r768["killfeed"]["x"], 930);
    assert_eq!(r768["killfeed"]["y"], 40);
    assert_eq!(r768["killfeed"]["w"], 436);
    assert_eq!(r768["killfeed"]["h"], 195);
    assert_eq!(r768["scoreboard"]["x"], 220);
    assert_eq!(r768["scoreboard"]["y"], 185);
    assert_eq!(r768["scoreboard"]["w"], 930);
    assert_eq!(r768["scoreboard"]["h"], 390);
    // Rectangles scale proportionally within 1px rounding.
    for key in ["killfeed", "scoreboard"] {
        for (r, w, h) in [(&r1080, 1920.0, 1080.0), (&r1440, 2560.0, 1440.0)] {
            for field in ["x", "y", "w", "h"] {
                let norm768 = r768[key][field].as_f64().unwrap();
                let expect = norm768
                    * if field == "x" || field == "w" {
                        w / 1366.0
                    } else {
                        h / 768.0
                    };
                let got = r[key][field].as_f64().unwrap();
                assert!(
                    (got - expect).abs() <= 2.0,
                    "{key}.{field}: {got} vs {expect}"
                );
            }
        }
    }
    let example = run(&[
        "identity",
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--text",
        "a1pha_0ne",
        "--side",
        "CT",
        "--compact",
    ]);
    assert_eq!(example["status"], "resolved");
    assert_eq!(example["key"], "76561198000000101");
    assert_eq!(example["tier"], "confusable");
    let assisted = run(&[
        "identity",
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--text",
        "alpha_one + bravo_two",
        "--compact",
    ]);
    assert_eq!(assisted["kind"], "assisted-split");
    assert_eq!(
        assisted["names"],
        serde_json::json!(["alpha_one", "bravo_two"])
    );
}

#[test]
fn weighted_and_unknown_killfeed_notes_placeholder_manifest() {
    let check = run(&[
        "icon-check",
        "--manifest",
        fixture("fixtures/vision/icons/synthetic/manifest.json").as_str(),
        "--compact",
    ]);
    assert_eq!(check["valid"], true);
    assert_eq!(check["templates"], 2);
    assert_eq!(check["weapons"], serde_json::json!(["ak47", "knife"]));
}

#[test]
fn killfeed_resolution_and_non_16x9_scaled_fixtures() {
    let scaled = run(&[
        "segment",
        "--kind",
        "killfeed",
        "--ocr",
        fixture("fixtures/vision/tokens/killfeed_1080p_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--compact",
    ]);
    let rows = scaled["killfeed"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{scaled:#}");
    assert_eq!(rows[0]["killerText"], "alpha_one");
    assert_eq!(rows[0]["assistsText"], serde_json::json!(["bravo_two"]));
    assert_eq!(rows[0]["victimText"], "charlie_3");
    assert_eq!(rows[0]["weaponCanonical"], "ak47");
    assert_eq!(rows[0]["killerIdentity"]["key"], "76561198000000101");
    assert_eq!(rows[2]["killerText"], "foxtrot_six");
    assert_eq!(rows[2]["victimText"], "alpha_one");
    assert_eq!(rows[2]["weaponCanonical"], "usp_s");

    // 4:3 / 75% UI-scale synthetic fixture needs the calibrated non-16:9 profile.
    let custom = run(&[
        "segment",
        "--kind",
        "killfeed",
        "--ocr",
        fixture("fixtures/vision/tokens/killfeed_4x3_ui_tokens.json").as_str(),
        "--layout",
        fixture("fixtures/vision/layout_1024x768_4x3.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--compact",
    ]);
    assert_eq!(custom["layoutProfile"], "synthetic-4x3-ui75-v1");
    let rows = custom["killfeed"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 3, "{custom:#}");
    assert_eq!(rows[0]["killerText"], "alpha_one");
    assert_eq!(rows[0]["assistsText"], serde_json::json!(["bravo_two"]));
    assert_eq!(rows[1]["killerText"], "delta_4");
    assert_eq!(rows[1]["victimText"], "echo_five");
    assert_eq!(rows[2]["killerText"], "foxtrot_six");
    assert_eq!(rows[2]["victimText"], "alpha_one");

    // Default 16:9 profile is not valid for this layout; it must not claim the
    // same rows/identities silently.
    let default = run(&[
        "segment",
        "--kind",
        "killfeed",
        "--ocr",
        fixture("fixtures/vision/tokens/killfeed_4x3_ui_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--compact",
    ]);
    assert_ne!(
        default["killfeed"]["rows"], custom["killfeed"]["rows"],
        "default 16:9 profile should not silently match custom 4:3 UI tokens"
    );
}

#[test]
fn killfeed_weapon_aliases_and_markers_fixture() {
    let value = run(&[
        "segment",
        "--kind",
        "killfeed",
        "--ocr",
        fixture("fixtures/vision/tokens/killfeed_markers_weapons_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/roster.json").as_str(),
        "--compact",
    ]);
    let rows = value["killfeed"]["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{value:#}");
    assert_eq!(rows[0]["killerText"], "alpha_one");
    assert_eq!(rows[0]["victimText"], "bravo_two");
    assert_eq!(rows[0]["weaponCanonical"], "deagle");
    assert_eq!(rows[0]["markers"]["headshot"], true);
    assert_eq!(rows[0]["markers"]["penetration"], true);
    assert_eq!(rows[1]["killerText"], "charlie_3");
    assert_eq!(rows[1]["victimText"], "delta_4");
    assert_eq!(rows[1]["weaponCanonical"], "p2000");
    assert_eq!(rows[1]["markers"]["penetration"], true);
    assert_eq!(rows[1]["markers"]["blinded"], true);
}

#[test]
fn scoreboard_1440p_equipment_and_ocr_variants_fixture() {
    let value = run(&[
        "segment",
        "--kind",
        "scoreboard",
        "--ocr",
        fixture("fixtures/vision/tokens/scoreboard_1440p_equip_tokens.json").as_str(),
        "--roster",
        fixture("fixtures/vision/tokens/scoreboard_roster.json").as_str(),
        "--compact",
    ]);
    let sb = &value["scoreboard"];
    assert_eq!(sb["frameWidth"], 2560);
    assert_eq!(sb["frameHeight"], 1440);
    assert_eq!(sb["detection"]["detected"], true);
    assert!(
        sb["columns"]["equipment"].is_number(),
        "{:#}",
        sb["columns"]
    );
    let teams = sb["teams"].as_array().unwrap();
    assert_eq!(teams.len(), 2);
    let rows: Vec<&Value> = teams
        .iter()
        .flat_map(|t| t["players"].as_array().unwrap().iter())
        .collect();
    assert_eq!(rows.len(), 10, "{:#}", sb["warnings"]);
    assert_eq!(rows[0]["nameText"], "alpha_one");
    assert_eq!(rows[0]["money"], 2500);
    assert_eq!(rows[0]["kills"], 10);
    assert_eq!(rows[0]["deaths"], 6);
    assert_eq!(rows[0]["assists"], 3);
    assert_eq!(rows[0]["hsPercent"].as_f64(), Some(60.0));
    assert_eq!(rows[0]["damage"], 858);
    assert_eq!(rows[0]["equipmentValue"], 4250);
    assert_eq!(rows[0]["fieldsFound"], 8);
    assert_eq!(rows[0]["identity"]["key"], "76561198000000201");
    assert_eq!(rows[1]["money"], 2050);
    assert_eq!(rows[1]["equipmentValue"], 2100);
    assert_eq!(rows[5]["kills"], 12); // `l2` normalized to 12
    assert_eq!(rows[5]["equipmentValue"], 5150);
    let observations = value["observations"].as_array().unwrap();
    assert_eq!(observations.len(), 10);
    assert_eq!(observations[0]["scoreboardRow"]["equipmentValue"], 4250);
    assert_eq!(
        observations[0]["scoreboardRow"]["steamidOrName"],
        "76561198000000201"
    );
}

#[test]
fn bridge_killfeed_and_scoreboard_match_core_and_economy_schema() {
    use gegenschlag_core::economy_estimation::adapt_vision_batch;
    use gegenschlag_core::vision::{ObservationBatch, VisionValidationLimits};

    for (args, golden_path, request_path, expected_obs) in [
        (
            vec![
                "bridge",
                "--kind",
                "killfeed",
                "--ocr",
                "fixtures/vision/tokens/killfeed_tokens.json",
                "--roster",
                "fixtures/vision/tokens/roster.json",
                "--seq",
                "7",
                "--observed-at-ms",
                "1766658000000",
                "--source",
                "local-ocr",
                "--frame-id",
                "42",
                "--captured-at-ms",
                "1766657999990",
                "--round",
                "5",
                "--moment",
                "freeze_end",
                "--model-version",
                "synthetic-fixture",
            ],
            "fixtures/vision/bridge/killfeed_bridge.json",
            "fixtures/vision/bridge/economy_observe_killfeed.json",
            3usize,
        ),
        (
            vec![
                "bridge",
                "--kind",
                "scoreboard",
                "--ocr",
                "fixtures/vision/tokens/scoreboard_1440p_equip_tokens.json",
                "--roster",
                "fixtures/vision/tokens/scoreboard_roster.json",
                "--seq",
                "8",
                "--observed-at-ms",
                "1766658001000",
                "--source",
                "local-ocr",
                "--frame-id",
                "43",
                "--captured-at-ms",
                "1766658000990",
                "--round",
                "5",
                "--moment",
                "freeze_end",
                "--model-version",
                "synthetic-fixture",
            ],
            "fixtures/vision/bridge/scoreboard_bridge.json",
            "fixtures/vision/bridge/economy_observe_scoreboard.json",
            10usize,
        ),
    ] {
        let mut full_args: Vec<String> = args
            .iter()
            .map(|s| {
                if s.starts_with("fixtures/") {
                    fixture(s)
                } else {
                    s.to_string()
                }
            })
            .collect();
        full_args.push("--compact".to_string());
        let refs: Vec<&str> = full_args.iter().map(String::as_str).collect();
        let bridge = run(&refs);
        assert_eq!(bridge["kind"], "vision-observation-bridge");
        let golden: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture(golden_path)).unwrap()).unwrap();
        assert_eq!(bridge, golden, "bridge output drifted from fixture");
        let request: Value =
            serde_json::from_str(&std::fs::read_to_string(fixture(request_path)).unwrap()).unwrap();
        assert_eq!(bridge["economyObserve"], request);
        assert_eq!(bridge["metadata"]["validation"]["valid"], true);

        let batch: ObservationBatch = serde_json::from_value(bridge["batch"].clone()).unwrap();
        batch.validate(&VisionValidationLimits::default()).unwrap();
        assert_eq!(batch.observations.len(), expected_obs);
        let adapted = adapt_vision_batch(&batch, 5, "freeze_end").unwrap();
        assert_eq!(adapted.observations.len(), expected_obs);
        assert_eq!(adapted.source, gegenschlag_core::provenance::Source::Vision);
        assert_eq!(
            bridge["metadata"]["economyObservationCount"]
                .as_u64()
                .unwrap() as usize,
            expected_obs
        );
        // The bridged request must deserialize as economy.observe params and
        // every nested vision batch must adapt cleanly.
        let vision_batches = bridge["economyObserve"]["visionBatches"]
            .as_array()
            .unwrap();
        assert_eq!(vision_batches.len(), 1);
        assert_eq!(vision_batches[0]["round"], 5);
        assert_eq!(vision_batches[0]["moment"], "freeze_end");
        let nested: ObservationBatch =
            serde_json::from_value(vision_batches[0]["batch"].clone()).unwrap();
        assert_eq!(nested, batch);
    }
}
