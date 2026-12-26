//! Data-driven, versioned calibration overlays and committed parity harness.
//!
//! Rules/prices are pure Rust tables (`RuleTable`/`PriceTable`). Future patch or
//! behavior calibration can be layered through an optional local
//! `<dataDir>/calibration.json` overlay (`EconomyModel`) without changing the
//! architecture: behavior priors (enemy buy estimates, drop buffers/priorities)
//! and optional rule/price patches are parsed, version-guarded and validated.
//!
//! `ParityFixture` is a compact anonymized corpus-parity record committed under
//! `fixtures/parity/`; it contains synthetic cases, never raw demos or player
//! data.

use crate::loadout::{classify_team, remaining_cost_with_prices, BuyTag, TemplateTier};
use crate::rules::{
    compute_round_income_with, LossBonusTracker, PriceTable, RoundIncomeInput, RuleOverlay,
    RuleTable, Side, RULESET_VERSION,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Version of the built-in calibration profile.
pub const CALIBRATION_VERSION: &str = "calibration-2025.12";

/// Enemy economy prior bucket (transparent low-confidence behavioral prior).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct EnemyPriorBucket {
    /// Probability/weight of full buys.
    pub full: f64,
    /// Probability/weight of half buys.
    pub half: f64,
    /// Probability/weight of force buys.
    pub force: f64,
    /// Probability/weight of eco/save rounds.
    pub eco: f64,
    /// Mean money prior (USD).
    pub average_money: i32,
    /// Money prior spread (USD, +/- range).
    pub money_spread: i32,
    /// Mean equipment value prior (USD).
    pub equipment_value: i32,
    /// Equipment value spread (USD, +/- range).
    pub equipment_spread: i32,
    /// Transparent notes displayed with the prior.
    pub notes: Vec<String>,
}

impl Default for EnemyPriorBucket {
    fn default() -> Self {
        Self {
            full: 0.25,
            half: 0.25,
            force: 0.25,
            eco: 0.25,
            average_money: 2600,
            money_spread: 1200,
            equipment_value: 2200,
            equipment_spread: 1400,
            notes: Vec::new(),
        }
    }
}

impl EnemyPriorBucket {
    /// Validate probabilities/spreads.
    pub fn validate(&self, name: &str) -> Result<(), String> {
        for (label, value) in [
            ("full", self.full),
            ("half", self.half),
            ("force", self.force),
            ("eco", self.eco),
        ] {
            if !value.is_finite() || value < 0.0 {
                return Err(format!(
                    "enemyPriors.{name}.{label} must be a finite non-negative number"
                ));
            }
        }
        if self.full + self.half + self.force + self.eco <= 0.0 {
            return Err(format!("enemyPriors.{name} probabilities must sum to > 0"));
        }
        if self.money_spread < 0 || self.equipment_spread < 0 {
            return Err(format!("enemyPriors.{name} spreads must be >= 0"));
        }
        Ok(())
    }

    /// Normalized (full, half, force, eco) probabilities.
    pub fn probabilities(&self) -> [f64; 4] {
        let sum = self.full + self.half + self.force + self.eco;
        if sum <= 0.0 {
            return [0.25, 0.25, 0.25, 0.25];
        }
        [
            self.full / sum,
            self.half / sum,
            self.force / sum,
            self.eco / sum,
        ]
    }
}

/// Enemy economy prior buckets by round context.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct EnemyPriorConfig {
    /// Pistol / half-start rounds (1, 13, 25, 28, 31...).
    pub pistol: EnemyPriorBucket,
    /// Early rounds of a half.
    pub early: EnemyPriorBucket,
    /// Mid-half rounds.
    pub mid: EnemyPriorBucket,
    /// Late-half / save rounds.
    pub late: EnemyPriorBucket,
    /// Number of early rounds after a half start (excluding the pistol round).
    pub early_rounds: u32,
    /// Number of trailing rounds in a half considered late/save.
    pub late_rounds: u32,
}

