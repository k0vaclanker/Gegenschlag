//! Versioned, pure Counter-Strike 2 economy rules and item price tables.
//!
//! Ruleset `cs2-2025.12`, validated against 12 locally held demos (raw demos
//! are not committed). See `docs/rules.md` for evidence and assumptions.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version identifier of the implemented rules/prices.
pub const RULESET_VERSION: &str = "cs2-2025.12";

/// Starting money for regulation halves (rounds 1 and 13).
pub const START_MONEY_REGULATION: i32 = 800;
/// Starting money for overtime halves (round 25, 28, 31, ...).
pub const START_MONEY_OVERTIME: i32 = 12_500;
/// Maximum player money.
pub const MONEY_CAP: i32 = 16_000;
/// Round win income for elimination or time expiry.
pub const WIN_REWARD_ELIMINATION: i32 = 3_250;
/// Round win income for bomb detonation or defuse.
pub const WIN_REWARD_OBJECTIVE: i32 = 3_500;
/// Individual defuser bonus.
pub const DEFUSER_BONUS: i32 = 300;
/// Individual planter bonus.
pub const PLANTER_BONUS: i32 = 300;
/// T-side award per player when T planted and CT defused.
pub const T_DEFUSED_BONUS: i32 = 600;
/// CT teamwide bonus per T player death in the round (each CT player).
pub const CT_TEAM_KILL_BONUS_PER_DEATH: i32 = 50;
/// Teamkill penalty.
pub const TEAMKILL_PENALTY: i32 = -300;
/// Loss-bonus ladder values.
pub const LOSS_LADDER: [i32; 5] = [1_400, 1_900, 2_400, 2_900, 3_400];
/// First-loss-of-half / pistol-loss override.
pub const PISTOL_LOSS_OVERRIDE: i32 = 1_900;

/// Side in the match.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "UPPERCASE")]
pub enum Side {
    /// Counter-Terrorists.
    CT,
    /// Terrorists.
    T,
}

impl Side {
    /// Uppercase short code (`CT`/`T`).
    pub fn as_str(self) -> &'static str {
        match self {
            Side::CT => "CT",
            Side::T => "T",
        }
    }

    /// Opposite side.
    pub fn opposite(self) -> Side {
        match self {
            Side::CT => Side::T,
            Side::T => Side::CT,
        }
    }

    /// Parse `CT`/`T` case-insensitively.
    pub fn parse(value: &str) -> Option<Side> {
        match value.trim().to_ascii_uppercase().as_str() {
            "CT" => Some(Side::CT),
            "T" => Some(Side::T),
            _ => None,
        }
    }
}

/// Round end reason as observed/assumed.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "snake_case")]
pub enum RoundEndReason {
    /// All T players eliminated.
    TKilled,
    /// All CT players eliminated.
    CtKilled,
    /// Bomb detonated.
    BombExploded,
    /// Bomb defused.
    BombDefused,
    /// Time ran out.
    TimeRanOut,
    /// Reason unknown.
    #[default]
    Unknown,
}

impl RoundEndReason {
    /// Whether the round win reward is the objective ($3,500) amount.
    pub fn is_objective(self) -> bool {
        matches!(
            self,
            RoundEndReason::BombExploded | RoundEndReason::BombDefused
        )
    }

    /// Winning team's per-player round reward.
    pub fn win_income(self) -> i32 {
        if self.is_objective() {
            WIN_REWARD_OBJECTIVE
        } else {
            WIN_REWARD_ELIMINATION
        }
    }

    /// Infer a reason from `round.win_team` and `round.bomb` strings when available.
    pub fn infer(win_team: Option<Side>, bomb_state: Option<&str>) -> RoundEndReason {
        let bomb = bomb_state.unwrap_or("").trim().to_ascii_lowercase();
        match win_team {
            Some(Side::T) if bomb == "exploded" => RoundEndReason::BombExploded,
            Some(Side::CT) if bomb == "defused" => RoundEndReason::BombDefused,
            Some(_) => RoundEndReason::Unknown,
            None => RoundEndReason::Unknown,
        }
    }
}

/// Regulation halves start at rounds 1 and 13; overtime starts at 25 and
/// repeats every 3 rounds (25, 28, 31, ...).
pub fn is_half_start(round: u32) -> bool {
    round == 1 || round == 13 || (round >= 25 && (round - 25).is_multiple_of(3))
}

/// Starting money when `round` is a half start; `None` otherwise.
pub fn start_money_for_round(round: u32) -> Option<i32> {
    if round == 1 || round == 13 {
        Some(START_MONEY_REGULATION)
    } else if round >= 25 && (round - 25).is_multiple_of(3) {
        Some(START_MONEY_OVERTIME)
    } else {
        None
    }
}

