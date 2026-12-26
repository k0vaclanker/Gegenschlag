//! Generic, bounded economy observation ingestion with provenance, dedup,
//! identity resolution and adapters for GSI, manual/legacy DTOs, evidence and
//! passive vision batches.
//!
//! The ledger is pure (no IO/network/capture). It keeps per-round normalized
//! observations, deduplicates batches/kills/rows, resolves visible names
//! conservatively through [`crate::identity::IdentityResolver`], surfaces
//! conflicts instead of silently overwriting direct facts, and stores manual
//! overrides separately so estimators apply the documented precedence
//! (`GSI > manual > vision > inferred/rules`).

use super::estimates::EvidenceSummary;
use super::subjects::{normalize_identity_key, EconomyPerspective};
use crate::enemy_economy::types::{
    FreezeObservation, KillEventObservation, LocalPlayerObservation, MatchStatsObservation,
    PublicRoundContext, RosterEntry, RoundOutcomeObservation as LegacyRoundOutcome,
    ScoreboardRowObservation as LegacyScoreboardRow,
};
use crate::evidence::{EvidenceSource, KillEvidence};
use crate::identity::{IdentityResolution, IdentityResolver, IdentitySide, PlayerProfile};
use crate::overrides::ManualOverrides;
use crate::provenance::Source;
use crate::rules::Side;
use crate::vision::{
    BombEventKind, ObservationBatch as VisionObservationBatch, VisionObservation,
    VisionValidationLimits,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Observation moment/phase label for freeze-end snapshots.
pub const MOMENT_FREEZE_END: &str = "freeze_end";
/// Observation moment label for live/in-round observations.
pub const MOMENT_LIVE: &str = "live";
/// Observation moment label for round-end/over observations.
pub const MOMENT_ROUND_END: &str = "round_end";

/// Observation source/channel label for GSI public match state.
pub const CHANNEL_PUBLIC: &str = "public";
/// Observation source/channel label for local/spectated/allplayers GSI.
pub const CHANNEL_GSI: &str = "gsi";
/// Observation source/channel label for scoreboard OCR KDA rows.
pub const CHANNEL_SCOREBOARD_KDA: &str = "scoreboard_kda";
/// Observation source/channel label for scoreboard money/equipment rows.
pub const CHANNEL_SCOREBOARD_MONEY: &str = "scoreboard_money";
/// Observation source/channel label for killfeed OCR/observed kills.
pub const CHANNEL_KILLFEED: &str = "killfeed";
/// Observation source/channel label for manual overrides.
pub const CHANNEL_MANUAL: &str = "manual";
/// Observation source/channel label for vision/OCR batches.
pub const CHANNEL_VISION: &str = "vision_ocr";

/// Generic observation ingestion error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ObservationError {
    /// Batch failed structural validation.
    Malformed(String),
    /// Batch exceeded configured bounds.
    LimitExceeded(String),
    /// Round number is missing/invalid.
    InvalidRound(String),
}

impl std::fmt::Display for ObservationError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(msg) => write!(f, "malformed observation batch: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "observation limit exceeded: {msg}"),
            Self::InvalidRound(msg) => write!(f, "invalid observation round: {msg}"),
        }
    }
}

impl std::error::Error for ObservationError {}

/// Public match/round context observation (absolute CT/T scores).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PublicContextObservation {
    /// Map name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map_name: Option<String>,
    /// Game mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Map/round phase label (`freezetime`/`live`/`over`/`gameover`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// Local player's side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_side: Option<Side>,
    /// Explicit enemy side override when local side is unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enemy_side: Option<Side>,
    /// CT score.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_ct: Option<u32>,
    /// T score.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score_t: Option<u32>,
    /// CT consecutive round losses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_streak_ct: Option<u32>,
    /// T consecutive round losses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_streak_t: Option<u32>,
    /// Whether this is a half start (explicit GSI/rules).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_start: Option<bool>,
    /// Whether this is overtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overtime: Option<bool>,
    /// Start money if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_money: Option<i32>,
    /// Current bomb state (`none`/`planted`/`defused`/`exploded`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bomb_state: Option<String>,
    /// Observed round winner if already known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_winner: Option<Side>,
    /// Local player identity key (SteamID when known).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_player_id: Option<String>,
    /// Local player display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_player_name: Option<String>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Roster identity observation.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RosterObservation {
    /// Stable identity key (SteamID64 when resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Observed side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Observer slot when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer_slot: Option<u32>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Match/scoreboard stats observation.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerMatchStats {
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
    /// MVPs when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mvps: Option<i32>,
    /// Score when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<i32>,
}

/// Direct player state observation (GSI local/spectated/allplayers or manual).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerStateObservation {
    /// Moment label (`freeze_end`/`live`/`round_end`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moment: Option<String>,
    /// Stable identity key (SteamID64 when resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Player side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Observer slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observer_slot: Option<u32>,
    /// Alive flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<bool>,
    /// Health.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<i32>,
    /// Armor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armor: Option<i32>,
    /// Helmet flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub helmet: Option<bool>,
    /// Defuse kit flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuse_kit: Option<bool>,
    /// Cash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<i32>,
    /// Equipment value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equipment_value: Option<i32>,
    /// Round kills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_kills: Option<i32>,
    /// Round headshot kills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round_headshot_kills: Option<i32>,
    /// Weapons in slot order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weapons: Vec<String>,
    /// Cumulative match stats.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub match_stats: Option<PlayerMatchStats>,
    /// Optional pre-buy cash (when an observer/scoreboard/vision source exposes it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_buy_money: Option<i32>,
    /// Optional freeze-time spend (`pre_buy - post_buy`) when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<i32>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Scoreboard row observation (KDA and/or money/equipment columns).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardRowObservation {
    /// Moment label (`freeze_end`/`live`/`round_end`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moment: Option<String>,
    /// Stable identity key (SteamID64 when resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Player side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Kills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kills: Option<i32>,
    /// Deaths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deaths: Option<i32>,
    /// Assists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assists: Option<i32>,
    /// Headshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headshots: Option<i32>,
    /// Damage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<i32>,
    /// Observed cash (freeze-end post-buy when captured at freeze).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<i32>,
    /// Observed equipment value.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equipment_value: Option<i32>,
    /// Alive flag when visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<bool>,
    /// Weapons when visible.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weapons: Vec<String>,
    /// Optional pre-buy cash (when exposed by an observer/vision/offline feed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_buy_money: Option<i32>,
    /// Optional freeze-time spend (`pre_buy - post_buy`) when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spent: Option<i32>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Kill observation (killfeed/evidence/GSI/manual).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillObservation {
    /// Attacker identity key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker_id: Option<String>,
    /// Attacker display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker_name: Option<String>,
    /// Attacker side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attacker_side: Option<Side>,
    /// Victim identity key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_id: Option<String>,
    /// Victim display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_name: Option<String>,
    /// Victim side.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_side: Option<Side>,
    /// Assister identity key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assister_id: Option<String>,
    /// Assister display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assister_name: Option<String>,
    /// Weapon name/alias.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon: Option<String>,
    /// Headshot flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headshot: Option<bool>,
    /// Teamkill flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub teamkill: Option<bool>,
    /// Suicide/world kill flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suicide: Option<bool>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Bomb event observation.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct BombObservation {
    /// Event kind.
    pub kind: BombEventKind,
    /// Player identity key when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Player display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_name: Option<String>,
    /// Player side when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Side>,
    /// Bomb site when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Round outcome observation.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoundOutcomeObservation {
    /// Observed winner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub winner: Option<Side>,
    /// Inferred/observed round end reason label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Bomb planted in this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planted: Option<bool>,
    /// Bomb defused in this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defused: Option<bool>,
    /// Bomb exploded in this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exploded: Option<bool>,
    /// Planter identity key when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planter_id: Option<String>,
    /// Planter display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub planter_name: Option<String>,
    /// Defuser identity key when observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuser_id: Option<String>,
    /// Defuser display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defuser_name: Option<String>,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Generic observation payload inside a batch.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum EconomyObservation {
    /// Public match/round context.
    Public(PublicContextObservation),
    /// Roster identity entry.
    Roster(RosterObservation),
    /// Direct player state.
    PlayerState(PlayerStateObservation),
    /// Scoreboard row.
    ScoreboardRow(ScoreboardRowObservation),
    /// Kill event.
    Kill(KillObservation),
    /// Bomb event.
    Bomb(BombObservation),
    /// Round outcome.
    RoundOutcome(RoundOutcomeObservation),
    /// Free-form visible name mention (promotes identity only after review).
    NameMention(NameMentionObservation),
}

/// Visible name mention observation (e.g. from HUD/vision text).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NameMentionObservation {
    /// Visible text.
    pub text: String,
    /// Record provenance source.
    #[serde(default)]
    pub source: Source,
    /// Record confidence score `0..=1`.
    #[serde(default)]
    pub confidence: f32,
}

/// Envelope for a batch of normalized generic observations.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EconomyObservationBatch {
    /// Stable batch id used for dedup.
    pub batch_id: String,
    /// Round number (1-based).
    pub round: u32,
    /// Moment/phase label (`freeze_end`/`live`/`round_end`).
    pub moment: String,
    /// Observation timestamp (epoch ms).
    #[serde(default)]
    pub observed_at_ms: u64,
    /// Baseline provenance source for the batch.
    #[serde(default)]
    pub source: Source,
    /// Source/channel label (e.g. `gsi`, `killfeed`, `scoreboard_ocr`).
    pub channel: String,
    /// Overall confidence score `0..=1`.
    pub confidence: f32,
    /// Observations in the batch.
    #[serde(default)]
    pub observations: Vec<EconomyObservation>,
}

impl EconomyObservationBatch {
    /// Validate structural bounds/confidence before ingestion.
    pub fn validate(&self) -> Result<(), ObservationError> {
        let invalid = |msg: String| Err(ObservationError::Malformed(msg));
        if self.batch_id.trim().is_empty() || self.batch_id.chars().count() > 128 {
            return invalid("batchId must be 1..=128 characters".to_string());
        }
        if self.round == 0 || self.round > 10_000 {
            return Err(ObservationError::InvalidRound(format!(
                "round must be 1..=10000, got {}",
                self.round
            )));
        }
        if self.moment.trim().is_empty() || self.moment.chars().count() > 64 {
            return invalid("moment must be 1..=64 characters".to_string());
        }
        if self.channel.trim().is_empty() || self.channel.chars().count() > 64 {
            return invalid("channel must be 1..=64 characters".to_string());
        }
        if !self.confidence.is_finite() || !(0.0..=1.0).contains(&self.confidence) {
            return invalid(format!(
                "batch confidence out of range 0..=1: {}",
                self.confidence
            ));
        }
        Ok(())
    }
}

/// Why an observation/batch was rejected.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ObservationRejectReason {
    /// Structural validation failed.
    Malformed,
    /// Confidence below configured minimum.
    LowConfidence,
    /// Duplicate batch id.
    DuplicateBatch,
    /// Duplicate observation (kill/row/event dedup).
    Duplicate,
    /// Round/bounds outside configured window.
    OutOfWindow,
    /// Exceeded configured observation/round limits.
    LimitExceeded,
}

/// Rejection/audit record.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationRejection {
    /// Batch id.
    pub batch_id: String,
    /// Round number.
    pub round: u32,
    /// Reason code.
    pub reason: ObservationRejectReason,
    /// Short detail.
    pub detail: String,
}

/// Conflict between observation sources (e.g. manual vs GSI) recorded rather
/// than silently overwritten.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationConflict {
    /// Round number.
    pub round: u32,
    /// Field path.
    pub path: String,
    /// Source that won/was retained.
    pub existing_source: Source,
    /// Challenger source.
    pub challenger_source: Source,
    /// Human-readable detail.
    pub message: String,
}