impl Default for EnemyPriorConfig {
    fn default() -> Self {
        Self {
            pistol: EnemyPriorBucket {
                full: 0.15,
                half: 0.25,
                force: 0.35,
                eco: 0.25,
                average_money: 800,
                money_spread: 150,
                equipment_value: 900,
                equipment_spread: 800,
                notes: vec!["pistol/half-start prior".to_string()],
            },
            early: EnemyPriorBucket {
                full: 0.25,
                half: 0.30,
                force: 0.25,
                eco: 0.20,
                average_money: 2600,
                money_spread: 1100,
                equipment_value: 2200,
                equipment_spread: 1400,
                notes: vec!["early-half prior (save/force/eco variance)".to_string()],
            },
            mid: EnemyPriorBucket {
                full: 0.35,
                half: 0.25,
                force: 0.20,
                eco: 0.20,
                average_money: 3600,
                money_spread: 1200,
                equipment_value: 2900,
                equipment_spread: 1500,
                notes: vec!["mid-half prior".to_string()],
            },
            late: EnemyPriorBucket {
                full: 0.15,
                half: 0.15,
                force: 0.20,
                eco: 0.50,
                average_money: 2200,
                money_spread: 1500,
                equipment_value: 2000,
                equipment_spread: 1700,
                notes: vec!["late-half save/eco prior".to_string()],
            },
            early_rounds: 2,
            late_rounds: 1,
        }
    }
}

impl EnemyPriorConfig {
    /// Validate all buckets.
    pub fn validate(&self) -> Result<(), String> {
        self.pistol.validate("pistol")?;
        self.early.validate("early")?;
        self.mid.validate("mid")?;
        self.late.validate("late")?;
        Ok(())
    }

    /// Select the prior bucket name/round context for a 1-based round number.
    pub fn bucket_for_round(&self, round: u32) -> (&'static str, &EnemyPriorBucket) {
        if crate::rules::is_half_start(round) {
            return ("pistol", &self.pistol);
        }
        if round < 25 {
            let offset = (round - 1) % 12 + 1;
            if offset <= 1 + self.early_rounds {
                ("early", &self.early)
            } else if offset + self.late_rounds > 12 {
                ("late", &self.late)
            } else {
                ("mid", &self.mid)
            }
        } else {
            let offset = (round - 25) % 3 + 1;
            if offset <= 1 + self.early_rounds {
                ("early", &self.early)
            } else if offset + self.late_rounds > 3 {
                ("late", &self.late)
            } else {
                ("mid", &self.mid)
            }
        }
    }
}

/// Drop suggestion tuning.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct DropConfig {
    /// Cash buffer a donor should keep after considering a drop.
    pub safety_buffer: i32,
    /// Minimum surplus above the buffer to consider a donor.
    pub min_surplus: i32,
    /// Weapon priority order (canonical/display/weapon names).
    pub weapon_priority: Vec<String>,
    /// Money threshold below which a recipient is considered in need.
    pub recipient_need_below: i32,
}

impl Default for DropConfig {
    fn default() -> Self {
        Self {
            safety_buffer: 4000,
            min_surplus: 800,
            weapon_priority: vec![
                "AWP".to_string(),
                "AK-47".to_string(),
                "M4A1-S".to_string(),
                "M4A4".to_string(),
                "Galil AR".to_string(),
                "FAMAS".to_string(),
                "MP9".to_string(),
                "MAC-10".to_string(),
                "P90".to_string(),
            ],
            recipient_need_below: 3000,
        }
    }
}

impl DropConfig {
    /// Validate drop config values.
    pub fn validate(&self) -> Result<(), String> {
        if self.safety_buffer < 0 || self.min_surplus < 0 || self.recipient_need_below < 0 {
            return Err("drop buffer/threshold values must be >= 0".to_string());
        }
        Ok(())
    }
}

/// Versioned calibration profile (defaults replicate slice-1/2 heuristics).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct CalibrationProfile {
    /// Profile format tag (unstable).
    pub format: u32,
    /// Calibration version identifier.
    pub version: String,
    /// Ruleset guard: overlays must target this ruleset version.
    pub ruleset_version: String,
    /// Enemy behavioral priors.
    pub enemy_priors: EnemyPriorConfig,
    /// Drop suggestion config.
    pub drop: DropConfig,
    /// Optional canonical item price overrides.
    pub prices: BTreeMap<String, i32>,
    /// Optional rule constant overrides (guarded by `rulesetVersion`).
    pub rules: RuleOverlay,
    /// Free-form calibration notes.
    pub notes: Vec<String>,
    /// Optional enemy-economy behavior calibration overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enemy_behavior: Option<crate::enemy_economy::EnemyBehaviorCalibration>,
    /// Optional adaptive strategy selection policy overlay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_policy: Option<crate::economy_estimation::AdaptivePolicy>,
    /// Optional calibrated future-round outcome probability model overlay
    /// (see `fixtures/economy-foundation/future-outcome-2025.12.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub future_outcome_model: Option<crate::economy_estimation::FutureOutcomeModel>,
    /// Optional forecast interval conformal calibration overlay (see
    /// `fixtures/economy-foundation/forecast-interval-calibration-2025.12.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forecast_interval_calibration:
        Option<crate::economy_estimation::ForecastIntervalCalibration>,
}

