#!/usr/bin/env bash
# Manual Linux/Ubuntu OCR validation for PP-OCRv6 small + medium (CPU, MNN).
# Not wired into the engine/CI build. First run needs build-time network for crates and
# the pinned mnn-runtime prebuilt MNN 3.6.1 archive; runtime is local/offline.
#
# Prerequisites: Ubuntu 24.04+ (glibc >= 2.39), git, curl, python3, Rust/cargo
# (validated 1.100.1). Optional: uv/.venv with scripts/ocr/requirements.lock
# for HF CLI inspection and fixture regeneration (committed fixtures/goldens
# work without Python packages).
#
# Usage: scripts/ocr/validate-ocr.sh [--quick] [--with-screenshots]
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel 2>/dev/null || true)"
if [ -z "$ROOT" ]; then
  echo "error: run from inside a clone of the Gegenschlag git repository" >&2
  exit 1
fi

QUICK=0
WITH_SCREENSHOTS=0
for arg in "$@"; do
  case "$arg" in
    --quick) QUICK=1 ;;
    --with-screenshots) WITH_SCREENSHOTS=1 ;;
    -h|--help)
      sed -n '2,18p' "$0"
      exit 0
      ;;
    *) echo "error: unknown argument: $arg (use --quick / --with-screenshots)" >&2; exit 2 ;;
  esac
done

die() {
  echo "error: $*" >&2
  exit 1
}

PYTHON_BIN="${PYTHON_BIN:-python3}"
command -v "$PYTHON_BIN" >/dev/null 2>&1 || die "python3 is required for validation assertions.
  Install: sudo apt-get update && sudo apt-get install -y python3"
command -v git >/dev/null 2>&1 || die "git is required to fetch the pinned ocr-rs fork.
  Install: sudo apt-get update && sudo apt-get install -y git"
command -v curl >/dev/null 2>&1 || die "curl is required for the build-time MNN prebuilt download (mnn-runtime-sys).
  Install: sudo apt-get update && sudo apt-get install -y curl"
if ! command -v cc >/dev/null 2>&1 || ! command -v c++ >/dev/null 2>&1; then
  die "a C/C++ compiler is required to build the mnn-runtime-sys bridge.
  Install: sudo apt-get update && sudo apt-get install -y build-essential"
fi
if ! command -v cargo >/dev/null 2>&1 || ! command -v rustc >/dev/null 2>&1; then
  die "Rust/cargo 1.100.1 is required.
  Install: curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- --default-toolchain 1.100.1
  Then: source \"\$HOME/.cargo/env\" (on Ubuntu you may also need: sudo apt-get install -y build-essential)"
fi
RUSTC_VERSION="$(rustc --version | awk '{print $2}')"
if [ "$RUSTC_VERSION" != "1.100.1" ]; then
  echo "warning: rustc $RUSTC_VERSION differs from validated Rust 1.100.1" >&2
fi

PINS="${MODEL_PINS:-$ROOT/scripts/ocr/MODEL_PINS.json}"
FIXTURES_DIR="${FIXTURES_DIR:-$ROOT/scripts/ocr/baselines/fixtures}"
GOLDEN_DIR="${GOLDEN_DIR:-$ROOT/scripts/ocr/baselines/golden}"
RESULTS_DIR="${RESULTS_DIR:-$ROOT/eval/ocr/results}"
PROBE_DIR="${PROBE_DIR:-$ROOT/eval/ocr/probe}"
PROBE_TARGET_DIR="${PROBE_TARGET_DIR:-$PROBE_DIR/target}"
OCR_RS="${OCR_RS:-$ROOT/prior-art/ocr-rs}"
MODELS_DIR="${MODELS_DIR:-$OCR_RS/models}"
[ -f "$PINS" ] || die "missing pin manifest: $PINS"
"$PYTHON_BIN" -m json.tool "$PINS" >/dev/null || die "invalid JSON in $PINS"

# Linux prebuilt MNN requirement check.
"$PYTHON_BIN" - <<'PY' || exit 1
import os, sys
try:
    raw = os.confstr("CS_GNU_LIBC_VERSION")  # e.g. "glibc 2.43"
    ver = tuple(int(x) for x in raw.split()[-1].split(".")[:2])
