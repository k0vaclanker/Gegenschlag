#!/usr/bin/env python3
"""Build anonymized representative GSI fixtures from a local GGSC_TestTool clone.

Source: https://github.com/k0valik/GGSC_TestTool (MIT) at commit
725dbeb2983f5f37e5715563ac8e907b0cd88cb9, directory gsi_integration/.

The tool captured real one-player CS2 GSI payloads (17 passive JSON snapshots)
plus hand-authored/annotated fixtures (.bak / commented / god_gsi). We copy a
representative subset, strip UTF-8 BOM, remove annotation/comment keys, and
anonymize real player names/SteamIDs deterministically. Original and output
SHA-256 hashes are recorded in manifest.json.

Usage:
  python3 scripts/fixtures/build_ggsc_testtool_fixtures.py \
      --source prior-art/GGSC_TestTool/gsi_integration \
      --out fixtures/gsi/recorded-ggsc-testtool
"""
import argparse
import hashlib
import json
import pathlib
import re

SOURCE_REPO = "https://github.com/k0valik/GGSC_TestTool"
SOURCE_COMMIT = "725dbeb2983f5f37e5715563ac8e907b0cd88cb9"
SOURCE_DIR = "gsi_integration"
LICENSE = "MIT"

# No real names/SteamIDs are embedded in this script. The anonymizer builds a
# deterministic role/encounter-order map from the source files: the first
# provider SteamID becomes local_player, the next distinct player block SteamID
# becomes spectated_player, further distinct players become player_3/player_4.
PROVIDER_ID = "76561198000000001"
PROVIDER_NAME = "local_player"


def build_anon_context(paths):
    """First pass: assign synthetic SteamIDs/names deterministically."""
    ids = {}
    names = {}
    order = [PROVIDER_ID]
    name_order = [PROVIDER_NAME]
    # Seed provider/local from the first payload provider block.
    for path in paths:
        try:
            obj = json.loads(path.read_bytes().decode("utf-8-sig"))
        except Exception:
            continue
        prov = obj.get("provider") if isinstance(obj.get("provider"), dict) else None
        if prov and isinstance(prov.get("steamid"), str) and prov["steamid"]:
            real = prov["steamid"]
            if real not in ids:
                ids[real] = PROVIDER_ID
            break

    def name_for(real_id, real_name):
        synthetic_id = ids.get(real_id) or (PROVIDER_ID if real_id == PROVIDER_ID else None)
        if synthetic_id == PROVIDER_ID:
            base = PROVIDER_NAME
        else:
            # numbered by synthetic SteamID suffix
            base = "player_" + synthetic_id[-1]
        if real_name and real_name not in names:
            names[real_name] = base
        return names.get(real_name, base)

    def visit(obj, current_player_name=None):
        if isinstance(obj, dict):
            sid = obj.get("steamid")
            nm = obj.get("name")
            if isinstance(sid, str) and sid and ("provider" in obj or "name" in obj or "team" in obj):
                if sid not in ids:
                    idx = len(ids) + 1
                    synthetic = f"7656119800000000{idx}" if idx < 10 else f"765611980000000{idx}"
                    ids[sid] = synthetic
                    order.append(synthetic)
                    role = "spectated_player" if idx == 2 else f"player_{idx}"
                    if isinstance(nm, str) and nm:
                        names[nm] = role
                elif isinstance(nm, str) and nm and nm not in names:
                    synthetic = ids[sid]
                    if synthetic == PROVIDER_ID:
                        names[nm] = PROVIDER_NAME
                    else:
                        idx = int(synthetic[-1])
                        names[nm] = "spectated_player" if idx == 2 else f"player_{idx}"
            for k, v in obj.items():
                visit(v, nm if isinstance(nm, str) else current_player_name)
        elif isinstance(obj, list):
            for v in obj:
                visit(v, current_player_name)

    # Walk selected files in copy order.
    for path in paths:
        try:
            obj = json.loads(path.read_bytes().decode("utf-8-sig"))
        except Exception:
            continue
        # collect provider/player ids first so provider mapped even if no name
        visit(obj)
    return ids, names