impl Default for CalibrationProfile {
    fn default() -> Self {
        Self {
            format: 0,
            version: CALIBRATION_VERSION.to_string(),
            ruleset_version: RULESET_VERSION.to_string(),
            enemy_priors: EnemyPriorConfig::default(),
            drop: DropConfig::default(),
            prices: BTreeMap::new(),
            rules: RuleOverlay::default(),
            notes: vec![
                "default priors are transparent low-confidence heuristics; calibrate with local sessions/corpus".to_string(),
            ],
            enemy_behavior: None,
            adaptive_policy: None,
            future_outcome_model: None,
            forecast_interval_calibration: None,
        }
    }
}

impl CalibrationProfile {
    /// Parse and validate a calibration profile from JSON.
    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let profile: CalibrationProfile =
            serde_json::from_str(text).map_err(|err| format!("invalid calibration JSON: {err}"))?;
        profile.validate()?;
        Ok(profile)
    }

    /// Validate profile fields.
    pub fn validate(&self) -> Result<(), String> {
        if self.version.trim().is_empty() {
            return Err("calibration version must not be empty".to_string());
        }
        if self.ruleset_version.trim().is_empty() {
            return Err("calibration rulesetVersion must not be empty".to_string());
        }
        self.enemy_priors.validate()?;
        self.drop.validate()?;
        for (name, price) in &self.prices {
            if *price < 0 {
                return Err(format!("price override for {name} must be >= 0"));
            }
        }
        if let Some(policy) = &self.adaptive_policy {
            policy
                .validate()
                .map_err(|err| format!("adaptivePolicy: {err}"))?;
        }
        if let Some(model) = &self.future_outcome_model {
            model
                .validate()
                .map_err(|err| format!("futureOutcomeModel: {err}"))?;
        }
        if let Some(calibration) = &self.forecast_interval_calibration {
            calibration
                .validate()
                .map_err(|err| format!("forecastIntervalCalibration: {err}"))?;
        }
        Ok(())
    }
}

/// Active pure economy model: versioned rules + prices + calibration profile.
#[derive(Clone, Debug)]
pub struct EconomyModel {
    /// Rules table.
    pub rules: RuleTable,
    /// Item price table.
    pub prices: PriceTable,
    /// Behavioral calibration.
    pub calibration: CalibrationProfile,
    /// Where this model came from (`builtin` or path).
    pub source: String,
    /// Resolved enemy-economy behavior calibration.
    pub enemy_behavior: Option<crate::enemy_economy::EnemyBehaviorCalibration>,
    /// Resolved adaptive strategy selection policy.
    pub adaptive_policy: Option<crate::economy_estimation::AdaptivePolicy>,
    /// Resolved calibrated future-round outcome probability model override.
    pub future_outcome_model: Option<crate::economy_estimation::FutureOutcomeModel>,
    /// Resolved forecast interval conformal calibration override.
    pub forecast_interval_calibration:
        Option<crate::economy_estimation::ForecastIntervalCalibration>,
}

impl Default for EconomyModel {
    fn default() -> Self {
        Self {
            rules: RuleTable::default(),
            prices: PriceTable::default(),
            calibration: CalibrationProfile::default(),
            source: "builtin".to_string(),
            enemy_behavior: None,
            adaptive_policy: None,
            future_outcome_model: None,
            forecast_interval_calibration: None,
        }
    }
}

impl EconomyModel {
    /// Default built-in CS2 2025-12 model.
    pub fn builtin() -> Self {
        Self::default()
    }

    /// Build a model from a calibration profile, applying rule/price overlays.
    pub fn from_profile(
        profile: CalibrationProfile,
        source: impl Into<String>,
    ) -> Result<Self, String> {
        profile.validate()?;
        let mut rules = RuleTable::default();
        if !profile.ruleset_version.trim().is_empty()
            && profile.ruleset_version != rules.ruleset_version
        {
            return Err(format!(
                "calibration targets ruleset {} but engine implements {}",
                profile.ruleset_version, rules.ruleset_version
            ));
        }
        profile.rules.apply_to(&mut rules)?;
        let mut prices = PriceTable::default();
        prices.apply_overrides(&profile.prices)?;
        Ok(Self {
            rules,
            prices,
            enemy_behavior: profile.enemy_behavior.clone(),
            adaptive_policy: profile.adaptive_policy.clone(),
            future_outcome_model: profile.future_outcome_model.clone(),
            forecast_interval_calibration: profile.forecast_interval_calibration.clone(),
            calibration: profile,
            source: source.into(),
        })
    }

