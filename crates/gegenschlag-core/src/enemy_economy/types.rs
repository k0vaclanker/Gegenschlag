//! Observation and estimate data transfer types for enemy-economy estimation.

use crate::loadout::BuyTag;
use crate::provenance::{Confidence, Source};
use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Version string for the enemy economy estimator implementation.
pub const ENEMY_ESTIMATOR_VERSION: &str = "enemy-economy-2025.12.1";

/// Match statistics snapshot (local player GSI `player_match_stats` or scoreboard).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MatchStatsObservation {
    /// Kills.
    #[serde(default)]
    pub kills: i32,
    /// Assists.
    #[serde(default)]
    pub assists: i32,
    /// Deaths.
    #[serde(default)]
    pub deaths: i32,
    /// Headshot kills.
    #[serde(default)]
    pub headshots: i32,
    /// Damage.
    #[serde(default)]
    pub damage: i32,
}

/// Live-player local observation at freeze end (what default GSI exposes).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalPlayerObservation {
    /// SteamID.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Side.
    pub side: Option<Side>,
    /// Cash after freeze-time purchases.
    pub post_buy_money: Option<i32>,
    /// Equipment value after freeze-time purchases.
    pub equip_value: Option<i32>,
    /// Armor value.
    pub armor: Option<i32>,
    /// Helmet flag.
    pub helmet: Option<bool>,
    /// Defuse kit flag.
    pub defuse_kit: Option<bool>,
    /// Weapon names.
    #[serde(default)]
    pub weapons: Vec<String>,
    /// Match stats before this round (cumulative).
    pub match_stats: Option<MatchStatsObservation>,
}

/// Public round context observable before/at freeze end.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublicRoundContext {
    /// 1-based round number.
    pub round: u32,
    /// Side being estimated (opposite the local POV side).
    pub enemy_side: Option<Side>,
    /// Local player's side.
    pub local_side: Option<Side>,
    /// Whether GSI/rules mark this as a half start.
    pub half_start: Option<bool>,
    /// Whether the round is overtime.
    pub overtime: Option<bool>,
    /// Observed/expected start money (if known; rules derive it anyway).
    pub start_money: Option<i32>,
    /// Enemy side score before this round.
    pub score_enemy: Option<u32>,
    /// Local side score before this round.
    pub score_local: Option<u32>,
    /// Enemy consecutive round losses before this round.
    pub enemy_loss_streak: Option<u32>,
    /// Local consecutive round losses before this round.
    pub local_loss_streak: Option<u32>,
    /// Map name.
    pub map: Option<String>,
    /// Local player observation (default live GSI).
    pub local_player: Option<LocalPlayerObservation>,
}

/// Roster identity entry (resolved from scoreboard OCR/killfeed/manual).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RosterEntry {
    /// Resolved SteamID (or stable identity key).
    pub player_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Side observed for this entry.
    pub side: Option<Side>,
    /// Optional observer slot.
    pub observer_slot: Option<u32>,
}

/// Scoreboard row observation (KDA and/or money/equipment columns).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardRowObservation {
    /// Resolved SteamID (or stable identity key).
    pub player_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Observed side.
    pub side: Option<Side>,
    /// Kills.
    pub kills: Option<i32>,
    /// Deaths.
    pub deaths: Option<i32>,
    /// Assists.
    pub assists: Option<i32>,
    /// Headshots.
    pub headshots: Option<i32>,
    /// Damage.
    pub damage: Option<i32>,
    /// Observed cash (freeze-end post-buy when captured at freeze).
    pub money: Option<i32>,
    /// Observed equipment value.
    pub equipment_value: Option<i32>,
    /// Alive flag if visible.
    pub alive: Option<bool>,
    /// Observation confidence 0..=1 (OCR/vision).
    pub confidence: Option<f32>,
}

/// Direct observation of one enemy player (spectated GSI block or manual row).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerDirectObservation {
    /// SteamID/identity key.
    pub player_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Side.
    pub side: Option<Side>,
    /// Observed cash.
    pub money: Option<i32>,
    /// Observed equipment value.
    pub equipment_value: Option<i32>,
    /// Observed weapons.
    #[serde(default)]
    pub weapons: Vec<String>,
    /// Alive flag.
    pub alive: Option<bool>,
    /// Source (`gsi` for spectated, `manual` for manual row).
    pub source: Source,
}

