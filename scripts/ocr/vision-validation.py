#!/usr/bin/env python3
"""Local OCR -> pure segmentation/extraction validation pipeline.

This script drives the external pinned OCR probe (PP-OCRv6 MNN models) over
the committed CS2 vision fixtures, runs the model-free `gegenschlag-vision`
CLI on the raw OCR JSON, compares the structured output against the committed
expected annotations, and (optionally) repeats the run on upscaled frames to
exercise resolution-independent geometry.

It is intentionally NOT part of the default Cargo workspace/CI: model files and
raw probe binaries stay gitignored/local. Default workspace CI only tests the
pure core/CLI separately.

Usage (from repo root after building the probe and CLI):
  cargo build --locked --release -p gegenschlag-vision
  scripts/ocr/vision-validation.py \
      --probe-bin eval/ocr/probe/target/release/ocr-probe \
      --models-dir prior-art/ocr-rs/models \
      --cli-bin target/release/gegenschlag-vision \
      --out-dir eval/vision \
      --frames-dir fixtures/vision/validation/frames \
      --summary-out fixtures/vision/validation/summary.json

Options:
  --tier small|medium       model tier (default small; medium optional)
  --threads N               OCR threads passed to probe (default 2)
  --scales 1920x1080,...    extra upscaled validation variants (use '' to skip)
  --no-extra-scales         only run the native 1366x768 fixtures
  --skip-compare            do not require expected annotations (smoke only)
  --reuse-ocr               reuse existing raw probe JSON in out-dir/ocr when present
                            (skip re-running models; useful for pure-CLI changes)
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import subprocess
import sys
import tempfile
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[2]
SCREENSHOTS = ROOT / "scripts/ocr/baselines/screenshots"
KILLFEED_DIR = SCREENSHOTS / "obs-firefox-cs2"
SCOREBOARD_DIR = SCREENSHOTS / "cs2-video-scoreboards"
VALIDATION_DIR = ROOT / "fixtures/vision/validation"
DEFAULT_MODELS = ROOT / "prior-art/ocr-rs/models"


def run(cmd: list[str], *, capture: bool = False) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, text=True, capture_output=capture)
    if proc.returncode != 0:
        sys.stderr.write(f"command failed ({proc.returncode}): {' '.join(cmd)}\n")
        if capture:
            sys.stderr.write(proc.stdout or "")
            sys.stderr.write(proc.stderr or "")
        raise SystemExit(proc.returncode)
    return proc


def load_json(path: pathlib.Path) -> Any:
    return json.loads(path.read_text())


def sha256_file(path: pathlib.Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def loose_norm(text: str) -> str:
    """OCR-tolerant token comparison helper for report metrics only."""
    out = []
    for ch in (text or "").lower():
        if ch in " _-[]()|.,:;'\"/\\·♥•":
            continue
        if ch == "0":
            ch = "o"
        elif ch in ("1", "l", "i"):
            ch = "1"
        elif ch == "5":
            ch = "s"
        elif ch == "8":
            ch = "b"
        out.append(ch)
    return "".join(out)


class Roster:
    def __init__(self, path: pathlib.Path, skip: bool = False):
        self.by_name: dict[str, str] = {}
        self.names: dict[str, str] = {}
        self.aliases: dict[str, set[str]] = {}
        self.entries = []
        if skip:
            return
        data = load_json(path)
        for entry in data:
            key = entry["steamId"]
            name = entry["name"]
            self.entries.append(entry)
            self.by_name[loose_norm(name)] = key
            self.names[key] = name
            vals = {name, *entry.get("aliases", [])}
            self.aliases[key] = {loose_norm(v) for v in vals}
            for v in vals:
                self.by_name.setdefault(loose_norm(v), key)

    def expected_key(self, name: str) -> str | None:
        name = name.strip()
        if name in self.names:
            return name
        for k, v in self.names.items():
            if v == name:
                return k
        return self.by_name.get(loose_norm(name))

    def text_matches_key(self, text: str | None, key: str | None) -> bool:
        if not text or not key:
            return False
        n = loose_norm(text)
        if not n:
            return False
        if n == loose_norm(self.names.get(key, "")):
            return True
        return n in self.aliases.get(key, set())

    def actual_resolution(self, resolution: dict | None) -> tuple[str | None, str | None]:
        """Return (profile_key, status) from a serialized IdentityResolution."""
        if not resolution:
            return None, "missing"
        status = resolution.get("status")
        if status == "resolved":
            key = resolution.get("key") or resolution.get("steamId")
            return key, status
        return None, status or "unknown"


def probe_ocr(
    probe_bin: pathlib.Path,
    models_dir: pathlib.Path,
    tier: str,
    image: pathlib.Path,
    out_path: pathlib.Path,
    *,
    roi: dict[str, int] | None,
    resize: tuple[int, int] | None,
    threads: int,
    min_conf: float,
    reuse: bool = False,
) -> dict[str, Any]:
    if reuse and out_path.is_file():
        raw = load_json(out_path)
        raw["image"] = image.name
        return raw
    det = models_dir / f"PP-OCRv6_{tier}_det.mnn"
    rec = models_dir / f"PP-OCRv6_{tier}_rec.mnn"
    charset = models_dir / f"ppocr_keys_v6_{tier}.txt"
    for p in (det, rec, charset):
        if not p.is_file():
            raise SystemExit(f"missing OCR model/charset: {p}")
    out_path.parent.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(probe_bin),
        str(det),
        str(rec),
        str(charset),
        str(image),
        "--threads",
        str(threads),
        "--min-conf",
        str(min_conf),
        "--warmup",
        "0",
        "--runs",
        "1",
        "--json-out",
        str(out_path),
    ]
    if roi:
        cmd += ["--roi", f"{roi['x']},{roi['y']},{roi['w']},{roi['h']}"]
    if resize:
        cmd += ["--resize", f"{resize[0]},{resize[1]}"]
    proc = run(cmd, capture=True)
    # Probe writes diagnostics to stdout/stderr only; keep stdout out of JSON.
    _ = proc
    raw = load_json(out_path)
    # Strip absolute local image paths from committed/summary metadata.
    raw["image"] = image.name
    out_path.write_text(json.dumps(raw, indent=2, sort_keys=True) + "\n")
    return raw


def cli_json(cli_bin: pathlib.Path, args: list[str]) -> dict[str, Any]:
    proc = run([str(cli_bin), *args, "--compact"], capture=True)
    return json.loads(proc.stdout)


def roi_for(cli_bin: pathlib.Path, width: int, height: int) -> dict[str, dict[str, int]]:
    return cli_json(cli_bin, ["roi", "--width", str(width), "--height", str(height)])


def run_killfeed_variant(
    *,
    name: str,
    target_size: tuple[int, int] | None,
    source_size: tuple[int, int],
    cli_bin: pathlib.Path,
    probe_bin: pathlib.Path,
    models_dir: pathlib.Path,
    tier: str,
    threads: int,
    min_conf: float,
    roster: pathlib.Path | None,
    out_dir: pathlib.Path,
    reuse: bool = False,
) -> dict[str, dict[str, Any]]:
    manifest = load_json(KILLFEED_DIR / "manifest.json")
    rois = roi_for(cli_bin, *source_size)
    source_roi = rois["killfeed"]
    frame_w, frame_h = target_size or source_size
    results: dict[str, dict[str, Any]] = {}
    for entry in manifest:
        key = entry["key"]
        image = KILLFEED_DIR / entry["filename"]
        raw_path = out_dir / "ocr" / name / "killfeed" / f"{key}.json"
        probe_ocr(
            probe_bin,
            models_dir,
            tier,
            image,
            raw_path,
            roi=source_roi,
            resize=target_size if target_size != source_size else None,
            threads=threads,
            min_conf=min_conf,
            reuse=reuse,
        )
        args = [
            "segment",
            "--kind",
            "killfeed",
            "--ocr",
            str(raw_path),
            "--width",
            str(frame_w),
            "--height",
            str(frame_h),
        ]
        if roster:
            args += ["--roster", str(roster)]
        extraction = cli_json(cli_bin, args)
        frame_out = out_dir / "frames" / name / "killfeed" / f"{key}.json"
        frame_out.parent.mkdir(parents=True, exist_ok=True)
        frame_out.write_text(json.dumps(extraction, indent=2, sort_keys=True) + "\n")
        results[key] = {"image": entry["filename"], "extraction": extraction, "raw_path": str(raw_path)}
    return results


def run_scoreboard_variant(
    *,
    name: str,
    target_size: tuple[int, int] | None,
    source_size: tuple[int, int],
    cli_bin: pathlib.Path,
    probe_bin: pathlib.Path,
    models_dir: pathlib.Path,
    tier: str,
    threads: int,
    min_conf: float,
    roster: pathlib.Path | None,
    out_dir: pathlib.Path,
    reuse: bool = False,
) -> dict[str, dict[str, Any]]:
    manifest = load_json(SCOREBOARD_DIR / "manifest.json")
    rois = roi_for(cli_bin, *source_size)
    source_roi = rois["scoreboard"]
    frame_w, frame_h = target_size or source_size
    results: dict[str, dict[str, Any]] = {}
    for entry in manifest:
        filename = entry["filename"]
        key = pathlib.Path(filename).stem
        image = SCOREBOARD_DIR / filename
        raw_path = out_dir / "ocr" / name / "scoreboard" / f"{key}.json"
        probe_ocr(
            probe_bin,
            models_dir,
            tier,
            image,
            raw_path,
            roi=source_roi,
            resize=target_size if target_size != source_size else None,
            threads=threads,
            min_conf=min_conf,
            reuse=reuse,
        )
        args = [
            "segment",
            "--kind",
            "scoreboard",
            "--ocr",
            str(raw_path),
            "--width",
            str(frame_w),
            "--height",
            str(frame_h),
        ]
        if roster:
            args += ["--roster", str(roster)]
        extraction = cli_json(cli_bin, args)
        frame_out = out_dir / "frames" / name / "scoreboard" / f"{key}.json"
        frame_out.parent.mkdir(parents=True, exist_ok=True)
        frame_out.write_text(json.dumps(extraction, indent=2, sort_keys=True) + "\n")
        results[key] = {"image": filename, "extraction": extraction, "raw_path": str(raw_path)}
    return results


def compare_killfeed(
    results: dict[str, dict[str, Any]],
    expected: dict[str, Any],
    roster: Roster,
) -> dict[str, Any]:
    frames_report = {}
    totals = {
        "expected_rows": 0,
        "actual_rows": 0,
        "aligned_rows": 0,
        "strict_rows": 0,
        "killer_strict": 0,
        "victim_strict": 0,
        "assists_strict": 0,
        "killer_loose_text": 0,
        "victim_loose_text": 0,
        "assists_loose_text": 0,
    }
    failures = []
    for frame in expected["frames"]:
        key = frame["key"]
        exp_rows = frame["rows"]
        exp_keys = []
        for row in exp_rows:
            k = roster.expected_key(row["killer"])
            v = roster.expected_key(row["victim"])
            a = [roster.expected_key(x) for x in row.get("assists", [])]
            if not k or not v or any(x is None for x in a):
                raise SystemExit(f"expected annotation roster mapping failed for {key}: {row}")
            exp_keys.append({"killer": k, "victim": v, "assists": a})
        actual_rows = results.get(key, {}).get("extraction", {}).get("killfeed", {}).get("rows", [])
        row_reports = []
        totals["expected_rows"] += len(exp_rows)
        totals["actual_rows"] += len(actual_rows)
        for idx, exp in enumerate(exp_keys):
            exp_row = exp_rows[idx]
            if idx >= len(actual_rows):
                failures.append(f"{key} row {idx}: missing actual row")
                row_reports.append(
                    {"index": idx, "expected": exp_row, "actual": None, "strict": False}
                )
                continue
            row = actual_rows[idx]
            killer_key, killer_status = roster.actual_resolution(row.get("killerIdentity"))
            victim_key, victim_status = roster.actual_resolution(row.get("victimIdentity"))
            assists_actual = []
            assist_strict = True
            for res in row.get("assistIdentities", []):
                akey, _ = roster.actual_resolution(res)
                assists_actual.append(akey)
            if len(assists_actual) != len(exp["assists"]):
                assist_strict = False
            elif any(x is None for x in assists_actual):
                assist_strict = False
            elif sorted(assists_actual) != sorted(exp["assists"]):
                assist_strict = False
            killer_ok = killer_key == exp["killer"]
            victim_ok = victim_key == exp["victim"]
            strict = killer_ok and victim_ok and assist_strict
            k_loose = roster.text_matches_key(row.get("killerText"), exp["killer"])
            v_loose = roster.text_matches_key(row.get("victimText"), exp["victim"])
            # Assist raw text match is order-sensitive list membership check.
            a_loose = len(row.get("assistsText", [])) == len(exp["assists"])
            if a_loose:
                remaining = list(exp["assists"])
                for txt in row.get("assistsText", []):
                    matched = None
                    for key_candidate in remaining:
                        if roster.text_matches_key(txt, key_candidate):
                            matched = key_candidate
                            break
                    if matched is None:
                        a_loose = False
                        break
                    remaining.remove(matched)
            totals["aligned_rows"] += 1
            totals["strict_rows"] += int(strict)
            totals["killer_strict"] += int(killer_ok)
            totals["victim_strict"] += int(victim_ok)
            totals["assists_strict"] += int(assist_strict)
            totals["killer_loose_text"] += int(k_loose)
            totals["victim_loose_text"] += int(v_loose)
            totals["assists_loose_text"] += int(a_loose)
            if not strict:
                failures.append(
                    f"{key} row {idx}: expected K={exp['killer']} A={sorted(exp['assists'])} V={exp['victim']} "
                    f"got K={killer_key or row.get('killerText')} A={assists_actual or row.get('assistsText')} V={victim_key or row.get('victimText')}"
                )
            row_reports.append(
                {
                    "index": idx,
                    "expected": exp_row,
                    "actual": {
                        "killerText": row.get("killerText"),
                        "assistsText": row.get("assistsText"),
                        "victimText": row.get("victimText"),
                        "killerKey": killer_key,
                        "assistKeys": assists_actual,
                        "victimKey": victim_key,
                        "warnings": row.get("warnings", []),
                    },
                    "strict": strict,
                    "killer_ok": killer_ok,
                    "victim_ok": victim_ok,
                    "assists_ok": assist_strict,
                    "killer_loose_text": k_loose,
                    "victim_loose_text": v_loose,
                    "assists_loose_text": a_loose,
                }
            )
        for idx in range(len(exp_rows), len(actual_rows)):
            failures.append(f"{key} row {idx}: extra actual row")
        frames_report[key] = {
            "expectedRows": len(exp_rows),
            "actualRows": len(actual_rows),
            "rows": row_reports,
            "warnings": results.get(key, {}).get("extraction", {}).get("killfeed", {}).get("warnings", []),
        }
    totals["row_count_exact_frames"] = sum(
        1
        for frame in expected["frames"]
        if frames_report[frame["key"]]["expectedRows"] == frames_report[frame["key"]]["actualRows"]
    )
    totals["frames"] = len(expected["frames"])
    return {"totals": totals, "frames": frames_report, "failures": failures}


def compare_scoreboard(
    results: dict[str, dict[str, Any]],
    expected: dict[str, Any],
    roster: Roster,
) -> dict[str, Any]:
    images_report = {}
    field_counts = {
        "mode": [0, 0],
        "map": [0, 0],
        "timer": [0, 0],
        "lossBonus": [0, 0],
        "halfWins": [0, 0],
        "teamName": [0, 0],
        "teamScore": [0, 0],
        "teamAlive": [0, 0],
        "teamSide": [0, 0],
        "rosterNameIdentity": [0, 0],
        "rosterNameLoose": [0, 0],
        "money": [0, 0],
        "kills": [0, 0],
        "deaths": [0, 0],
        "assists": [0, 0],
        "hsPercent": [0, 0],
        "damage": [0, 0],
        "rowOrder": [0, 0],
    }
    failures = []

    def check_bool(name: str, got: bool) -> bool:
        field_counts[name][1] += 1
        if got:
            field_counts[name][0] += 1
        return got

    for image in expected["images"]:
        key = image["key"]
        act = results.get(key, {}).get("extraction", {}).get("scoreboard", {})
        header = act.get("header", {})
        exp_header = image["header"]
        h_checks = {
            "mode": check_bool(
                "mode", loose_norm(header.get("mode") or "") == loose_norm(exp_header["mode"])
            ),
            "map": check_bool(
                "map", loose_norm(header.get("map") or "") == loose_norm(exp_header["map"])
            ),
            "timer": check_bool("timer", (header.get("timer") or "") == exp_header["timer"]),
            "lossBonus": check_bool(
                "lossBonus", bool(header.get("lossBonus")) == bool(exp_header["lossBonus"])
            ),
        }
        exp_hw = exp_header["halfWins"]
        act_hw = header.get("halfWins") or {}
        hw_ok = (
            act_hw.get("labels") == exp_hw["labels"]
            and act_hw.get("top") == exp_hw["top"]
            and act_hw.get("bottom") == exp_hw["bottom"]
        )
        h_checks["halfWins"] = check_bool("halfWins", hw_ok)
        if not hw_ok:
            failures.append(f"{key} halfWins: expected {exp_hw} got {act_hw}")
        teams = act.get("teams") or []
        team_reports = []
        row_order_ok = True
        for team_idx, exp_team in enumerate(image["teams"]):
            team = teams[team_idx] if team_idx < len(teams) else {}
            name_ok = loose_norm(team.get("name") or "") == loose_norm(exp_team["name"])
            check_bool("teamName", name_ok)
            if not name_ok:
                failures.append(
                    f"{key} team {team_idx} name: expected {exp_team['name']} got {team.get('name')}"
                )
            score_ok = team.get("score") == exp_team["score"]
            check_bool("teamScore", score_ok)
            if not score_ok:
                failures.append(
                    f"{key} team {team_idx} score: expected {exp_team['score']} got {team.get('score')}"
                )
            alive_ok = team.get("alive") == exp_team["alive"] and team.get("aliveTotal") == exp_team["aliveTotal"]
            check_bool("teamAlive", alive_ok)
            side_ok = (team.get("side") or "") == exp_team["side"]
            check_bool("teamSide", side_ok)
            if not side_ok:
                failures.append(
                    f"{key} team {team_idx} side: expected {exp_team['side']} got {team.get('side')}"
                )
            players = team.get("players") or []
            exp_players = exp_team["players"]
            if len(players) != len(exp_players):
                row_order_ok = False
                failures.append(
                    f"{key} team {team_idx} row count: expected {len(exp_players)} got {len(players)}"
                )
            row_reports = []
            for row_idx, exp_row in enumerate(exp_players):
                exp_key = roster.expected_key(exp_row["name"])
                if row_idx >= len(players):
                    for field in ("rosterNameIdentity", "rosterNameLoose", "money", "kills", "deaths", "assists", "hsPercent", "damage"):
                        field_counts[field][1] += 1
                    row_reports.append({"index": row_idx, "expected": exp_row, "actual": None})
                    continue
                row = players[row_idx]
                actual_key, _status = roster.actual_resolution(row.get("identity"))
                name_id_ok = actual_key == exp_key
                name_loose_ok = roster.text_matches_key(row.get("nameText"), exp_key)
                check_bool("rosterNameIdentity", name_id_ok)
                check_bool("rosterNameLoose", name_loose_ok)

                def num_ok(field: str, actual_val: Any, expected_val: Any, is_float: bool = False) -> bool:
                    field_counts[field][1] += 1
                    if actual_val is None:
                        return False
                    if is_float:
                        ok = abs(float(actual_val) - float(expected_val)) < 1e-4
                    else:
                        ok = actual_val == expected_val
                    field_counts[field][0] += int(ok)
                    return ok

                checks = {
                    "money": num_ok("money", row.get("money"), exp_row["money"]),
                    "kills": num_ok("kills", row.get("kills"), exp_row["kills"]),
                    "deaths": num_ok("deaths", row.get("deaths"), exp_row["deaths"]),
                    "assists": num_ok("assists", row.get("assists"), exp_row["assists"]),
                    "hsPercent": num_ok("hsPercent", row.get("hsPercent"), exp_row["hsPercent"], True),
                    "damage": num_ok("damage", row.get("damage"), exp_row["damage"]),
                }
                for field, ok in checks.items():
                    if not ok:
                        actual_val = row.get(field)
                        failures.append(
                            f"{key} {exp_team['name']} row {row_idx} {exp_row['name']} {field}: expected {exp_row[field]} got {actual_val}"
                        )
                if not name_id_ok:
                    failures.append(
                        f"{key} {exp_team['name']} row {row_idx} identity: expected {exp_row['name']} got {row.get('nameText')} / {actual_key}"
                    )
                row_reports.append(
                    {
                        "index": row_idx,
                        "expectedName": exp_row["name"],
                        "actualNameText": row.get("nameText"),
                        "actualIdentityKey": actual_key,
                        "identityOk": name_id_ok,
                        "looseNameOk": name_loose_ok,
                        **checks,
                        "actualValues": {
                            "money": row.get("money"),
                            "kills": row.get("kills"),
                            "deaths": row.get("deaths"),
                            "assists": row.get("assists"),
                            "hsPercent": row.get("hsPercent"),
                            "damage": row.get("damage"),
                        },
                        "rowWarnings": row.get("warnings", []),
                    }
                )
            team_reports.append(
                {
                    "side": exp_team["side"],
                    "name": team.get("name"),
                    "score": team.get("score"),
                    "scoreWarnings": team.get("warnings", []),
                    "alive": team.get("alive"),
                    "aliveTotal": team.get("aliveTotal"),
                    "teamChecks": {
                        "name": name_ok,
                        "score": score_ok,
                        "alive": alive_ok,
                        "side": side_ok,
                    },
                    "rows": row_reports,
                }
            )
        check_bool("rowOrder", row_order_ok)
        images_report[key] = {
            "headerChecks": h_checks,
            "header": {
                "mode": header.get("mode"),
                "map": header.get("map"),
                "timer": header.get("timer"),
                "lossBonus": header.get("lossBonus"),
                "halfWins": act_hw,
            },
            "teams": team_reports,
            "warnings": act.get("warnings", []),
            "assumptions": act.get("assumptions", []),
        }
    totals = {
        "checks": len(field_counts),
        "fields": {k: {"ok": v[0], "total": v[1]} for k, v in field_counts.items()},
    }
    return {"totals": totals, "images": images_report, "failures": failures}


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--probe-bin", default=str(ROOT / "eval/ocr/probe/target/release/ocr-probe"))
    ap.add_argument("--models-dir", default=str(DEFAULT_MODELS))
    ap.add_argument("--tier", default="small", choices=["small", "medium"])
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--min-conf", type=float, default=0.15)
    ap.add_argument("--cli-bin", default=str(ROOT / "target/release/gegenschlag-vision"))
    ap.add_argument("--roster", default=str(VALIDATION_DIR / "roster.json"))
    ap.add_argument("--expected-killfeed", default=str(VALIDATION_DIR / "expected_killfeed.json"))
    ap.add_argument("--expected-scoreboard", default=str(VALIDATION_DIR / "expected_scoreboard.json"))
    ap.add_argument("--out-dir", default=str(ROOT / "eval/vision"))
    ap.add_argument("--frames-dir", default=None, help="optional dir to copy per-frame extraction+comparison JSON (base variant by default)")
    ap.add_argument("--frames-all-variants", action="store_true", help="also publish per-frame JSON for upscaled variants")
    ap.add_argument("--summary-out", default=None, help="optional path for the validation summary JSON")
    ap.add_argument("--scales", default="1920x1080,2560x1440")
    ap.add_argument("--no-extra-scales", action="store_true")
    ap.add_argument("--skip-compare", action="store_true")
    ap.add_argument("--reuse-ocr", action="store_true")
    args = ap.parse_args()

    probe_bin = pathlib.Path(args.probe_bin)
    cli_bin = pathlib.Path(args.cli_bin)
    models_dir = pathlib.Path(args.models_dir)
    out_dir = pathlib.Path(args.out_dir)
    roster_path = pathlib.Path(args.roster)
    if not probe_bin.is_file():
        raise SystemExit(f"probe binary not found: {probe_bin}")
    if not cli_bin.is_file():
        raise SystemExit(f"vision CLI not found: {cli_bin} (cargo build --release -p gegenschlag-vision)")

    roster = Roster(roster_path, skip=args.skip_compare)
    source_size = (1366, 768)
    variants: list[tuple[str, tuple[int, int] | None]] = [("base_1366x768", None)]
    if not args.no_extra_scales and args.scales.strip():
        for part in args.scales.split(","):
            part = part.strip()
            if not part:
                continue
            w, h = part.lower().split("x")
            size = (int(w), int(h))
            variants.append((f"upscaled_{size[0]}x{size[1]}", size))

    summary: dict[str, Any] = {
        "description": "Local OCR extraction validation against committed CS2 video fixtures. Upscaled variants resize the same 1366x768 fixtures to exercise scale handling; they are not real 1920x1080/1440p game captures.",
        "modelTier": args.tier,
        "ocrMinConfidence": args.min_conf,
        "ocrThreads": args.threads,
        "sourceFixtureSize": list(source_size),
        "fixtures": {
            "killfeedFrames": len(load_json(KILLFEED_DIR / "manifest.json")),
            "scoreboardImages": len(load_json(SCOREBOARD_DIR / "manifest.json")),
        },
        "variants": {},
    }
    expected_killfeed = load_json(pathlib.Path(args.expected_killfeed)) if not args.skip_compare else None
    expected_scoreboard = load_json(pathlib.Path(args.expected_scoreboard)) if not args.skip_compare else None

    for name, target_size in variants:
        kf = run_killfeed_variant(
            name=name,
            target_size=target_size,
            source_size=source_size,
            cli_bin=cli_bin,
            probe_bin=probe_bin,
            models_dir=models_dir,
            tier=args.tier,
            threads=args.threads,
            min_conf=args.min_conf,
            roster=roster_path if roster.entries else None,
            out_dir=out_dir,
            reuse=args.reuse_ocr,
        )
        sb = run_scoreboard_variant(
            name=name,
            target_size=target_size,
            source_size=source_size,
            cli_bin=cli_bin,
            probe_bin=probe_bin,
            models_dir=models_dir,
            tier=args.tier,
            threads=args.threads,
            min_conf=args.min_conf,
            roster=roster_path if roster.entries else None,
            out_dir=out_dir,
            reuse=args.reuse_ocr,
        )
        var_report: dict[str, Any] = {
            "targetSize": list(target_size or source_size),
            "killfeed": {
                "frames": len(kf),
                "actualRows": sum(
                    len(v["extraction"].get("killfeed", {}).get("rows", [])) for v in kf.values()
                ),
            },
            "scoreboard": {
                "images": len(sb),
                "parsedRows": sum(
                    sum(len(t.get("players", [])) for t in v["extraction"].get("scoreboard", {}).get("teams", []))
                    for v in sb.values()
                ),
            },
        }
        if not args.skip_compare:
            kf_cmp = compare_killfeed(kf, expected_killfeed, roster)
            sb_cmp = compare_scoreboard(sb, expected_scoreboard, roster)
            var_report["killfeed"]["comparison"] = kf_cmp
            var_report["scoreboard"]["comparison"] = sb_cmp
            print(
                f"[{name}] killfeed rows strict={kf_cmp['totals']['strict_rows']}/{kf_cmp['totals']['expected_rows']} "
                f"loose K/V/A={kf_cmp['totals']['killer_loose_text']}/{kf_cmp['totals']['victim_loose_text']}/{kf_cmp['totals']['assists_loose_text']} "
                f"| scoreboard failures={len(sb_cmp['failures'])}"
            )
            if args.frames_dir and (name == "base_1366x768" or args.frames_all_variants):
                publish = pathlib.Path(args.frames_dir) / name
                publish.mkdir(parents=True, exist_ok=True)
                # Per-frame compact extraction + comparison (no raw OCR tokens/binary paths).
                for key, val in kf.items():
                    entry = kf_cmp["frames"].get(key, {})
                    doc = {
                        "kind": "killfeed",
                        "variant": name,
                        "fixture": val["image"],
                        "mirrorOf": "scripts/ocr/baselines/screenshots/obs-firefox-cs2/" + val["image"],
                        "extraction": val["extraction"],
                        "comparison": entry,
                    }
                    (publish / f"killfeed_{key}.json").write_text(
                        json.dumps(doc, indent=2, sort_keys=True) + "\n"
                    )
                for key, val in sb.items():
                    entry = sb_cmp["images"].get(key, {})
                    doc = {
                        "kind": "scoreboard",
                        "variant": name,
                        "fixture": val["image"],
                        "mirrorOf": "scripts/ocr/baselines/screenshots/cs2-video-scoreboards/" + val["image"],
                        "extraction": val["extraction"],
                        "comparison": entry,
                    }
                    (publish / f"scoreboard_{key}.json").write_text(
                        json.dumps(doc, indent=2, sort_keys=True) + "\n"
                    )
        summary["variants"][name] = var_report

    summary["fixtureHashes"] = {
        "roster": sha256_file(roster_path) if roster_path.is_file() else None,
        "expectedKillfeed": sha256_file(pathlib.Path(args.expected_killfeed))
        if pathlib.Path(args.expected_killfeed).is_file()
        else None,
        "expectedScoreboard": sha256_file(pathlib.Path(args.expected_scoreboard))
        if pathlib.Path(args.expected_scoreboard).is_file()
        else None,
    }
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "summary.json").write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    if args.summary_out:
        target = pathlib.Path(args.summary_out)
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(json.dumps(summary, indent=2, sort_keys=True) + "\n")
    print(f"wrote validation summary to {out_dir / 'summary.json'}")


if __name__ == "__main__":
    main()