    /// Load an optional overlay file (`calibration.json`). Missing file returns
    /// `Ok(None)`; malformed/invalid overrides return `Err`.
    pub fn load_optional_file(path: &Path) -> Result<Option<Self>, String> {
        if !path.is_file() {
            return Ok(None);
        }
        let text = std::fs::read_to_string(path)
            .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
        let profile = CalibrationProfile::from_json_str(&text)?;
        Self::from_profile(profile, path.display().to_string()).map(Some)
    }

    /// Price for a raw/canonical item name.
    pub fn item_price(&self, raw: &str) -> Option<i32> {
        self.prices.price(raw)
    }

    /// Remaining template cost using the active price table.
    pub fn remaining_cost(
        &self,
        side: Side,
        tier: TemplateTier,
        owned: &std::collections::BTreeSet<String>,
    ) -> i32 {
        remaining_cost_with_prices(side, tier, owned, &self.prices)
    }
}

/// Corpus summary metadata committed with the parity fixture (no raw data).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParityCorpus {
    /// Number of locally held demos summarized.
    pub demos: u32,
    /// Rounds in the corpus.
    pub rounds: u32,
    /// Team-rounds in the corpus.
    pub team_rounds: u32,
    /// Kills in the corpus.
    pub kills: u32,
    /// Unique players.
    pub players: u32,
    /// Maps covered.
    pub maps: u32,
    /// Round end reasons observed.
    pub outcomes: BTreeMap<String, u32>,
    /// Bomb event counts observed.
    pub bomb_events: BTreeMap<String, u32>,
    /// Validation counters from the corpus evaluation.
    pub validation: BTreeMap<String, u32>,
}

/// Loss-bonus parity case (team-agnostic winner sequence).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LossBonusParityCase {
    /// Case id.
    pub id: String,
    /// Round winners in order.
    pub winners: Vec<ParityRoundWinner>,
    /// Expected loss payments observed (round, losing side, amount).
    pub expected_payments: Vec<ParityLossPayment>,
}

/// A round winner entry in a loss-bonus parity case.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParityRoundWinner {
    /// Round number.
    pub round: u32,
    /// Winning side.
    pub winner: Side,
}

/// Expected loss bonus payment.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParityLossPayment {
    /// Round number.
    pub round: u32,
    /// Losing side that received the payment.
    pub side: Side,
    /// Amount in USD.
    pub paid: i32,
}

/// Next-round player money transition parity case.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NextMoneyParityCase {
    /// Case id.
    pub id: String,
    /// Optional anonymized team label (never a SteamID).
    pub team: String,
    /// Round number.
    pub round: u32,
    /// Player side.
    pub side: Side,
    /// Whether player was alive at round end.
    pub alive: bool,
    /// Whether player's side won.
    pub won: bool,
    /// Round end reason.
    pub reason: crate::rules::RoundEndReason,
    /// Whether bomb was planted.
    pub planted: bool,
    /// Whether bomb was defused.
    pub defused: bool,
    /// Whether this player planted.
    pub is_planter: bool,
    /// Whether this player defused.
    pub is_defuser: bool,
    /// Number of unique T deaths in the round.
    pub t_deaths: u32,
    /// Loss bonus amount paid (used when losing; ignored when winning).
    pub loss_bonus: i32,
    /// Sum of kill awards (including late/post-round kills).
    pub kill_awards: i32,
    /// Player money before the round income is applied (pre-end cash).
    pub start_money: i32,
    /// Expected total income lines sum (before cap).
    pub expected_income: i32,
    /// Expected next-round cash after money cap.
    pub expected_next_money: i32,
}

/// Kill award parity case.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KillAwardParityCase {
    /// Anonymized weapon key/name.
    pub weapon: String,
    /// Whether the kill was a teamkill.
    pub teamkill: bool,
    /// Expected award.
    pub expected: i32,
}

/// Loadout/template parity case.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoadoutParityCase {
    /// Case id.
    pub id: String,
    /// Side.
    pub side: Side,
    /// Player money.
    pub money: i32,
    /// Owned canonical items.
    pub owned: Vec<String>,
    /// Expected individual affordability tag.
    pub expected_individual: String,
    /// Optional list of 5 individual tags expected to classify to `expected_team`.
    pub team_tags: Vec<String>,
    /// Expected team tag if `team_tags` is provided.
    pub expected_team: Option<String>,
}