/// Result of ingesting one batch.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IngestReport {
    /// Batch id.
    pub batch_id: String,
    /// Round number.
    pub round: u32,
    /// Observations accepted into normalized state.
    pub accepted: u32,
    /// Observations rejected (malformed/low confidence/out of window).
    pub rejected: u32,
    /// Duplicate observations/batches suppressed.
    pub duplicates: u32,
    /// Conflicts surfaced.
    pub conflicts: u32,
    /// Non-fatal notes/warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

/// Bounded observation ledger configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationIngestConfig {
    /// Minimum effective confidence for observations (default 0.35).
    pub min_confidence: f32,
    /// Maximum observations accepted per batch (default 256).
    pub max_observations_per_batch: usize,
    /// Maximum batches per round (default 128).
    pub max_batches_per_round: usize,
    /// Maximum retained rounds (default 64).
    pub max_rounds: usize,
    /// Whether low-confidence observations are rejected (default true).
    pub reject_low_confidence: bool,
}

impl Default for ObservationIngestConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.35,
            max_observations_per_batch: 256,
            max_batches_per_round: 128,
            max_rounds: 64,
            reject_low_confidence: true,
        }
    }
}

/// Normalized observations for one round.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoundObservationSnapshot {
    /// Round number.
    pub round: u32,
    /// Public round context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<PublicContextObservation>,
    /// Resolved/observed roster entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roster: Vec<RosterObservation>,
    /// Direct player state observations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<PlayerStateObservation>,
    /// Scoreboard rows (KDA/money/equipment).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scoreboard: Vec<ScoreboardRowObservation>,
    /// Deduplicated kill observations for the round.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kills: Vec<KillObservation>,
    /// Bomb event observations.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bomb_events: Vec<BombObservation>,
    /// Round outcome if observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outcome: Option<RoundOutcomeObservation>,
    /// Visible name mentions not yet promoted to identities.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub name_mentions: Vec<String>,
    /// Evidence summary for this round.
    #[serde(default)]
    pub evidence: EvidenceSummary,
}

impl RoundObservationSnapshot {
    /// Direct player state observations for a side (source/confidence retained
    /// on each record).
    pub fn players_on_side(&self, side: Side) -> Vec<&PlayerStateObservation> {
        self.players
            .iter()
            .filter(|player| player.side.is_none() || player.side == Some(side))
            .collect()
    }

    /// Scoreboard rows for a side.
    pub fn scoreboard_on_side(&self, side: Side) -> Vec<&ScoreboardRowObservation> {
        self.scoreboard
            .iter()
            .filter(|row| row.side.is_none() || row.side == Some(side))
            .collect()
    }

    /// Kills observed for the round.
    pub fn kills_observed(&self) -> bool {
        !self.kills.is_empty()
    }

    /// Build a legacy `FreezeObservation` for a concrete target side.
    ///
    /// `local_player` is the observer's local GSI state when it belongs to the
    /// legacy estimator's "local/opponent" perspective (pass `None` when the
    /// target side is the observer's own team so local state is not treated as
    /// opposing-side latent evidence).
    pub fn to_legacy_freeze(
        &self,
        target_side: Side,
        perspective: &EconomyPerspective,
        local_player: Option<LocalPlayerObservation>,
        manual: Option<crate::overrides::EnemyTeamOverride>,
    ) -> FreezeObservation {
        let public = self.public.clone().unwrap_or_default();
        let opponent_side = target_side.opposite();
        let score_for = |side: Side| match side {
            Side::CT => public.score_ct,
            Side::T => public.score_t,
        };
        let loss_for = |side: Side| match side {
            Side::CT => public.loss_streak_ct,
            Side::T => public.loss_streak_t,
        };
        let half_start = public
            .half_start
            .or_else(|| crate::rules::is_half_start(self.round).then_some(true));
        let start_money = public
            .start_money
            .or_else(|| crate::rules::start_money_for_round(self.round));
        let _ = perspective;
        let context = PublicRoundContext {
            round: self.round,
            enemy_side: Some(target_side),
            local_side: Some(opponent_side),
            half_start,
            overtime: public.overtime.or(Some(self.round >= 25)),
            start_money,
            score_enemy: score_for(target_side),
            score_local: score_for(opponent_side),
            enemy_loss_streak: loss_for(target_side),
            local_loss_streak: loss_for(opponent_side),
            map: public.map_name.clone(),
            local_player,
        };
        let mut roster: Vec<RosterEntry> = self
            .roster
            .iter()
            .filter(|entry| entry.side.is_none() || entry.side == Some(target_side))
            .map(|entry| RosterEntry {
                player_id: entry.player_id.clone(),
                name: entry.name.clone(),
                side: entry.side.or(Some(target_side)),
                observer_slot: entry.observer_slot,
            })
            .collect();
        for player in self.players_on_side(target_side) {
            if player.player_id.is_some() || player.name.is_some() {
                let entry = RosterEntry {
                    player_id: player.player_id.clone(),
                    name: player.name.clone(),
                    side: Some(target_side),
                    observer_slot: player.observer_slot,
                };
                if !roster.iter().any(|existing| {
                    (existing.player_id.is_some() && existing.player_id == entry.player_id)
                        || (existing.name.is_some() && existing.name == entry.name)
                }) {
                    roster.push(entry);
                }
            }
        }
        if let Some(manual) = manual.as_ref() {
            if let Some(players) = manual.players.as_ref() {
                for (key, row) in players {
                    let entry = RosterEntry {
                        player_id: Some(key.clone()),
                        name: row.name.clone().or_else(|| Some(key.clone())),
                        side: Some(target_side),
                        observer_slot: None,
                    };
                    if !roster.iter().any(|existing| {
                        (existing.player_id.is_some() && existing.player_id == entry.player_id)
                            || (existing.name.is_some() && existing.name == entry.name)
                    }) {
                        roster.push(entry);
                    }
                }
            }
        }
        let mut scoreboard_kda = Vec::new();
        let mut scoreboard_money = Vec::new();
        for row in self.scoreboard_on_side(target_side) {
            let has_kda = row.kills.is_some()
                || row.deaths.is_some()
                || row.assists.is_some()
                || row.headshots.is_some()
                || row.damage.is_some();
            let has_money = row.money.is_some() || row.equipment_value.is_some();
            if has_kda {
                scoreboard_kda.push(LegacyScoreboardRow {
                    player_id: row.player_id.clone(),
                    name: row.name.clone(),
                    side: row.side.or(Some(target_side)),
                    kills: row.kills,
                    deaths: row.deaths,
                    assists: row.assists,
                    headshots: row.headshots,
                    damage: row.damage,
                    money: None,
                    equipment_value: None,
                    alive: row.alive,
                    confidence: Some(row.confidence),
                });
            }
            if has_money {
                scoreboard_money.push(LegacyScoreboardRow {
                    player_id: row.player_id.clone(),
                    name: row.name.clone(),
                    side: row.side.or(Some(target_side)),
                    kills: None,
                    deaths: None,
                    assists: None,
                    headshots: None,
                    damage: None,
                    money: row.money,
                    equipment_value: row.equipment_value,
                    alive: row.alive,
                    confidence: Some(row.confidence),
                });
            }
        }
        // First direct target-side player observation becomes the legacy
        // single-player direct/spectated block; additional direct rows with
        // money/equipment feed the money assimilation seam as well.
        let mut spectated: Option<crate::enemy_economy::PlayerDirectObservation> = None;
        let mut direct_money_rows: Vec<LegacyScoreboardRow> = Vec::new();
        for player in self.players_on_side(target_side) {
            if player.money.is_none() && player.equipment_value.is_none() {
                continue;
            }
            if spectated.is_none() {
                spectated = Some(crate::enemy_economy::PlayerDirectObservation {
                    player_id: player.player_id.clone(),
                    name: player.name.clone(),
                    side: Some(target_side),
                    money: player.money,
                    equipment_value: player.equipment_value,
                    weapons: player.weapons.clone(),
                    alive: player.alive,
                    source: player.source,
                });
            } else {
                direct_money_rows.push(LegacyScoreboardRow {
                    player_id: player.player_id.clone(),
                    name: player.name.clone(),
                    side: Some(target_side),
                    kills: None,
                    deaths: None,
                    assists: None,
                    headshots: None,
                    damage: None,
                    money: player.money,
                    equipment_value: player.equipment_value,
                    alive: player.alive,
                    confidence: Some(player.confidence.max(0.5)),
                });
            }
        }
        scoreboard_money.extend(direct_money_rows);
        FreezeObservation {
            public: context,
            roster,
            scoreboard_kda,
            scoreboard_money,
            spectated_enemy: spectated,
            manual,
        }
    }

    /// Build a legacy `RoundOutcomeObservation` from the normalized round.
    pub fn to_legacy_outcome(&self) -> LegacyRoundOutcome {
        let outcome = self.outcome.clone().unwrap_or_default();
        let mut planted = outcome.planted;
        let mut defused = outcome.defused;
        let mut exploded = outcome.exploded;
        for event in &self.bomb_events {
            match event.kind {
                BombEventKind::Planted => planted = Some(true),
                BombEventKind::Defused => {
                    planted = planted.or(Some(true));
                    defused = Some(true);
                }
                BombEventKind::Exploded => {
                    planted = planted.or(Some(true));
                    exploded = Some(true);
                }
                BombEventKind::Dropped | BombEventKind::PickedUp => {}
            }
        }
        let planter_id = outcome.planter_id.clone().or_else(|| {
            self.bomb_events
                .iter()
                .find(|event| event.kind == BombEventKind::Planted)
                .and_then(|event| {
                    event
                        .player_id
                        .clone()
                        .or_else(|| normalize_identity_key(event.player_name.as_deref()))
                })
        });
        let defuser_id = outcome.defuser_id.clone().or_else(|| {
            self.bomb_events
                .iter()
                .find(|event| event.kind == BombEventKind::Defused)
                .and_then(|event| {
                    event
                        .player_id
                        .clone()
                        .or_else(|| normalize_identity_key(event.player_name.as_deref()))
                })
        });
        let end_scoreboard_kda: Vec<LegacyScoreboardRow> = self
            .scoreboard
            .iter()
            .filter(|row| row.kills.is_some() || row.deaths.is_some() || row.assists.is_some())
            .map(|row| LegacyScoreboardRow {
                player_id: row.player_id.clone(),
                name: row.name.clone(),
                side: row.side,
                kills: row.kills,
                deaths: row.deaths,
                assists: row.assists,
                headshots: row.headshots,
                damage: row.damage,
                money: None,
                equipment_value: None,
                alive: row.alive,
                confidence: Some(row.confidence),
            })
            .collect();
        LegacyRoundOutcome {
            round: self.round,
            winner: outcome
                .winner
                .or_else(|| self.public.as_ref().and_then(|public| public.round_winner)),
            planted,
            defused,
            exploded,
            kills: self.kills.iter().map(kill_to_legacy).collect(),
            planter_id,
            defuser_id,
            end_scoreboard_kda,
        }
    }

