# Rules/parity fixtures

`cs2-2025.12.json` is an **anonymized, compact parity fixture** reconstructed
from the local 12-demo validation summary (`eval/ggsc/results.md`, gitignored;
raw demos, SteamIDs and player data are never committed). It stores:

- corpus/evidence counters (rounds, outcomes, bomb events, exact validation
  counts such as 1,222/1,222 loss-bonus observations and 2,365/2,370 next-money
  transitions);
- synthetic loss-bonus winner sequences with expected payments across
  regulation halves, overtime resets and win reductions;
- synthetic next-money transition cases (wins/objective/defuse/plant/T timeout
  zero/dead T/CT team bonus/teamkill/cap);
- kill-award table cases;
- loadout/affordability template cases.

The core test `calibration::tests::committed_parity_fixture_passes_builtin_model`
and `gegenschlag-core::calibration::run_parity` evaluate this fixture against
the active versioned `EconomyModel`; when rules or prices are intentionally
recalibrated for a patch, bump/extend the fixture and run parity before
shipping. Never add raw demos or real player identifiers here.
