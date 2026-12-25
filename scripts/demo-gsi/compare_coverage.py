#!/usr/bin/env python3
"""Compare GSI schema/field/value coverage between recorded fixtures and a
reconstructed demo->GSI JSONL stream.

Usage:
  python3 scripts/demo-gsi/compare_coverage.py \
    --recorded-dir fixtures/gsi/recorded-ggsc-testtool \
    --generated eval/demo-gsi/g2-nuke.jsonl \
    [--out eval/demo-gsi/coverage.json]
"""
import argparse
import glob
import json
import os
import re
from collections import Counter, defaultdict

# Collapse dynamic map keys (weapon_0..N, round_wins "1".."N", steamids) so
# schema comparison is meaningful.
WEAPON_KEY = re.compile(r"^(weapon_\d+)$")
DIGITS = re.compile(r"^\d+$")
STEAMID = re.compile(r"^\d{17}$")


def normalize_key(key):
    if WEAPON_KEY.match(key):
        return "weapon_*"
    if DIGITS.match(key):
        return "*"
    if STEAMID.match(key):
        return "<steamid>"
    return key


def walk(value, prefix, paths, types, values):
    if isinstance(value, dict):
        if not value and prefix:
            paths[prefix] += 1
            types[prefix].add("object")
        for k, v in value.items():
            path = f"{prefix}.{normalize_key(k)}" if prefix else normalize_key(k)
            if isinstance(v, (dict, list)):
                if isinstance(v, dict) and not v:
                    paths[path] += 1
                    types[path].add("object")
                walk(v, path, paths, types, values)
            elif isinstance(v, list):
                paths[path] += 1
                types[path].add("array")
                for item in v[:5]:
                    if isinstance(item, (dict, list)):
                        walk(item, path + "[]", paths, types, values)
            else:
                paths[path] += 1
                types[path].add(type(v).__name__)
                if prefix.count(".") <= 2 and path in (
                    "provider.name",
                    "provider.appid",
                    "provider.version",
                    "map.mode",
                    "map.name",
                    "map.phase",
                    "round.phase",
                    "round.win_team",
                    "round.bomb",
                    "player.team",
                    "player.activity",
                    "player.weapons.weapon_*.name",
                    "player.weapons.weapon_*.type",
                    "player.weapons.weapon_*.state",
                ):
                    values[path].add(str(v))
    elif isinstance(value, list):
        paths[prefix] += 1
        types[prefix].add("array")


def load_files(files):
    payloads = []
    for f in files:
        with open(f, "r", encoding="utf-8") as fh:
            for line in fh:
                line = line.strip()
                if line:
                    payloads.append(json.loads(line))
    return payloads


def collect(payloads):
    paths = Counter()
    types = defaultdict(set)
    values = defaultdict(set)
    sections = Counter()
    present = Counter()
    total = len(payloads)
    for p in payloads:
        for k in p:
            sections[k] += 1
        if isinstance(p.get("player"), dict):
            present["hasPlayer"] += 1
            if "weapons" in p["player"]:
                present["hasWeapons"] += 1
            if "state" in p["player"]:
                present["hasState"] += 1
            if "match_stats" in p["player"]:
                present["hasMatchStats"] += 1
            if p["player"].get("steamid") != p.get("provider", {}).get("steamid"):
                present["playerSteamIdDiffersFromProvider"] += 1
        if isinstance(p.get("map"), dict):
            present["hasMap"] += 1
        if isinstance(p.get("round"), dict):
            present["hasRound"] += 1
            if "win_team" in p["round"]:
                present["hasWinTeam"] += 1
            if "bomb" in p["round"]:
                present["hasBomb"] += 1
        if "previously" in p:
            present["hasPreviously"] += 1
            if isinstance(p["previously"], dict):
                for k, v in p["previously"].items():
                    if v is True:
                        present[f"previouslyBool:{k}"] += 1
        if "added" in p:
            present["hasAdded"] += 1
        walk(p, "", paths, types, values)
    return {
        "payloadCount": total,
        "sections": dict(sections),
        "presence": {k: v for k, v in sorted(present.items())},
        "paths": sorted(paths.keys()),
        "pathTypes": {k: sorted(v) for k, v in sorted(types.items())},
        "values": {k: sorted(v) for k, v in sorted(values.items())},
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--recorded-dir", default="fixtures/gsi/recorded-ggsc-testtool")
    ap.add_argument("--recorded", nargs="*", default=[])
    ap.add_argument("--generated", nargs="+", required=True)
    ap.add_argument("--out")
    args = ap.parse_args()

    recorded_files = list(args.recorded)
    if not recorded_files and os.path.isdir(args.recorded_dir):
        for path in sorted(glob.glob(os.path.join(args.recorded_dir, "*.json"))):
            if os.path.basename(path) == "manifest.json":
                continue
            recorded_files.append(path)
    recorded_payloads = [json.load(open(f, "r", encoding="utf-8")) for f in recorded_files]
    generated_payloads = load_files(args.generated)

    rec = collect(recorded_payloads)
    gen = collect(generated_payloads)
    rec_paths = set(rec["paths"])
    gen_paths = set(gen["paths"])
    # Normalize top-level paths for set comparison (weapon_* already normalized).
    report = {
        "recordedFiles": len(recorded_files),
        "recordedPayloads": rec["payloadCount"],
        "generatedFiles": args.generated,
        "generatedPayloads": gen["payloadCount"],
        "sections": {
            "recorded": rec["sections"],
            "generated": gen["sections"],
            "onlyInRecorded": sorted(set(rec["sections"]) - set(gen["sections"])),
            "onlyInGenerated": sorted(set(gen["sections"]) - set(rec["sections"])),
        },
        "presence": {
            "recorded": rec["presence"],
            "generated": gen["presence"],
        },
        "fieldCoverage": {
            "recordedPathCount": len(rec_paths),
            "generatedPathCount": len(gen_paths),
            "commonPathCount": len(rec_paths & gen_paths),
            "onlyInRecorded": sorted(rec_paths - gen_paths),
            "onlyInGenerated": sorted(gen_paths - rec_paths),
            "typeDiffs": {
                p: {"recorded": rec["pathTypes"].get(p, []), "generated": gen["pathTypes"].get(p, [])}
                for p in sorted(rec_paths & gen_paths)
                if rec["pathTypes"].get(p) != gen["pathTypes"].get(p)
            },
        },
        "values": {
            "recorded": rec["values"],
            "generated": gen["values"],
            "valueSetDiffs": {
                k: {
                    "onlyInRecorded": sorted(set(rec["values"].get(k, [])) - set(gen["values"].get(k, []))),
                    "onlyInGenerated": sorted(set(gen["values"].get(k, [])) - set(rec["values"].get(k, []))),
                }
                for k in sorted(set(rec["values"]) | set(gen["values"]))
            },
        },
    }
    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as fh:
            json.dump(report, fh, indent=2)
            fh.write("\n")
    print(
        json.dumps(
            {
                "recordedPayloads": report["recordedPayloads"],
                "generatedPayloads": report["generatedPayloads"],
                "sections": report["sections"],
                "fieldCoverage": {
                    "recordedPathCount": len(rec_paths),
                    "generatedPathCount": len(gen_paths),
                    "commonPathCount": len(rec_paths & gen_paths),
                    "onlyInRecorded": report["fieldCoverage"]["onlyInRecorded"],
                    "onlyInGenerated": report["fieldCoverage"]["onlyInGenerated"],
                    "typeDiffs": report["fieldCoverage"]["typeDiffs"],
                },
                "presence": report["presence"],
            },
            indent=2,
        )
    )


if __name__ == "__main__":
    main()
