# Gegenschlag ruleset `cs2-2025.12`

Versioned, pure CS2 round-economy rules and item prices implemented in
`gegenschlag-core::rules` / `gegenschlag-core::loadout`. No runtime network
fetch; rules are recomputable and versioned via `rulesetVersion`.

Sources/evidence:

- Clean-room reconstruction validated against 12 locally held CS2 demos
  (249 rounds, 498 team-rounds, 1,647 kills; raw demos are not committed).
  Summary evidence: income transitions 2,365/2,370 exact (99.8%, 5 known
  post-round timing edge mismatches); loss-bonus observations 1,222/1,222
  exact.
- Public Valve GSI documentation and community field schemas (local extracts
  used for static design); real Windows live GSI payloads remain to be
  validated in a later slice.
- CS2 buy-menu USD prices (integers). Naive item-price sums matched observed
  freeze-end `current_equip_value` only 56.6% of the time (saved items,
  armor/bomb/equipment-value quirks), so prices/templates are used for
  affordability estimates with explicit assumptions and confidence, not as
  ground truth for observed loadout value.

## Round start money / half boundaries

- Regulation halves start at rounds **1** and **13** with **$800**.
- Overtime starts at round **25**, then new OT halves every 3 rounds
  (**25, 28, 31, ...**) with **$12,500**.
- All players reset money/loadout at half start.
- `start_money_for_round(round)` returns `Some(800)`, `Some(12500)` or `None`
  (not a half start).

## Round win rewards

- Elimination or time expiry win: **$3,250** (each winning player).
- Bomb detonation or defuse win: **$3,500** (each winning player).
- Defuser individual bonus: **+$300**.
- Planter individual bonus: **+$300** (credited on plant, including
  post-round plant events assigned to the round).

## Loss bonus

Sequence values: **$1,400 / $1,900 / $2,400 / $2,900 / $3,400**.

State per team side is `(last_paid: Option<i32>, consecutive_wins: u32)` and
resets at each half start (rounds 1, 13, 25, 28, ...):

- On a loss:
  - if it is the first loss of a half (first round of half): **$1,900**
    (pistol-loss override);
  - else if `last_paid` is `None` (no prior loss since half reset): **$1,400**;
  - else if the team had 0 consecutive wins (i.e. previous round was also a
    loss): `min(3400, last_paid + 500)`;
  - else (lost after one or more wins): `max(1400, last_paid - 500 * consecutive_wins)`.
  - store the paid value as `last_paid`, reset `consecutive_wins = 0`.
- On a win: `consecutive_wins += 1` (`last_paid` unchanged).

Additional loss-side rules:

- **T planted + CT defused**: every T player receives **+$600** on top of
  loss bonus.
- **T timeout with no plant**: CT wins by time and bomb was not planted:
  - alive T players receive **$0 round-end income** (no loss bonus or other
    round-end income; kill awards already credited are retained);
  - dead T players still receive their normal loss bonus.
- **CT teamwide kill bonus**: each CT player receives **+$50 for every T
  player death in the round** (any cause, win or lose).
- **Money cap**: **$16,000**.

## Kill awards

Credited immediately at kill time (including post-round kills before the
next round starts), capped by the money cap.

| Weapon group | Award |
| --- | --- |
| Pistol / Rifle / LMG / Grenade | $300 |
| SMG (MP9, MAC-10, MP7, MP5-SD, UMP-45, PP-Bizon) | $600 |
| P90 | $300 |
| Shotgun (Nova, MAG-7, Sawed-Off) | $900 |
| XM1014 | $300 |
| AWP / Zeus x27 / taser | $100 |
| Knife | $1,500 |
| Teamkill | -$300 |
| World / `planted_c4` | $0 |

Canonicalization strips a leading `weapon_` and normalizes demo/GSI aliases
(e.g. `usp_silencer`, `m4a1_silencer`, `mp5sd`, `incgrenade`). Unknown
weapons yield $0 with an explicit unknown rather than a rifle-class default.

## Round income ledger (`compute_round_income`)

Input per player: side, alive, won, round end reason, planted/defused,
defuser/planter identity, CT T-deaths count, kill awards earned, late
plant/kill awards. The pure function produces ordered income lines:

1. Win reward (elimination/time $3,250 or objective $3,500) + defuser +$300.
2. Loss bonus (per state above) + T defused-bomb +$600; timeout-no-plant
   alive T zeroes round-end loss income.
3. Planter +$300 (if not already represented).
4. CT teamwide `$50 * T deaths`.
5. Kill awards (retained even on timeout-zero).
6. Cap at $16,000.

The engine's live projection uses the same rules with transparent branches
(`ifWin`/`ifLoss`) and marks unknown kill awards/objective details as
assumptions.

## Buy affordability and loadout classification

- Weapon/item price table (`cs2-2025.12`, USD integers):
  - Pistols: Glock-18 200, USP-S 200, Dual Berettas 300, P250 300, Tec-9 500,
    Five-SeveN 500, CZ75-Auto 500, Desert Eagle 700, R8 Revolver 600.
  - SMG: MP9 1250, MAC-10 1050, MP7 1500, MP5-SD 1500, UMP-45 1200, P90 2350,
    PP-Bizon 1400.
  - Rifles: Galil AR 1800, FAMAS 2050, AK-47 2700, M4A1-S 2900, M4A4 3000,
    SSG 08 1700, SG 553 3000, AUG 3300, AWP 4750, G3SG1 5000, SCAR-20 5000.
  - Shotguns: Nova 1050, XM1014 2000, MAG-7 1300, Sawed-Off 1100.
  - LMG: Negev 1700, M249 5200.
  - Grenades: HE 300, Flashbang 200, Smoke 300, Molotov 400, Incendiary 600,
    Decoy 50.
  - Gear: Zeus x27 200, Kevlar 650, Helmet 350, Defuse Kit 400.