/// Pure loss-bonus calculator matching validated demo behavior.
///
/// `half_start` is true for the first round of each half (including OT halves).
#[allow(clippy::too_many_arguments)]
pub fn loss_bonus_for(
    last_paid: Option<i32>,
    consecutive_wins: u32,
    consecutive_losses: u32,
    half_start: bool,
) -> i32 {
    if half_start {
        return PISTOL_LOSS_OVERRIDE;
    }
    match last_paid {
        None => LOSS_LADDER[0],
        Some(last) if consecutive_losses == 0 => {
            // Lost after a win (or wins>0): reduce by 500 per consecutive win.
            let wins = consecutive_wins.max(1) as i32;
            (last - 500 * wins).max(LOSS_LADDER[0])
        }
        Some(last) => {
            // Consecutive loss: increase by 500 from last paid, capped at 3400.
            (last + 500).min(*LOSS_LADDER.last().unwrap())
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct SideLossState {
    last_paid: Option<i32>,
    consecutive_wins: u32,
}

impl SideLossState {
    fn reset(&mut self) {
        self.last_paid = None;
        self.consecutive_wins = 0;
    }

    fn preview_loss(&self, half_start: bool) -> i32 {
        if half_start {
            return PISTOL_LOSS_OVERRIDE;
        }
        match self.last_paid {
            None => LOSS_LADDER[0],
            Some(last) if self.consecutive_wins == 0 => {
                (last + 500).min(*LOSS_LADDER.last().unwrap())
            }
            Some(last) => (last - 500 * self.consecutive_wins as i32).max(LOSS_LADDER[0]),
        }
    }

    fn on_win(&mut self) {
        self.consecutive_wins += 1;
    }

    fn on_loss(&mut self, paid: i32) {
        self.last_paid = Some(paid);
        self.consecutive_wins = 0;
    }
}

/// Per-side loss-bonus tracker that resets at half starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LossBonusTracker {
    ct: SideLossState,
    t: SideLossState,
}

/// Result of recording a completed round.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LossBonusUpdate {
    /// Whether this round reset the half state.
    pub half_reset: bool,
    /// Loss bonus paid to CT if CT lost.
    pub ct_loss_paid: Option<i32>,
    /// Loss bonus paid to T if T lost.
    pub t_loss_paid: Option<i32>,
}

impl LossBonusTracker {
    /// Record a completed round using an explicit rule table.
    pub fn record_round_with(
        &mut self,
        rules: &RuleTable,
        round_number: u32,
        winner: Side,
    ) -> LossBonusUpdate {
        let half_reset = rules.is_half_start(round_number);
        if half_reset {
            self.reset();
        }
        let (mut ct_loss_paid, mut t_loss_paid) = (None, None);
        match winner {
            Side::CT => {
                self.ct.on_win();
                let paid =
                    rules.preview_loss_state(self.t.last_paid, self.t.consecutive_wins, half_reset);
                self.t.on_loss(paid);
                t_loss_paid = Some(paid);
            }
            Side::T => {
                self.t.on_win();
                let paid = rules.preview_loss_state(
                    self.ct.last_paid,
                    self.ct.consecutive_wins,
                    half_reset,
                );
                self.ct.on_loss(paid);
                ct_loss_paid = Some(paid);
            }
        }
        LossBonusUpdate {
            half_reset,
            ct_loss_paid,
            t_loss_paid,
        }
    }

    /// Loss bonus preview using an explicit rule table.
    pub fn preview_loss_paid_with(&self, rules: &RuleTable, side: Side, round_number: u32) -> i32 {
        let state = match side {
            Side::CT => &self.ct,
            Side::T => &self.t,
        };
        rules.preview_loss_state(
            state.last_paid,
            state.consecutive_wins,
            rules.is_half_start(round_number),
        )
    }
    /// Fresh tracker with no recorded rounds.
    pub fn new() -> Self {
        Self::default()
    }

    /// Reset both sides (e.g. at half start).
    pub fn reset(&mut self) {
        self.ct.reset();
        self.t.reset();
    }

    /// Whether any round has been recorded since the last reset.
    pub fn has_history(&self) -> bool {
        self.ct.last_paid.is_some()
            || self.t.last_paid.is_some()
            || self.ct.consecutive_wins > 0
            || self.t.consecutive_wins > 0
    }

    /// Record a completed round outcome and update loss state.
    pub fn record_round(&mut self, round_number: u32, winner: Side) -> LossBonusUpdate {
        let half_reset = is_half_start(round_number);
        if half_reset {
            self.reset();
        }
        let (mut ct_loss_paid, mut t_loss_paid) = (None, None);
        match winner {
            Side::CT => {
                self.ct.on_win();
                let paid = self.t.preview_loss(half_reset);
                self.t.on_loss(paid);
                t_loss_paid = Some(paid);
            }
            Side::T => {
                self.t.on_win();
                let paid = self.ct.preview_loss(half_reset);
                self.ct.on_loss(paid);
                ct_loss_paid = Some(paid);
            }
        }
        LossBonusUpdate {
            half_reset,
            ct_loss_paid,
            t_loss_paid,
        }
    }

    /// Loss bonus that `side` would receive if it lost `round_number`,
    /// assuming `side`'s state reflects all prior completed rounds.
    pub fn preview_loss_paid(&self, side: Side, round_number: u32) -> i32 {
        let state = match side {
            Side::CT => &self.ct,
            Side::T => &self.t,
        };
        state.preview_loss(is_half_start(round_number))
    }
}

/// Canonicalize a CS2/demo weapon or item name to either a rules key or GSI
/// key used by the award table. Returns lowercase no-`weapon_` key.
pub fn canonical_weapon_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    lower
        .strip_prefix("weapon_")
        .unwrap_or(&lower)
        .replace(['-', ' '], "_")
}