except Exception as exc:
    print(f"error: unable to determine glibc version: {exc}", file=sys.stderr)
    sys.exit(1)
if ver < (2, 39):
    current = ".".join(map(str, ver))
    print(f"error: glibc {current} is too old; mnn-runtime 0.1.0 prebuilt MNN 3.6.1 requires glibc >= 2.39 (Ubuntu 24.04+).", file=sys.stderr)
    sys.exit(1)
PY

PIN_COMMIT="$("$PYTHON_BIN" -c 'import json,sys; print(json.load(open(sys.argv[1]))["ocr_rs"]["commit"])' "$PINS")"
PIN_REPO="$("$PYTHON_BIN" -c 'import json,sys; print(json.load(open(sys.argv[1]))["ocr_rs"]["repository"])' "$PINS")"

# 1. Bootstrap the pinned ocr-rs fork when missing (sparse checkout keeps the
#    fresh-clone fetch small while still checking out sources + selected models).
TMP_BOOTSTRAP=""
cleanup() {
  if [ -n "$TMP_BOOTSTRAP" ]; then
    rm -rf "$TMP_BOOTSTRAP"
  fi
}
trap cleanup EXIT
if [ ! -d "$OCR_RS/.git" ]; then
  if [ -e "$OCR_RS" ]; then
    if [ -d "$OCR_RS" ] && [ -z "$(ls -A "$OCR_RS" 2>/dev/null)" ]; then
      rmdir "$OCR_RS"
    else
      die "$OCR_RS exists but is not a git checkout; remove it or set OCR_RS=/path/to/ocr-rs"
    fi
  fi
  mkdir -p "$(dirname "$OCR_RS")"
  TMP_BOOTSTRAP="${OCR_RS}.bootstrap.$$"
  rm -rf "$TMP_BOOTSTRAP"
  echo "Fetching pinned ocr-rs fork $PIN_REPO @ $PIN_COMMIT into $OCR_RS ..."
  git init -q "$TMP_BOOTSTRAP"
  git -C "$TMP_BOOTSTRAP" remote add origin "$PIN_REPO"
  if ! git -C "$TMP_BOOTSTRAP" fetch --depth 1 --filter=blob:none origin "$PIN_COMMIT"; then
    die "failed to fetch ocr-rs commit $PIN_COMMIT (need network access to GitHub for the first bootstrap)"
  fi
  mapfile -t SPARSE_PATTERNS < <("$PYTHON_BIN" -c 'import json,sys; print("\n".join(json.load(open(sys.argv[1]))["ocr_rs"]["sparse_checkout_patterns"]))' "$PINS")
  git -C "$TMP_BOOTSTRAP" sparse-checkout init --no-cone
  git -C "$TMP_BOOTSTRAP" sparse-checkout set "${SPARSE_PATTERNS[@]}"
  git -C "$TMP_BOOTSTRAP" checkout -q --detach FETCH_HEAD
  mv "$TMP_BOOTSTRAP" "$OCR_RS"
  TMP_BOOTSTRAP=""
fi

# 2. Verify checkout identity plus pinned source/model/charset SHA-256s.
ACTUAL_COMMIT="$(git -C "$OCR_RS" rev-parse HEAD 2>/dev/null || true)"
[ "$ACTUAL_COMMIT" = "$PIN_COMMIT" ] || die "$OCR_RS is at ${ACTUAL_COMMIT:-unknown}, expected $PIN_COMMIT. Remove it or set OCR_RS to a fresh path."
ORIGIN_URL="$(git -C "$OCR_RS" remote get-url origin 2>/dev/null || true)"
"$PYTHON_BIN" - "$ORIGIN_URL" "$PIN_REPO" <<'PY' || die "OCR_RS origin '$ORIGIN_URL' does not match pinned repository '$PIN_REPO'"
import re, sys
def norm(url):
    url = url.strip().removesuffix('.git').rstrip('/')
    url = re.sub(r'^git@github\.com:', 'https://github.com/', url)
    return url.lower()
sys.exit(0 if norm(sys.argv[1]) == norm(sys.argv[2]) else 1)
PY

