#!/usr/bin/env python3
"""Compare pinned PP-OCRv6 small vs medium on the committed OCR/vision fixtures.

Runs (all locally, model files stay gitignored under prior-art/):
  1. extraction validation (scripts/ocr/vision-validation.py) for each tier
     on the 8 captured killfeed frames + 2 scoreboard PNGs at 1366x768 and
     upscaled 1920x1080/2560x1440 geometry variants;
  2. the 7 deterministic synthetic OCR fixtures in scripts/ocr/baselines/fixtures
     (text/golden diffs, latency, RSS, CPU);
  3. the 3 committed reference CS2 HUD screenshots (quick non-golden anchors);
  4. thread/timing/VmHWM benchmark (threads 1/2/4 on labels/rgba/720p HUD).

Raw probe JSON stays under gitignored eval/; the emitted summary JSON contains
compact metrics/text diffs/tables suitable for docs and review.

Example:
  cargo build --locked --release -p gegenschlag-vision
  python3 scripts/ocr/compare-ocr-tiers.py \
    --probe-bin eval/ocr/probe/target/release/ocr-probe \
    --models-dir prior-art/ocr-rs/models \
    --cli-bin target/release/gegenschlag-vision \
    --out-dir eval/ocr/tier-comparison \
    --summary-out fixtures/vision/validation/tier-comparison.json
"""

from __future__ import annotations

import argparse
import json
import pathlib
import statistics
import subprocess
import sys
from typing import Any

ROOT = pathlib.Path(__file__).resolve().parents[2]
PINS = ROOT / "scripts/ocr/MODEL_PINS.json"
FIXTURES_DIR = ROOT / "scripts/ocr/baselines/fixtures"
GOLDEN_DIR = ROOT / "scripts/ocr/baselines/golden"
SCREENSHOTS = ROOT / "scripts/ocr/baselines/screenshots"
VALIDATION_DIR = ROOT / "fixtures/vision/validation"

SCREENSHOT_ANCHORS = {
    "csscreen1.jpg": ["$2150", "AK-47", "1:27", "Tunnel Stairs"],
    "1080p-2kills-cs2-screen.jpg": ["$150", "1:42", "Lower Tunnel", "Butterfly Knife"],
    "3kills-1080p-screen.jpg": ["$550", "Bombsite B", "M4A1-S"],
}

THREAD_BENCH = {
    "cs2_labels_crop.png": {"warmup": 1, "runs": 3},
    "killfeed_rgba.png": {"warmup": 1, "runs": 3},
    "cs2_hud_720p.png": {"warmup": 1, "runs": 2},
}