/// Individual kill award for a weapon; teamkills are -$300, unknown weapons $0.
///
/// `world`/`planted_c4` deaths pass `None` for attacker (award 0); passing
/// `planted_c4`/`world` as weapon also yields 0.
pub fn kill_award(weapon: &str, is_teamkill: bool) -> i32 {
    if is_teamkill {
        return TEAMKILL_PENALTY;
    }
    let key = canonical_weapon_key(weapon);
    match key.as_str() {
        // Pistols
        "glock" | "usp_silencer" | "usp" | "elite" | "dual_berettas" | "p250" | "tec9"
        | "fiveseven" | "cz75a" | "deagle" | "revolver" => 300,
        // SMGs (exception: P90 is $300)
        "mp9" | "mac10" | "mp7" | "mp5sd" | "ump45" | "bizon" => 600,
        "p90" => 300,
        // Rifles
        "ak47" | "m4a1_silencer" | "m4a1" | "galilar" | "famas" | "ssg08" | "sg556" | "aug"
        | "scar20" | "g3sg1" => 300,
        // LMGs
        "negev" | "m249" => 300,
        // Shotguns (exception: XM1014 is $300)
        "nova" | "mag7" | "sawedoff" => 900,
        "xm1014" => 300,
        // Snipers / taser
        "awp" | "zeus" | "taser" | "zeusx27" => 100,
        // Knife
        "knife" | "knife_t" | "knife_ct" => 1500,
        // Grenades
        "hegrenade" | "inferno" | "molotov" | "incgrenade" | "flashbang" | "smokegrenade"
        | "decoy" => 300,
        // World / bomb deaths
        "planted_c4" | "world" | "" => 0,
        _ => 0,
    }
}

/// One line of a player's round income ledger.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct IncomeLine {
    /// Stable code (e.g. `win.round`, `loss.bonus`).
    pub code: String,
    /// Human-readable English label.
    pub label: String,
    /// Dollar amount for this line.
    pub amount: i32,
}

/// Input for pure per-player round income computation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoundIncomeInput {
    /// Player side.
    pub side: Side,
    /// Whether the player stayed alive to round end.
    pub alive: bool,
    /// Whether the player's side won.
    pub won: bool,
    /// Round end reason.
    pub reason: RoundEndReason,
    /// Whether the bomb was planted (at/before round end).
    pub planted: bool,
    /// Whether the bomb was defused.
    pub defused: bool,
    /// Whether this player defused the bomb.
    pub is_defuser: bool,
    /// Whether this player planted the bomb.
    pub is_planter: bool,
    /// Number of unique T deaths in the round.
    pub t_deaths: u32,
    /// Loss bonus amount paid to this player if their side lost.
    pub loss_bonus: i32,
    /// Sum of kill awards earned (already capped per rule table, includes
    /// post-round kills retained across timeout-zero).
    pub kill_awards: i32,
}

/// Result of pure round income computation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerRoundIncome {
    /// Ordered income lines (may include 0-amount lines for clarity).
    pub lines: Vec<IncomeLine>,
    /// Sum of lines before the money cap is applied to the balance.
    pub total: i32,
}

/// Compute a player's round income lines using the default validated rules.
pub fn compute_round_income(input: &RoundIncomeInput) -> PlayerRoundIncome {
    compute_round_income_with(input, &RuleTable::default())
}

/// Compute a player's round income lines using an explicit versioned rule table.
pub fn compute_round_income_with(input: &RoundIncomeInput, rules: &RuleTable) -> PlayerRoundIncome {
    let mut lines = Vec::new();

    if input.won {
        let amount = rules.win_income(input.reason);
        lines.push(IncomeLine {
            code: "win.round".to_string(),
            label: if input.reason.is_objective() {
                "Round win (bomb objective)".to_string()
            } else {
                "Round win (elimination/time)".to_string()
            },
            amount,
        });
        if input.side == Side::CT && input.is_defuser {
            lines.push(IncomeLine {
                code: "win.defuser".to_string(),
                label: "Defuser bonus".to_string(),
                amount: rules.defuser_bonus,
            });
        }
    } else {
        let timeout_zero = input.side == Side::T
            && input.reason == RoundEndReason::TimeRanOut
            && !input.planted
            && input.alive;
        if timeout_zero {
            lines.push(IncomeLine {
                code: "loss.timeout_zero".to_string(),
                label: "Alive T timeout with no plant ($0 round-end income)".to_string(),
                amount: 0,
            });
        } else {
            lines.push(IncomeLine {
                code: "loss.bonus".to_string(),
                label: "Loss bonus".to_string(),
                amount: input.loss_bonus,
            });
            if input.side == Side::T && input.planted && input.defused {
                lines.push(IncomeLine {
                    code: "loss.t_defused".to_string(),
                    label: "T planted bomb, defused bonus".to_string(),
                    amount: rules.t_defused_bonus,
                });
            }
        }
    }

    if input.is_planter {
        lines.push(IncomeLine {
            code: "plant.bonus".to_string(),
            label: "Bomb plant bonus".to_string(),
            amount: rules.planter_bonus,
        });
    }

    if input.side == Side::CT && input.t_deaths > 0 {
        lines.push(IncomeLine {
            code: "ct.team_kill_bonus".to_string(),
            label: "CT teamkill-participation bonus".to_string(),
            amount: rules.ct_team_kill_bonus_per_death * input.t_deaths as i32,
        });
    }

    if input.kill_awards != 0 {
        lines.push(IncomeLine {
            code: "kill.awards".to_string(),
            label: "Kill awards".to_string(),
            amount: input.kill_awards,
        });
    }

    let total = lines.iter().map(|l| l.amount).sum();
    PlayerRoundIncome { lines, total }
}