/// Compact anonymized corpus-parity fixture.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ParityFixture {
    /// Fixture format tag.
    pub fixture_version: u32,
    /// Target ruleset version.
    pub ruleset_version: String,
    /// Provenance note.
    pub source: String,
    /// Corpus summary.
    pub corpus: ParityCorpus,
    /// Loss-bonus sequences.
    pub loss_bonus_cases: Vec<LossBonusParityCase>,
    /// Next-money cases.
    pub next_money_cases: Vec<NextMoneyParityCase>,
    /// Kill award cases.
    pub kill_award_cases: Vec<KillAwardParityCase>,
    /// Loadout affordability cases.
    pub loadout_cases: Vec<LoadoutParityCase>,
}

/// Result of running parity checks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ParityReport {
    /// Fixture ruleset version checked.
    pub ruleset_version: String,
    /// Number of loss-bonus payment assertions checked.
    pub loss_bonus_checks: u32,
    /// Number of next-money cases checked.
    pub next_money_checks: u32,
    /// Number of kill-award cases checked.
    pub kill_award_checks: u32,
    /// Number of loadout cases checked.
    pub loadout_checks: u32,
    /// Total checks.
    pub total_checks: u32,
}

/// Evaluate a parity fixture against the active economy model.
pub fn run_parity(fixture: &ParityFixture, model: &EconomyModel) -> Result<ParityReport, String> {
    if fixture.ruleset_version != model.rules.ruleset_version {
        return Err(format!(
            "parity fixture ruleset {} does not match model {}",
            fixture.ruleset_version, model.rules.ruleset_version
        ));
    }
    let mut loss_bonus_checks = 0u32;
    for case in &fixture.loss_bonus_cases {
        let mut tracker = LossBonusTracker::new();
        let mut paid_events: Vec<(u32, Side, i32)> = Vec::new();
        for item in &case.winners {
            let update = tracker.record_round_with(&model.rules, item.round, item.winner);
            match item.winner {
                Side::CT => {
                    if let Some(paid) = update.t_loss_paid {
                        paid_events.push((item.round, Side::T, paid));
                    }
                }
                Side::T => {
                    if let Some(paid) = update.ct_loss_paid {
                        paid_events.push((item.round, Side::CT, paid));
                    }
                }
            }
        }
        for expected in &case.expected_payments {
            loss_bonus_checks += 1;
            let found = paid_events
                .iter()
                .find(|(round, side, _)| *round == expected.round && *side == expected.side);
            match found {
                Some((_, _, paid)) if *paid == expected.paid => {}
                Some((_, _, paid)) => {
                    return Err(format!(
                        "parity case {} round {} {}: expected loss bonus {}, got {}",
                        case.id,
                        expected.round,
                        expected.side.as_str(),
                        expected.paid,
                        paid
                    ));
                }
                None => {
                    return Err(format!(
                        "parity case {} missing loss payment for round {} {}",
                        case.id,
                        expected.round,
                        expected.side.as_str()
                    ));
                }
            }
        }
    }

    let mut next_money_checks = 0u32;
    for case in &fixture.next_money_cases {
        next_money_checks += 1;
        let reason = case.reason;
        let input = RoundIncomeInput {
            side: case.side,
            alive: case.alive,
            won: case.won,
            reason,
            planted: case.planted,
            defused: case.defused,
            is_defuser: case.is_defuser,
            is_planter: case.is_planter,
            t_deaths: case.t_deaths,
            loss_bonus: case.loss_bonus,
            kill_awards: case.kill_awards,
        };
        let income = compute_round_income_with(&input, &model.rules);
        let (next_money, _) = model.rules.apply_money_cap(case.start_money, income.total);
        if income.total != case.expected_income || next_money != case.expected_next_money {
            return Err(format!(
                "parity case {}: expected income {} money {}, got income {} money {} (lines {:?})",
                case.id,
                case.expected_income,
                case.expected_next_money,
                income.total,
                next_money,
                income.lines
            ));
        }
    }

    let mut kill_award_checks = 0u32;
    for case in &fixture.kill_award_cases {
        kill_award_checks += 1;
        let award = model.rules.kill_award(&case.weapon, case.teamkill);
        if award != case.expected {
            return Err(format!(
                "parity kill case {} teamkill={}: expected {}, got {}",
                case.weapon, case.teamkill, case.expected, award
            ));
        }
    }

    let mut loadout_checks = 0u32;
    for case in &fixture.loadout_cases {
        loadout_checks += 1;
        let owned: std::collections::BTreeSet<String> = case.owned.iter().cloned().collect();
        let tag = classify_individual_with_model(model, case.side, case.money, &owned);
        if tag.as_str() != case.expected_individual {
            return Err(format!(
                "parity loadout case {}: expected individual {}, got {}",
                case.id,
                case.expected_individual,
                tag.as_str()
            ));
        }
        if let Some(expected_team) = &case.expected_team {
            let tags: Vec<BuyTag> = case
                .team_tags
                .iter()
                .filter_map(|tag| BuyTag::parse(tag))
                .collect();
            let team = classify_team(&tags);
            if team.as_str() != expected_team {
                return Err(format!(
                    "parity loadout case {}: expected team {}, got {}",
                    case.id,
                    expected_team,
                    team.as_str()
                ));
            }
        }
    }

    let total_checks = loss_bonus_checks + next_money_checks + kill_award_checks + loadout_checks;
    Ok(ParityReport {
        ruleset_version: model.rules.ruleset_version.clone(),
        loss_bonus_checks,
        next_money_checks,
        kill_award_checks,
        loadout_checks,
        total_checks,
    })
}

