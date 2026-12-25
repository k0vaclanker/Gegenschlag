#!/usr/bin/env python3
"""Local-only probe for weapon killfeed icon extraction prerequisites.

Checks the local CS2 install for the `pak01_dir.vpk` directory index needed to
locate HUD/killfeed icon resources, reports exact blockers, and validates an
optional icon template manifest through `gegenschlag-vision icon-check`. Never
downloads anything, modifies game files, reads old GGSC assets, or performs
network access.

Exit status is 0 when a manifest check succeeded (or `--allow-blocked` is set),
otherwise 2 when extraction prerequisites are still blocked.
"""
from __future__ import annotations

import argparse
import json
import os
import pathlib
import subprocess
import sys

DEFAULT_GAME = pathlib.Path(
    "/home/k0valik/.steam/debian-installation/steamapps/downloading/730/game"
)


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--game-dir", default=os.environ.get("CS2_GAME_DIR", str(DEFAULT_GAME)))
    ap.add_argument("--source2viewer-cli", default=os.environ.get("SOURCE2VIEWER_CLI"))
    ap.add_argument("--manifest", help="optional icon manifest JSON to validate with gegenschlag-vision")
    ap.add_argument("--cli-bin", default=str(pathlib.Path(__file__).resolve().parents[2] / "target/release/gegenschlag-vision"))
    ap.add_argument("--allow-blocked", action="store_true")
    args = ap.parse_args()

    game = pathlib.Path(args.game_dir)
    csgo = game / "csgo"
    dir_vpk = csgo / "pak01_dir.vpk"
    core_dir = game / "core" / "pak01_dir.vpk"
    chunks = sorted(csgo.glob("pak01_[0-9][0-9][0-9].vpk")) if csgo.is_dir() else []
    maps = sorted((csgo / "maps").glob("*.vpk")) if (csgo / "maps").is_dir() else []
    s2v = pathlib.Path(args.source2viewer_cli) if args.source2viewer_cli else None

    blockers = []
    if not game.is_dir():
        blockers.append(f"game_dir_missing:{game}")
    if not dir_vpk.is_file():
        blockers.append(f"missing_csgo_pak01_dir_vpk:{dir_vpk}")
    if s2v is None:
        blockers.append("source2viewer_cli_not_configured (--source2viewer-cli or SOURCE2VIEWER_CLI)")
    elif not s2v.is_file():
        blockers.append(f"source2viewer_cli_missing:{s2v}")

    report = {
        "kind": "weapon-icon-extraction-probe",
        "gameDir": str(game),
        "localOnly": True,
        "csgoPak01Dir": {"path": str(dir_vpk), "present": dir_vpk.is_file()},
        "corePak01Dir": {"path": str(core_dir), "present": core_dir.is_file()},
        "csgoPakChunkCount": len(chunks),
        "mapVpkCount": len(maps),
        "source2ViewerCli": {
            "configured": args.source2viewer_cli is not None,
            "path": str(s2v) if s2v else None,
            "present": bool(s2v and s2v.is_file()),
        },
        "blockers": blockers,
        "status": "blocked_missing_pak01_dir" if any(b.startswith("missing_csgo_pak01_dir_vpk") for b in blockers) else ("ready_for_manifest_extraction" if not blockers else "blocked"),
        "notes": [
            "CS2 maps/VPK chunks present locally are not sufficient without the pak01_dir.vpk directory index.",
            "Real extracted icons should live under gitignored eval/vision/icons/; only small synthetic placeholder fixtures are committed.",
            "Old prior-art GGSC weapon_icons assets are reference-only and are never copied.",
        ],
        "manifestCheck": None,
    }

    if args.manifest:
        cli = pathlib.Path(args.cli_bin)
        if not cli.is_file():
            report["manifestCheck"] = {"ok": False, "error": f"missing CLI binary: {cli}"}
        else:
            proc = subprocess.run(
                [str(cli), "icon-check", "--manifest", args.manifest, "--compact"],
                text=True,
                capture_output=True,
            )
            if proc.returncode == 0:
                report["manifestCheck"] = {"ok": True, "output": json.loads(proc.stdout)}
            else:
                report["manifestCheck"] = {"ok": False, "error": proc.stderr.strip()}
    print(json.dumps(report, indent=2, sort_keys=True))
    ok = (not blockers) or args.allow_blocked
    if args.manifest and not (report["manifestCheck"] or {}).get("ok"):
        return 1
    return 0 if ok else 2


if __name__ == "__main__":
    sys.exit(main())