/// Apply money cap to a starting balance plus round income.
pub fn apply_money_cap(start_money: i32, income: i32) -> (i32, bool) {
    let uncapped = start_money + income;
    let capped = uncapped.min(MONEY_CAP);
    (capped, uncapped > MONEY_CAP)
}

/// Price table entries (canonical display item names, USD integer prices).
pub const ITEM_PRICES: &[(&str, i32)] = &[
    // Pistols
    ("Glock-18", 200),
    ("USP-S", 200),
    ("Dual Berettas", 300),
    ("P250", 300),
    ("Tec-9", 500),
    ("Five-SeveN", 500),
    ("CZ75-Auto", 500),
    ("Desert Eagle", 700),
    ("R8 Revolver", 600),
    // SMGs
    ("MP9", 1250),
    ("MAC-10", 1050),
    ("MP7", 1500),
    ("MP5-SD", 1500),
    ("UMP-45", 1200),
    ("P90", 2350),
    ("PP-Bizon", 1400),
    // Rifles
    ("Galil AR", 1800),
    ("FAMAS", 2050),
    ("AK-47", 2700),
    ("M4A1-S", 2900),
    ("M4A4", 3000),
    ("SSG 08", 1700),
    ("SG 553", 3000),
    ("AUG", 3300),
    ("AWP", 4750),
    ("G3SG1", 5000),
    ("SCAR-20", 5000),
    // Shotguns
    ("Nova", 1050),
    ("XM1014", 2000),
    ("MAG-7", 1300),
    ("Sawed-Off", 1100),
    // LMGs
    ("Negev", 1700),
    ("M249", 5200),
    // Grenades
    ("High Explosive Grenade", 300),
    ("Flashbang", 200),
    ("Smoke Grenade", 300),
    ("Molotov", 400),
    ("Incendiary Grenade", 600),
    ("Decoy Grenade", 50),
    // Gear
    ("Zeus x27", 200),
    ("Kevlar", 650),
    ("Helmet", 350),
    ("Defuse Kit", 400),
];

/// Canonicalize a GSI/demo/display item name to canonical display name.
pub fn canonical_item_name(raw: &str) -> Option<&'static str> {
    let key = canonical_weapon_key(raw);
    let canonical = match key.as_str() {
        "glock" | "glock18" | "glock_18" => "Glock-18",
        "usp_silencer" | "usp" | "usps" => "USP-S",
        "elite" | "dual_berettas" | "dualberettas" => "Dual Berettas",
        "p250" => "P250",
        "tec9" | "tec_9" => "Tec-9",
        "fiveseven" | "five_seven" => "Five-SeveN",
        "cz75a" | "cz75_auto" | "cz75auto" => "CZ75-Auto",
        "deagle" | "desert_eagle" => "Desert Eagle",
        "revolver" | "r8_revolver" => "R8 Revolver",
        "mp9" => "MP9",
        "mac10" | "mac_10" => "MAC-10",
        "mp7" => "MP7",
        "mp5sd" | "mp5_sd" | "mp5sd2" => "MP5-SD",
        "ump45" | "ump_45" => "UMP-45",
        "p90" => "P90",
        "bizon" | "pp_bizon" | "ppbizon" => "PP-Bizon",
        "galilar" | "galil_ar" | "galil" => "Galil AR",
        "famas" => "FAMAS",
        "ak47" | "ak_47" => "AK-47",
        "m4a1_silencer" | "m4a1s" | "m4a1_s" => "M4A1-S",
        "m4a1" | "m4a4" => "M4A4",
        "ssg08" | "ssg_08" => "SSG 08",
        "sg556" | "sg_553" | "sg553" => "SG 553",
        "aug" => "AUG",
        "awp" => "AWP",
        "g3sg1" => "G3SG1",
        "scar20" | "scar_20" => "SCAR-20",
        "nova" => "Nova",
        "xm1014" | "xm_1014" => "XM1014",
        "mag7" | "mag_7" => "MAG-7",
        "sawedoff" | "sawed_off" => "Sawed-Off",
        "negev" => "Negev",
        "m249" => "M249",
        "hegrenade" | "he_grenade" | "high_explosive_grenade" => "High Explosive Grenade",
        "flashbang" => "Flashbang",
        "smokegrenade" | "smoke_grenade" => "Smoke Grenade",
        "molotov" => "Molotov",
        "incgrenade" | "incendiary_grenade" | "incendiary" => "Incendiary Grenade",
        "decoy" | "decoy_grenade" => "Decoy Grenade",
        "taser" | "zeus" | "zeusx27" | "zeus_x27" => "Zeus x27",
        "kevlar" | "armor" => "Kevlar",
        "helmet" => "Helmet",
        "defuse_kit" | "defusekit" | "defuse" => "Defuse Kit",
        _ => return None,
    };
    // Ensure the canonical name exists in the table.
    ITEM_PRICES
        .iter()
        .find(|(name, _)| *name == canonical)
        .map(|(name, _)| *name)
}

/// Price for an item name (canonicalized). Unknown items return `None`.
pub fn item_price(raw: &str) -> Option<i32> {
    let canonical = canonical_item_name(raw)?;
    ITEM_PRICES
        .iter()
        .find(|(name, _)| *name == canonical)
        .map(|(_, price)| *price)
}