echo "Verifying pinned ocr-rs source files and PP-OCRv6 model/charset hashes ..."
"$PYTHON_BIN" - "$PINS" "$OCR_RS" "$MODELS_DIR" <<'PY'
import hashlib, json, pathlib, sys
pins = json.load(open(sys.argv[1]))
fork = pathlib.Path(sys.argv[2])
models_root = pathlib.Path(sys.argv[3])
errors = []
def sha(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()
for rel, expected in pins['ocr_rs']['source_files_sha256'].items():
    path = fork / rel
    if not path.is_file():
        errors.append(f"missing ocr-rs source file: {path}")
    elif sha(path) != expected:
        errors.append(f"sha256 mismatch: {path}")
for tier in ('small', 'medium'):
    for kind in ('det', 'rec', 'charset'):
        entry = pins['models'][tier][kind]
        path = models_root / pathlib.Path(entry['path']).name
        if not path.is_file():
            errors.append(f"missing model artifact: {path}")
        elif sha(path) != entry['sha256']:
            errors.append(f"sha256 mismatch: {path} (expected {entry['sha256']})")
if errors:
    for err in errors:
        print(f"error: {err}", file=sys.stderr)
    print("hint: remove a stale prior-art/ocr-rs and rerun, or set OCR_RS to a fresh path", file=sys.stderr)
    sys.exit(1)
print(f"pins verified: {len(pins['ocr_rs']['source_files_sha256'])} source files, 4 models, 2 charsets")
PY

# 3. Fixtures: committed deterministic PNGs under scripts/ocr/baselines/fixtures.
if [ "${REGEN_FIXTURES:-0}" = "1" ] || [ ! -f "$FIXTURES_DIR/cs2_labels_crop.png" ]; then
  if ! "$PYTHON_BIN" -c 'import PIL' >/dev/null 2>&1; then
    die "Pillow is required to regenerate fixtures, but is missing in $PYTHON_BIN.
  Setup: uv venv --python 3.12 .venv && uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock
  Then: PYTHON_BIN=\$PWD/.venv/bin/python scripts/ocr/validate-ocr.sh"
  fi
  "$PYTHON_BIN" "$ROOT/scripts/ocr/make_fixtures.py" --out "$FIXTURES_DIR" >/dev/null
fi
"$PYTHON_BIN" - "$PINS" "$FIXTURES_DIR" <<'PY' || exit 1
import hashlib, json, pathlib, sys
pins = json.load(open(sys.argv[1]))
fixtures = pathlib.Path(sys.argv[2])
for name, meta in pins['baselines']['fixtures'].items():
    path = fixtures / name
    if not path.is_file():
        print(f"error: missing fixture {path}", file=sys.stderr)
        sys.exit(1)
    if hashlib.sha256(path.read_bytes()).hexdigest() != meta['sha256']:
        print(f"error: fixture sha256 mismatch: {path}", file=sys.stderr)
        sys.exit(1)
PY

# 3b. Verify committed reference screenshots (quick static HUD checks).
"$PYTHON_BIN" - "$PINS" "$ROOT" <<'PY' || exit 1
import hashlib, json, pathlib, sys
pins = json.load(open(sys.argv[1]))
root = pathlib.Path(sys.argv[2])
for name, meta in pins.get('reference_screenshots', {}).get('files', {}).items():
    path = root / meta['path']
    if not path.is_file():
        print(f"error: missing reference screenshot {path}", file=sys.stderr)
        sys.exit(1)
    if hashlib.sha256(path.read_bytes()).hexdigest() != meta['sha256']:
        print(f"error: reference screenshot sha256 mismatch: {path}", file=sys.stderr)
        sys.exit(1)
for key in ('captured_killfeed_fixtures', 'captured_scoreboard_fixtures'):
    captured = pins.get(key)
    if not captured:
        continue
    manifest = root / captured['manifest']
    if not manifest.is_file():
        print(f"error: missing captured fixture manifest {manifest}", file=sys.stderr)
        sys.exit(1)
    entries = json.loads(manifest.read_text())
    if len(entries) != captured.get('count'):
        print(f"error: {key} count mismatch: {len(entries)} vs {captured.get('count')}", file=sys.stderr)
        sys.exit(1)
    for entry in entries:
        path = root / captured['dir'] / entry['filename']
        if not path.is_file():
            print(f"error: missing captured fixture {path}", file=sys.stderr)
            sys.exit(1)
        if hashlib.sha256(path.read_bytes()).hexdigest() != entry['sha256']:
            print(f"error: captured fixture sha256 mismatch: {path}", file=sys.stderr)
            sys.exit(1)
PY

# 4. Build the probe with committed exact Cargo.lock and run golden cases.
mkdir -p "$PROBE_DIR/src" "$RESULTS_DIR"
sync_file() {
  local src="$1" dst="$2"
  if [ ! -f "$dst" ] || ! cmp -s "$src" "$dst"; then
    cp "$src" "$dst"
  fi
}
sync_file "$ROOT/scripts/ocr/probe/Cargo.toml" "$PROBE_DIR/Cargo.toml"
sync_file "$ROOT/scripts/ocr/probe/Cargo.lock" "$PROBE_DIR/Cargo.lock"
sync_file "$ROOT/scripts/ocr/probe/src/main.rs" "$PROBE_DIR/src/main.rs"
# Rewrite the generated probe manifest to the selected OCR_RS checkout so
# OCR_RS=/tmp/... works even when prior-art/ocr-rs is absent. Only touch the
# file when content changes so repeated validation runs do not trigger rebuilds.
"$PYTHON_BIN" - "$PROBE_DIR/Cargo.toml" "$OCR_RS" <<'PY'
import json, pathlib, re, sys
manifest = pathlib.Path(sys.argv[1])
ocr_rs = pathlib.Path(sys.argv[2]).resolve()
text = manifest.read_text()
updated, count = re.subn(
    r'ocr-rs = \{ path = "[^"]+" \}',
    'ocr-rs = { path = ' + json.dumps(str(ocr_rs)) + ' }',
    text,
)
if count != 1:
    raise SystemExit(f"error: could not rewrite ocr-rs path dependency in {manifest}")
if updated != text:
    manifest.write_text(updated)
PY
cargo build --release --locked --manifest-path "$PROBE_DIR/Cargo.toml" --target-dir "$PROBE_TARGET_DIR"
BIN="$PROBE_TARGET_DIR/release/ocr-probe"

run_case() {
  local name="$1" tier="$2" image="$3"; shift 3
  "$BIN" \
    "$MODELS_DIR/PP-OCRv6_${tier}_det.mnn" \
    "$MODELS_DIR/PP-OCRv6_${tier}_rec.mnn" \
    "$MODELS_DIR/ppocr_keys_v6_${tier}.txt" \
    "$image" \
    --json-out "$RESULTS_DIR/$name.json" >/dev/null "$@"
}

run_case "small_labels" small "$FIXTURES_DIR/cs2_labels_crop.png" --threads 2 --min-conf 0.0 --warmup 1 --runs 3
run_case "small_killfeed_rgba" small "$FIXTURES_DIR/killfeed_rgba.png" --threads 2 --min-conf 0.5 --warmup 0 --runs 1
run_case "small_blank" small "$FIXTURES_DIR/blank_400x100.png" --threads 2 --min-conf 0.5 --warmup 0 --runs 1
if [ "$QUICK" = "0" ]; then
  run_case "small_hud" small "$FIXTURES_DIR/cs2_hud_720p.png" --threads 2 --min-conf 0.0 --warmup 0 --runs 1
  run_case "medium_labels" medium "$FIXTURES_DIR/cs2_labels_crop.png" --threads 2 --min-conf 0.0 --warmup 0 --runs 1
fi

# 5. Compare key OCR golden fields (texts exact, confidence/bbox within tolerance).
"$PYTHON_BIN" - "$ROOT" "$PINS" "$GOLDEN_DIR" "$FIXTURES_DIR" "$RESULTS_DIR" "$QUICK" <<'PY'
import hashlib, json, pathlib, sys
root, pins_path, golden_dir, fixtures_dir, results_dir = map(pathlib.Path, sys.argv[1:6])
quick = sys.argv[6] == '1'
pins = json.loads(pins_path.read_text())
golden_dir = golden_dir if golden_dir.is_absolute() else root / golden_dir
fixtures_dir = fixtures_dir if fixtures_dir.is_absolute() else root / fixtures_dir
results_dir = results_dir if results_dir.is_absolute() else root / results_dir

# Resolve relative/default paths passed above (ROOT is already absolute).
pins = json.loads(pins_path.read_text())
checked = []
for golden_path in sorted(golden_dir.glob('*.json')):
    golden = json.loads(golden_path.read_text())
    if quick and not golden.get('quick', False):
        continue
    case = golden['case']
    raw_path = results_dir / f'{case}.json'
    assert raw_path.is_file(), f'missing raw result {raw_path}; did the probe run?'
    raw = json.loads(raw_path.read_text())
    fixture = fixtures_dir / golden['fixture']
    assert fixture.is_file(), f'missing fixture {fixture}'
    assert hashlib.sha256(fixture.read_bytes()).hexdigest() == golden['fixture_sha256'], f'fixture hash mismatch: {fixture}'
    assert raw['version'] == golden['expected_ocr_version'], (case, 'ocr-rs version', raw['version'])
    assert raw['mnn_version'] == golden['expected_mnn_version'], (case, 'MNN version', raw['mnn_version'])
    assert raw['result_count'] == golden['result_count'], (case, 'count', raw['result_count'], golden['result_count'])
    expected = sorted(golden['results'], key=lambda r: (r['text'], r['bbox']['x'], r['bbox']['y']))
    actual = sorted(raw['results'], key=lambda r: (r['text'], r['bbox']['x'], r['bbox']['y']))
    assert len(actual) == len(expected), (case, 'result count', len(actual), len(expected))
    tol_conf = golden.get('tolerances', {}).get('confidence_abs', 0.05)
    tol_box = golden.get('tolerances', {}).get('bbox_px', 2)
    for a, e in zip(actual, expected):
        assert a['text'] == e['text'], (case, 'text mismatch', a['text'], e['text'])
        assert abs(a['confidence'] - e['confidence']) <= tol_conf, (case, a['text'], 'confidence', a['confidence'], e['confidence'])
        for key in ('x', 'y', 'w', 'h'):
            assert abs(a['bbox'][key] - e['bbox'][key]) <= tol_box, (case, a['text'], 'bbox', key, a['bbox'], e['bbox'])
    checked.append(case)

assert checked, f'no golden cases checked in {golden_dir}'
print(f"golden baseline matched: {', '.join(checked)}")
print('timings below are machine-specific/indicative (golden files exclude timings):')
for case in checked:
    d = json.loads((results_dir / f'{case}.json').read_text())
    print(f"  {case}: load={d['load_ms']:.1f}ms cold={d['cold_run_ms']:.1f}ms "
          f"warm_median={d['warm_median_ms']:.1f}ms rss={d['proc_stats_after']['peak_rss_kb']}kB "
          f"results={d['result_count']}")
print('validation assertions passed')
PY
# 6. Optional quick checks on committed reference CS2 HUD screenshots.
if [ "$WITH_SCREENSHOTS" = "1" ]; then
  SCREENSHOT_DIR="$ROOT/scripts/ocr/baselines/screenshots"
  for name in csscreen1.jpg 1080p-2kills-cs2-screen.jpg 3kills-1080p-screen.jpg; do
    out="$RESULTS_DIR/screenshot_${name%.jpg}.json"
    run_case "screenshot_${name%.jpg}" small "$SCREENSHOT_DIR/$name" --threads 2 --min-conf 0.5 --warmup 0 --runs 1
  done
  "$PYTHON_BIN" - "$RESULTS_DIR" <<'PY'
import json, pathlib, sys
root = pathlib.Path(sys.argv[1])
for name in ['screenshot_csscreen1', 'screenshot_1080p-2kills-cs2-screen', 'screenshot_3kills-1080p-screen']:
    d = json.loads((root / f'{name}.json').read_text())
    assert d['result_count'] >= 5, (name, 'expected HUD text results', d['result_count'])
    top = sorted(d['results'], key=lambda r: -r['confidence'])[:8]
    print(f"{name}: {d['result_count']} results, cold={d['cold_run_ms']:.1f}ms; sample: " +
          ' | '.join(r['text'] for r in top))
print('reference screenshot checks passed (non-golden quick check)')
PY
fi
