# Synthetic saved-session fixtures

`slice6-session/` is a fully synthetic persisted session directory (format 0)
with no real IDs/names/raw demos: 4 completed rounds (CT local `alice` plus
synthetic teammates, sparse noisy scoreboard rows in `observations.ndjson`,
one round-4 kill observation, and a notes-only `overrides.json`). It is copied
into a temporary data directory by engine integration/runtime tests and used
by protocol fixture `slice6.jsonl` validation examples.

Files match the real session store layout:

- `meta.json` — `SessionMeta` fields
- `payloads.ndjson` — `{seq, receivedAtMs, raw}` GSI payload log
- `observations.ndjson` — normalized `EconomyObservationBatch` lines
- `overrides.json` — manual override object

Real demo-derived sessions must stay under gitignored `eval/`, never here.
