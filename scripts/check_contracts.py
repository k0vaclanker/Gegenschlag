#!/usr/bin/env python3
"""Offline owning-repo contract check for Gegenschlag.

Validates contracts/demolab-contract.json against the actual engine source constants,
protocol dispatch/events, docs, protocol fixtures, OBS/OCR pins and Cargo metadata.
Read-only, stdlib only, no network. Runs in Gegenschlag CI and is mirrored by
DemoLab's cross-repo pinned-checkout job.
"""

import hashlib
import json
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
CONTRACT_REL = "contracts/demolab-contract.json"
METHOD_ALLOWLIST_SENTINELS = {"unknown.method", "no.such.method"}


def read(rel):
    return (ROOT / rel).read_text(encoding="utf-8")


def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def strip_test_module(text):
    marker = "\n#[cfg(test)]"
    idx = text.find(marker)
    return text if idx == -1 else text[:idx]


def parse_engine_contract():
    cli = read("crates/gegenschlag-engine/src/cli.rs")
    engine = read("crates/gegenschlag-engine/src/engine.rs")
    protocol = read("crates/gegenschlag-engine/src/protocol.rs")
    rules = read("crates/gegenschlag-core/src/rules.rs")
    config = read("crates/gegenschlag-capture/src/config.rs")
    cargo = read("Cargo.toml")

    version = re.search(r"\[workspace\.package\][\s\S]*?^version\s*=\s*\"([^\"]+)\"", cargo, re.M)
    protocol_version = re.search(r"pub const PROTOCOL_VERSION:\s*\w+\s*=\s*(\d+);", cli)
    engine_name = re.search(r"pub const ENGINE_NAME:\s*&str\s*=\s*\"([^\"]+)\";", cli)
    ruleset = re.search(r"pub const RULESET_VERSION:\s*&str\s*=\s*\"([^\"]+)\";", rules)
    obs_version = re.search(r"pub const EXPECTED_OBS_VERSION:\s*&str\s*=\s*\"([^\"]+)\";", config)
    obs_ws = re.search(r"pub const EXPECTED_OBS_WEBSOCKET_VERSION:\s*&str\s*=\s*\"([^\"]+)\";", config)
    hello_block = re.search(r"pub fn hello_result\(\) -> Value \{\s*json!\(\{(.*?)\n        \}\)", engine, re.S)
    result = {}
    if version:
        result["version"] = version.group(1)
    if protocol_version:
        result["protocol"] = int(protocol_version.group(1))
    if engine_name:
        result["engine"] = engine_name.group(1)
    if ruleset:
        result["rulesetVersion"] = ruleset.group(1)
    if obs_version and obs_ws:
        result["obs"] = {
            "expectedVersion": obs_version.group(1),
            "expectedWebSocketVersion": obs_ws.group(1),
        }
    if hello_block:
        block = hello_block.group(1)
        features = re.search(r"\"features\":\s*\[([^\]]*)\]", block)
        modes = re.search(r"\"modes\":\s*\[([^\]]*)\]", block)
        if features:
            result["features"] = re.findall(r"\"([^\"]+)\"", features.group(1))
        if modes:
            result["modes"] = re.findall(r"\"([^\"]+)\"", modes.group(1))

    prod_protocol = strip_test_module(protocol)
    methods_block = re.search(
        r"let result: Result<Value, ProtocolError> = match method\.as_str\(\) \{(.*?)\n    \};",
        prod_protocol,
        re.S,
    )
    if methods_block:
        methods = re.findall(r'^\s{8}"([^"]+)"\s*=>', methods_block.group(1), re.M)
        result["methods"] = methods

    events = set()
    for rel in (
        "crates/gegenschlag-engine/src/engine.rs",
        "crates/gegenschlag-engine/src/capture_runtime.rs",
        "crates/gegenschlag-engine/src/protocol.rs",
    ):
        src = strip_test_module(read(rel))
        events.update(re.findall(r'push_event\(\s*"([^"]+)"', src))
        events.update(re.findall(r'(?<!push_)event\(\s*"([^"]+)"', src))
        events.update(re.findall(r'emit_event\(\s*"([^"]+)"', src))
    result["events"] = sorted(events)

    # workspace Cargo metadata
    license_m = re.search(r"\[workspace\.package\][\s\S]*?^license\s*=\s*\"([^\"]+)\"", cargo, re.M)
    repo_m = re.search(r"\[workspace\.package\][\s\S]*?^repository\s*=\s*\"([^\"]+)\"", cargo, re.M)
    if license_m:
        result["license"] = license_m.group(1)
    if repo_m:
        result["repository"] = repo_m.group(1)
    engine_cargo = read("crates/gegenschlag-engine/Cargo.toml")
    if 'name = "gegenschlag-engine"' not in engine_cargo:
        result["engineCargoNameError"] = "crates/gegenschlag-engine/Cargo.toml package name is not gegenschlag-engine"
    return result