/// Freeze-time observations available before/at the freeze-end prediction.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FreezeObservation {
    /// Public round context.
    pub public: PublicRoundContext,
    /// Roster identities for this round (if resolved).
    #[serde(default)]
    pub roster: Vec<RosterEntry>,
    /// Scoreboard KDA rows at freeze (if captured/visible).
    #[serde(default)]
    pub scoreboard_kda: Vec<ScoreboardRowObservation>,
    /// Scoreboard money/equipment rows at freeze (unvalidated in live CS2).
    #[serde(default)]
    pub scoreboard_money: Vec<ScoreboardRowObservation>,
    /// Optional direct observation of one enemy player (spectated GSI block).
    pub spectated_enemy: Option<PlayerDirectObservation>,
    /// Optional manual overrides supplied with the observation.
    pub manual: Option<crate::overrides::EnemyTeamOverride>,
}

/// One kill observation from killfeed OCR or demo evidence.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillEventObservation {
    /// Attacker SteamID/key.
    pub attacker_id: Option<String>,
    /// Attacker display name.
    pub attacker_name: Option<String>,
    /// Attacker side.
    pub attacker_side: Option<Side>,
    /// Victim SteamID/key.
    pub victim_id: Option<String>,
    /// Victim display name.
    pub victim_name: Option<String>,
    /// Victim side.
    pub victim_side: Option<Side>,
    /// Assister SteamID/key.
    pub assister_id: Option<String>,
    /// Assister display name.
    pub assister_name: Option<String>,
    /// Weapon name (GSI/demo alias).
    pub weapon: Option<String>,
    /// Headshot flag.
    pub headshot: Option<bool>,
    /// Teamkill flag (derived by caller when sides match).
    pub teamkill: Option<bool>,
    /// Suicide/world flag.
    pub suicide: Option<bool>,
    /// OCR confidence 0..=1.
    pub confidence: Option<f32>,
}

/// Round end observations (consumed after the round freeze-end prediction).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoundOutcomeObservation {
    /// Round number.
    pub round: u32,
    /// Observed winner.
    pub winner: Option<Side>,
    /// Bomb planted flag (public `round.bomb` / outcome).
    pub planted: Option<bool>,
    /// Bomb defused flag.
    pub defused: Option<bool>,
    /// Bomb exploded flag.
    pub exploded: Option<bool>,
    /// Killfeed observations for this round (empty when unavailable).
    #[serde(default)]
    pub kills: Vec<KillEventObservation>,
    /// Optional direct planter identity (manual/vision/spectator).
    pub planter_id: Option<String>,
    /// Optional direct defuser identity (manual/vision/spectator).
    pub defuser_id: Option<String>,
    /// Optional end-of-round scoreboard KDA capture (alternative to next freeze).
    #[serde(default)]
    pub end_scoreboard_kda: Vec<ScoreboardRowObservation>,
}

/// Canonical evidence labels used in estimates.
pub fn evidence_label_public() -> &'static str {
    "public"
}