# Representative raw recorded payloads (category, original file, output file, notes).
RECORDED = [
    ("round-over-spectating-other", "GSI_20250820_183056.json",
     "rec-01-round-over-spectating-other.json",
     "round.phase=over, win_team=CT; player block is a different SteamID than provider (spectated other player); previously.player.state.money delta; casual de_dust2 round 8; no bomb field"),
    ("freezetime-local-added-weapon", "GSI_20250820_183101.json",
     "rec-02-freezetime-local-added-weapon.json",
     "round.phase=freezetime; local player block; added.player.weapons.weapon_4=true; previously.player.state money/equip_value delta; full weapons incl. knife_t/glock/smoke/ak47/flashbang"),
    ("live-unchanged-weapons-delta", "GSI_20250820_183106.json",
     "rec-03-live-unchanged-weapons-delta.json",
     "round.phase=live; player block omits weapons (delta/unchanged) while previously.player.weapons has old slot states; demonstrates sparse delta semantics"),
    ("live-observer-slot-change", "GSI_20250820_183111.json",
     "rec-04-live-observer-slot-change.json",
     "round.phase=live; full player block; previously.player.observer_slot changed 18->17; observer_slot can exceed 9 in casual"),
    ("live-menu-activity-dead-zeroed", "GSI_20250820_183251.json",
     "rec-05-live-menu-activity-dead-zeroed.json",
     "map.round=9 live score 7-2 / loss streaks 1,3; player.activity=menu, health 0, armor 0, money 0, weapons {}; previously.player.activity=playing"),
    ("menu-partial-sections-removed", "GSI_20250820_183256.json",
     "rec-06-menu-partial-sections-removed.json",
     "payload with only provider+player identity/activity (menu); map and round removed; previously.map=true, previously.round=true, previously.player holds last full state"),
    ("warmup-local-full-weapons", "GSI_20250820_183702.json",
     "rec-07-warmup-local-full-weapons.json",
     "map.phase=warmup on de_mirage round 0; round block absent (round.phase defaults unknown); full weapons incl. molotov; previously weapon states"),
    ("warmup-health-armor-change", "GSI_20250820_183717.json",
     "rec-08-warmup-health-armor-change.json",
     "warmup live-ish player health 59 armor 99 after damage, round_kills 1, weapons full; previously.player state delta"),
    ("warmup-utility-used-weapons-shrink", "GSI_20250820_183727.json",
     "rec-09-warmup-utility-used-weapons-shrink.json",
     "warmup player weapons list shrinks (flash/molotov removed after use); round_kills=1; match_stats assists=1"),
    ("warmup-taser-added", "GSI_20250820_183732.json",
     "rec-10-warmup-taser-added.json",
     "warmup added.player.weapons.weapon_4=true with weapon_taser (weapon type omitted/None? inspect); previously.player.state.equip_value 4800->4400"),
    ("warmup-death-zero-weapons", "GSI_20250820_183747.json",
     "rec-11-warmup-death-zero-weapons.json",
     "warmup health 0 armor 0 deaths 1 round_kills 3 weapons {}"),
    ("menu-partial-map-removed-previous-state", "GSI_20250820_183752.json",
     "rec-12-menu-partial-map-removed-previous-state.json",
     "menu payload with map removed (previously.map=true) and previously.player full last state incl. weapons {}"),
]

