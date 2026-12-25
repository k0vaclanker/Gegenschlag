# Weapon killfeed icon templates (manifest/provider seam)

No Valve-derived weapon icon assets are committed here and no old GGSC
`assets/weapon_icons` files are copied or reused.

## Local extraction status / blocker (2026-12-25)

The local partial Steam CS2 download under
`/home/k0valik/.steam/debian-installation/steamapps/downloading/730/game/`
has `csgo/maps/*.vpk` and 383 `csgo/pak01_0xx.vpk` chunk files, but **no
`csgo/pak01_dir.vpk` directory index** (only the small `core/pak01_dir.vpk`
shader index exists). Weapon HUD/killfeed icon resources are resolved through
the `csgo` package directory index, so templates cannot be located/extracted
yet. There is also no `dotnet`/`Source2Viewer-CLI` installed locally and the
interface is not available on Linux without a built VRF checkout. Run
`scripts/vision/probe-weapon-icons.py` for a local machine-readable report.

The pure scorer/provider seam lives in
`crates/gegenschlag-core/src/vision/icon.rs`:
`GrayImage`, `IconTemplate`, `IconTemplateSet::match_patch/find_in_roi`,
masked contrast-normalized ZNCC, scale search, confidence gating,
`IconTemplateProvider` and `IconTemplateManifest` validation.

## Synthetic placeholder fixture

`synthetic/` contains two hand-written 16x16 PGM test patterns and a valid
manifest (`synthetic/manifest.json`). They exist only to validate the manifest
schema and CLI `icon-check`; they are **not** real CS2 weapon icons and must not
be used for accuracy claims.

When a complete local CS2 install (with `pak01_dir.vpk`) and a pinned local
Source2Viewer/VRF build are available, extract killfeed icon textures to
gitignored `eval/vision/icons/<build>/`, convert to grayscale/alpha patches,
record per-template SHA-256 in a generated manifest, and run
`gegenschlag-vision icon-check --manifest <path>`. Real extracted icons remain
local-only unless policy explicitly allows committing them; keep the pinned
model/asset provenance/hash manifest in sync.