- Templates have ordered slots; each slot is a list of alternatives; each
  alternative is a group of items that must all be owned/bought. Remaining
  cost subtracts owned items (weapons/armor/helmet/kit).
- Individual affordability tags are checked `full` -> `gun` (half) ->
  `force` -> `eco`, using remaining cost against known money.
- Team tag from individual tags: `full` if >=4 full; `half` if
  full+gun >= 3; `force` if >=1 full/gun or >=2 force; else `eco`.
- **Affordability is not intent.** On the local demo corpus, all 21 actual
  eco team-rounds could afford at least a force template and 25/60 actual
  force teams averaged >= $3,000 start money. Suggestions therefore state
  assumptions/confidence and are manually overridable; observed loadout
  classification is separate from affordability.

## Manual overrides and provenance

- Sources: `gsi`, `manual`, `vision`, `inferred`, `rules`, `unknown`.
- Confidence: `high`, `medium`, `low`, `unknown`.
- Merge precedence: GSI direct facts (local player/observed allplayers) >
  manual > vision > inferred/rules. Conflicts are surfaced, not silently
  dropped.
- Enemy/team values unavailable from live GSI default sections are explicit
  unknowns (`value: null`) unless manually entered/estimated.


## Slice 2: versioned tables, parity fixture and calibration seam

- **Pure data tables:** `gegenschlag-core::rules::{RuleTable, PriceTable}`
  hold the validated constants/prices as serializable versioned data. Existing
  pure functions (`loss_bonus_for`, `LossBonusTracker`, `compute_round_income`,
  `kill_award`, `apply_money_cap`, `item_price`) remain and delegate to the
  default tables; `_with` variants (`record_round_with`,
  `preview_loss_paid_with`, `compute_round_income_with`,
  `remaining_cost_with_prices`, `classify_individual_with_prices`) consume an
  explicit table/model. `rules.get` exposes the active tables.
- **Committed parity fixture:** `fixtures/parity/cs2-2025.12.json` is a compact
  anonymized reconstruction of the corpus evidence (12 demos / 249 rounds /
  498 team-rounds / 1,647 kills; 1,222/1,222 loss-bonus observations exact;
  2,365/2,370 next-money transitions exact; 450 non-pistol team-rounds; 21/21
  actual eco teams could afford a force template; 25/60 force teams averaged
  >= $3,000). It contains only synthetic team labels and representative cases
  (loss ladder, half/OT resets, win reductions, win/objective/defuse/plant/
  T-defused/T-timeout/dead-T/CT-bonus/teamkill/cap/case grid, kill awards,
  loadout/team tags). `calibration::run_parity` evaluates it against the active
  `EconomyModel` in CI; never commit raw demos or real identifiers.
- **Calibration overlay seam:** optional local `<dataDir>/calibration.json`
  (documented in `docs/protocol.md` §8) can adjust the versioned rule/price
  tables and behavioral priors/drop tuning with a `rulesetVersion` guard and
  validation. It is loaded at engine startup without network access; invalid
  overlays fall back to built-ins with a `CALIBRATION_INVALID` warning.
- **Actual observed loadout vs affordability:** `classify_loadout_with_prices`
  returns both an observed-loadout summary (structural tag, weapon/primary/
  utility counts, armor/helmet/kit, equipment value) and an affordability
  summary (tag + remaining full/gun/force template cost + owned items). Team
  `buyMetrics` keeps actual/affordability tag distributions and derived team
  tags separate from the legacy `team.buyTag` hint. Affordability remains
  capability, never intent.
- **Per-round/player ledger/history:** `gegenschlag-core::ledger` builds one
  `LedgerEntry` per observed completed round using the versioned rules:
  observed winner/side/outcome, inferred reason/bomb state/planted/defused,
  recorded loss-bonus payments, per-player income lines, estimated income and
  next money, observed money delta and explicit reconciliation. Unobservable
  facts (defuser/planter identity, T deaths, kill weapon awards) stay explicit
  assumptions/unknowns; observed `round_kills` produce a low-confidence $300/
  kill estimate, and residual observed money difference is surfaced in
  `reconciliation`.
- **Deterministic replay:** `session.replay` runs the same derivation pipeline
  over stored raw payloads and returns `snapshot`, `summary`, per-payload
  `frames`, `events` and `rounds`; `events.ndjson` is recomputable from stored
  payloads. Loss-bonus state is hydrated from `map.round_wins` when the session
  started mid-match.
- **Suggestions and enemy priors:** real team buy, force/save and drop
  suggestions use known/manual team state, calibrated safety buffer/weapon
  priority and enemy manual/prior context. Enemy priors come from versioned
  low-confidence transparent buckets (`pistol`/`early`/`mid`/`late`) with
  ranges/probabilities; manual enemy inputs feed them as `manual`/`inferred`
  values into suggestions/projection context without overriding direct
  GSI/manual facts.
- **Manual overrides through calculations:** manual local/team/teammate/enemy
  fields feed snapshot values, loadout/team metrics, ledger player entries,
  enemy priors, suggestions and projection branches (with conflicts preserved
  for GSI-precedence fields).
- **Vision:** trait/type/stub only (`vision.status` false); reserved
  `vision.observation` shape documented in `docs/protocol.md` §8, no model/
  capture/OCR dependencies.
