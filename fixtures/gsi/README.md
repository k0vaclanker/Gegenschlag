# Synthetic GSI payloads

No real players, SteamIDs or tokens. IDs are synthetic (`765611980000000xx`, `alice`/`bob`).
Tests inject an `auth.token` block when auth is required, or run the engine
with `--no-auth` for fixture bypass.

Recorded (anonymized, representative) real one-user payloads mined from
`GGSC_TestTool` live under [`recorded-ggsc-testtool/`](recorded-ggsc-testtool/README.md)
with provenance/manifest/coverage notes. They include delta-style `previously`/
`added` blocks, spectating (`player.steamid != provider.steamid`), menu partial
payloads and recorded quirks; no raw `allplayers`/observer/bomb/positions.