    /// Merge observations from another snapshot into this one (identity-aware,
    /// preserving existing values and appending new records; outcomes take the
    /// newest non-empty fields when not already observed).
    pub fn merge_from(&mut self, other: &RoundObservationSnapshot) {
        if other.round != 0 && self.round == 0 {
            self.round = other.round;
        }
        if let Some(incoming) = &other.public {
            if let Some(existing) = self.public.as_mut() {
                merge_opt(
                    &mut existing.map_name,
                    incoming.map_name.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.mode,
                    incoming.mode.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.phase,
                    incoming.phase.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.local_side,
                    incoming.local_side,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.enemy_side,
                    incoming.enemy_side,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.score_ct,
                    incoming.score_ct,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.score_t,
                    incoming.score_t,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.loss_streak_ct,
                    incoming.loss_streak_ct,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.loss_streak_t,
                    incoming.loss_streak_t,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.half_start,
                    incoming.half_start,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.overtime,
                    incoming.overtime,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.start_money,
                    incoming.start_money,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.bomb_state,
                    incoming.bomb_state.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.round_winner,
                    incoming.round_winner,
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.local_player_id,
                    incoming.local_player_id.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.local_player_name,
                    incoming.local_player_name.clone(),
                    existing.source,
                    incoming.source,
                    &mut IngestReport::default(),
                );
                if source_priority(incoming.source) >= source_priority(existing.source) {
                    existing.source = incoming.source;
                    existing.confidence = existing.confidence.max(incoming.confidence);
                }
            } else {
                self.public = Some(incoming.clone());
            }
        }
        for entry in &other.roster {
            if !self.roster.iter().any(|existing| {
                (entry.player_id.is_some() && existing.player_id == entry.player_id)
                    || (entry.name.is_some() && existing.name == entry.name)
            }) {
                self.roster.push(entry.clone());
            }
        }
        for player in &other.players {
            let norm =
                normalize_identity_key(player.player_id.as_deref().or(player.name.as_deref()));
            let moment = player.moment.clone();
            if let Some(existing) = self.players.iter_mut().find(|existing| {
                let existing_norm = normalize_identity_key(
                    existing.player_id.as_deref().or(existing.name.as_deref()),
                );
                existing.moment == moment && norm.is_some() && existing_norm == norm
            }) {
                let replace = source_priority(player.source) > source_priority(existing.source)
                    || (player.source == existing.source && player.source == Source::Gsi);
                if replace || existing.money.is_none() {
                    existing.money = player.money.or(existing.money);
                }
                if replace || existing.equipment_value.is_none() {
                    existing.equipment_value = player.equipment_value.or(existing.equipment_value);
                }
                if replace || existing.pre_buy_money.is_none() {
                    existing.pre_buy_money = player.pre_buy_money.or(existing.pre_buy_money);
                }
                if replace || existing.spent.is_none() {
                    existing.spent = player.spent.or(existing.spent);
                }
                existing.side = existing.side.or(player.side);
                existing.alive = player.alive.or(existing.alive);
                if replace {
                    existing.source = player.source;
                }
                existing.confidence = existing.confidence.max(player.confidence);
            } else {
                self.players.push(player.clone());
            }
        }
        for row in &other.scoreboard {
            let norm = normalize_identity_key(row.player_id.as_deref().or(row.name.as_deref()));
            if let Some(existing) = self.scoreboard.iter_mut().find(|existing| {
                let existing_norm = normalize_identity_key(
                    existing.player_id.as_deref().or(existing.name.as_deref()),
                );
                norm.is_some() && existing_norm == norm
            }) {
                if row.source == Source::Gsi
                    || source_priority(row.source) > source_priority(existing.source)
                {
                    existing.money = row.money.or(existing.money);
                    existing.equipment_value = row.equipment_value.or(existing.equipment_value);
                    existing.pre_buy_money = row.pre_buy_money.or(existing.pre_buy_money);
                    existing.spent = row.spent.or(existing.spent);
                    existing.kills = row.kills.or(existing.kills);
                    existing.deaths = row.deaths.or(existing.deaths);
                    existing.assists = row.assists.or(existing.assists);
                    existing.headshots = row.headshots.or(existing.headshots);
                    existing.damage = row.damage.or(existing.damage);
                    existing.alive = row.alive.or(existing.alive);
                    existing.source = row.source;
                    existing.confidence = existing.confidence.max(row.confidence);
                }
            } else {
                self.scoreboard.push(row.clone());
            }
        }
        for kill in &other.kills {
            let key = (
                normalize_identity_key(
                    kill.attacker_id
                        .as_deref()
                        .or(kill.attacker_name.as_deref()),
                ),
                normalize_identity_key(kill.victim_id.as_deref().or(kill.victim_name.as_deref())),
                kill.weapon
                    .as_deref()
                    .map(crate::rules::canonical_weapon_key)
                    .unwrap_or_default(),
            );
            let dup = self.kills.iter().any(|existing| {
                (
                    normalize_identity_key(
                        existing
                            .attacker_id
                            .as_deref()
                            .or(existing.attacker_name.as_deref()),
                    ),
                    normalize_identity_key(
                        existing
                            .victim_id
                            .as_deref()
                            .or(existing.victim_name.as_deref()),
                    ),
                    existing
                        .weapon
                        .as_deref()
                        .map(crate::rules::canonical_weapon_key)
                        .unwrap_or_default(),
                ) == key
            });
            if !dup {
                self.kills.push(kill.clone());
            }
        }
        for event in &other.bomb_events {
            if !self.bomb_events.iter().any(|existing| {
                existing.kind == event.kind
                    && existing.player_id == event.player_id
                    && existing.site == event.site
            }) {
                self.bomb_events.push(event.clone());
            }
        }
        if let Some(outcome) = &other.outcome {
            if let Some(existing) = self.outcome.as_mut() {
                merge_copy(
                    &mut existing.winner,
                    outcome.winner,
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.planted,
                    outcome.planted,
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.defused,
                    outcome.defused,
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_copy(
                    &mut existing.exploded,
                    outcome.exploded,
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.planter_id,
                    outcome.planter_id.clone(),
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.defuser_id,
                    outcome.defuser_id.clone(),
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
                merge_opt(
                    &mut existing.reason,
                    outcome.reason.clone(),
                    existing.source,
                    outcome.source,
                    &mut IngestReport::default(),
                );
            } else {
                self.outcome = Some(outcome.clone());
            }
        }
        for mention in &other.name_mentions {
            if !self
                .name_mentions
                .iter()
                .any(|existing| existing == mention)
            {
                self.name_mentions.push(mention.clone());
            }
        }
        self.evidence.merge_from(&other.evidence);
    }

    /// Build a generic snapshot from a legacy `FreezeObservation`.
    pub fn from_legacy_freeze(freeze: &FreezeObservation) -> Self {
        let mut snapshot = Self {
            round: freeze.public.round,
            ..Default::default()
        };
        let local_side = freeze.public.local_side.or_else(|| {
            freeze
                .public
                .local_player
                .as_ref()
                .and_then(|player| player.side)
        });
        let enemy_side = freeze
            .public
            .enemy_side
            .or_else(|| local_side.map(Side::opposite));
        snapshot.public = Some(PublicContextObservation {
            map_name: freeze.public.map.clone(),
            mode: None,
            phase: None,
            local_side,
            enemy_side,
            score_ct: match (enemy_side, local_side) {
                (Some(Side::CT), _) => freeze.public.score_enemy,
                (_, Some(Side::CT)) => freeze.public.score_local,
                _ => None,
            },
            score_t: match (enemy_side, local_side) {
                (Some(Side::T), _) => freeze.public.score_enemy,
                (_, Some(Side::T)) => freeze.public.score_local,
                _ => None,
            },
            loss_streak_ct: match (enemy_side, local_side) {
                (Some(Side::CT), _) => freeze.public.enemy_loss_streak,
                (_, Some(Side::CT)) => freeze.public.local_loss_streak,
                _ => None,
            },
            loss_streak_t: match (enemy_side, local_side) {
                (Some(Side::T), _) => freeze.public.enemy_loss_streak,
                (_, Some(Side::T)) => freeze.public.local_loss_streak,
                _ => None,
            },
            half_start: freeze.public.half_start,
            overtime: freeze.public.overtime,
            start_money: freeze.public.start_money,
            bomb_state: None,
            round_winner: None,
            local_player_id: freeze
                .public
                .local_player
                .as_ref()
                .and_then(|player| player.steam_id.clone()),
            local_player_name: freeze
                .public
                .local_player
                .as_ref()
                .and_then(|player| player.name.clone()),
            source: Source::Gsi,
            confidence: 1.0,
        });
        for entry in &freeze.roster {
            snapshot.roster.push(RosterObservation {
                player_id: entry.player_id.clone(),
                name: entry.name.clone(),
                side: entry.side,
                observer_slot: entry.observer_slot,
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
        for row in &freeze.scoreboard_kda {
            snapshot
                .scoreboard
                .push(row_from_legacy(row, Source::Vision));
        }
        for row in &freeze.scoreboard_money {
            let source = Source::Vision;
            snapshot.scoreboard.push(row_from_legacy(row, source));
        }
        if let Some(player) = &freeze.public.local_player {
            snapshot.players.push(PlayerStateObservation {
                moment: Some(MOMENT_FREEZE_END.to_string()),
                player_id: player.steam_id.clone(),
                name: player.name.clone(),
                side: player.side.or(local_side),
                observer_slot: None,
                alive: Some(true),
                health: None,
                armor: player.armor,
                helmet: player.helmet,
                defuse_kit: player.defuse_kit,
                money: player.post_buy_money,
                equipment_value: player.equip_value,
                round_kills: None,
                round_headshot_kills: None,
                weapons: player.weapons.clone(),
                match_stats: player.match_stats.as_ref().map(match_stats_from_legacy),
                pre_buy_money: None,
                spent: None,
                source: Source::Gsi,
                confidence: 1.0,
            });
        }
        if let Some(direct) = &freeze.spectated_enemy {
            snapshot.players.push(PlayerStateObservation {
                moment: Some(MOMENT_FREEZE_END.to_string()),
                player_id: direct.player_id.clone(),
                name: direct.name.clone(),
                side: direct.side,
                observer_slot: None,
                alive: direct.alive,
                health: None,
                armor: None,
                helmet: None,
                defuse_kit: None,
                money: direct.money,
                equipment_value: direct.equipment_value,
                round_kills: None,
                round_headshot_kills: None,
                weapons: direct.weapons.clone(),
                match_stats: None,
                pre_buy_money: None,
                spent: None,
                source: direct.source,
                confidence: 1.0,
            });
        }
        snapshot
    }

    /// Add/merge a legacy round outcome (including embedded kills/KDA) into
    /// this snapshot.
    pub fn merge_legacy_outcome(&mut self, outcome: &LegacyRoundOutcome) {
        self.outcome = Some(RoundOutcomeObservation {
            winner: outcome.winner,
            reason: None,
            planted: outcome.planted,
            defused: outcome.defused,
            exploded: outcome.exploded,
            planter_id: outcome.planter_id.clone(),
            planter_name: None,
            defuser_id: outcome.defuser_id.clone(),
            defuser_name: None,
            source: Source::Gsi,
            confidence: 1.0,
        });
        for kill in &outcome.kills {
            self.kills.push(kill_from_legacy(kill));
        }
        for row in &outcome.end_scoreboard_kda {
            self.scoreboard.push(row_from_legacy(row, Source::Vision));
        }
    }
}

/// Generic bounded observation ledger.
#[derive(Clone, Debug)]
pub struct ObservationLedger {
    config: ObservationIngestConfig,
    rounds: BTreeMap<u32, RoundObservationSnapshot>,
    seen_batches: BTreeSet<String>,
    batches_per_round: BTreeMap<u32, usize>,
    identities: IdentityResolver,
    evidence: EvidenceSummary,
    manual: ManualOverrides,
    manual_set: bool,
    conflicts: Vec<ObservationConflict>,
    rejections: Vec<ObservationRejection>,
    revision: u64,
}

impl Default for ObservationLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl ObservationLedger {
    /// Create an empty ledger with default bounds.
    pub fn new() -> Self {
        Self::with_config(ObservationIngestConfig::default())
    }

    /// Create an empty ledger with explicit bounds.
    pub fn with_config(config: ObservationIngestConfig) -> Self {
        Self {
            config,
            rounds: BTreeMap::new(),
            seen_batches: BTreeSet::new(),
            batches_per_round: BTreeMap::new(),
            identities: IdentityResolver::new(),
            evidence: EvidenceSummary::default(),
            manual: ManualOverrides::default(),
            manual_set: false,
            conflicts: Vec::new(),
            rejections: Vec::new(),
            revision: 0,
        }
    }

    /// Monotonic revision incremented on any accepted mutation.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Active configuration.
    pub fn config(&self) -> &ObservationIngestConfig {
        &self.config
    }

    /// Read-only identity resolver seeded by ingested GSI/manual profiles.
    pub fn identity_resolver(&self) -> &IdentityResolver {
        &self.identities
    }

    /// Combined evidence summary.
    pub fn evidence(&self) -> &EvidenceSummary {
        &self.evidence
    }

    /// Surfaced observation conflicts.
    pub fn conflicts(&self) -> &[ObservationConflict] {
        &self.conflicts
    }

    /// Audit trail of rejected batches/observations.
    pub fn rejections(&self) -> &[ObservationRejection] {
        &self.rejections
    }

    /// Stored manual overrides.
    pub fn manual(&self) -> &ManualOverrides {
        &self.manual
    }

    /// Whether manual overrides were set (even if empty clear was called).
    pub fn manual_set(&self) -> bool {
        self.manual_set
    }

    /// Stored rounds in ascending order.
    pub fn rounds(&self) -> impl Iterator<Item = &RoundObservationSnapshot> {
        self.rounds.values()
    }

    /// Read a normalized round snapshot.
    pub fn round(&self, round: u32) -> Option<&RoundObservationSnapshot> {
        self.rounds.get(&round)
    }

    /// Latest stored round number.
    pub fn latest_round(&self) -> Option<u32> {
        self.rounds.keys().next_back().copied()
    }

    /// Ordered round snapshots up to and including `round`.
    pub fn frames_up_to(&self, round: u32) -> Vec<RoundObservationSnapshot> {
        self.rounds
            .range(..=round)
            .map(|(_, snapshot)| snapshot.clone())
            .collect()
    }

    /// Summary shape for protocol/diagnostics.
    pub fn summary(&self) -> ObservationSummary {
        ObservationSummary {
            rounds: self.rounds.len() as u32,
            batches: self.seen_batches.len() as u64,
            conflicts: self.conflicts.len() as u64,
            rejections: self.rejections.len() as u64,
            manual_active: !self.manual.is_empty(),
            evidence: self.evidence.clone(),
            revision: self.revision,
            latest_round: self.latest_round(),
        }
    }

    /// Set/replace manual overrides (manual is stored separately and never
    /// overwritten by vision/GSI observations).
    pub fn set_manual(&mut self, manual: ManualOverrides) {
        self.manual = manual;
        self.manual_set = true;
        self.evidence.record_source(CHANNEL_MANUAL);
        self.revision += 1;
    }

    /// Ingest one normalized observation batch.
    pub fn ingest_batch(&mut self, batch: &EconomyObservationBatch) -> IngestReport {
        let mut report = IngestReport {
            batch_id: batch.batch_id.clone(),
            round: batch.round,
            ..Default::default()
        };
        if let Err(err) = batch.validate() {
            report.rejected = 1;
            report.notes.push(err.to_string());
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Malformed,
                err.to_string(),
            );
            return report;
        }
        if batch.observations.len() > self.config.max_observations_per_batch {
            report.rejected = 1;
            let detail = format!(
                "batch has {} observations (max {})",
                batch.observations.len(),
                self.config.max_observations_per_batch
            );
            report.notes.push(detail.clone());
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::LimitExceeded,
                detail,
            );
            return report;
        }
        if self.seen_batches.contains(&batch.batch_id) {
            report.duplicates = 1;
            report
                .notes
                .push("duplicate batch id suppressed".to_string());
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::DuplicateBatch,
                "batch id already ingested".to_string(),
            );
            return report;
        }
        let batches = self
            .batches_per_round
            .get(&batch.round)
            .copied()
            .unwrap_or(0);
        if batches >= self.config.max_batches_per_round {
            report.rejected = 1;
            let detail = format!(
                "round {} reached max batches per round ({})",
                batch.round, self.config.max_batches_per_round
            );
            report.notes.push(detail.clone());
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::LimitExceeded,
                detail,
            );
            return report;
        }
        // Enforce bounded retained rounds.
        while self.rounds.len() >= self.config.max_rounds.max(1)
            && !self.rounds.contains_key(&batch.round)
        {
            if let Some(oldest) = self.rounds.keys().next().copied() {
                self.rounds.remove(&oldest);
            } else {
                break;
            }
        }
        self.seen_batches.insert(batch.batch_id.clone());
        self.batches_per_round.insert(batch.round, batches + 1);
        if batch.source != Source::Unknown {
            self.evidence.record_source(source_label(batch.source));
        }
        if !batch.channel.trim().is_empty() {
            self.evidence.record_source(batch.channel.clone());
        }
        let mut snapshot =
            self.rounds
                .remove(&batch.round)
                .unwrap_or_else(|| RoundObservationSnapshot {
                    round: batch.round,
                    ..Default::default()
                });
        let mut accepted = 0u32;
        for observation in &batch.observations {
            self.evidence.observations_ingested += 1;
            let outcome: Result<(), ()> = match observation {
                EconomyObservation::Public(public) => {
                    self.apply_public(&mut snapshot, public, batch, &mut report)
                }
                EconomyObservation::Roster(entry) => {
                    self.apply_roster(&mut snapshot, entry, batch, &mut report)
                }
                EconomyObservation::PlayerState(player) => {
                    self.apply_player_state(&mut snapshot, player, batch, &mut report)
                }
                EconomyObservation::ScoreboardRow(row) => {
                    self.apply_scoreboard_row(&mut snapshot, row, batch, &mut report)
                }
                EconomyObservation::Kill(kill) => {
                    self.apply_kill(&mut snapshot, kill, batch, &mut report)
                }
                EconomyObservation::Bomb(bomb) => {
                    self.apply_bomb(&mut snapshot, bomb, batch, &mut report)
                }
                EconomyObservation::RoundOutcome(outcome) => {
                    self.apply_outcome(&mut snapshot, outcome, batch, &mut report)
                }
                EconomyObservation::NameMention(mention) => {
                    self.apply_name_mention(&mut snapshot, mention, batch, &mut report)
                }
            };
            if outcome.is_ok() {
                accepted += 1;
            }
        }
        let total = batch.observations.len() as u32;
        report.accepted = accepted.min(total);
        report.rejected = total.saturating_sub(report.accepted + report.duplicates);
        self.evidence.observations_accepted += report.accepted as u64;
        self.evidence.observations_rejected += report.rejected as u64;
        if batch.source != Source::Unknown {
            snapshot.evidence.record_source(source_label(batch.source));
        }
        if !batch.channel.trim().is_empty() {
            snapshot.evidence.record_source(batch.channel.clone());
        }
        self.rounds.insert(batch.round, snapshot);
        self.revision += 1;
        report
    }

    /// Adapt and ingest a passive vision/OCR `ObservationBatch`.
    pub fn ingest_vision_batch(
        &mut self,
        batch: &VisionObservationBatch,
        round: u32,
        moment: &str,
    ) -> Result<IngestReport, ObservationError> {
        let adapted = adapt_vision_batch(batch, round, moment)?;
        Ok(self.ingest_batch(&adapted))
    }

    /// Adapt and ingest a kill evidence record (`evidence::KillEvidence`).
    pub fn ingest_kill_evidence(&mut self, evidence: &KillEvidence) -> IngestReport {
        let source = match evidence.source {
            EvidenceSource::KillfeedOcr | EvidenceSource::ScoreboardOcr => Source::Vision,
            EvidenceSource::Gsi => Source::Gsi,
            EvidenceSource::Manual => Source::Manual,
            EvidenceSource::Synthetic => Source::Inferred,
        };
        let channel = match evidence.source {
            EvidenceSource::KillfeedOcr => CHANNEL_KILLFEED,
            EvidenceSource::ScoreboardOcr => CHANNEL_SCOREBOARD_KDA,
            EvidenceSource::Gsi => CHANNEL_GSI,
            EvidenceSource::Manual => CHANNEL_MANUAL,
            EvidenceSource::Synthetic => "synthetic",
        };
        let kill = KillObservation {
            attacker_id: evidence
                .killer
                .as_ref()
                .map(|identity| identity.key.clone()),
            attacker_name: (!evidence.killer_text.trim().is_empty())
                .then(|| evidence.killer_text.clone()),
            victim_id: evidence
                .victim
                .as_ref()
                .map(|identity| identity.key.clone()),
            victim_name: (!evidence.victim_text.trim().is_empty())
                .then(|| evidence.victim_text.clone()),
            weapon: evidence.weapon.clone(),
            headshot: evidence.headshot,
            source,
            confidence: evidence.confidence,
            ..Default::default()
        };
        let batch = EconomyObservationBatch {
            batch_id: format!("evidence-{}-{}", evidence.round, evidence.id),
            round: evidence.round,
            moment: MOMENT_LIVE.to_string(),
            observed_at_ms: evidence.observed_at_ms,
            source,
            channel: channel.to_string(),
            confidence: evidence.confidence,
            observations: vec![EconomyObservation::Kill(kill)],
        };
        self.ingest_batch(&batch)
    }

    fn record_rejection(
        &mut self,
        batch_id: &str,
        round: u32,
        reason: ObservationRejectReason,
        detail: String,
    ) {
        self.rejections.push(ObservationRejection {
            batch_id: batch_id.to_string(),
            round,
            reason,
            detail,
        });
        if self.rejections.len() > 512 {
            let excess = self.rejections.len() - 512;
            self.rejections.drain(..excess);
        }
    }

    fn effective_confidence(batch: &EconomyObservationBatch, confidence: f32) -> f32 {
        if confidence.is_finite() && confidence > 0.0 {
            confidence
        } else {
            batch.confidence
        }
    }

    fn effective_source(&self, batch: &EconomyObservationBatch, source: Source) -> Source {
        if source == Source::Unknown {
            batch.source
        } else {
            source
        }
    }

    fn gate_observation(
        &mut self,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
        confidence: f32,
        detail: &str,
    ) -> bool {
        if self.config.reject_low_confidence && confidence < self.config.min_confidence {
            report.rejected += 1;
            report.notes.push(format!(
                "rejected low-confidence observation ({confidence:.2}): {detail}"
            ));
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::LowConfidence,
                detail.to_string(),
            );
            self.evidence.observations_rejected += 1;
            return false;
        }
        true
    }