# Curated / hand-edited fixtures from the same tool directory (valid JSON that
# was clearly derived/annotated rather than raw passive capture). We copy a
# compact representative subset with comment keys removed.
CURATED = [
    ("curated-bomb-planted-added-round", "live_bombplanted.json.bak",
     "curated-01-bomb-planted-added-round.json",
     "hand-edited capture: round.phase=live, round.bomb=planted, added.round.bomb=true, previously weapon state swap; map.mode casual; player local"),
    ("curated-god-gsi-bomb-and-winner", "god_gsi.json",
     "curated-02-bomb-planted-and-win-team.json",
     "hand-edited/annotated: round.phase=live with bomb=planted and win_team=T simultaneously; added.round.bomb=true; previously.contains map/round booleans; no weapons block"),
    ("curated-freezetime-warmup-previous", "phase_round_live_freezetime.json.bak",
     "curated-03-freezetime-warmup-previous.json",
     "hand-edited: round.phase=freezetime, previously.map.phase=warmup, added.player weapons ammo fields; player dead->alive state delta; no bomb"),
    ("curated-round-over-player-switch", "over_winner.json.bak",
     "curated-04-round-over-player-switch.json",
     "hand-edited: round.phase=over win_team=T; player block is different SteamID/name than provider style; previously.player is another player (old identity), added weapons/xpoverload; casual round 1"),
    ("curated-round-over-no-player", "over_winner.json",
     "curated-05-round-over-no-player.json",
     "hand-authored minimal payload: provider+map+round only (no player block); over win_team=T; casual de_dust2 round 1"),
    ("curated-live-no-player", "example_live.json",
     "curated-06-live-no-player.json",
     "hand-authored minimal payload: provider+map+round live only; no player block; casual round 9"),
]


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def replace_in_obj(obj, mapping, name_mapping):
    # mapping/name_mapping are deterministic synthetic maps built from source.
    if isinstance(obj, dict):
        out = {}
        for k, v in obj.items():
            if k.startswith("_") and ("comment" in k.lower() or k.startswith("_parent")):
                continue
            if k in ("steamid",) and isinstance(v, str):
                out[k] = mapping.get(v, v)
            elif k == "name" and isinstance(v, str) and v in name_mapping:
                out[k] = name_mapping[v]
            else:
                out[k] = replace_in_obj(v, mapping, name_mapping)
        return out
    if isinstance(obj, list):
        return [replace_in_obj(v, mapping, name_mapping) for v in obj]
    if isinstance(obj, str) and obj in mapping:
        # spectarget / provider steamid-like string anywhere
        return mapping[obj]
    if isinstance(obj, str) and obj in name_mapping:
        return name_mapping[obj]
    return obj