/// Price table version identifier (separate from ruleset version so prices can
/// be calibrated/reviewed independently).
pub const PRICE_TABLE_VERSION: &str = "cs2-prices-2025.12";

/// Data-driven, versioned CS2 economy rule table.
///
/// `RuleTable::default()` reproduces the compile-time constants validated by
/// `docs/rules.md`; the table can be serialized for `rules.get`, overlaid from
/// `<dataDir>/calibration.json` (optional `rules` patch) and used by the pure
/// ledger/projection code without re-architecting future patch calibration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleTable {
    /// Ruleset version string.
    pub ruleset_version: String,
    /// Regulation half start money (rounds 1/13).
    pub start_money_regulation: i32,
    /// Overtime half start money (rounds 25,28,31,...).
    pub start_money_overtime: i32,
    /// Player money cap.
    pub money_cap: i32,
    /// Elimination/time win reward.
    pub win_reward_elimination: i32,
    /// Objective (explode/defuse) win reward.
    pub win_reward_objective: i32,
    /// Individual defuser bonus.
    pub defuser_bonus: i32,
    /// Individual planter bonus.
    pub planter_bonus: i32,
    /// T-side planted+defused loss bonus.
    pub t_defused_bonus: i32,
    /// CT teamwide bonus per T death.
    pub ct_team_kill_bonus_per_death: i32,
    /// Teamkill penalty (negative).
    pub teamkill_penalty: i32,
    /// Loss-bonus ladder values (observed 1400..3400).
    pub loss_ladder: Vec<i32>,
    /// First loss of a half / pistol-loss override.
    pub pistol_loss_override: i32,
    /// Optional canonical weapon-key kill award overrides (patch calibration).
    pub kill_award_overrides: BTreeMap<String, i32>,
}

impl Default for RuleTable {
    fn default() -> Self {
        Self {
            ruleset_version: RULESET_VERSION.to_string(),
            start_money_regulation: START_MONEY_REGULATION,
            start_money_overtime: START_MONEY_OVERTIME,
            money_cap: MONEY_CAP,
            win_reward_elimination: WIN_REWARD_ELIMINATION,
            win_reward_objective: WIN_REWARD_OBJECTIVE,
            defuser_bonus: DEFUSER_BONUS,
            planter_bonus: PLANTER_BONUS,
            t_defused_bonus: T_DEFUSED_BONUS,
            ct_team_kill_bonus_per_death: CT_TEAM_KILL_BONUS_PER_DEATH,
            teamkill_penalty: TEAMKILL_PENALTY,
            loss_ladder: LOSS_LADDER.to_vec(),
            pistol_loss_override: PISTOL_LOSS_OVERRIDE,
            kill_award_overrides: BTreeMap::new(),
        }
    }
}

impl RuleTable {
    /// Default validated CS2 2025-12 rule table.
    pub fn cs2_2025_12() -> Self {
        Self::default()
    }

    /// Validate a rule table overlay for obvious inconsistencies.
    pub fn validate(&self) -> Result<(), String> {
        if self.ruleset_version.trim().is_empty() {
            return Err("rulesetVersion must not be empty".to_string());
        }
        if self.loss_ladder.is_empty() {
            return Err("lossLadder must not be empty".to_string());
        }
        if self.loss_ladder.windows(2).any(|pair| pair[0] > pair[1]) {
            return Err("lossLadder must be non-decreasing".to_string());
        }
        if self.loss_ladder.iter().any(|value| *value < 0) {
            return Err("lossLadder values must be >= 0".to_string());
        }
        if self.money_cap <= 0 {
            return Err("moneyCap must be positive".to_string());
        }
        if self.start_money_regulation < 0 || self.start_money_overtime < 0 {
            return Err("start money values must be >= 0".to_string());
        }
        Ok(())
    }

    /// Half-start boundary check (rounds 1, 13, 25, 28, 31, ...).
    pub fn is_half_start(&self, round: u32) -> bool {
        is_half_start(round)
    }

    /// Half start money (if `round` starts a half).
    pub fn start_money_for_round(&self, round: u32) -> Option<i32> {
        if round == 1 || round == 13 {
            Some(self.start_money_regulation)
        } else if round >= 25 && (round - 25).is_multiple_of(3) {
            Some(self.start_money_overtime)
        } else {
            None
        }
    }

    /// Winning-player round reward for a reason.
    pub fn win_income(&self, reason: RoundEndReason) -> i32 {
        if reason.is_objective() {
            self.win_reward_objective
        } else {
            self.win_reward_elimination
        }
    }

    fn preview_loss_state(
        &self,
        last_paid: Option<i32>,
        consecutive_wins: u32,
        half_start: bool,
    ) -> i32 {
        if half_start {
            return self.pistol_loss_override;
        }
        match last_paid {
            None => self.loss_ladder.first().copied().unwrap_or(0),
            Some(last) if consecutive_wins == 0 => {
                let next = last + 500;
                let cap = self.loss_ladder.last().copied().unwrap_or(next);
                next.min(cap)
            }
            Some(last) => {
                let min = self.loss_ladder.first().copied().unwrap_or(0);
                (last - 500 * consecutive_wins as i32).max(min)
            }
        }
    }

    /// Pure loss-bonus calculator using this rule table.
    pub fn loss_bonus_for(
        &self,
        last_paid: Option<i32>,
        consecutive_wins: u32,
        consecutive_losses: u32,
        half_start: bool,
    ) -> i32 {
        let _ = consecutive_losses;
        self.preview_loss_state(last_paid, consecutive_wins, half_start)
    }