def load_fixture_records(rel):
    records = []
    for lineno, line in enumerate(read(rel).splitlines(), 1):
        line = line.strip()
        if not line:
            continue
        try:
            rec = json.loads(line)
        except Exception as exc:
            raise ValueError(f"{rel}:{lineno}: invalid JSON: {exc}") from exc
        if not isinstance(rec, dict):
            raise ValueError(f"{rel}:{lineno}: line must be an object")
        records.append((lineno, rec))
    return records


def check_contract(contract, errors):
    engine = parse_engine_contract()
    for err in [engine.get("engineCargoNameError")]:
        if err:
            errors.append(err)
    for field in (
        "engine",
        "version",
        "protocol",
        "rulesetVersion",
        "license",
        "repository",
        "modes",
        "features",
        "methods",
        "events",
        "obs",
    ):
        if field not in engine:
            errors.append(f"could not parse {field} from Gegenschlag source")
        elif contract.get(field) != engine[field]:
            errors.append(
                f"contract.{field} {json.dumps(contract.get(field))} != source {json.dumps(engine[field])}"
            )

    if contract.get("schema") != 1:
        errors.append("contract.schema must be 1")
    if contract.get("contract") != "demolab-gegenschlag-engine":
        errors.append("contract.contract must be demolab-gegenschlag-engine")
    if engine.get("methods") and len(engine["methods"]) != len(set(engine["methods"])):
        errors.append("duplicate methods in protocol.rs dispatch")

    # Methods must be unique; protocol fixtures must match.
    methods = contract.get("methods") or []
    if not isinstance(methods, list) or len(methods) != len(set(methods)):
        errors.append("contract.methods must be a unique list")
    for required in ["hello", "engine.status", "gsi.configure", "economy.getState", "session.replay", "vision.status", "shutdown"]:
        if required not in methods:
            errors.append(f"contract.methods missing required method {required}")

    # Docs and fixtures.
    docs = contract.get("docs") or []
    if not isinstance(docs, list) or "docs/protocol.md" not in docs or "docs/rules.md" not in docs:
        errors.append("contract.docs must include docs/protocol.md and docs/rules.md")
    protocol_doc = ""
    if (ROOT / "docs/protocol.md").exists():
        protocol_doc = read("docs/protocol.md")
    else:
        errors.append("docs/protocol.md is missing")
    for rel in docs:
        if not (ROOT / rel).is_file():
            errors.append(f"contract.doc missing: {rel}")
    for method in methods:
        if method not in protocol_doc:
            errors.append(f"docs/protocol.md does not mention contract method {method}")
    for event in contract.get("events") or []:
        if event not in protocol_doc:
            errors.append(f"docs/protocol.md does not mention contract event {event}")
    for feature in contract.get("features") or []:
        if feature not in protocol_doc:
            errors.append(f"docs/protocol.md does not mention hello feature {feature}")

    fixture_dir = ROOT / "fixtures/protocol"
    actual_fixtures = sorted(p.name for p in fixture_dir.glob("*.jsonl")) if fixture_dir.is_dir() else []
    if contract.get("protocolFixtures") != actual_fixtures:
        errors.append(
            f"contract.protocolFixtures {json.dumps(contract.get('protocolFixtures'))} != actual {json.dumps(actual_fixtures)}"
        )
    method_set = set(methods)
    event_set = set(contract.get("events") or [])
    feature_set = set(contract.get("features") or [])
    for fixture_name in actual_fixtures:
        rel = f"fixtures/protocol/{fixture_name}"
        try:
            records = load_fixture_records(rel)
        except ValueError as exc:
            errors.append(str(exc))
            continue
        if not records:
            errors.append(f"{rel}: fixture is empty")
        for lineno, rec in records:
            direction = rec.get("dir")
            msg = rec.get("msg")
            if direction not in ("c2s", "s2c") or not isinstance(msg, dict):
                errors.append(f"{rel}:{lineno}: expected dir c2s|s2c and msg object")
                continue
            if direction == "c2s":
                if "id" not in msg or not isinstance(msg.get("method"), str):
                    errors.append(f"{rel}:{lineno}: c2s must have id and method")
                elif msg["method"] not in method_set and msg["method"] not in METHOD_ALLOWLIST_SENTINELS:
                    errors.append(f"{rel}:{lineno}: fixture method {msg['method']} is not in contract.methods")
            else:
                is_event = isinstance(msg.get("event"), str)
                is_response = "id" in msg and isinstance(msg.get("ok"), bool)
                if not is_event and not is_response:
                    errors.append(f"{rel}:{lineno}: s2c must be response or event")
                if is_event and msg["event"] not in event_set:
                    errors.append(f"{rel}:{lineno}: fixture event {msg['event']} is not in contract.events")
                if is_response and isinstance(msg.get("result"), dict):
                    result = msg["result"]
                    if "engine" in result and result["engine"] != contract.get("engine"):
                        errors.append(f"{rel}:{lineno}: hello engine mismatch")
                    if "engineVersion" in result and result["engineVersion"] != contract.get("version"):
                        errors.append(f"{rel}:{lineno}: hello engineVersion mismatch")
                    if "protocol" in result and result["protocol"] != contract.get("protocol"):
                        errors.append(f"{rel}:{lineno}: hello protocol mismatch")
                    if "rulesetVersion" in result and result["rulesetVersion"] != contract.get("rulesetVersion"):
                        errors.append(f"{rel}:{lineno}: hello rulesetVersion mismatch")
                    if isinstance(result.get("features"), list):
                        for feature in result["features"]:
                            if feature not in feature_set:
                                errors.append(f"{rel}:{lineno}: fixture hello feature {feature} not in contract.features")

    # OBS docs.
    obs = contract.get("obs") or {}
    obs_doc = read("docs/obs-capture.md") if (ROOT / "docs/obs-capture.md").is_file() else ""
    for key in ("expectedVersion", "expectedWebSocketVersion"):
        val = obs.get(key)
        if not isinstance(val, str) or not val:
            errors.append(f"contract.obs.{key} must be a non-empty string")
        elif val not in obs_doc:
            errors.append(f"docs/obs-capture.md does not mention contract.obs.{key} {val}")

    # OCR model pins consistency + committed fixtures.
    ocr = contract.get("ocr") or {}
    model_pins_rel = ocr.get("modelPinsFile", "scripts/ocr/MODEL_PINS.json")
    if model_pins_rel != "scripts/ocr/MODEL_PINS.json":
        errors.append("contract.ocr.modelPinsFile must be scripts/ocr/MODEL_PINS.json")
    model_pins_path = ROOT / model_pins_rel
    if not model_pins_path.is_file():
        errors.append(f"missing OCR model pins: {model_pins_rel}")
    else:
        pins = json.loads(model_pins_path.read_text(encoding="utf-8"))
        if pins.get("schema_version") != 1:
            errors.append("scripts/ocr/MODEL_PINS.json schema_version must be 1")
        if ocr.get("validatedAt") != pins.get("validated_at"):
            errors.append("contract.ocr.validatedAt does not match MODEL_PINS.json")
        if ocr.get("ocrRsCommit") != pins.get("ocr_rs", {}).get("commit"):
            errors.append("contract.ocr.ocrRsCommit does not match MODEL_PINS.json")
        mnn = pins.get("mnn_prebuilt", {})
        expected_mnn = {
            "version": mnn.get("mnn_version"),
            "releaseTag": mnn.get("release_tag"),
            "archive": mnn.get("archive", {}).get("name"),
            "size": mnn.get("archive", {}).get("size"),
            "sha256": mnn.get("archive", {}).get("sha256"),
        }
        if ocr.get("mnn") != expected_mnn:
            errors.append("contract.ocr.mnn does not match MODEL_PINS.json mnn_prebuilt")
        for tier in ("small", "medium"):
            for kind in ("det", "rec", "charset"):
                pin_model = pins.get("models", {}).get(tier, {}).get(kind, {})
                contract_model = (ocr.get("models") or {}).get(tier, {}).get(kind, {})
                expected = {"path": pin_model.get("path"), "size": pin_model.get("size"), "sha256": pin_model.get("sha256")}
                if contract_model != expected:
                    errors.append(f"contract.ocr.models.{tier}.{kind} does not match MODEL_PINS.json")

        # Committed baseline fixtures/reference screenshots hashes.
        fixtures_dir = ROOT / "scripts/ocr/baselines/fixtures"
        for name, meta in (pins.get("baselines", {}).get("fixtures") or {}).items():
            path = fixtures_dir / name
            if not path.is_file():
                errors.append(f"missing OCR baseline fixture: {path.relative_to(ROOT)}")
            elif sha256_file(path) != meta.get("sha256") or path.stat().st_size != meta.get("size"):
                errors.append(f"OCR baseline fixture size/sha256 mismatch: {path.relative_to(ROOT)}")
        for name, meta in (pins.get("reference_screenshots", {}).get("files") or {}).items():
            rel_path = meta.get("path")
            path = ROOT / rel_path if rel_path else None
            if not path or not path.is_file():
                errors.append(f"missing OCR reference screenshot: {rel_path or name}")
            elif sha256_file(path) != meta.get("sha256") or path.stat().st_size != meta.get("size"):
                errors.append(f"OCR reference screenshot size/sha256 mismatch: {rel_path}")
        for key in ("captured_killfeed_fixtures", "captured_scoreboard_fixtures"):
            captured = pins.get(key)
            if not captured:
                continue
            manifest = ROOT / captured.get("manifest", "")
            if not manifest.is_file():
                errors.append(f"missing captured fixture manifest: {captured.get('manifest')}")
                continue
            entries = json.loads(manifest.read_text(encoding="utf-8"))
            if len(entries) != captured.get("count"):
                errors.append(f"{key}: manifest entry count {len(entries)} != {captured.get('count')}")
            for entry in entries:
                fname = entry.get("filename")
                if not fname or not (ROOT / captured.get("dir", "") / fname).is_file():
                    errors.append(f"{key}: missing captured frame {fname}")

    # Release metadata.
    assets = (contract.get("release") or {}).get("assets") or {}
    for platform, name in (("win32-x64", "gegenschlag-engine-windows-x64.zip"), ("linux-x64", "gegenschlag-engine-linux-x64.tar.gz")):
        entry = assets.get(platform) or {}
        if entry.get("name") != name:
            errors.append(f"contract.release.assets.{platform}.name must be {name}")
        if not entry.get("archiveRoot") or not entry.get("binary"):
            errors.append(f"contract.release.assets.{platform} must define archiveRoot and binary")
    if assets.get("win32-x64", {}).get("binary") != "gegenschlag-engine.exe":
        errors.append("contract.release.assets.win32-x64.binary must be gegenschlag-engine.exe")
    if assets.get("linux-x64", {}).get("binary") != "gegenschlag-engine":
        errors.append("contract.release.assets.linux-x64.binary must be gegenschlag-engine")