def summarize_payload(obj):
    sections = list(obj.keys())
    player = obj.get("player") if isinstance(obj.get("player"), dict) else None
    mapd = obj.get("map") if isinstance(obj.get("map"), dict) else None
    roundd = obj.get("round") if isinstance(obj.get("round"), dict) else None
    return {
        "topLevelSections": sections,
        "hasMap": bool(mapd),
        "map": {
            "name": mapd.get("name") if mapd else None,
            "mode": mapd.get("mode") if mapd else None,
            "phase": mapd.get("phase") if mapd else None,
            "round": mapd.get("round") if mapd else None,
        } if mapd else None,
        "round": roundd,
        "player": {
            "steamid": player.get("steamid"),
            "name": player.get("name"),
            "activity": player.get("activity"),
            "team": player.get("team"),
            "observerSlot": player.get("observer_slot"),
            "hasState": "state" in player,
            "hasMatchStats": "match_stats" in player,
            "hasWeapons": "weapons" in player,
            "weaponNames": [w.get("name") for w in (player.get("weapons") or {}).values() if isinstance(w, dict)],
            "money": (player.get("state") or {}).get("money"),
            "health": (player.get("state") or {}).get("health"),
            "equipValue": (player.get("state") or {}).get("equip_value"),
        } if player else None,
        "hasAllPlayers": "allplayers" in obj,
        "hasAuth": "auth" in obj,
        "hasPreviously": "previously" in obj,
        "previouslyKeys": list(obj.get("previously").keys()) if isinstance(obj.get("previously"), dict) else None,
        "previouslyBoolKeys": [k for k, v in (obj.get("previously") or {}).items() if v is True] if isinstance(obj.get("previously"), dict) else [],
        "hasAdded": "added" in obj,
        "addedKeys": list(obj.get("added").keys()) if isinstance(obj.get("added"), dict) else None,
        "hasRoundWins": bool(mapd and "round_wins" in mapd),
        "hasPhaseCountdowns": "phase_countdowns" in obj,
        "hasRootBomb": "bomb" in obj,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--source", default="prior-art/GGSC_TestTool/gsi_integration")
    ap.add_argument("--out", default="fixtures/gsi/recorded-ggsc-testtool")
    args = ap.parse_args()
    src = pathlib.Path(args.source)
    out = pathlib.Path(args.out)
    out.mkdir(parents=True, exist_ok=True)
    entries = []
    # Build anonymization maps over selected files in copy order (no real IDs stored).
    selected_paths = [src / row[1] for row in RECORDED + CURATED]
    global STEAMID_MAP, NAME_MAP
    STEAMID_MAP, NAME_MAP = build_anon_context(selected_paths)

    def emit(kind, category, src_name, out_name, note):
        path = src / src_name
        raw = path.read_bytes()
        text = raw.decode("utf-8-sig")
        try:
            obj = json.loads(text)
        except json.JSONDecodeError:
            # Curated commented files are not eligible; skip them explicitly.
            raise SystemExit(f"{src_name} is not valid JSON; not eligible for copy")
        anon = replace_in_obj(obj, STEAMID_MAP, NAME_MAP)
        anon_bytes = (json.dumps(anon, ensure_ascii=False, indent=2, sort_keys=False) + "\n").encode("utf-8")
        (out / out_name).write_bytes(anon_bytes)
        entries.append({
            "category": category,
            "kind": kind,
            "originalFile": f"{SOURCE_DIR}/{src_name}",
            "originalSha256": sha256(raw),
            "originalBytes": len(raw),
            "originalHadUtf8Bom": raw.startswith(b"\xef\xbb\xbf"),
            "anonymizedFile": out_name,
            "anonymizedSha256": sha256(anon_bytes),
            "anonymizedBytes": len(anon_bytes),
            "notes": note,
            "summary": summarize_payload(anon),
        })

    for category, src_name, out_name, note in RECORDED:
        emit("recorded-passive", category, src_name, out_name, note)
    for category, src_name, out_name, note in CURATED:
        emit("curated-derived-or-hand-authored", category, src_name, out_name, note)

    # Catalog every original file examined (including skipped/invalid ones) for provenance.
    catalog = []
    for path in sorted(src.iterdir()):
        if not path.is_file():
            continue
        if path.name in ("Program.cs", "Program.cs.bak", "README.md", "GEMINI.md",
                         "IMPLEMENTATION_SUMMARY.md", "CS2GSIDataLogger.csproj",
                         "gamestate_integration_testlogger.cfg"):
            catalog.append({"file": f"{SOURCE_DIR}/{path.name}", "sha256": sha256(path.read_bytes()),
                            "bytes": path.stat().st_size, "role": "tool-source-or-doc", "copied": False})
            continue
        raw = path.read_bytes()
        status = "valid-json"
        detail = None
        try:
            json.loads(raw.decode("utf-8-sig"))
        except Exception as e:
            status = "invalid-json"
            detail = str(e)
        copied_as = None
        for _, orig, out_name, _ in RECORDED + CURATED:
            if orig == path.name:
                copied_as = out_name
        catalog.append({
            "file": f"{SOURCE_DIR}/{path.name}",
            "sha256": sha256(raw),
            "bytes": len(raw),
            "role": "gsi-fixture-or-snapshot",
            "jsonStatus": status,
            "jsonError": detail,
            "copiedAs": copied_as,
        })

    manifest = {
        "source": {
            "repository": SOURCE_REPO,
            "commit": SOURCE_COMMIT,
            "directory": SOURCE_DIR,
            "license": LICENSE,
            "note": "Reference-only mining of the user's own test tool; no C# code/assets/models copied into Gegenschlag.",
        },
        "anonymization": {
            "method": "deterministic role/encounter-order replacement; real identifiers are not present in this repo",
            "transformations": [
                "stripped UTF-8 BOM",
                "replaced provider/local SteamID and names with synthetic 7656119800000000x / local_player, spectated_player, player_N in encounter order",
                "removed _*comment/_parentcomment annotation keys in curated files",
                "reformatted JSON (2-space indent, trailing newline)",
                "original sha256 and original BOM flag recorded for every copied file (original files stay local/gitignored)",
            ],
        },
        "coverageSummary": {
            "recordedPassiveCount": len(RECORDED),
            "curatedCount": len(CURATED),
            "sectionsObservedInRecorded": ["provider", "map", "round (optional/absent in menu/warmup)", "player (optional/absent)", "previously", "added"],
            "sectionsAbsentInAllRecorded": ["allplayers", "auth", "phase_countdowns", "bomb (root)", "allgrenades", "player_position", "position/forward", "tournamentdraft", "map.round_wins"],
            "note": "Recorded files came from a one-user GSI cfg (provider,map,round,player_*) and contain no observer/allplayers sections, no root bomb object, no phase countdowns and no positions.",
        },
        "entries": entries,
        "allSourceFilesExamined": catalog,
    }
    (out / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")
    print(f"wrote {len(entries)} fixtures + manifest.json + catalog {len(catalog)} files to {out}")
    for e in entries:
        print(f"  {e['anonymizedFile']} <- {e['originalFile']} ({e['originalBytes']} B, bom={e['originalHadUtf8Bom']})")


if __name__ == "__main__":
    main()