/// Evidence summary attached to estimates.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EvidenceUsed {
    /// Canonical observation sources used (e.g. `public`, `killfeed`,
    /// `roster`, `scoreboard_kda`, `scoreboard_money`, `spectated_enemy`,
    /// `manual`).
    pub sources: Vec<String>,
    /// Number of completed rounds committed into the state.
    pub rounds_committed: u32,
    /// Killfeed kill records ingested in committed rounds.
    pub kills_observed: u32,
    /// Scoreboard rows ingested (KDA and money).
    pub scoreboard_rows_observed: u32,
    /// Scoreboard money/equipment rows assimilated.
    pub money_rows_assimilated: u32,
    /// Direct (spectated/manual) player rows assimilated.
    pub direct_rows_assimilated: u32,
    /// Non-fatal notes (e.g. noisy rows dropped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Money estimate with interval, provenance, confidence and assumptions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MoneyEstimate {
    /// Point estimate (rounded dollars).
    pub point: Option<i32>,
    /// Lower interval bound (rounded dollars).
    pub low: Option<i32>,
    /// Upper interval bound (rounded dollars).
    pub high: Option<i32>,
    /// Provenance source of the point value.
    pub source: Source,
    /// Confidence tier.
    pub confidence: Confidence,
    /// Transparent assumptions (omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl MoneyEstimate {
    /// Explicitly unknown estimate.
    pub fn unknown() -> Self {
        Self {
            point: None,
            low: None,
            high: None,
            source: Source::Unknown,
            confidence: Confidence::Unknown,
            assumptions: Vec::new(),
        }
    }

    /// Estimate from point + interval.
    pub fn new(
        point: Option<i32>,
        low: Option<i32>,
        high: Option<i32>,
        source: Source,
        confidence: Confidence,
    ) -> Self {
        let (low, high) = match (low, high) {
            (Some(mut l), Some(mut h)) => {
                if l > h {
                    std::mem::swap(&mut l, &mut h);
                }
                (Some(l), Some(h))
            }
            (l, h) => (l, h),
        };
        Self {
            point,
            low,
            high,
            source,
            confidence,
            assumptions: Vec::new(),
        }
    }

    /// Exact deterministic rules value (zero-width interval).
    pub fn rules(value: i32) -> Self {
        Self::new(
            Some(value),
            Some(value),
            Some(value),
            Source::Rules,
            Confidence::High,
        )
    }

    /// Manual override value (zero-width interval, high confidence).
    pub fn manual(value: i32, assumption: impl Into<String>) -> Self {
        let mut estimate = Self::new(
            Some(value),
            Some(value),
            Some(value),
            Source::Manual,
            Confidence::High,
        );
        estimate.assumptions.push(assumption.into());
        estimate
    }

    /// Attach an assumption.
    pub fn with_assumption(mut self, assumption: impl Into<String>) -> Self {
        self.assumptions.push(assumption.into());
        self
    }

    /// Whether a concrete point value exists.
    pub fn is_known(&self) -> bool {
        self.point.is_some()
    }
}

/// Probability distribution over structural team buy tags.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TagDistribution {
    /// Full-buy probability.
    #[serde(default)]
    pub full: f64,
    /// Half-buy probability.
    #[serde(default)]
    pub half: f64,
    /// Force-buy probability.
    #[serde(default)]
    pub force: f64,
    /// Eco/save probability.
    #[serde(default)]
    pub eco: f64,
}

impl TagDistribution {
    /// Normalize probabilities (all-zero becomes uniform).
    pub fn normalized(&self) -> Self {
        let sum = self.full + self.half + self.force + self.eco;
        if !sum.is_finite() || sum <= 0.0 {
            return Self {
                full: 0.25,
                half: 0.25,
                force: 0.25,
                eco: 0.25,
            };
        }
        Self {
            full: self.full / sum,
            half: self.half / sum,
            force: self.force / sum,
            eco: self.eco / sum,
        }
    }

    /// Add weighted probability mass from another distribution.
    pub fn accumulate(&mut self, other: &Self, weight: f64) {
        if weight <= 0.0 || !weight.is_finite() {
            return;
        }
        self.full += other.full * weight;
        self.half += other.half * weight;
        self.force += other.force * weight;
        self.eco += other.eco * weight;
    }

    /// Most likely tag (ties resolved full -> half -> force -> eco).
    pub fn argmax(&self) -> BuyTag {
        let dist = self.normalized();
        let candidates = [
            (BuyTag::Full, dist.full),
            (BuyTag::Half, dist.half),
            (BuyTag::Force, dist.force),
            (BuyTag::Eco, dist.eco),
        ];
        candidates
            .into_iter()
            .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(tag, _)| tag)
            .unwrap_or(BuyTag::Eco)
    }
}

/// Buy-tag estimate with distribution, provenance and assumptions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct TagEstimate {
    /// Most likely buy tag.
    pub point: BuyTag,
    /// Probability distribution over tags.
    pub distribution: TagDistribution,
    /// Provenance source.
    pub source: Source,
    /// Confidence tier.
    pub confidence: Confidence,
    /// Transparent assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