def run(cmd: list[str], *, capture: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(cmd, cwd=ROOT, text=True, capture_output=capture)
    if proc.returncode != 0:
        sys.stderr.write(f"command failed ({proc.returncode}): {' '.join(cmd)}\n")
        if capture:
            sys.stderr.write(proc.stdout or "")
            sys.stderr.write(proc.stderr or "")
        raise SystemExit(proc.returncode)
    return proc


def load_json(path: pathlib.Path) -> Any:
    return json.loads(path.read_text())


def write_json(path: pathlib.Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")


def r1(v: float) -> float:
    return round(float(v), 1)


def r3(v: float) -> float:
    return round(float(v), 3)


def alnum_norm(text: str) -> str:
    return "".join(ch for ch in (text or "").lower() if ch.isalnum())


def probe_models(models_dir: pathlib.Path, tier: str) -> list[str]:
    det = models_dir / f"PP-OCRv6_{tier}_det.mnn"
    rec = models_dir / f"PP-OCRv6_{tier}_rec.mnn"
    charset = models_dir / f"ppocr_keys_v6_{tier}.txt"
    for path in (det, rec, charset):
        if not path.is_file():
            raise SystemExit(f"missing OCR model/charset: {path}")
    return [str(det), str(rec), str(charset)]


def probe_ocr(
    *,
    probe_bin: pathlib.Path,
    models_dir: pathlib.Path,
    tier: str,
    image: pathlib.Path,
    out_path: pathlib.Path,
    threads: int,
    min_conf: float,
    warmup: int = 0,
    runs: int = 1,
    reuse: bool = False,
) -> dict[str, Any]:
    raw_path = out_path.with_suffix(".json") if out_path.suffix != ".json" else out_path
    if reuse and raw_path.is_file():
        raw = load_json(raw_path)
        raw["image"] = image.name
        return raw
    raw_path.parent.mkdir(parents=True, exist_ok=True)
    det, rec, charset = probe_models(models_dir, tier)
    cmd = [
        str(probe_bin),
        det,
        rec,
        charset,
        str(image),
        "--mode",
        "engine",
        "--threads",
        str(threads),
        "--min-conf",
        str(min_conf),
        "--warmup",
        str(warmup),
        "--runs",
        str(runs),
        "--json-out",
        str(raw_path),
    ]
    run(cmd)
    raw = load_json(raw_path)
    raw["image"] = image.name
    write_json(raw_path, raw)
    return raw


def metrics_from_raw(raw: dict[str, Any]) -> dict[str, Any]:
    proc = raw.get("proc_stats_after") or {}
    warm_runs = raw.get("warm_runs_ms") or []
    all_runs = raw.get("all_run_ms") or []
    return {
        "loadMs": r1(raw.get("load_ms", 0.0)),
        "coldMs": r1(raw.get("cold_run_ms", all_runs[0] if all_runs else 0.0)),
        "warmMedianMs": r1(raw.get("warm_median_ms", 0.0)),
        "warmMinMs": r1(raw.get("warm_min_ms", 0.0)),
        "warmMaxMs": r1(max(warm_runs) if warm_runs else raw.get("warm_median_ms", 0.0)),
        "totalElapsedMs": r1(raw.get("total_elapsed_ms", 0.0)),
        "peakRssKb": int(proc.get("peak_rss_kb") or 0),
        "threadsObserved": int(proc.get("threads") or 0),
        "cpuUserS": r3(proc.get("cpu_user_s") or 0.0),
        "cpuSysS": r3(proc.get("cpu_sys_s") or 0.0),
        "resultCount": int(raw.get("result_count", len(raw.get("results", [])))),
    }


def normalized_result_summary(raw: dict[str, Any]) -> tuple[list[str], float | None]:
    results = raw.get("results") or []
    texts = sorted(str(r.get("text", "")).strip() for r in results)
    confs = [float(r.get("confidence", 0.0)) for r in results]
    return texts, (r3(statistics.mean(confs)) if confs else None)


def aggregate_raw_perf(directory: pathlib.Path) -> dict[str, Any]:
    raws = sorted(directory.glob("*.json")) if directory.is_dir() else []
    if not raws:
        return {"cases": 0}
    metrics = [metrics_from_raw(load_json(p)) for p in raws]
    return {
        "cases": len(metrics),
        "meanLoadMs": r1(statistics.mean(m["loadMs"] for m in metrics)),
        "meanColdMs": r1(statistics.mean(m["coldMs"] for m in metrics)),
        "maxColdMs": r1(max(m["coldMs"] for m in metrics)),
        "meanTotalElapsedMs": r1(statistics.mean(m["totalElapsedMs"] for m in metrics)),
        "maxPeakRssKb": max(m["peakRssKb"] for m in metrics),
        "maxThreadsObserved": max(m["threadsObserved"] for m in metrics),
        "meanCpuUserS": r3(statistics.mean(m["cpuUserS"] for m in metrics)),
        "maxCpuUserS": r3(max(m["cpuUserS"] for m in metrics)),
    }


def run_validation_tier(
    args: argparse.Namespace,
    tier: str,
    validation_dir: pathlib.Path,
) -> dict[str, Any]:
    cmd = [
        sys.executable,
        str(ROOT / "scripts/ocr/vision-validation.py"),
        "--probe-bin",
        str(pathlib.Path(args.probe_bin).resolve()),
        "--models-dir",
        str(pathlib.Path(args.models_dir).resolve()),
        "--cli-bin",
        str(pathlib.Path(args.cli_bin).resolve()),
        "--roster",
        str(VALIDATION_DIR / "roster.json"),
        "--out-dir",
        str(validation_dir.resolve()),
        "--tier",
        tier,
        "--threads",
        str(args.threads),
        "--min-conf",
        str(args.min_conf),
    ]
    if args.reuse_ocr:
        cmd.append("--reuse-ocr")
    proc = run(cmd)
    sys.stderr.write(proc.stdout)
    return load_json(validation_dir / "summary.json")


def collect_extraction_summary(
    summary: dict[str, Any],
    validation_dir: pathlib.Path,
) -> dict[str, Any]:
    variants: dict[str, Any] = {}
    for variant, data in summary.get("variants", {}).items():
        kf = data["killfeed"]["comparison"]
        sb = data["scoreboard"]["comparison"]
        variants[variant] = {
            "targetSize": data["targetSize"],
            "killfeed": {
                "frames": kf["totals"]["frames"],
                "expectedRows": kf["totals"]["expected_rows"],
                "actualRows": kf["totals"]["actual_rows"],
                "strictRows": kf["totals"]["strict_rows"],
                "rowCountExactFrames": kf["totals"]["row_count_exact_frames"],
                "killerStrict": kf["totals"]["killer_strict"],
                "victimStrict": kf["totals"]["victim_strict"],
                "assistsStrict": kf["totals"]["assists_strict"],
                "killerLooseText": kf["totals"]["killer_loose_text"],
                "victimLooseText": kf["totals"]["victim_loose_text"],
                "assistsLooseText": kf["totals"]["assists_loose_text"],
                "failures": kf["failures"],
            },
            "scoreboard": {
                "checks": sb["totals"]["checks"],
                "fields": sb["totals"]["fields"],
                "failures": sb["failures"],
            },
            "ocrPerformance": {
                "killfeed": aggregate_raw_perf(validation_dir / "ocr" / variant / "killfeed"),
                "scoreboard": aggregate_raw_perf(validation_dir / "ocr" / variant / "scoreboard"),
            },
        }
    return variants


def golden_expectations() -> dict[str, dict[str, Any]]:
    by_fixture: dict[str, dict[str, Any]] = {}
    for gpath in sorted(GOLDEN_DIR.glob("*.json")):
        golden = load_json(gpath)
        fixture = golden["fixture"]
        entry = by_fixture.setdefault(
            fixture,
            {
                "byTier": {},
                "minConf": golden.get("min_conf", 0.15),
                "texts": sorted(str(r["text"]) for r in golden["results"]),
            },
        )
        entry["byTier"][golden.get("tier", "small")] = {
            "case": golden["case"],
            "resultCount": golden["result_count"],
            "texts": sorted(str(r["text"]) for r in golden["results"]),
        }
    return by_fixture


def compare_text_lists(a: list[str], b: list[str]) -> dict[str, Any]:
    ca: dict[str, int] = {}
    cb: dict[str, int] = {}
    for t in a:
        ca[t] = ca.get(t, 0) + 1
    for t in b:
        cb[t] = cb.get(t, 0) + 1
    only_a = sorted(k for k, v in ca.items() if v > cb.get(k, 0))
    only_b = sorted(k for k, v in cb.items() if v > ca.get(k, 0))
    return {"onlyFirst": only_a, "onlySecond": only_b}


def run_synthetic(
    args: argparse.Namespace,
    tiers: list[str],
    goldens: dict[str, dict[str, Any]],
) -> dict[str, Any]:
    cases: dict[str, Any] = {}
    for fixture_path in sorted(FIXTURES_DIR.glob("*.png")):
        name = fixture_path.name
        exp = goldens.get(name)
        min_conf = exp["minConf"] if exp else args.min_conf
        tiers_out: dict[str, Any] = {}
        for tier in tiers:
            raw = probe_ocr(
                probe_bin=pathlib.Path(args.probe_bin),
                models_dir=pathlib.Path(args.models_dir),
                tier=tier,
                image=fixture_path,
                out_path=pathlib.Path(args.out_dir) / "synthetic" / tier / f"{fixture_path.stem}.json",
                threads=args.threads,
                min_conf=min_conf,
                reuse=args.reuse_ocr,
            )
            texts, mean_conf = normalized_result_summary(raw)
            metrics = metrics_from_raw(raw)
            golden_info = None
            if exp:
                expected_entry = exp["byTier"].get(tier)
                expected_texts = (
                    expected_entry["texts"] if expected_entry else exp["texts"]
                )
                diff = compare_text_lists(texts, expected_texts)
                golden_info = {
                    "case": expected_entry["case"] if expected_entry else None,
                    "expectedCount": len(expected_texts),
                    "exactTextMatch": texts == expected_texts,
                    "missingExpected": diff["onlySecond"],
                    "extraActual": diff["onlyFirst"],
                    "matchedCount": sum(
                        min(texts.count(t), expected_texts.count(t))
                        for t in set(expected_texts)
                    ),
                }
            tiers_out[tier] = {
                "resultCount": len(texts),
                "meanConfidence": mean_conf,
                "texts": texts,
                "golden": golden_info,
                **metrics,
            }
        diff = compare_text_lists(tiers_out[tiers[0]]["texts"], tiers_out[tiers[1]]["texts"])
        cases[name] = {
            "minConfidence": min_conf,
            "smallVsMedium": {
                "onlySmall": diff["onlyFirst"],
                "onlyMedium": diff["onlySecond"],
                "resultCountDelta": (
                    tiers_out[tiers[1]]["resultCount"] - tiers_out[tiers[0]]["resultCount"]
                ),
            },
            "tiers": tiers_out,
        }
        # Read dimensions from image header without Pillow via probe raw metadata
        sample = load_json(
            pathlib.Path(args.out_dir) / "synthetic" / tiers[0] / f"{fixture_path.stem}.json"
        )
        cases[name]["width"] = sample.get("source_width")
        cases[name]["height"] = sample.get("source_height")
        cases[name]["sourceWidth"] = sample.get("source_width")
        cases[name]["sourceHeight"] = sample.get("source_height")
    return cases


def run_screenshots(
    args: argparse.Namespace,
    tiers: list[str],
) -> dict[str, Any]:
    cases: dict[str, Any] = {}
    for filename, anchors in SCREENSHOT_ANCHORS.items():
        image = SCREENSHOTS / filename
        if not image.is_file():
            raise SystemExit(f"missing reference screenshot: {image}")
        tiers_out: dict[str, Any] = {}
        for tier in tiers:
            raw = probe_ocr(
                probe_bin=pathlib.Path(args.probe_bin),
                models_dir=pathlib.Path(args.models_dir),
                tier=tier,
                image=image,
                out_path=pathlib.Path(args.out_dir) / "screenshots" / tier / f"{image.stem}.json",
                threads=args.threads,
                min_conf=0.5,
                reuse=args.reuse_ocr,
            )
            texts, mean_conf = normalized_result_summary(raw)
            joined = " ".join(alnum_norm(t) for t in texts)
            found = [a for a in anchors if alnum_norm(a) in joined]
            missing = [a for a in anchors if a not in found]
            ranked = sorted(
                raw.get("results", []),
                key=lambda r: -float(r.get("confidence", 0.0)),
            )
            tiers_out[tier] = {
                "resultCount": len(texts),
                "meanConfidence": mean_conf,
                "anchorsFound": found,
                "anchorsMissing": missing,
                "sampleTexts": [str(r.get("text", "")) for r in ranked[:10]],
                "texts": texts,
                **metrics_from_raw(raw),
            }
        diff = compare_text_lists(tiers_out[tiers[0]]["texts"], tiers_out[tiers[1]]["texts"])
        cases[filename] = {
            "anchors": anchors,
            "smallVsMedium": {
                "onlySmall": diff["onlyFirst"],
                "onlyMedium": diff["onlySecond"],
                "resultCountDelta": (
                    tiers_out[tiers[1]]["resultCount"] - tiers_out[tiers[0]]["resultCount"]
                ),
            },
            "tiers": tiers_out,
        }
    return cases


def run_thread_benchmark(
    args: argparse.Namespace,
    tiers: list[str],
    thread_grid: list[int],
) -> dict[str, Any]:
    benches: dict[str, Any] = {}
    for filename, spec in THREAD_BENCH.items():
        image = FIXTURES_DIR / filename
        tiers_out: dict[str, Any] = {}
        for tier in tiers:
            per_thread: dict[str, Any] = {}
            for threads in thread_grid:
                raw = probe_ocr(
                    probe_bin=pathlib.Path(args.probe_bin),
                    models_dir=pathlib.Path(args.models_dir),
                    tier=tier,
                    image=image,
                    out_path=pathlib.Path(args.out_dir)
                    / "thread-bench"
                    / tier
                    / filename
                    / f"threads-{threads}.json",
                    threads=threads,
                    min_conf=0.15,
                    warmup=spec["warmup"],
                    runs=spec["runs"],
                    reuse=args.reuse_ocr,
                )
                metrics = metrics_from_raw(raw)
                metrics["warmRunsMs"] = [
                    r1(v) for v in (raw.get("warm_runs_ms") or [])
                ]
                metrics["threadsRequested"] = threads
                per_thread[str(threads)] = metrics
            tiers_out[tier] = per_thread
        benches[filename] = {
            "warmup": spec["warmup"],
            "runs": spec["runs"],
            "tiers": tiers_out,
        }
    return benches


def model_sizes() -> dict[str, Any]:
    pins = load_json(PINS)
    out = {}
    for tier, entry in pins["models"].items():
        if not isinstance(entry, dict) or "det" not in entry:
            continue
        det = entry["det"]
        rec = entry["rec"]
        charset = entry["charset"]
        total = det["size"] + rec["size"] + charset["size"]
        out[tier] = {
            "detBytes": det["size"],
            "recBytes": rec["size"],
            "charsetBytes": charset["size"],
            "totalBytes": total,
            "totalMiB": round(total / (1024 * 1024), 2),
            "license": entry.get("license"),
        }
    return out


def environment_info() -> dict[str, Any]:
    cpu = None
    try:
        for line in pathlib.Path("/proc/cpuinfo").read_text().splitlines():
            if line.startswith("model name"):
                cpu = line.split(":", 1)[1].strip()
                break
    except OSError:
        pass
    mem_kb = None
    try:
        for line in pathlib.Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemTotal:"):
                mem_kb = int(line.split()[1])
                break
    except OSError:
        pass
    return {
        "cpuModel": cpu,
        "logicalCpus": os_cpu_count(),
        "memTotalKiB": mem_kb,
        "platform": sys.platform,
    }


def os_cpu_count() -> int | None:
    try:
        import os

        return os.cpu_count()
    except Exception:
        return None


def build_tradeoff(
    models: dict[str, Any],
    extraction: dict[str, dict[str, Any]],
    synthetic: dict[str, Any],
    screenshots: dict[str, Any],
    benches: dict[str, Any],
    tiers: list[str],
) -> dict[str, Any]:
    first, second = tiers[0], tiers[1]
    out: dict[str, Any] = {}
    if first in models and second in models:
        out["modelSizeRatio"] = round(models[second]["totalBytes"] / models[first]["totalBytes"], 2)
    extraction_delta: dict[str, Any] = {}
    for variant, a in extraction.get(first, {}).items():
        if not isinstance(a, dict) or "killfeed" not in a:
            continue
        b = extraction.get(second, {}).get(variant, {})
        if not isinstance(b, dict) or "killfeed" not in b:
            continue
        extraction_delta[variant] = {
            "killfeedStrictRowDelta": b["killfeed"]["strictRows"] - a["killfeed"]["strictRows"],
            "killfeedRowCountExactDelta": b["killfeed"]["rowCountExactFrames"]
            - a["killfeed"]["rowCountExactFrames"],
            "scoreboardFailureDelta": len(b["scoreboard"]["failures"])
            - len(a["scoreboard"]["failures"]),
        }
    out["extractionDeltas"] = extraction_delta
    syn_counts = {
        tier: sum(c["tiers"][tier]["resultCount"] for c in synthetic.values()) for tier in tiers
    }
    out["syntheticTotalResults"] = syn_counts
    out["syntheticGoldenExact"] = {
        tier: sum(
            1
            for c in synthetic.values()
            if c["tiers"][tier]["golden"] and c["tiers"][tier]["golden"]["exactTextMatch"]
        )
        for tier in tiers
    }
    out["syntheticGoldenCases"] = sum(1 for c in synthetic.values() if c["tiers"][first]["golden"])
    out["screenshotTotalResults"] = {
        tier: sum(c["tiers"][tier]["resultCount"] for c in screenshots.values()) for tier in tiers
    }
    out["screenshotAnchorsFound"] = {
        tier: sum(len(c["tiers"][tier]["anchorsFound"]) for c in screenshots.values())
        for tier in tiers
    }
    out["screenshotAnchorTotal"] = sum(len(c["anchors"]) for c in screenshots.values())
    # Mean latency/RSS ratios at validation thread count (2 unless overridden).
    sample_threads = next(iter(benches.values()))["tiers"][first]
    thread_key = "2" if "2" in sample_threads else next(iter(sample_threads))
    lat_a = [b["tiers"][first][thread_key]["warmMedianMs"] for b in benches.values()]
    lat_b = [b["tiers"][second][thread_key]["warmMedianMs"] for b in benches.values()]
    if lat_a and lat_b:
        out[f"warmMedianLatencyRatioAt{thread_key}Threads"] = round(
            statistics.mean(lat_b) / statistics.mean(lat_a), 2
        )
    rss_a = [b["tiers"][first][thread_key]["peakRssKb"] for b in benches.values()]
    rss_b = [b["tiers"][second][thread_key]["peakRssKb"] for b in benches.values()]
    if rss_a and rss_b:
        out[f"peakRssRatioAt{thread_key}Threads"] = round(
            statistics.mean(rss_b) / statistics.mean(rss_a), 2
        )
    return out


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--probe-bin", default=str(ROOT / "eval/ocr/probe/target/release/ocr-probe"))
    ap.add_argument("--models-dir", default=str(ROOT / "prior-art/ocr-rs/models"))
    ap.add_argument("--cli-bin", default=str(ROOT / "target/release/gegenschlag-vision"))
    ap.add_argument("--out-dir", default=str(ROOT / "eval/ocr/tier-comparison"))
    ap.add_argument("--summary-out", default=str(VALIDATION_DIR / "tier-comparison.json"))
    ap.add_argument("--tiers", default="small,medium")
    ap.add_argument("--threads", type=int, default=2)
    ap.add_argument("--threads-grid", default="1,2,4")
    ap.add_argument("--min-conf", type=float, default=0.15)
    ap.add_argument("--validation-root", default=None, help="directory containing per-tier validation subdirs (default: out-dir/validation)")
    ap.add_argument("--reuse-ocr", action="store_true", help="reuse existing raw probe JSON when present (skip model reruns)")
    ap.add_argument("--skip-validation", action="store_true")
    ap.add_argument("--skip-synthetic", action="store_true")
    ap.add_argument("--skip-screenshots", action="store_true")
    ap.add_argument("--skip-thread-bench", action="store_true")
    args = ap.parse_args()

    tiers = [t.strip() for t in args.tiers.split(",") if t.strip()]
    if len(tiers) != 2:
        raise SystemExit("--tiers must list exactly two tiers (small,medium)")
    probe = pathlib.Path(args.probe_bin)
    cli = pathlib.Path(args.cli_bin)
    models_dir = pathlib.Path(args.models_dir)
    if not probe.is_file():
        raise SystemExit(f"probe binary not found: {probe}")
    if not cli.is_file():
        raise SystemExit(f"vision CLI not found: {cli}")
    out_dir = pathlib.Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    thread_grid = [int(x) for x in args.threads_grid.split(",") if x.strip()]

    summary: dict[str, Any] = {
        "description": (
            "Local PP-OCRv6 small vs medium comparison on committed OCR/vision fixtures. "
            "Upscaled variants resize the same 1366x768 fixtures; they are not real 1080p/1440p captures. "
            "Timings/RSS are machine-specific/noisy; raw probe JSON stays under gitignored eval/."
        ),
        "tiers": tiers,
        "threadsRequested": args.threads,
        "minConfidence": args.min_conf,
        "environment": environment_info(),
        "models": model_sizes(),
    }

    validation_root = (
        pathlib.Path(args.validation_root)
        if args.validation_root
        else out_dir / "validation"
    )
    extraction: dict[str, Any] = {}
    validation_summaries: dict[str, Any] = {}
    if not args.skip_validation:
        for tier in tiers:
            val_dir = validation_root / tier
            val_summary = run_validation_tier(args, tier, val_dir)
            validation_summaries[tier] = val_summary
            extraction[tier] = collect_extraction_summary(val_summary, val_dir)
            summary["sourceFixtureSize"] = val_summary.get("sourceFixtureSize")
    summary["extractionValidation"] = extraction

    synthetic: dict[str, Any] = {}
    if not args.skip_synthetic:
        goldens = golden_expectations()
        synthetic = run_synthetic(args, tiers, goldens)
        summary["syntheticFixtures"] = synthetic

    screenshots: dict[str, Any] = {}
    if not args.skip_screenshots:
        screenshots = run_screenshots(args, tiers)
        summary["referenceScreenshots"] = screenshots

    benches: dict[str, Any] = {}
    if not args.skip_thread_bench:
        benches = run_thread_benchmark(args, tiers, thread_grid)
        summary["threadBenchmark"] = {
            "notes": (
                "Probe --mode engine, fresh process per run; cold=first recognize after load, "
                "warm median over runs after warmup. MNN CPU thread pool is process-global; "
                "set one fixed thread budget before loading models in a long-lived worker."
            ),
            "fixtures": benches,
        }

    if extraction and synthetic and screenshots and benches:
        summary["tradeoff"] = build_tradeoff(
            summary["models"], extraction, synthetic, screenshots, benches, tiers
        )
    elif extraction:
        summary["tradeoff"] = build_tradeoff(
            summary["models"], extraction, {}, {}, {}, tiers
        )

    # Round no extra huge structures; write committed summary + local copy.
    write_json(pathlib.Path(args.summary_out), summary)
    write_json(out_dir / "tier-comparison.json", summary)
    tradeoff = summary.get("tradeoff", {})
    print(f"wrote comparison summary: {args.summary_out}")
    for tier in tiers:
        ev = extraction.get(tier, {})
        if ev:
            variant_lines = []
            for variant, data in ev.items():
                if not isinstance(data, dict) or "killfeed" not in data:
                    continue
                variant_lines.append(
                    f"{variant}: kf {data['killfeed']['strictRows']}/{data['killfeed']['expectedRows']}, "
                    f"sb failures {len(data['scoreboard']['failures'])}"
                )
            print(f"  {tier}: " + " | ".join(variant_lines))
    if tradeoff:
        print(f"  tradeoff: {json.dumps(tradeoff, sort_keys=True)}")


if __name__ == "__main__":
    main()