    fn apply_public(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        public: &PublicContextObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, public.confidence);
        let source = self.effective_source(batch, public.source);
        if !self.gate_observation(batch, report, confidence, "public context") {
            return Err(());
        }
        let existing = snapshot
            .public
            .get_or_insert_with(|| PublicContextObservation {
                source,
                confidence,
                ..Default::default()
            });
        merge_opt(
            &mut existing.map_name,
            public.map_name.clone(),
            Source::Gsi,
            source,
            report,
        );
        merge_opt(
            &mut existing.mode,
            public.mode.clone(),
            Source::Gsi,
            source,
            report,
        );
        merge_opt(
            &mut existing.phase,
            public.phase.clone(),
            Source::Gsi,
            source,
            report,
        );
        merge_copy(
            &mut existing.local_side,
            public.local_side,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.enemy_side,
            public.enemy_side,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.score_ct,
            public.score_ct,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.score_t,
            public.score_t,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.loss_streak_ct,
            public.loss_streak_ct,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.loss_streak_t,
            public.loss_streak_t,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.half_start,
            public.half_start,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.overtime,
            public.overtime,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.start_money,
            public.start_money,
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.bomb_state,
            public.bomb_state.clone(),
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.round_winner,
            public.round_winner,
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.local_player_id,
            public.local_player_id.clone(),
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.local_player_name,
            public.local_player_name.clone(),
            existing.source,
            source,
            report,
        );
        if source_priority(source) >= source_priority(existing.source) {
            existing.source = source;
            existing.confidence = existing.confidence.max(confidence);
        }
        snapshot.evidence.record_source(CHANNEL_PUBLIC);
        Ok(())
    }

    fn apply_roster(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        entry: &RosterObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, entry.confidence);
        let source = self.effective_source(batch, entry.source);
        if entry.player_id.is_none() && entry.name.is_none() {
            report.rejected += 1;
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Malformed,
                "roster entry missing playerId and name".to_string(),
            );
            return Err(());
        }
        let (resolved_id, resolved_name, resolution_note) = self.resolve_identity(
            entry.player_id.as_deref(),
            entry.name.as_deref(),
            entry.side,
            source,
            confidence,
        );
        let _ = resolution_note;
        if let Some(id) = &resolved_id {
            if let Some(name) = &resolved_name {
                self.seed_identity(id, name, entry.side, source);
            }
        }
        let normalized_id = normalize_identity_key(resolved_id.as_deref());
        let normalized_name = normalize_identity_key(resolved_name.as_deref());
        if let Some(existing) = snapshot.roster.iter_mut().find(|existing| {
            (normalized_id.is_some()
                && normalize_identity_key(existing.player_id.as_deref()) == normalized_id)
                || (normalized_name.is_some()
                    && normalize_identity_key(existing.name.as_deref()) == normalized_name)
        }) {
            if existing.player_id.is_none() {
                existing.player_id = resolved_id;
            }
            if existing.name.is_none() {
                existing.name = resolved_name;
            }
            if existing.side.is_none() {
                existing.side = entry.side;
            }
            if existing.observer_slot.is_none() {
                existing.observer_slot = entry.observer_slot;
            }
            if source_priority(source) >= source_priority(existing.source) {
                existing.source = source;
                existing.confidence = existing.confidence.max(confidence);
            }
        } else {
            snapshot.roster.push(RosterObservation {
                player_id: resolved_id,
                name: resolved_name,
                side: entry.side,
                observer_slot: entry.observer_slot,
                source,
                confidence,
            });
        }
        snapshot.evidence.record_source("roster");
        Ok(())
    }

    fn apply_player_state(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        player: &PlayerStateObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, player.confidence);
        let source = self.effective_source(batch, player.source);
        if player.player_id.is_none() && player.name.is_none() {
            report.rejected += 1;
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Malformed,
                "player observation missing playerId and name".to_string(),
            );
            return Err(());
        }
        if !self.gate_observation(batch, report, confidence, "player state") {
            return Err(());
        }
        let (resolved_id, resolved_name, _) = self.resolve_identity(
            player.player_id.as_deref(),
            player.name.as_deref(),
            player.side,
            source,
            confidence,
        );
        if let Some(id) = &resolved_id {
            if let Some(name) = &resolved_name {
                self.seed_identity(id, name, player.side, source);
            }
        }
        let normalized_id = normalize_identity_key(resolved_id.as_deref());
        let normalized_name = normalize_identity_key(resolved_name.as_deref());
        let moment = player
            .moment
            .clone()
            .unwrap_or_else(|| batch.moment.clone());
        let existing_idx = snapshot.players.iter().position(|existing| {
            let moment_match = existing.moment.as_deref() == Some(moment.as_str());
            let identity_match = (normalized_id.is_some()
                && normalize_identity_key(existing.player_id.as_deref()) == normalized_id)
                || (normalized_name.is_some()
                    && normalize_identity_key(existing.name.as_deref()) == normalized_name);
            let anonymous_slot_match = normalized_id.is_none()
                && normalized_name.is_none()
                && existing.observer_slot.is_some()
                && existing.observer_slot == player.observer_slot
                && existing.side == player.side;
            moment_match && (identity_match || anonymous_slot_match)
        });
        let incoming = PlayerStateObservation {
            moment: Some(moment),
            player_id: resolved_id.clone(),
            name: resolved_name.clone(),
            side: player.side,
            observer_slot: player.observer_slot,
            alive: player.alive,
            health: player.health,
            armor: player.armor,
            helmet: player.helmet,
            defuse_kit: player.defuse_kit,
            money: player.money,
            equipment_value: player.equipment_value,
            round_kills: player.round_kills,
            round_headshot_kills: player.round_headshot_kills,
            weapons: player.weapons.clone(),
            match_stats: player.match_stats.clone(),
            pre_buy_money: player.pre_buy_money,
            spent: player.spent,
            source,
            confidence,
        };
        match existing_idx {
            Some(idx) => {
                let existing = &mut snapshot.players[idx];
                merge_opt_with_source(
                    &mut existing.side,
                    incoming.side,
                    &format!("round{}.player.side", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.money,
                    incoming.money,
                    &format!("round{}.player.money", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.equipment_value,
                    incoming.equipment_value,
                    &format!("round{}.player.equipValue", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.alive,
                    incoming.alive,
                    &format!("round{}.player.alive", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.health,
                    incoming.health,
                    &format!("round{}.player.health", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.armor,
                    incoming.armor,
                    &format!("round{}.player.armor", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.helmet,
                    incoming.helmet,
                    &format!("round{}.player.helmet", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.defuse_kit,
                    incoming.defuse_kit,
                    &format!("round{}.player.defuseKit", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.round_kills,
                    incoming.round_kills,
                    &format!("round{}.player.roundKills", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.round_headshot_kills,
                    incoming.round_headshot_kills,
                    &format!("round{}.player.roundHeadshotKills", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                if !incoming.weapons.is_empty() && existing.weapons != incoming.weapons {
                    if source_priority(incoming.source) >= source_priority(existing.source) {
                        existing.weapons = incoming.weapons.clone();
                    } else {
                        report.conflicts += 1;
                        self.conflicts.push(ObservationConflict {
                            round: batch.round,
                            path: format!("round{}.player.weapons", batch.round),
                            existing_source: existing.source,
                            challenger_source: incoming.source,
                            message: "lower-precedence weapons observation ignored".to_string(),
                        });
                    }
                }
                if incoming.match_stats.is_some()
                    && (existing.match_stats.is_none()
                        || source_priority(incoming.source) >= source_priority(existing.source))
                {
                    existing.match_stats = incoming.match_stats.clone();
                }
                merge_opt_with_source(
                    &mut existing.pre_buy_money,
                    incoming.pre_buy_money,
                    &format!("round{}.player.preBuyMoney", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.spent,
                    incoming.spent,
                    &format!("round{}.player.spent", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                if incoming.player_id.is_some() && existing.player_id.is_none() {
                    existing.player_id = incoming.player_id.clone();
                }
                if incoming.name.is_some() && existing.name.is_none() {
                    existing.name = incoming.name.clone();
                }
                if incoming.observer_slot.is_some() && existing.observer_slot.is_none() {
                    existing.observer_slot = incoming.observer_slot;
                }
                if source_priority(incoming.source) >= source_priority(existing.source) {
                    existing.source = incoming.source;
                    existing.confidence = existing.confidence.max(incoming.confidence);
                }
            }
            None => snapshot.players.push(incoming),
        }
        self.evidence.direct_rows_observed += 1;
        snapshot.evidence.record_source(source_label(source));
        snapshot.evidence.direct_rows_observed += 1;
        Ok(())
    }

    fn apply_scoreboard_row(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        row: &ScoreboardRowObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, row.confidence);
        let source = self.effective_source(batch, row.source);
        if row.player_id.is_none() && row.name.is_none() {
            report.rejected += 1;
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Malformed,
                "scoreboard row missing playerId and name".to_string(),
            );
            return Err(());
        }
        if !self.gate_observation(batch, report, confidence, "scoreboard row") {
            return Err(());
        }
        let (resolved_id, resolved_name, _) = self.resolve_identity(
            row.player_id.as_deref(),
            row.name.as_deref(),
            row.side,
            source,
            confidence,
        );
        if let Some(id) = &resolved_id {
            if let Some(name) = &resolved_name {
                self.seed_identity(id, name, row.side, source);
            }
        }
        let normalized_id = normalize_identity_key(resolved_id.as_deref());
        let normalized_name = normalize_identity_key(resolved_name.as_deref());
        let moment = row.moment.clone().unwrap_or_else(|| batch.moment.clone());
        let existing_idx = snapshot.scoreboard.iter().position(|existing| {
            (normalized_id.is_some()
                && normalize_identity_key(existing.player_id.as_deref()) == normalized_id)
                || (normalized_name.is_some()
                    && normalize_identity_key(existing.name.as_deref()) == normalized_name)
                || (normalized_id.is_none()
                    && normalized_name.is_none()
                    && existing.side == row.side
                    && existing.name.as_deref() == row.name.as_deref())
        });
        let incoming = ScoreboardRowObservation {
            moment: Some(moment),
            player_id: resolved_id,
            name: resolved_name,
            side: row.side,
            kills: row.kills,
            deaths: row.deaths,
            assists: row.assists,
            headshots: row.headshots,
            damage: row.damage,
            money: row.money,
            equipment_value: row.equipment_value,
            alive: row.alive,
            weapons: row.weapons.clone(),
            pre_buy_money: row.pre_buy_money,
            spent: row.spent,
            source,
            confidence,
        };
        match existing_idx {
            Some(idx) => {
                let existing = &mut snapshot.scoreboard[idx];
                merge_opt_with_source(
                    &mut existing.side,
                    incoming.side,
                    &format!("round{}.scoreboard.side", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.kills,
                    incoming.kills,
                    &format!("round{}.scoreboard.kills", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.deaths,
                    incoming.deaths,
                    &format!("round{}.scoreboard.deaths", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.assists,
                    incoming.assists,
                    &format!("round{}.scoreboard.assists", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.headshots,
                    incoming.headshots,
                    &format!("round{}.scoreboard.headshots", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.damage,
                    incoming.damage,
                    &format!("round{}.scoreboard.damage", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.money,
                    incoming.money,
                    &format!("round{}.scoreboard.money", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.equipment_value,
                    incoming.equipment_value,
                    &format!("round{}.scoreboard.equipValue", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.alive,
                    incoming.alive,
                    &format!("round{}.scoreboard.alive", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.pre_buy_money,
                    incoming.pre_buy_money,
                    &format!("round{}.scoreboard.preBuyMoney", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                merge_opt_with_source(
                    &mut existing.spent,
                    incoming.spent,
                    &format!("round{}.scoreboard.spent", batch.round),
                    existing.source,
                    incoming.source,
                    report,
                    self,
                );
                if incoming.player_id.is_some() && existing.player_id.is_none() {
                    existing.player_id = incoming.player_id;
                }
                if incoming.name.is_some() && existing.name.is_none() {
                    existing.name = incoming.name;
                }
                if !incoming.weapons.is_empty() && existing.weapons.is_empty() {
                    existing.weapons = incoming.weapons;
                }
                if source_priority(incoming.source) >= source_priority(existing.source) {
                    existing.source = incoming.source;
                    existing.confidence = existing.confidence.max(incoming.confidence);
                }
            }
            None => snapshot.scoreboard.push(incoming),
        }
        let has_money = row.money.is_some() || row.equipment_value.is_some();
        if has_money {
            self.evidence.scoreboard_rows_observed += 1;
            snapshot.evidence.record_source(CHANNEL_SCOREBOARD_MONEY);
        } else {
            snapshot.evidence.record_source(CHANNEL_SCOREBOARD_KDA);
        }
        snapshot.evidence.scoreboard_rows_observed += 1;
        Ok(())
    }

    fn apply_kill(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        kill: &KillObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, kill.confidence);
        let source = self.effective_source(batch, kill.source);
        if !self.gate_observation(batch, report, confidence, "killfeed kill") {
            return Err(());
        }
        let (attacker_id, attacker_name, _) = self.resolve_identity(
            kill.attacker_id.as_deref(),
            kill.attacker_name.as_deref(),
            kill.attacker_side,
            source,
            confidence,
        );
        let (victim_id, victim_name, _) = self.resolve_identity(
            kill.victim_id.as_deref(),
            kill.victim_name.as_deref(),
            kill.victim_side,
            source,
            confidence,
        );
        let (assister_id, assister_name, _) = self.resolve_identity(
            kill.assister_id.as_deref(),
            kill.assister_name.as_deref(),
            None,
            source,
            confidence,
        );
        let attacker_key = normalize_identity_key(attacker_id.as_deref())
            .or_else(|| normalize_identity_key(attacker_name.as_deref()));
        let victim_key = normalize_identity_key(victim_id.as_deref())
            .or_else(|| normalize_identity_key(victim_name.as_deref()));
        let weapon_key = kill
            .weapon
            .as_deref()
            .map(crate::rules::canonical_weapon_key)
            .unwrap_or_default();
        if attacker_key.is_none() || victim_key.is_none() || attacker_key == victim_key {
            report.rejected += 1;
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Malformed,
                "kill missing/identical attacker and victim".to_string(),
            );
            self.evidence.observations_rejected += 1;
            return Err(());
        }
        let dedup = (
            attacker_key.clone().unwrap_or_default(),
            victim_key.clone().unwrap_or_default(),
            weapon_key,
        );
        let duplicate = snapshot.kills.iter().any(|existing| {
            let existing_att = normalize_identity_key(
                existing
                    .attacker_id
                    .as_deref()
                    .or(existing.attacker_name.as_deref()),
            )
            .unwrap_or_default();
            let existing_vic = normalize_identity_key(
                existing
                    .victim_id
                    .as_deref()
                    .or(existing.victim_name.as_deref()),
            )
            .unwrap_or_default();
            let existing_weapon = existing
                .weapon
                .as_deref()
                .map(crate::rules::canonical_weapon_key)
                .unwrap_or_default();
            (existing_att, existing_vic, existing_weapon) == dedup
        });
        if duplicate {
            report.duplicates += 1;
            report
                .notes
                .push("duplicate kill observation suppressed".to_string());
            self.record_rejection(
                &batch.batch_id,
                batch.round,
                ObservationRejectReason::Duplicate,
                format!(
                    "kill {} -> {} already observed",
                    attacker_key.unwrap_or_default(),
                    victim_key.unwrap_or_default()
                ),
            );
            self.evidence.duplicates_rejected += 1;
            return Err(());
        }
        snapshot.kills.push(KillObservation {
            attacker_id,
            attacker_name,
            attacker_side: kill.attacker_side,
            victim_id,
            victim_name,
            victim_side: kill.victim_side,
            assister_id,
            assister_name,
            weapon: kill.weapon.clone(),
            headshot: kill.headshot,
            teamkill: kill.teamkill.or_else(|| {
                kill.attacker_side
                    .zip(kill.victim_side)
                    .map(|(attacker, victim)| attacker == victim)
            }),
            suicide: kill.suicide,
            source,
            confidence,
        });
        self.evidence.kills_observed += 1;
        snapshot.evidence.kills_observed += 1;
        snapshot.evidence.record_source(CHANNEL_KILLFEED);
        Ok(())
    }

    fn apply_bomb(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        bomb: &BombObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, bomb.confidence);
        let source = self.effective_source(batch, bomb.source);
        if !self.gate_observation(batch, report, confidence, "bomb event") {
            return Err(());
        }
        let (player_id, player_name, _) = self.resolve_identity(
            bomb.player_id.as_deref(),
            bomb.player_name.as_deref(),
            bomb.side,
            source,
            confidence,
        );
        let incoming = BombObservation {
            kind: bomb.kind,
            player_id,
            player_name,
            side: bomb.side,
            site: bomb.site.clone(),
            source,
            confidence,
        };
        let already = snapshot.bomb_events.iter().any(|existing| {
            existing.kind == incoming.kind
                && normalize_identity_key(existing.player_id.as_deref())
                    == normalize_identity_key(incoming.player_id.as_deref())
                && existing.site == incoming.site
        });
        if already {
            report.duplicates += 1;
            self.evidence.duplicates_rejected += 1;
            return Err(());
        }
        snapshot.bomb_events.push(incoming);
        snapshot.evidence.record_source(match source {
            Source::Vision => CHANNEL_VISION,
            _ => CHANNEL_PUBLIC,
        });
        Ok(())
    }

    fn apply_outcome(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        outcome: &RoundOutcomeObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, outcome.confidence);
        let source = self.effective_source(batch, outcome.source);
        if !self.gate_observation(batch, report, confidence, "round outcome") {
            return Err(());
        }
        let existing = snapshot
            .outcome
            .get_or_insert_with(|| RoundOutcomeObservation {
                source,
                confidence,
                ..Default::default()
            });
        merge_copy(
            &mut existing.winner,
            outcome.winner,
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.reason,
            outcome.reason.clone(),
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.planted,
            outcome.planted,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.defused,
            outcome.defused,
            existing.source,
            source,
            report,
        );
        merge_copy(
            &mut existing.exploded,
            outcome.exploded,
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.planter_id,
            outcome.planter_id.clone(),
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.planter_name,
            outcome.planter_name.clone(),
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.defuser_id,
            outcome.defuser_id.clone(),
            existing.source,
            source,
            report,
        );
        merge_opt(
            &mut existing.defuser_name,
            outcome.defuser_name.clone(),
            existing.source,
            source,
            report,
        );
        if source_priority(source) >= source_priority(existing.source) {
            existing.source = source;
            existing.confidence = existing.confidence.max(confidence);
        }
        if let Some(public) = snapshot.public.as_mut() {
            if public.round_winner.is_none() {
                public.round_winner = outcome.winner;
            }
        }
        snapshot.evidence.record_source(CHANNEL_PUBLIC);
        Ok(())
    }

    fn apply_name_mention(
        &mut self,
        snapshot: &mut RoundObservationSnapshot,
        mention: &NameMentionObservation,
        batch: &EconomyObservationBatch,
        report: &mut IngestReport,
    ) -> Result<(), ()> {
        let confidence = Self::effective_confidence(batch, mention.confidence);
        if mention.text.trim().is_empty() {
            report.rejected += 1;
            return Err(());
        }
        if !self.gate_observation(batch, report, confidence, "name mention") {
            return Err(());
        }
        if !snapshot
            .name_mentions
            .iter()
            .any(|existing| existing == &mention.text)
        {
            snapshot.name_mentions.push(mention.text.clone());
        }
        snapshot.evidence.record_source("name_mention");
        Ok(())
    }

    fn resolve_identity(
        &self,
        id: Option<&str>,
        name: Option<&str>,
        side: Option<Side>,
        source: Source,
        confidence: f32,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let _ = confidence;
        let trimmed_id = id.map(str::trim).filter(|value| !value.is_empty());
        let trimmed_name = name.map(str::trim).filter(|value| !value.is_empty());
        if let Some(id) = trimmed_id {
            let profile = self.identities.profiles.iter().find(|profile| {
                profile.key.eq_ignore_ascii_case(id)
                    || profile
                        .steam_id
                        .as_deref()
                        .map(|steam_id| steam_id.eq_ignore_ascii_case(id))
                        .unwrap_or(false)
            });
            if let Some(profile) = profile {
                return (
                    Some(profile.key.clone()),
                    trimmed_name
                        .map(str::to_string)
                        .or_else(|| Some(profile.canonical_name.clone())),
                    Some("matched identity key".to_string()),
                );
            }
            let _ = source;
            return (
                Some(id.to_string()),
                trimmed_name.map(str::to_string),
                Some("identity key supplied directly".to_string()),
            );
        }
        let Some(name) = trimmed_name else {
            return (None, None, None);
        };
        let side_hint = side.map(|side| match side {
            Side::CT => IdentitySide::CT,
            Side::T => IdentitySide::T,
        });
        let analysis: IdentityResolution = self.identities.resolve(name, side_hint);
        if analysis.is_resolved() {
            if let Some(key) = analysis.key.clone() {
                let canonical = analysis
                    .canonical_name
                    .clone()
                    .unwrap_or_else(|| name.to_string());
                return (
                    Some(key),
                    Some(canonical),
                    Some(format!("resolved via {:?}", analysis.status)),
                );
            }
        }
        (None, Some(name.to_string()), None)
    }

    fn seed_identity(&mut self, key: &str, name: &str, side: Option<Side>, source: Source) {
        let identity_side = side.map(|side| match side {
            Side::CT => IdentitySide::CT,
            Side::T => IdentitySide::T,
        });
        let existing = self
            .identities
            .profiles
            .iter()
            .any(|profile| profile.key == key);
        if !existing {
            if source == Source::Gsi || source == Source::Manual {
                let mut profile = if source == Source::Manual {
                    PlayerProfile::new(key, name)
                } else {
                    PlayerProfile::gsi(key, name)
                };
                profile.source = match source {
                    Source::Gsi => crate::identity::IdentitySource::Gsi,
                    Source::Manual => crate::identity::IdentitySource::Manual,
                    Source::Vision => crate::identity::IdentitySource::Vision,
                    _ => crate::identity::IdentitySource::Unknown,
                };
                profile.side_hint = identity_side;
                self.identities.add_profile(profile);
            } else {
                let mut profile = PlayerProfile::new(key, name);
                profile.source = crate::identity::IdentitySource::Vision;
                profile.side_hint = identity_side;
                self.identities.add_profile(profile);
            }
        } else if let Some(profile) = self
            .identities
            .profiles
            .iter_mut()
            .find(|profile| profile.key == key)
        {
            profile.add_alias(name);
            if identity_side.is_some() {
                profile.side_hint = identity_side;
            }
        }
    }
}

fn source_label(source: Source) -> &'static str {
    match source {
        Source::Gsi => "gsi",
        Source::Manual => "manual",
        Source::Vision => "vision",
        Source::Rules => "rules",
        Source::Inferred => "inferred",
        Source::Unknown => "unknown",
    }
}

/// Source precedence rank (`GSI > manual > vision > rules/inferred > unknown`).
pub fn source_priority(source: Source) -> u8 {
    match source {
        Source::Gsi => 5,
        Source::Manual => 4,
        Source::Vision => 3,
        Source::Rules => 2,
        Source::Inferred => 1,
        Source::Unknown => 0,
    }
}

fn merge_opt<T: PartialEq + Clone>(
    existing: &mut Option<T>,
    incoming: Option<T>,
    existing_source: Source,
    incoming_source: Source,
    report: &mut IngestReport,
) {
    let Some(new_value) = incoming else {
        return;
    };
    match existing {
        Some(old_value) if *old_value != new_value => {
            report.conflicts += 1;
            if source_priority(incoming_source) > source_priority(existing_source) {
                *old_value = new_value;
            }
        }
        Some(_) => {}
        None => *existing = Some(new_value),
    }
}

fn merge_copy<T: Copy + PartialEq>(
    existing: &mut Option<T>,
    incoming: Option<T>,
    existing_source: Source,
    incoming_source: Source,
    report: &mut IngestReport,
) {
    let Some(new_value) = incoming else {
        return;
    };
    match existing {
        Some(old_value) if *old_value != new_value => {
            report.conflicts += 1;
            if source_priority(incoming_source) > source_priority(existing_source) {
                *old_value = new_value;
            }
        }
        Some(_) => {}
        None => *existing = Some(new_value),
    }
}

#[allow(clippy::too_many_arguments)]
fn merge_opt_with_source<T: PartialEq + Clone>(
    existing: &mut Option<T>,
    incoming: Option<T>,
    path: &str,
    existing_source: Source,
    incoming_source: Source,
    report: &mut IngestReport,
    ledger: &mut ObservationLedger,
) {
    let Some(new_value) = incoming else {
        return;
    };
    match existing {
        Some(old_value) if *old_value != new_value => {
            let replace = source_priority(incoming_source) > source_priority(existing_source)
                || (incoming_source == existing_source && incoming_source == Source::Gsi);
            report.conflicts += 1;
            ledger.conflicts.push(ObservationConflict {
                round: ledger.latest_round().unwrap_or(0),
                path: path.to_string(),
                existing_source,
                challenger_source: incoming_source,
                message: if replace {
                    "higher/newer-precedence observation replaced prior value".to_string()
                } else {
                    "lower-precedence observation kept prior value".to_string()
                },
            });
            if replace {
                *old_value = new_value;
            }
        }
        Some(_) => {}
        None => *existing = Some(new_value),
    }
}

fn row_from_legacy(row: &LegacyScoreboardRow, source: Source) -> ScoreboardRowObservation {
    ScoreboardRowObservation {
        moment: Some(MOMENT_FREEZE_END.to_string()),
        player_id: row.player_id.clone(),
        name: row.name.clone(),
        side: row.side,
        kills: row.kills,
        deaths: row.deaths,
        assists: row.assists,
        headshots: row.headshots,
        damage: row.damage,
        money: row.money,
        equipment_value: row.equipment_value,
        alive: row.alive,
        weapons: Vec::new(),
        pre_buy_money: None,
        spent: None,
        source,
        confidence: row.confidence.unwrap_or(0.85),
    }
}

fn match_stats_from_legacy(stats: &MatchStatsObservation) -> PlayerMatchStats {
    PlayerMatchStats {
        kills: stats.kills,
        assists: stats.assists,
        deaths: stats.deaths,
        headshots: stats.headshots,
        damage: stats.damage,
        mvps: None,
        score: None,
    }
}

fn kill_to_legacy(kill: &KillObservation) -> KillEventObservation {
    KillEventObservation {
        attacker_id: kill.attacker_id.clone(),
        attacker_name: kill.attacker_name.clone(),
        attacker_side: kill.attacker_side,
        victim_id: kill.victim_id.clone(),
        victim_name: kill.victim_name.clone(),
        victim_side: kill.victim_side,
        assister_id: kill.assister_id.clone(),
        assister_name: kill.assister_name.clone(),
        weapon: kill.weapon.clone(),
        headshot: kill.headshot,
        teamkill: kill.teamkill,
        suicide: kill.suicide,
        confidence: Some(kill.confidence),
    }
}

fn kill_from_legacy(kill: &KillEventObservation) -> KillObservation {
    KillObservation {
        attacker_id: kill.attacker_id.clone(),
        attacker_name: kill.attacker_name.clone(),
        attacker_side: kill.attacker_side,
        victim_id: kill.victim_id.clone(),
        victim_name: kill.victim_name.clone(),
        victim_side: kill.victim_side,
        assister_id: kill.assister_id.clone(),
        assister_name: kill.assister_name.clone(),
        weapon: kill.weapon.clone(),
        headshot: kill.headshot,
        teamkill: kill.teamkill,
        suicide: kill.suicide,
        source: Source::Gsi,
        confidence: kill.confidence.unwrap_or(1.0),
    }
}

/// Convert a passive vision/OCR `ObservationBatch` into a normalized generic
/// observation batch (deterministic; validated; no IO).
pub fn adapt_vision_batch(
    batch: &VisionObservationBatch,
    round: u32,
    moment: &str,
) -> Result<EconomyObservationBatch, ObservationError> {
    batch
        .validate(&VisionValidationLimits::default())
        .map_err(|err| ObservationError::Malformed(err.to_string()))?;
    let mut observations = Vec::with_capacity(batch.observations.len());
    for observation in &batch.observations {
        match observation {
            VisionObservation::KillfeedKill {
                killer,
                victim,
                weapon,
                headshot,
                confidence,
                killer_identity_key,
                victim_identity_key,
                ..
            } => observations.push(EconomyObservation::Kill(KillObservation {
                attacker_id: killer_identity_key.clone(),
                attacker_name: killer.clone(),
                victim_id: victim_identity_key.clone(),
                victim_name: victim.clone(),
                weapon: weapon.clone(),
                headshot: *headshot,
                source: Source::Vision,
                confidence: *confidence,
                ..Default::default()
            })),
            VisionObservation::ScoreboardRow {
                steamid_or_name,
                side,
                money,
                kills,
                deaths,
                equipment_value,
                confidence,
                assists,
                damage,
                alive,
                identity_key,
                canonical_name,
                ..
            } => observations.push(EconomyObservation::ScoreboardRow(
                ScoreboardRowObservation {
                    moment: Some(moment.to_string()),
                    player_id: identity_key.clone(),
                    name: canonical_name
                        .clone()
                        .or_else(|| Some(steamid_or_name.clone())),
                    side: side.as_deref().and_then(Side::parse),
                    kills: *kills,
                    deaths: *deaths,
                    assists: *assists,
                    damage: *damage,
                    money: *money,
                    equipment_value: *equipment_value,
                    alive: *alive,
                    source: Source::Vision,
                    confidence: *confidence,
                    ..Default::default()
                },
            )),
            VisionObservation::BombEvent { kind, confidence } => {
                observations.push(EconomyObservation::Bomb(BombObservation {
                    kind: *kind,
                    player_id: None,
                    player_name: None,
                    side: None,
                    site: None,
                    source: Source::Vision,
                    confidence: *confidence,
                }));
            }
            VisionObservation::PlayerNameSeen { text, confidence } => {
                observations.push(EconomyObservation::NameMention(NameMentionObservation {
                    text: text.clone(),
                    source: Source::Vision,
                    confidence: *confidence,
                }));
            }
        }
    }
    let batch_id = format!("vision-{}-{}", batch.seq, batch.source);
    Ok(EconomyObservationBatch {
        batch_id,
        round,
        moment: moment.to_string(),
        observed_at_ms: batch.observed_at_ms,
        source: Source::Vision,
        channel: CHANNEL_VISION.to_string(),
        confidence: batch.confidence,
        observations,
    })
}

/// Observation ledger summary exposed over protocol/diagnostics.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ObservationSummary {
    /// Number of retained rounds.
    pub rounds: u32,
    /// Number of ingested batches.
    pub batches: u64,
    /// Conflicts surfaced.
    pub conflicts: u64,
    /// Rejections recorded.
    pub rejections: u64,
    /// Whether manual overrides are active.
    pub manual_active: bool,
    /// Evidence summary.
    pub evidence: EvidenceSummary,
    /// Ledger revision.
    pub revision: u64,
    /// Latest stored round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_round: Option<u32>,
}

/// Conversion helpers for legacy round outcome/observation ingestion.
pub fn round_snapshot_from_legacy(
    round: u32,
    freeze: Option<&FreezeObservation>,
    outcome: Option<&LegacyRoundOutcome>,
) -> RoundObservationSnapshot {
    let mut snapshot = freeze
        .map(RoundObservationSnapshot::from_legacy_freeze)
        .unwrap_or_else(|| RoundObservationSnapshot {
            round,
            ..Default::default()
        });
    snapshot.round = round;
    if let Some(outcome) = outcome {
        snapshot.merge_legacy_outcome(outcome);
    }
    snapshot
}

/// Derive a generic perspective from a legacy freeze observation.
pub fn perspective_from_legacy_freeze(freeze: &FreezeObservation) -> EconomyPerspective {
    let local_side = freeze.public.local_side.or_else(|| {
        freeze
            .public
            .local_player
            .as_ref()
            .and_then(|player| player.side)
    });
    EconomyPerspective {
        local_side,
        local_player_id: freeze
            .public
            .local_player
            .as_ref()
            .and_then(|player| player.steam_id.clone()),
        local_player_name: freeze
            .public
            .local_player
            .as_ref()
            .and_then(|player| player.name.clone()),
        enemy_side: freeze.public.enemy_side,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::{Frame, VisionObservation};

    fn public_obs() -> PublicContextObservation {
        PublicContextObservation {
            map_name: Some("de_dust2".into()),
            mode: Some("competitive".into()),
            phase: Some("freezetime".into()),
            local_side: Some(Side::CT),
            enemy_side: Some(Side::T),
            score_ct: Some(3),
            score_t: Some(1),
            loss_streak_ct: Some(0),
            loss_streak_t: Some(1),
            half_start: Some(false),
            overtime: Some(false),
            start_money: None,
            bomb_state: Some("none".into()),
            round_winner: None,
            local_player_id: Some("local".into()),
            local_player_name: Some("alice".into()),
            source: Source::Gsi,
            confidence: 1.0,
        }
    }

    fn batch(round: u32, batch_id: &str, obs: Vec<EconomyObservation>) -> EconomyObservationBatch {
        EconomyObservationBatch {
            batch_id: batch_id.to_string(),
            round,
            moment: MOMENT_FREEZE_END.to_string(),
            observed_at_ms: 1000,
            source: Source::Gsi,
            channel: CHANNEL_GSI.to_string(),
            confidence: 0.95,
            observations: obs,
        }
    }

    #[test]
    fn ingests_public_roster_and_player_state_with_identity_resolution() {
        let mut ledger = ObservationLedger::new();
        let ingest = ledger.ingest_batch(&batch(
            5,
            "b1",
            vec![
                EconomyObservation::Public(public_obs()),
                EconomyObservation::Roster(RosterObservation {
                    player_id: Some("76561198000000002".into()),
                    name: Some("bob".into()),
                    side: Some(Side::CT),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                EconomyObservation::PlayerState(PlayerStateObservation {
                    name: Some("bob".into()),
                    side: Some(Side::CT),
                    money: Some(3500),
                    equipment_value: Some(4200),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
            ],
        ));
        assert_eq!(ingest.accepted, 3);
        let round = ledger.round(5).unwrap();
        assert_eq!(
            round.public.as_ref().unwrap().map_name.as_deref(),
            Some("de_dust2")
        );
        assert_eq!(round.players.len(), 1);
        assert_eq!(
            round.players[0].player_id.as_deref(),
            Some("76561198000000002")
        );
        assert_eq!(round.players[0].money, Some(3500));
        assert_eq!(round.evidence.direct_rows_observed, 1);
        assert_eq!(ledger.summary().rounds, 1);
        assert_eq!(ledger.revision(), 1);
    }

    #[test]
    fn dedups_batches_kills_and_rejects_low_confidence() {
        let mut ledger = ObservationLedger::new();
        let kill = KillObservation {
            attacker_id: Some("local".into()),
            attacker_side: Some(Side::CT),
            victim_id: Some("enemy1".into()),
            victim_side: Some(Side::T),
            weapon: Some("weapon_ak47".into()),
            source: Source::Vision,
            confidence: 0.9,
            ..Default::default()
        };
        let first = ledger.ingest_batch(&batch(
            3,
            "kf-1",
            vec![
                EconomyObservation::Kill(kill.clone()),
                EconomyObservation::Kill(kill.clone()),
            ],
        ));
        assert_eq!(first.accepted, 1);
        assert_eq!(first.duplicates, 1);
        assert_eq!(first.conflicts, 0);
        // Duplicate batch id suppressed.
        let duplicate_batch = ledger.ingest_batch(&batch(
            3,
            "kf-1",
            vec![EconomyObservation::Kill(kill.clone())],
        ));
        assert_eq!(duplicate_batch.duplicates, 1);
        assert_eq!(duplicate_batch.accepted, 0);
        // Duplicate kill across batches suppressed (independent of weapon alias).
        let second_batch = ledger.ingest_batch(&batch(
            3,
            "kf-2",
            vec![EconomyObservation::Kill(KillObservation {
                weapon: Some("ak47".into()),
                ..kill.clone()
            })],
        ));
        assert_eq!(second_batch.duplicates, 1);
        assert_eq!(second_batch.accepted, 0);
        assert_eq!(ledger.round(3).unwrap().kills.len(), 1);
        // Low confidence rejected in a non-GSI batch.
        let low_conf = ledger.ingest_batch(&EconomyObservationBatch {
            batch_id: "vision-low".into(),
            round: 3,
            moment: MOMENT_FREEZE_END.into(),
            observed_at_ms: 2,
            source: Source::Vision,
            channel: CHANNEL_VISION.into(),
            confidence: 0.2,
            observations: vec![EconomyObservation::PlayerState(PlayerStateObservation {
                player_id: Some("x".into()),
                side: Some(Side::T),
                money: Some(1234),
                confidence: 0.2,
                source: Source::Vision,
                ..Default::default()
            })],
        });
        assert_eq!(low_conf.accepted, 0);
        assert_eq!(low_conf.rejected, 1);
        assert!(!ledger.rejections().is_empty());
    }

    #[test]
    fn conflict_precedence_gsi_beats_manual_and_vision_surfaces_conflicts() {
        let mut ledger = ObservationLedger::new();
        let player = |money: i32, source: Source, moment: &str| {
            EconomyObservation::PlayerState(PlayerStateObservation {
                moment: Some(moment.into()),
                player_id: Some("76561198000000002".into()),
                name: Some("bob".into()),
                side: Some(Side::T),
                money: Some(money),
                source,
                confidence: 1.0,
                ..Default::default()
            })
        };
        let gsi = ledger.ingest_batch(&batch(
            4,
            "gsi-1",
            vec![player(1000, Source::Gsi, "freeze_end")],
        ));
        assert_eq!(gsi.accepted, 1);
        // Manual differs but is lower precedence than GSI direct fact.
        let mut manual_batch = batch(
            4,
            "manual-1",
            vec![player(2000, Source::Manual, "freeze_end")],
        );
        manual_batch.source = Source::Manual;
        manual_batch.channel = CHANNEL_MANUAL.into();
        let manual = ledger.ingest_batch(&manual_batch);
        assert_eq!(manual.accepted, 1);
        assert!(manual.conflicts >= 1);
        assert_eq!(
            ledger.round(4).unwrap().players[0].money,
            Some(1000),
            "GSI direct fact must win"
        );
        // Vision cannot overwrite GSI either.
        let mut vision_batch = batch(
            4,
            "vision-1",
            vec![player(3000, Source::Vision, "freeze_end")],
        );
        vision_batch.source = Source::Vision;
        vision_batch.channel = CHANNEL_VISION.into();
        let vision = ledger.ingest_batch(&vision_batch);
        assert!(vision.conflicts >= 1);
        assert_eq!(ledger.round(4).unwrap().players[0].money, Some(1000));
        // Manual overrides are stored separately and never overwritten.
        let overrides = crate::overrides::parse_overrides(&serde_json::json!({
            "enemyTeam": {"averageMoney": 4000, "buyTag": "force"}
        }))
        .unwrap();
        ledger.set_manual(overrides.clone());
        assert_eq!(ledger.manual(), &overrides);
        assert!(ledger
            .evidence()
            .sources
            .iter()
            .any(|s| s == CHANNEL_MANUAL));
    }

    #[test]
    fn vision_batch_adapter_maps_kills_scoreboard_and_bombs() {
        let mut ledger = ObservationLedger::new();
        let batch = VisionObservationBatch {
            seq: 7,
            observed_at_ms: 5000,
            source: "local-ocr".into(),
            confidence: 0.9,
            frame: Some(Frame {
                id: 9,
                captured_at_ms: 4990,
                width: 1920,
                height: 1080,
            }),
            observations: vec![
                VisionObservation::KillfeedKill {
                    killer: Some("alice".into()),
                    victim: Some("bob".into()),
                    weapon: Some("ak47".into()),
                    headshot: Some(true),
                    confidence: 0.88,
                    assists: Vec::new(),
                    killer_identity_key: Some("local".into()),
                    victim_identity_key: Some("e1".into()),
                    assist_identity_keys: Vec::new(),
                    penetration: None,
                    blinded: None,
                    weapon_icon_confidence: None,
                    raw_text: None,
                },
                VisionObservation::ScoreboardRow {
                    steamid_or_name: "e1".into(),
                    side: Some("T".into()),
                    money: Some(2500),
                    kills: Some(2),
                    deaths: Some(1),
                    equipment_value: Some(3000),
                    confidence: 0.85,
                    assists: None,
                    hs_percent: None,
                    damage: None,
                    alive: Some(true),
                    identity_key: Some("e1".into()),
                    canonical_name: Some("bob".into()),
                },
                VisionObservation::BombEvent {
                    kind: BombEventKind::Planted,
                    confidence: 0.8,
                },
            ],
        };
        let report = ledger.ingest_vision_batch(&batch, 6, MOMENT_LIVE).unwrap();
        assert_eq!(report.accepted, 3);
        let round = ledger.round(6).unwrap();
        assert_eq!(round.kills.len(), 1);
        assert_eq!(round.kills[0].weapon.as_deref(), Some("ak47"));
        assert_eq!(round.scoreboard.len(), 1);
        assert_eq!(round.scoreboard[0].money, Some(2500));
        assert_eq!(round.bomb_events.len(), 1);
        assert_eq!(round.bomb_events[0].kind, BombEventKind::Planted);
        let legacy_outcome = round.to_legacy_outcome();
        assert_eq!(legacy_outcome.planted, Some(true));
    }

    #[test]
    fn legacy_freeze_and_outcome_round_trip_to_normalized_snapshot() {
        let freeze = FreezeObservation {
            public: PublicRoundContext {
                round: 7,
                enemy_side: Some(Side::T),
                local_side: Some(Side::CT),
                half_start: Some(false),
                overtime: Some(false),
                start_money: None,
                score_enemy: Some(2),
                score_local: Some(4),
                enemy_loss_streak: Some(1),
                local_loss_streak: Some(0),
                map: Some("de_mirage".into()),
                local_player: Some(LocalPlayerObservation {
                    steam_id: Some("local".into()),
                    name: Some("alice".into()),
                    side: Some(Side::CT),
                    post_buy_money: Some(3100),
                    equip_value: Some(4200),
                    armor: Some(100),
                    helmet: Some(true),
                    defuse_kit: Some(false),
                    weapons: vec!["weapon_m4a1".into()],
                    match_stats: Some(MatchStatsObservation::default()),
                }),
            },
            roster: vec![RosterEntry {
                player_id: Some("e1".into()),
                name: Some("bob".into()),
                side: Some(Side::T),
                observer_slot: Some(6),
            }],
            scoreboard_kda: vec![LegacyScoreboardRow {
                player_id: Some("e1".into()),
                name: Some("bob".into()),
                side: Some(Side::T),
                kills: Some(4),
                deaths: Some(2),
                confidence: Some(0.9),
                ..Default::default()
            }],
            scoreboard_money: vec![LegacyScoreboardRow {
                player_id: Some("e1".into()),
                name: Some("bob".into()),
                side: Some(Side::T),
                money: Some(1700),
                equipment_value: Some(2500),
                confidence: Some(0.8),
                ..Default::default()
            }],
            spectated_enemy: None,
            manual: None,
        };
        let mut snapshot = RoundObservationSnapshot::from_legacy_freeze(&freeze);
        snapshot.merge_legacy_outcome(&LegacyRoundOutcome {
            round: 7,
            winner: Some(Side::CT),
            planted: Some(true),
            defused: Some(true),
            exploded: Some(false),
            kills: vec![KillEventObservation {
                attacker_id: Some("alice".into()),
                victim_id: Some("bob".into()),
                victim_side: Some(Side::T),
                weapon: Some("m4a1".into()),
                ..Default::default()
            }],
            planter_id: Some("e1".into()),
            defuser_id: Some("local".into()),
            end_scoreboard_kda: Vec::new(),
        });
        let perspective = EconomyPerspective::with_local_side(Side::CT);
        let back = snapshot.to_legacy_freeze(
            Side::T,
            &perspective,
            Some(LocalPlayerObservation {
                steam_id: Some("local".into()),
                name: Some("alice".into()),
                side: Some(Side::CT),
                post_buy_money: Some(3100),
                equip_value: Some(4200),
                ..Default::default()
            }),
            None,
        );
        assert_eq!(back.public.round, 7);
        assert_eq!(back.public.score_enemy, Some(2));
        assert_eq!(back.public.score_local, Some(4));
        assert_eq!(back.public.enemy_loss_streak, Some(1));
        assert_eq!(back.roster.len(), 1);
        assert_eq!(back.scoreboard_kda[0].deaths, Some(2));
        assert_eq!(back.scoreboard_money[0].money, Some(1700));
        let outcome = snapshot.to_legacy_outcome();
        assert_eq!(outcome.winner, Some(Side::CT));
        assert_eq!(outcome.planted, Some(true));
        assert_eq!(outcome.defused, Some(true));
        assert_eq!(outcome.kills.len(), 1);
        assert_eq!(outcome.defuser_id.as_deref(), Some("local"));
    }

    #[test]
    fn observation_batch_serde_round_trips_including_bomb_variant() {
        let batch = EconomyObservationBatch {
            batch_id: "roundtrip".into(),
            round: 5,
            moment: MOMENT_FREEZE_END.into(),
            observed_at_ms: 42,
            source: Source::Gsi,
            channel: CHANNEL_GSI.into(),
            confidence: 0.95,
            observations: vec![
                EconomyObservation::Public(public_obs()),
                EconomyObservation::PlayerState(PlayerStateObservation {
                    moment: Some(MOMENT_FREEZE_END.into()),
                    player_id: Some("p1".into()),
                    side: Some(Side::CT),
                    money: Some(1200),
                    equipment_value: Some(2400),
                    pre_buy_money: Some(1600),
                    spent: Some(400),
                    source: Source::Gsi,
                    confidence: 1.0,
                    ..Default::default()
                }),
                EconomyObservation::Bomb(BombObservation {
                    kind: BombEventKind::Planted,
                    player_id: None,
                    player_name: None,
                    side: None,
                    site: Some("A".into()),
                    source: Source::Vision,
                    confidence: 0.8,
                }),
                EconomyObservation::NameMention(NameMentionObservation {
                    text: "alice".into(),
                    source: Source::Vision,
                    confidence: 0.7,
                }),
            ],
        };
        let value = serde_json::to_value(&batch).unwrap();
        assert_eq!(value["observations"][0]["type"], "public");
        assert_eq!(value["observations"][2]["type"], "bomb");
        assert_eq!(value["observations"][2]["kind"], "planted");
        let parsed: EconomyObservationBatch = serde_json::from_value(value).unwrap();
        assert_eq!(parsed, batch);
    }

    #[test]
    fn kill_award_evidence_adapter_ingests_into_round() {
        use crate::evidence::{EvidenceSource, IdentityRef, KillEvidence};
        let mut ledger = ObservationLedger::new();
        let report = ledger.ingest_kill_evidence(&KillEvidence {
            id: 1,
            source: EvidenceSource::KillfeedOcr,
            round: 9,
            observed_at_ms: 1234,
            killer_text: "alice".into(),
            victim_text: "bob".into(),
            killer: Some(IdentityRef::new("local", Some("local".into()))),
            victim: Some(IdentityRef::new("e1", Some("e1".into()))),
            weapon: Some("ak47".into()),
            headshot: Some(false),
            confidence: 0.9,
        });
        assert_eq!(report.accepted, 1);
        let round = ledger.round(9).unwrap();
        assert_eq!(round.kills.len(), 1);
        assert_eq!(round.kills[0].attacker_id.as_deref(), Some("local"));
        assert_eq!(round.kills[0].source, Source::Vision);
        assert!(round.evidence.sources.iter().any(|s| s == "vision"));
        assert!(round.evidence.sources.iter().any(|s| s == "killfeed"));
    }
}