fn classify_individual_with_model(
    model: &EconomyModel,
    side: Side,
    money: i32,
    owned: &std::collections::BTreeSet<String>,
) -> BuyTag {
    for tier in [TemplateTier::Full, TemplateTier::Gun, TemplateTier::Force] {
        if money >= model.remaining_cost(side, tier, owned) {
            return tier.tag();
        }
    }
    BuyTag::Eco
}

/// Parse a committed parity fixture JSON string.
pub fn parse_parity_fixture(text: &str) -> Result<ParityFixture, String> {
    serde_json::from_str(text).map_err(|err| format!("invalid parity fixture: {err}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_model_validates_and_selects_priors_by_round() {
        let model = EconomyModel::builtin();
        assert_eq!(model.rules.ruleset_version, "cs2-2025.12");
        assert_eq!(model.prices.price("weapon_ak47"), Some(2700));
        let cfg = &model.calibration.enemy_priors;
        assert_eq!(cfg.bucket_for_round(1).0, "pistol");
        assert_eq!(cfg.bucket_for_round(13).0, "pistol");
        assert_eq!(cfg.bucket_for_round(25).0, "pistol");
        assert_eq!(cfg.bucket_for_round(28).0, "pistol");
        assert_eq!(cfg.bucket_for_round(2).0, "early");
        assert_eq!(cfg.bucket_for_round(7).0, "mid");
        assert_eq!(cfg.bucket_for_round(12).0, "late");
        let probs = cfg.pistol.probabilities();
        let sum: f64 = probs.iter().sum();
        assert!((sum - 1.0).abs() < 1e-9);
    }

    #[test]
    fn calibration_overlay_applies_prices_rules_and_guards_version() {
        let profile = CalibrationProfile::from_json_str(
            r#"{
                "version": "cal-test",
                "rulesetVersion": "cs2-2025.12",
                "prices": {"AK-47": 2800},
                "rules": {"winRewardElimination": 3300},
                "drop": {"safetyBuffer": 5000}
            }"#,
        )
        .unwrap();
        let model = EconomyModel::from_profile(profile, "test").unwrap();
        assert_eq!(model.prices.price("weapon_ak47"), Some(2800));
        assert_eq!(model.rules.win_reward_elimination, 3300);
        assert_eq!(model.calibration.drop.safety_buffer, 5000);
        assert_eq!(model.rules.win_reward_objective, 3500);

        let bad = CalibrationProfile::from_json_str(r#"{"rulesetVersion": "cs2-future"}"#).unwrap();
        assert!(EconomyModel::from_profile(bad, "test").is_err());
        assert!(CalibrationProfile::from_json_str("{not json").is_err());
    }

    #[test]
    fn committed_parity_fixture_passes_builtin_model() {
        let text = include_str!("../../../fixtures/parity/cs2-2025.12.json");
        let fixture = parse_parity_fixture(text).unwrap();
        let model = EconomyModel::builtin();
        let report = run_parity(&fixture, &model).unwrap();
        assert!(report.total_checks > 20);
        assert_eq!(report.ruleset_version, "cs2-2025.12");
    }
}