    /// Individual kill award using this table/overrides.
    pub fn kill_award(&self, weapon: &str, is_teamkill: bool) -> i32 {
        if is_teamkill {
            return self.teamkill_penalty;
        }
        let key = canonical_weapon_key(weapon);
        if let Some(value) = self.kill_award_overrides.get(&key) {
            return *value;
        }
        kill_award(weapon, false)
    }

    /// Apply the money cap.
    pub fn apply_money_cap(&self, start_money: i32, income: i32) -> (i32, bool) {
        let uncapped = start_money + income;
        let capped = uncapped.min(self.money_cap);
        (capped, uncapped > self.money_cap)
    }

    /// Loss ladder max value.
    pub fn loss_ladder_cap(&self) -> i32 {
        self.loss_ladder.last().copied().unwrap_or(0)
    }
}

/// Optional partial overlay for [`RuleTable`] (from `calibration.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct RuleOverlay {
    /// Optional ruleset version guard (must match base when provided).
    pub ruleset_version: Option<String>,
    /// Optional start money regulation override.
    pub start_money_regulation: Option<i32>,
    /// Optional start money overtime override.
    pub start_money_overtime: Option<i32>,
    /// Optional money cap override.
    pub money_cap: Option<i32>,
    /// Optional elimination/time win reward override.
    pub win_reward_elimination: Option<i32>,
    /// Optional objective win reward override.
    pub win_reward_objective: Option<i32>,
    /// Optional defuser bonus override.
    pub defuser_bonus: Option<i32>,
    /// Optional planter bonus override.
    pub planter_bonus: Option<i32>,
    /// Optional T defused bonus override.
    pub t_defused_bonus: Option<i32>,
    /// Optional CT team kill bonus override.
    pub ct_team_kill_bonus_per_death: Option<i32>,
    /// Optional teamkill penalty override.
    pub teamkill_penalty: Option<i32>,
    /// Optional loss ladder override.
    pub loss_ladder: Option<Vec<i32>>,
    /// Optional pistol loss override.
    pub pistol_loss_override: Option<i32>,
    /// Optional kill award overrides.
    pub kill_award_overrides: Option<BTreeMap<String, i32>>,
}

impl RuleOverlay {
    /// Apply this overlay to a rule table, validating the result.
    pub fn apply_to(&self, table: &mut RuleTable) -> Result<(), String> {
        if let Some(version) = &self.ruleset_version {
            if version != &table.ruleset_version {
                return Err(format!(
                    "rules overlay version {version} does not match base {}",
                    table.ruleset_version
                ));
            }
        }
        macro_rules! apply {
            ($field:ident) => {
                if let Some(value) = self.$field.clone() {
                    table.$field = value;
                }
            };
        }
        apply!(start_money_regulation);
        apply!(start_money_overtime);
        apply!(money_cap);
        apply!(win_reward_elimination);
        apply!(win_reward_objective);
        apply!(defuser_bonus);
        apply!(planter_bonus);
        apply!(t_defused_bonus);
        apply!(ct_team_kill_bonus_per_death);
        apply!(teamkill_penalty);
        apply!(loss_ladder);
        apply!(pistol_loss_override);
        if let Some(overrides) = &self.kill_award_overrides {
            for (key, value) in overrides {
                table
                    .kill_award_overrides
                    .insert(canonical_weapon_key(key), *value);
            }
        }
        table.validate()
    }
}

/// Data-driven, versioned CS2 item price table (USD integers).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct PriceTable {
    /// Price table version.
    pub version: String,
    /// Canonical display name -> price.
    pub prices: BTreeMap<String, i32>,
}

impl Default for PriceTable {
    fn default() -> Self {
        let prices = ITEM_PRICES
            .iter()
            .map(|(name, price)| ((*name).to_string(), *price))
            .collect();
        Self {
            version: PRICE_TABLE_VERSION.to_string(),
            prices,
        }
    }
}

impl PriceTable {
    /// Default CS2 2025-12 price table.
    pub fn cs2_2025_12() -> Self {
        Self::default()
    }

