#!/usr/bin/env bash
# Manual-only: download/verify the pinned PaddlePaddle PP-OCRv6 model repos used
# for provenance inspection into gitignored prior-art/hf-models/. Never run in
# CI and never download models at application runtime.
#
# Optional setup for the Hugging Face CLI:
#   uv venv --python 3.12 .venv
#   uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock
#
# Set SKIP_DOWNLOAD=1 to verify already-downloaded local files offline.
set -euo pipefail

ROOT="$(git rev-parse --show-toplevel 2>/dev/null || true)"
[ -n "$ROOT" ] || { echo "error: run from inside a clone of the Gegenschlag repository" >&2; exit 1; }
PYTHON_BIN="${PYTHON_BIN:-python3}"
command -v "$PYTHON_BIN" >/dev/null 2>&1 || { echo "error: python3 is required (sudo apt-get install -y python3)" >&2; exit 1; }
PINS="${MODEL_PINS:-$ROOT/scripts/ocr/MODEL_PINS.json}"
OUT_DIR="${HF_MODELS_DIR:-$ROOT/prior-art/hf-models}"
[ -f "$PINS" ] || { echo "error: missing pin manifest: $PINS" >&2; exit 1; }

HF_BIN="${HF_BIN:-}"
if [ "${SKIP_DOWNLOAD:-0}" != "1" ]; then
  if [ -z "$HF_BIN" ]; then
    if [ -x "$ROOT/.venv/bin/hf" ]; then
      HF_BIN="$ROOT/.venv/bin/hf"
    elif command -v hf >/dev/null 2>&1; then
      HF_BIN="$(command -v hf)"
    else
      echo "error: Hugging Face CLI not found (no .venv/bin/hf and no 'hf' on PATH)." >&2
      echo "Setup: uv venv --python 3.12 .venv && uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock" >&2
      echo "Or set HF_BIN=/path/to/hf. To verify already-downloaded files offline run with SKIP_DOWNLOAD=1." >&2
      exit 1
    fi
  fi
  if [ ! -x "$HF_BIN" ]; then
    echo "error: HF_BIN is not executable: $HF_BIN" >&2
    echo "Setup: uv venv --python 3.12 .venv && uv pip install --python .venv/bin/python -r scripts/ocr/requirements.lock" >&2
    exit 1
  fi
fi

"$PYTHON_BIN" - "$PINS" "$OUT_DIR" "$HF_BIN" "${SKIP_DOWNLOAD:-0}" <<'PY'
import hashlib, json, pathlib, subprocess, sys
pins_path, out_dir, hf_bin, skip = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2]), sys.argv[3], sys.argv[4] == '1'
pins = json.loads(pins_path.read_text())
def sha(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for chunk in iter(lambda: f.read(1 << 20), b''):
            h.update(chunk)
    return h.hexdigest()
errors = []
for repo in pins['hf_repos']:
    dest = out_dir / repo['name']
    if not skip:
        print(f"downloading {repo['repo']} @ {repo['revision']} -> {dest}")
        proc = subprocess.run([hf_bin, 'download', repo['repo'], '--revision', repo['revision'], '--local-dir', str(dest)])
        if proc.returncode != 0:
            print(f"error: hf download failed for {repo['repo']}", file=sys.stderr)
            sys.exit(1)
    for fname, meta in repo['files'].items():
        path = dest / fname
        if not path.is_file():
            errors.append(f"missing {path} (run without SKIP_DOWNLOAD=1 and set up the HF CLI, or set HF_MODELS_DIR)")
            continue
        actual = sha(path)
        if actual != meta['sha256']:
            errors.append(f"sha256 mismatch: {path} expected {meta['sha256']} got {actual}")
        else:
            print(f"ok {repo['name']}/{fname}")
if errors:
    for err in errors:
        print(f"error: {err}", file=sys.stderr)
    sys.exit(1)
print(f"HF model inspection files verified under {out_dir}")
PY