impl TagEstimate {
    /// Unknown buy-tag estimate with uniform distribution.
    pub fn unknown() -> Self {
        Self {
            point: BuyTag::Unknown,
            distribution: TagDistribution::default(),
            source: Source::Unknown,
            confidence: Confidence::Unknown,
            assumptions: Vec::new(),
        }
    }

    /// Build from a distribution and provenance.
    pub fn from_distribution(
        distribution: TagDistribution,
        source: Source,
        confidence: Confidence,
    ) -> Self {
        let normalized = distribution.normalized();
        let point = normalized.argmax();
        Self {
            point,
            distribution: normalized,
            source,
            confidence,
            assumptions: Vec::new(),
        }
    }
}

/// One explicit unknown in an enemy estimate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EstimateUnknown {
    /// Field path (e.g. `enemyTeam.players[0].money`).
    pub path: String,
    /// Why the value is unknown/uncertain.
    pub reason: String,
    /// Optional suggested action to resolve it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Per-player enemy estimate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyPlayerEstimate {
    /// SteamID/identity key when resolved.
    pub player_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Enemy side.
    pub side: Side,
    /// Whether the roster identity is known (false for anonymous slots).
    pub identified: bool,
    /// Cash before freeze-time buys.
    pub pre_buy_money: MoneyEstimate,
    /// Cash after freeze-time buys.
    pub post_buy_money: MoneyEstimate,
    /// Freeze-time spend.
    pub spent: MoneyEstimate,
    /// Equipment value after freeze-time buys.
    pub equip_value: MoneyEstimate,
    /// Structural per-player loadout/buy tag.
    pub buy_tag: TagEstimate,
    /// Transparent assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Team-level enemy economy estimate for one round.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyTeamEstimate {
    /// Round number.
    pub round: u32,
    /// Enemy side.
    pub enemy_side: Side,
    /// Phase label (`freeze_end`).
    pub phase: String,
    /// Team cash before freeze-time buys.
    pub team_pre_buy_money: MoneyEstimate,
    /// Team cash after freeze-time buys.
    pub team_post_buy_money: MoneyEstimate,
    /// Team total freeze-time spend.
    pub team_spent: MoneyEstimate,
    /// Team total equipment value.
    pub team_equip_value: MoneyEstimate,
    /// Optional next-round pre-buy forecast (filled after round events).
    pub team_next_pre_buy_money: Option<MoneyEstimate>,
    /// Team structural buy tag.
    pub team_buy_tag: TagEstimate,
    /// Per-player estimates (empty when roster unknown).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<EnemyPlayerEstimate>,
    /// Evidence summary.
    pub evidence: EvidenceUsed,
    /// Overall assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknowns: Vec<EstimateUnknown>,
    /// Estimator version.
    pub estimator_version: String,
    /// Behavior calibration version.
    pub calibration_version: String,
    /// Ruleset version.
    pub ruleset_version: String,
    /// Estimator method label.
    pub method: String,
    /// Nominal interval coverage (e.g. 0.8 for 10th-90th percentile).
    pub interval_nominal_coverage: f64,
    /// Overall confidence tier.
    pub confidence: Confidence,
}

/// Next-round pre-buy forecast after observing a completed round.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyNextRoundForecast {
    /// Round whose events were consumed.
    pub from_round: u32,
    /// Next round number.
    pub next_round: u32,
    /// Enemy side.
    pub enemy_side: Side,
    /// Forecasted team cash before next round's buys.
    pub team_next_pre_buy_money: MoneyEstimate,
    /// Evidence summary.
    pub evidence: EvidenceUsed,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Estimator version.
    pub estimator_version: String,
    /// Calibration version.
    pub calibration_version: String,
}

/// Convenience map from tag string to probability used in protocol/DTO output.
pub fn tag_distribution_map(dist: &TagDistribution) -> BTreeMap<String, f64> {
    let normalized = dist.normalized();
    BTreeMap::from([
        ("full".to_string(), normalized.full),
        ("half".to_string(), normalized.half),
        ("force".to_string(), normalized.force),
        ("eco".to_string(), normalized.eco),
    ])
}

/// Choose the best tag from a distribution for a normalized tag name map.
pub fn tag_from_distribution(dist: &TagDistribution) -> BuyTag {
    dist.argmax()
}