    /// Validate price table values.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("price table version must not be empty".to_string());
        }
        if let Some((name, _price)) = self.prices.iter().find(|(_, price)| **price < 0) {
            return Err(format!("item price for {name} must be >= 0"));
        }
        Ok(())
    }

    /// Price for a raw/canonical item name using this table.
    pub fn price(&self, raw: &str) -> Option<i32> {
        if let Some(canonical) = canonical_item_name(raw) {
            if let Some(price) = self.prices.get(canonical) {
                return Some(*price);
            }
        }
        let trimmed = raw.trim();
        self.prices
            .get(trimmed)
            .copied()
            .or_else(|| self.prices.get(&canonical_weapon_key(trimmed)).copied())
    }

    /// Apply canonical display-name price overrides.
    pub fn apply_overrides(&mut self, overrides: &BTreeMap<String, i32>) -> Result<(), String> {
        for (raw_name, price) in overrides {
            if *price < 0 {
                return Err(format!("price override for {raw_name} must be >= 0"));
            }
            let canonical = canonical_item_name(raw_name)
                .map(str::to_string)
                .unwrap_or_else(|| raw_name.trim().to_string());
            if !self.prices.contains_key(&canonical) && canonical_item_name(raw_name).is_none() {
                return Err(format!("unknown item in price override: {raw_name}"));
            }
            self.prices.insert(canonical, *price);
        }
        self.validate()
    }

    /// Export as JSON map of canonical name -> price.
    pub fn to_json_map(&self) -> serde_json::Map<String, serde_json::Value> {
        self.prices
            .iter()
            .map(|(name, price)| (name.clone(), serde_json::json!(price)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_boundaries_and_start_money() {
        assert_eq!(start_money_for_round(1), Some(800));
        assert_eq!(start_money_for_round(12), None);
        assert_eq!(start_money_for_round(13), Some(800));
        assert_eq!(start_money_for_round(24), None);
        assert_eq!(start_money_for_round(25), Some(12_500));
        assert_eq!(start_money_for_round(27), None);
        assert_eq!(start_money_for_round(28), Some(12_500));
        assert_eq!(start_money_for_round(31), Some(12_500));
        for round in [1, 13, 25, 28, 31, 34] {
            assert!(is_half_start(round), "round {round}");
        }
        for round in [2, 12, 14, 24, 26, 27, 29, 30, 32] {
            assert!(!is_half_start(round), "round {round}");
        }
    }

    #[test]
    fn loss_bonus_sequence_override_and_win_reset() {
        // First loss of half = $1900; consecutive losses 2400, 2900, 3400, cap.
        let mut tracker = LossBonusTracker::new();
        let u1 = tracker.record_round(1, Side::CT);
        assert!(u1.half_reset);
        assert_eq!(u1.t_loss_paid, Some(1900));
        let u2 = tracker.record_round(2, Side::CT);
        assert_eq!(u2.t_loss_paid, Some(2400));
        let u3 = tracker.record_round(3, Side::CT);
        assert_eq!(u3.t_loss_paid, Some(2900));
        let u4 = tracker.record_round(4, Side::CT);
        assert_eq!(u4.t_loss_paid, Some(3400));
        let u5 = tracker.record_round(5, Side::CT);
        assert_eq!(u5.t_loss_paid, Some(3400));
        // T wins one round: CT's next loss = max(1400, 3400 - 500*1) = 2900.
        let u6 = tracker.record_round(6, Side::T);
        // CT won rounds 1-5, so CT has no prior loss this half -> $1400.
        assert_eq!(u6.ct_loss_paid, Some(1400));
        // T loses after its win: last_paid was 3400, wins=1 -> 3400 - 500 = 2900.
        // Wait: CT won round 6 so T's loss state has wins=1 from round 6? Let's check sequence:
        // Actually round 6 T won, T wins=1; round 7 CT wins => T loss preview max(1400, last_paid? T last_paid=3400 from r5) - 500*1 = 2900.
        let u7 = tracker.record_round(7, Side::CT);
        assert_eq!(u7.t_loss_paid, Some(2900));
        // Half reset at round 13.
        let u13 = tracker.record_round(13, Side::CT);
        assert!(u13.half_reset);
        assert_eq!(u13.t_loss_paid, Some(1900));
        // Round 25 OT start reset.
        let u25 = tracker.record_round(25, Side::T);
        assert!(u25.half_reset);
        assert_eq!(u25.ct_loss_paid, Some(1900));
    }

    #[test]
    fn loss_bonus_no_prior_loss_after_win_is_1400() {
        let mut tracker = LossBonusTracker::new();
        let u1 = tracker.record_round(1, Side::T); // CT loses -> paid 1900
        assert_eq!(u1.ct_loss_paid, Some(1900));
        // New half: CT wins first round, then loses second -> no prior loss -> 1400.
        let mut tracker = LossBonusTracker::new();
        tracker.record_round(13, Side::CT);
        // Wait at half start round 13 this reset and CT wins -> T lost (paid 1900), T state has last_paid.
        // Use fresh tracker: round 2 T wins -> CT has no last_paid, wins? CT wins=0?
        let mut tracker = LossBonusTracker::new();
        tracker.record_round(1, Side::T); // CT loses, last_paid=1900
        tracker.record_round(2, Side::CT); // T loses; CT wins => CT consecutive_wins=1
        tracker.record_round(3, Side::CT); // CT wins => consecutive_wins=2
                                           // preview loss for CT in round 4: max(1400, 1900 - 500*2)=1400
        assert_eq!(tracker.preview_loss_paid(Side::CT, 4), 1400);
        // No prior loss in half: reset tracker manually via round 13 win for CT.
        let mut tracker = LossBonusTracker::new();
        tracker.record_round(13, Side::CT); // half reset; CT wins; T last_paid=1900; CT last_paid=None
        let update = tracker.record_round(14, Side::T); // CT loses after win with no prior loss
        assert_eq!(update.ct_loss_paid, Some(1400));
    }

    #[test]
    fn loss_bonus_function_table() {
        assert_eq!(loss_bonus_for(None, 0, 0, true), 1900);
        assert_eq!(loss_bonus_for(None, 0, 0, false), 1400);
        assert_eq!(loss_bonus_for(Some(1400), 0, 1, false), 1900);
        assert_eq!(loss_bonus_for(Some(1900), 0, 1, false), 2400);
        assert_eq!(loss_bonus_for(Some(2400), 0, 2, false), 2900);
        assert_eq!(loss_bonus_for(Some(2900), 0, 3, false), 3400);
        assert_eq!(loss_bonus_for(Some(3400), 0, 4, false), 3400);
        assert_eq!(loss_bonus_for(Some(3400), 1, 0, false), 2900);
        assert_eq!(loss_bonus_for(Some(3400), 2, 0, false), 2400);
        assert_eq!(loss_bonus_for(Some(1900), 3, 0, false), 1400);
        assert_eq!(loss_bonus_for(Some(1400), 1, 0, false), 1400);
    }

    #[test]
    fn win_rewards_and_defuser_planter_lines() {
        let base = RoundIncomeInput {
            side: Side::CT,
            alive: true,
            won: true,
            reason: RoundEndReason::BombDefused,
            planted: true,
            defused: true,
            is_defuser: true,
            is_planter: false,
            t_deaths: 4,
            loss_bonus: 0,
            kill_awards: 300,
        };
        let income = compute_round_income(&base);
        assert_eq!(income.total, 3500 + 300 + 200 + 300);
        let codes: Vec<&str> = income.lines.iter().map(|l| l.code.as_str()).collect();
        assert_eq!(
            codes,
            vec![
                "win.round",
                "win.defuser",
                "ct.team_kill_bonus",
                "kill.awards"
            ]
        );

        let mut elim = base.clone();
        elim.reason = RoundEndReason::TKilled;
        elim.is_defuser = false;
        elim.t_deaths = 0;
        elim.kill_awards = 0;
        assert_eq!(compute_round_income(&elim).total, 3250);
    }

    #[test]
    fn t_defused_bonus_loss_and_timeout_zero() {
        let loss = RoundIncomeInput {
            side: Side::T,
            alive: true,
            won: false,
            reason: RoundEndReason::BombDefused,
            planted: true,
            defused: true,
            is_defuser: false,
            is_planter: true,
            t_deaths: 5,
            loss_bonus: 2400,
            kill_awards: 300,
        };
        let income = compute_round_income(&loss);
        // loss 2400 + T defused 600 + planter 300 + kills 300.
        assert_eq!(income.total, 3600);
        assert!(income.lines.iter().any(|l| l.code == "loss.t_defused"));

        let timeout_zero = RoundIncomeInput {
            side: Side::T,
            alive: true,
            won: false,
            reason: RoundEndReason::TimeRanOut,
            planted: false,
            defused: false,
            is_defuser: false,
            is_planter: false,
            t_deaths: 0,
            loss_bonus: 2400,
            kill_awards: 300,
        };
        let income = compute_round_income(&timeout_zero);
        assert_eq!(income.total, 300, "kill awards retained, loss bonus zeroed");
        assert!(income.lines.iter().any(|l| l.code == "loss.timeout_zero"));

        // Dead T on timeout still gets normal loss bonus.
        let mut dead = timeout_zero.clone();
        dead.alive = false;
        assert_eq!(compute_round_income(&dead).total, 2700);
    }

    #[test]
    fn ct_team_bonus_applies_on_loss_too() {
        let input = RoundIncomeInput {
            side: Side::CT,
            alive: false,
            won: false,
            reason: RoundEndReason::TimeRanOut,
            planted: true,
            defused: false,
            is_defuser: false,
            is_planter: false,
            t_deaths: 3,
            loss_bonus: 1900,
            kill_awards: 0,
        };
        assert_eq!(compute_round_income(&input).total, 1900 + 150);
    }

    #[test]
    fn kill_award_table_matches_validated_values() {
        assert_eq!(kill_award("glock", false), 300);
        assert_eq!(kill_award("weapon_usp_silencer", false), 300);
        assert_eq!(kill_award("weapon_ak47", false), 300);
        assert_eq!(kill_award("m4a1_silencer", false), 300);
        assert_eq!(kill_award("mp9", false), 600);
        assert_eq!(kill_award("p90", false), 300);
        assert_eq!(kill_award("nova", false), 900);
        assert_eq!(kill_award("xm1014", false), 300);
        assert_eq!(kill_award("awp", false), 100);
        assert_eq!(kill_award("zeus", false), 100);
        assert_eq!(kill_award("knife", false), 1500);
        assert_eq!(kill_award("hegrenade", false), 300);
        assert_eq!(kill_award("planted_c4", false), 0);
        assert_eq!(kill_award("world", false), 0);
        assert_eq!(kill_award("weapon_unknown_future", false), 0);
        assert_eq!(kill_award("ak47", true), -300);
    }

    #[test]
    fn money_cap() {
        assert_eq!(apply_money_cap(15000, 1000), (16000, false));
        assert_eq!(apply_money_cap(15000, 2000), (16000, true));
        assert_eq!(apply_money_cap(0, 800), (800, false));
    }

    #[test]
    fn prices_and_canonical_items() {
        assert_eq!(item_price("weapon_ak47"), Some(2700));
        assert_eq!(item_price("AK-47"), Some(2700));
        assert_eq!(item_price("weapon_m4a1_silencer"), Some(2900));
        assert_eq!(item_price("weapon_m4a1"), Some(3000));
        assert_eq!(item_price("Smoke Grenade"), Some(300));
        assert_eq!(item_price("weapon_smokegrenade"), Some(300));
        assert_eq!(item_price("weapon_incgrenade"), Some(600));
        assert_eq!(item_price("weapon_molotov"), Some(400));
        assert_eq!(item_price("kevlar"), Some(650));
        assert_eq!(item_price("defusekit"), Some(400));
        assert_eq!(item_price("weapon_not_real"), None);
    }
}