def self_test():
    base = json.loads((ROOT / CONTRACT_REL).read_text(encoding="utf-8"))
    cases = [
        ("features", lambda c: c["features"].append("bogus-feature")),
        ("protocol", lambda c: c.__setitem__("protocol", 9)),
        ("methods", lambda c: c["methods"].remove("shutdown") or c["methods"].remove("hello")),
        ("events", lambda c: c["events"].remove("economy.snapshot")),
        ("fixtures", lambda c: c["protocolFixtures"].remove("slice1.jsonl")),
        ("obs", lambda c: c["obs"].__setitem__("expectedVersion", "0.0.0")),
        ("ocr", lambda c: c["ocr"]["mnn"].__setitem__("sha256", "0" * 64)),
        ("release", lambda c: c["release"]["assets"]["linux-x64"].__setitem__("binary", "")),
    ]
    for name, mutate in cases:
        candidate = json.loads(json.dumps(base))
        mutate(candidate)
        errors = []
        check_contract(candidate, errors)
        if not errors:
            print(f"self-test failed: mutation {name} was not detected", file=sys.stderr)
            return 1
    print(f"self-test ok ({len(cases)} mutations detected)")
    return 0


def main():
    if "--self-test" in sys.argv[1:]:
        return self_test()
    if "--help" in sys.argv[1:] or "-h" in sys.argv[1:]:
        print("Usage: python3 scripts/check_contracts.py [--self-test]")
        return 0
    if sys.argv[1:]:
        print(f"unknown argument: {sys.argv[1]}", file=sys.stderr)
        return 2
    contract_path = ROOT / CONTRACT_REL
    errors = []
    if not contract_path.is_file():
        print(f"Gegenschlag contract missing: {CONTRACT_REL}", file=sys.stderr)
        return 1
    try:
        contract = json.loads(contract_path.read_text(encoding="utf-8"))
    except Exception as exc:
        print(f"Invalid JSON in {CONTRACT_REL}: {exc}", file=sys.stderr)
        return 1
    check_contract(contract, errors)
    if errors:
        print(f"Gegenschlag contract mismatches ({len(errors)}):", file=sys.stderr)
        for err in errors:
            print(f"- {err}", file=sys.stderr)
        return 1
    print(
        "Gegenschlag contracts OK: protocol %s %s %s, %s features, %s methods, %s events, %s fixtures"
        % (
            contract.get("protocol"),
            contract.get("engine"),
            contract.get("version"),
            len(contract.get("features") or []),
            len(contract.get("methods") or []),
            len(contract.get("events") or []),
            len(contract.get("protocolFixtures") or []),
        )
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
