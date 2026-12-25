//! Pure evidence buffering, round reconciliation and killfeed/scoreboard
//! cross-validation seams.
//!
//! Vision/OCR observations are evidence, never direct facts. This module keeps
//! per-round evidence deterministic and auditable: duplicate/dead-killer/
//! ghost-kill/low-confidence rejections, GSI local-anchor inviolability,
//! scoreboard death-delta caps and killfeed↔scoreboard kill-count comparison.
//! It performs no IO, timing, capture or OCR work.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Maximum evidence records retained per round (bounded memory).
pub const MAX_EVIDENCE_RECORDS_PER_ROUND: usize = 256;

/// Evidence source identifier.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum EvidenceSource {
    /// Local killfeed OCR.
    KillfeedOcr,
    /// Scoreboard TAB overlay OCR.
    ScoreboardOcr,
    /// Direct GSI observation (anchor facts).
    Gsi,
    /// Manual input.
    Manual,
    /// Planned/synthetic fixture.
    Synthetic,
}

/// Stable reference to a resolved player identity.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "camelCase")]
pub struct IdentityRef {
    /// Stable profile key (SteamID64 when known).
    pub key: String,
    /// Optional SteamID64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<String>,
}

impl IdentityRef {
    /// Create from a key and optional SteamID.
    pub fn new(key: impl Into<String>, steam_id: Option<String>) -> Self {
        Self {
            key: key.into(),
            steam_id,
        }
    }
}

/// A kill observation buffered as evidence.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillEvidence {
    /// Stable record id within a round buffer.
    pub id: u64,
    /// Source of the observation.
    pub source: EvidenceSource,
    /// Round number hint.
    pub round: u32,
    /// Observation timestamp (epoch ms).
    pub observed_at_ms: u64,
    /// Killer text as read.
    pub killer_text: String,
    /// Victim text as read.
    pub victim_text: String,
    /// Resolved killer reference (when unambiguous).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killer: Option<IdentityRef>,
    /// Resolved victim reference (when unambiguous).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim: Option<IdentityRef>,
    /// Canonical weapon key if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon: Option<String>,
    /// Headshot marker if observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headshot: Option<bool>,
    /// Observation confidence 0..=1.
    pub confidence: f32,
}

impl KillEvidence {
    /// Canonical dedup key `(round, killer match key, victim match key, weapon)`.
    pub fn dedup_key(&self) -> String {
        let killer = self
            .killer
            .as_ref()
            .map(|k| k.key.clone())
            .unwrap_or_else(|| self.killer_text.trim().to_lowercase());
        let victim = self
            .victim
            .as_ref()
            .map(|v| v.key.clone())
            .unwrap_or_else(|| self.victim_text.trim().to_lowercase());
        format!(
            "{}|{}|{}|{}",
            self.round,
            killer,
            victim,
            self.weapon.as_deref().unwrap_or("")
        )
    }
}

/// Why an evidence record was rejected/not confirmed.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum RejectionReason {
    /// Exact duplicate key already buffered.
    Duplicate,
    /// Confidence below the configured threshold.
    LowConfidence,
    /// Killer was already dead in this round.
    DeadKiller,
    /// Killer/victim unresolved or identical.
    InvalidIdentity,
    /// Killfeed claims a kill for the local player but GSI local delta is zero
    /// (anchor inviolability).
    GsiAnchorConflict,
    /// More kills against a victim than the scoreboard death delta allows.
    DeathDeltaMismatch,
    /// Victim is on the same side as the killer (teamkill/OCR cross-side error).
    SideMismatch,
    /// Evidence arrived outside the accepted round window.
    OutOfWindow,
    /// Record was malformed (empty names, non-finite confidence).
    Malformed,
    /// Local GSI anchor deaths do not match observed victim deaths.
    AnchorDeathMismatch,
}

/// A confirmed or rejected evidence record with audit detail.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReconciledEvidence {
    /// Original observation.
    pub evidence: KillEvidence,
    /// Rejection reason when not confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejection: Option<RejectionReason>,
    /// Human-readable detail/reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// True when confirmed.
    pub confirmed: bool,
}

/// Direct GSI round facts used as anchors (never overwritten by vision).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct GsiRoundAnchors {
    /// Local player identity reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_player: Option<IdentityRef>,
    /// Local player's round kill count delta (from GSI `round_kills`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_kills_delta: Option<i32>,
    /// Local player's deaths delta (from GSI match stats / scoreboard).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_deaths_delta: Option<i32>,
    /// Whether the local anchor is authoritative for this round.
    pub anchor_authoritative: bool,
}

/// Scoreboard death-delta facts for one round.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardDeathDeltas {
    /// Previous scoreboard death counts per player key.
    #[serde(default)]
    pub previous_deaths: BTreeMap<String, i32>,
    /// Current scoreboard death counts per player key.
    #[serde(default)]
    pub current_deaths: BTreeMap<String, i32>,
    /// Kills delta per player key (from scoreboard kills column).
    #[serde(default)]
    pub previous_kills: BTreeMap<String, i32>,
    /// Current kills per player key.
    #[serde(default)]
    pub current_kills: BTreeMap<String, i32>,
}

impl ScoreboardDeathDeltas {
    /// Non-negative death delta for a player (or `None` if not observed).
    pub fn death_delta(&self, key: &str) -> Option<i32> {
        let current = self.current_deaths.get(key)?;
        let previous = self.previous_deaths.get(key).copied().unwrap_or(0);
        // A decreasing death counter is ignored as a scoreboard anomaly.
        if current < &previous {
            None
        } else {
            Some(current - previous)
        }
    }

    /// Non-negative kill delta for a player (or `None` if not observed).
    pub fn kill_delta(&self, key: &str) -> Option<i32> {
        let current = self.current_kills.get(key)?;
        let previous = self.previous_kills.get(key).copied().unwrap_or(0);
        if current < &previous {
            None
        } else {
            Some(current - previous)
        }
    }
}

/// Reconciliation configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReconcileConfig {
    /// Minimum kill confidence to consider.
    pub min_confidence: f32,
    /// Enforce GSI local-anchor kills/deaths.
    pub enforce_gsi_anchor: bool,
    /// Cap kills per victim by scoreboard death deltas.
    pub enforce_death_delta_cap: bool,
    /// Maximum kills accepted per victim when no scoreboard delta exists.
    pub default_victim_cap: usize,
}

impl Default for ReconcileConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.55,
            enforce_gsi_anchor: true,
            enforce_death_delta_cap: true,
            default_victim_cap: 5,
        }
    }
}

/// Cross-validation result between killfeed kill counts and scoreboard deltas.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct CrossValidationReport {
    /// Players whose killfeed count matches scoreboard delta.
    #[serde(default)]
    pub matched: Vec<CrossValidationEntry>,
    /// Players whose killfeed count differs from scoreboard delta.
    #[serde(default)]
    pub mismatched: Vec<CrossValidationEntry>,
    /// Killfeed kills for players absent from scoreboard deltas.
    #[serde(default)]
    pub unmatched: Vec<CrossValidationEntry>,
    /// Overall quality tag.
    pub quality: CrossValidationQuality,
    /// Assumptions/notes.
    #[serde(default)]
    pub assumptions: Vec<String>,
}

/// Quality bucket for cross-validation.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum CrossValidationQuality {
    /// All observed killfeed counts match scoreboard deltas.
    Matched,
    /// Some match, some differ.
    Partial,
    /// No overlapping players or scoreboard deltas unavailable.
    Unmatched,
}

/// One player's killfeed vs scoreboard comparison.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CrossValidationEntry {
    /// Player key.
    pub key: String,
    /// Kills observed in killfeed evidence.
    pub killfeed_kills: i32,
    /// Optional scoreboard kill delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scoreboard_kills_delta: Option<i32>,
    /// Difference (killfeed - scoreboard) when scoreboard delta exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub difference: Option<i32>,
}

/// Bounded per-round evidence buffer.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoundEvidenceBuffer {
    /// Round number.
    pub round: u32,
    /// Buffered raw observations (accepted for consideration).
    #[serde(default)]
    pub records: Vec<KillEvidence>,
    /// Dedup keys accepted so far.
    #[serde(default)]
    pub dedup_keys: Vec<String>,
    /// Monotonic scoreboard death counters (max observed per player).
    #[serde(default)]
    pub max_deaths_seen: BTreeMap<String, i32>,
    /// Monotonic scoreboard kill counters (max observed per player).
    #[serde(default)]
    pub max_kills_seen: BTreeMap<String, i32>,
    /// Rejected-on-ingest records with reasons (audit trail).
    #[serde(default)]
    pub rejected_at_ingest: Vec<ReconciledEvidence>,
    /// Next record id.
    pub next_id: u64,
    /// Monotonicity anomalies observed while ingesting scoreboards.
    #[serde(default)]
    pub counter_anomalies: Vec<String>,
}

impl RoundEvidenceBuffer {
    /// Create an empty buffer for a round.
    pub fn new(round: u32) -> Self {
        Self {
            round,
            records: Vec::new(),
            dedup_keys: Vec::new(),
            max_deaths_seen: BTreeMap::new(),
            max_kills_seen: BTreeMap::new(),
            rejected_at_ingest: Vec::new(),
            next_id: 1,
            counter_anomalies: Vec::new(),
        }
    }

    /// Ingest a kill observation, applying dedup/malformed/bounds checks.
    ///
    /// Returns `true` when buffered. Rejections are retained in the audit
    /// trail; they never mutate GSI/manual facts.
    pub fn ingest_kill(&mut self, mut evidence: KillEvidence) -> bool {
        if self.records.len() >= MAX_EVIDENCE_RECORDS_PER_ROUND {
            return false;
        }
        if !evidence.confidence.is_finite()
            || !(0.0..=1.0).contains(&evidence.confidence)
            || evidence.killer_text.trim().is_empty()
            || evidence.victim_text.trim().is_empty()
            || evidence
                .killer_text
                .trim()
                .eq_ignore_ascii_case(evidence.victim_text.trim())
        {
            evidence.id = 0;
            self.rejected_at_ingest.push(ReconciledEvidence {
                evidence,
                rejection: Some(RejectionReason::Malformed),
                reason: Some("malformed or self-referential kill evidence".to_string()),
                confirmed: false,
            });
            return false;
        }
        let key = evidence.dedup_key();
        if self.dedup_keys.iter().any(|existing| existing == &key) {
            evidence.id = 0;
            self.rejected_at_ingest.push(ReconciledEvidence {
                evidence,
                rejection: Some(RejectionReason::Duplicate),
                reason: Some("duplicate kill evidence key".to_string()),
                confirmed: false,
            });
            return false;
        }
        evidence.id = self.next_id;
        self.next_id += 1;
        self.dedup_keys.push(key);
        self.records.push(evidence);
        true
    }

    /// Ingest monotonic scoreboard counters, recording regressions as
    /// anomalies while never lowering the high-water mark.
    pub fn observe_scoreboard_counters(
        &mut self,
        deaths: &BTreeMap<String, i32>,
        kills: &BTreeMap<String, i32>,
    ) {
        for (key, value) in deaths {
            if *value < 0 {
                continue;
            }
            match self.max_deaths_seen.get(key).copied() {
                Some(previous) if *value < previous => {
                    self.counter_anomalies
                        .push(format!("deaths regressed for {key}: {previous} -> {value}"));
                }
                _ => {
                    self.max_deaths_seen.insert(key.clone(), *value);
                }
            }
        }
        for (key, value) in kills {
            if *value < 0 {
                continue;
            }
            match self.max_kills_seen.get(key).copied() {
                Some(previous) if *value < previous => {
                    self.counter_anomalies
                        .push(format!("kills regressed for {key}: {previous} -> {value}"));
                }
                _ => {
                    self.max_kills_seen.insert(key.clone(), *value);
                }
            }
        }
    }

    /// Reconcile buffered evidence against GSI anchors and scoreboard deltas.
    pub fn reconcile(
        &self,
        anchors: &GsiRoundAnchors,
        scoreboard: Option<&ScoreboardDeathDeltas>,
        dead_players: &[IdentityRef],
        side_of: &BTreeMap<String, String>,
        config: &ReconcileConfig,
    ) -> ReconciliationReport {
        let mut confirmed = Vec::new();
        let mut rejected = Vec::new();
        let mut per_victim_counts: BTreeMap<String, i32> = BTreeMap::new();
        let mut per_killer_counts: BTreeMap<String, i32> = BTreeMap::new();
        let mut local_kills_confirmed = 0i32;
        let mut local_deaths_confirmed = 0i32;

        for record in &self.records {
            if !record.confidence.is_finite() || record.confidence < config.min_confidence {
                rejected.push(Recovery::reject(
                    record,
                    RejectionReason::LowConfidence,
                    "confidence below threshold",
                ));
                continue;
            }
            let (Some(killer), Some(victim)) = (&record.killer, &record.victim) else {
                rejected.push(Recovery::reject(
                    record,
                    RejectionReason::InvalidIdentity,
                    "killer or victim identity unresolved",
                ));
                continue;
            };
            if killer.key == victim.key {
                rejected.push(Recovery::reject(
                    record,
                    RejectionReason::InvalidIdentity,
                    "killer and victim resolved to the same identity",
                ));
                continue;
            }
            if let (Some(k_side), Some(v_side)) =
                (side_of.get(&killer.key), side_of.get(&victim.key))
            {
                if k_side == v_side {
                    rejected.push(Recovery::reject(
                        record,
                        RejectionReason::SideMismatch,
                        "killer and victim are on the same side (teamkill or OCR error)",
                    ));
                    continue;
                }
            }
            if dead_players.iter().any(|dead| dead.key == killer.key) {
                rejected.push(Recovery::reject(
                    record,
                    RejectionReason::DeadKiller,
                    "killer already recorded dead in this round",
                ));
                continue;
            }
            if let Some(local) = &anchors.local_player {
                if config.enforce_gsi_anchor
                    && anchors.anchor_authoritative
                    && local.key == killer.key
                    && anchors.local_kills_delta == Some(0)
                {
                    rejected.push(Recovery::reject(
                        record,
                        RejectionReason::GsiAnchorConflict,
                        "GSI local kills delta is zero; killfeed kill for local player rejected",
                    ));
                    continue;
                }
                if config.enforce_gsi_anchor
                    && anchors.anchor_authoritative
                    && local.key == victim.key
                    && anchors.local_deaths_delta == Some(0)
                {
                    rejected.push(Recovery::reject(
                        record,
                        RejectionReason::AnchorDeathMismatch,
                        "GSI local deaths delta is zero; killfeed death for local player rejected",
                    ));
                    continue;
                }
            }
            let victim_count = per_victim_counts.entry(victim.key.clone()).or_insert(0);
            let cap = if config.enforce_death_delta_cap {
                scoreboard
                    .and_then(|sb| sb.death_delta(&victim.key))
                    .map(|delta| delta.max(0))
                    .unwrap_or(config.default_victim_cap as i32)
            } else {
                config.default_victim_cap as i32
            };
            if *victim_count >= cap {
                rejected.push(Recovery::reject(
                    record,
                    RejectionReason::DeathDeltaMismatch,
                    "kills against victim exceed scoreboard death delta cap",
                ));
                continue;
            }
            *victim_count += 1;
            *per_killer_counts.entry(killer.key.clone()).or_insert(0) += 1;
            if let Some(local) = &anchors.local_player {
                if local.key == killer.key {
                    local_kills_confirmed += 1;
                }
                if local.key == victim.key {
                    local_deaths_confirmed += 1;
                }
            }
            confirmed.push(ReconciledEvidence {
                evidence: record.clone(),
                rejection: None,
                reason: None,
                confirmed: true,
            });
        }

        let mut assumptions = Vec::new();
        if let (Some(local), Some(expected)) = (&anchors.local_player, anchors.local_kills_delta) {
            if expected > 0 && local_kills_confirmed != expected {
                assumptions.push(format!(
                    "local killfeed confirmations ({local_kills_confirmed}) differ from GSI local kills delta ({expected}) for {}",
                    local.key
                ));
            }
        }
        if let (Some(local), Some(expected)) = (&anchors.local_player, anchors.local_deaths_delta) {
            if expected > 0 && local_deaths_confirmed != expected {
                assumptions.push(format!(
                    "local killfeed deaths ({local_deaths_confirmed}) differ from GSI local deaths delta ({expected}) for {}",
                    local.key
                ));
            }
        }

        let cross = cross_validate_killfeed_scoreboard(
            &per_killer_counts,
            scoreboard.map(|sb| (sb.previous_kills.clone(), sb.current_kills.clone())),
        );

        ReconciliationReport {
            round: self.round,
            confirmed,
            rejected,
            per_killer_counts,
            per_victim_counts,
            cross_validation: cross,
            assumptions,
        }
    }
}

struct Recovery;

impl Recovery {
    fn reject(
        evidence: &KillEvidence,
        reason: RejectionReason,
        detail: &str,
    ) -> ReconciledEvidence {
        ReconciledEvidence {
            evidence: evidence.clone(),
            rejection: Some(reason),
            reason: Some(detail.to_string()),
            confirmed: false,
        }
    }
}

/// Result of reconciling one round's vision evidence.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ReconciliationReport {
    /// Round number.
    pub round: u32,
    /// Confirmed observations.
    #[serde(default)]
    pub confirmed: Vec<ReconciledEvidence>,
    /// Rejected observations with explicit reasons.
    #[serde(default)]
    pub rejected: Vec<ReconciledEvidence>,
    /// Confirmed kill count per killer key.
    #[serde(default)]
    pub per_killer_counts: BTreeMap<String, i32>,
    /// Confirmed death count per victim key.
    #[serde(default)]
    pub per_victim_counts: BTreeMap<String, i32>,
    /// Killfeed↔scoreboard cross-validation.
    pub cross_validation: CrossValidationReport,
    /// Explicit assumptions/gaps.
    #[serde(default)]
    pub assumptions: Vec<String>,
}

/// Compare killfeed-derived kill counts against scoreboard kill deltas.
///
/// `previous`/`current` are scoreboard kill columns per player key; when
/// `None`, scoreboard deltas are unavailable and every killfeed entry is
/// reported unmatched.
pub fn cross_validate_killfeed_scoreboard(
    killfeed_counts: &BTreeMap<String, i32>,
    scoreboard_kills: Option<(BTreeMap<String, i32>, BTreeMap<String, i32>)>,
) -> CrossValidationReport {
    let mut matched = Vec::new();
    let mut mismatched = Vec::new();
    let mut unmatched = Vec::new();
    let Some((previous, current)) = scoreboard_kills else {
        for (key, count) in killfeed_counts {
            unmatched.push(CrossValidationEntry {
                key: key.clone(),
                killfeed_kills: *count,
                scoreboard_kills_delta: None,
                difference: None,
            });
        }
        return CrossValidationReport {
            matched,
            mismatched,
            unmatched,
            quality: CrossValidationQuality::Unmatched,
            assumptions: vec!["scoreboard kill deltas unavailable".to_string()],
        };
    };
    let mut delta_map: BTreeMap<String, i32> = BTreeMap::new();
    for (key, current_value) in &current {
        let previous_value = previous.get(key).copied().unwrap_or(0);
        if *current_value >= previous_value {
            delta_map.insert(key.clone(), current_value - previous_value);
        }
    }
    let mut keys: Vec<String> = killfeed_counts
        .keys()
        .chain(delta_map.keys())
        .cloned()
        .collect();
    keys.sort();
    keys.dedup();
    for key in keys {
        let feed = killfeed_counts.get(&key).copied().unwrap_or(0);
        let Some(scoreboard) = delta_map.get(&key).copied() else {
            if feed > 0 {
                unmatched.push(CrossValidationEntry {
                    key,
                    killfeed_kills: feed,
                    scoreboard_kills_delta: None,
                    difference: None,
                });
            }
            continue;
        };
        let difference = feed - scoreboard;
        let entry = CrossValidationEntry {
            key,
            killfeed_kills: feed,
            scoreboard_kills_delta: Some(scoreboard),
            difference: Some(difference),
        };
        if difference == 0 {
            matched.push(entry);
        } else {
            mismatched.push(entry);
        }
    }
    let quality = if matched.is_empty() && mismatched.is_empty() {
        CrossValidationQuality::Unmatched
    } else if mismatched.is_empty() && unmatched.is_empty() {
        CrossValidationQuality::Matched
    } else {
        CrossValidationQuality::Partial
    };
    let mut assumptions = Vec::new();
    if !mismatched.is_empty() {
        assumptions.push(
            "killfeed vs scoreboard kill delta differs; possible OCR/row loss, assists, teamkills or scoreboard timing".to_string(),
        );
    }
    CrossValidationReport {
        matched,
        mismatched,
        unmatched,
        quality,
        assumptions,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(id_hint: &str, killer: &str, victim: &str, conf: f32) -> KillEvidence {
        KillEvidence {
            id: 0,
            source: EvidenceSource::KillfeedOcr,
            round: 5,
            observed_at_ms: 1000,
            killer_text: killer.to_string(),
            victim_text: victim.to_string(),
            killer: Some(IdentityRef::new(format!("id-{killer}"), None)),
            victim: Some(IdentityRef::new(format!("id-{victim}"), None)),
            weapon: Some(format!("w-{id_hint}")),
            headshot: None,
            confidence: conf,
        }
    }

    fn sides() -> BTreeMap<String, String> {
        BTreeMap::from([
            ("id-alice".to_string(), "CT".to_string()),
            ("id-bob".to_string(), "T".to_string()),
            ("id-carol".to_string(), "T".to_string()),
        ])
    }

    #[test]
    fn ingest_rejects_duplicates_and_malformed() {
        let mut buf = RoundEvidenceBuffer::new(5);
        assert!(buf.ingest_kill(ev("ak", "alice", "bob", 0.9)));
        assert!(!buf.ingest_kill(ev("ak", "alice", "bob", 0.9)));
        assert!(!buf.ingest_kill(ev("ak", "alice", "alice", 0.9)));
        assert!(!buf.ingest_kill(ev("ak", "alice", "", 0.9)));
        assert!(!buf.ingest_kill(ev("ak", "alice", "bob", f32::NAN)));
        assert_eq!(buf.records.len(), 1);
        let reasons: Vec<RejectionReason> = buf
            .rejected_at_ingest
            .iter()
            .filter_map(|r| r.rejection)
            .collect();
        assert!(reasons.contains(&RejectionReason::Duplicate));
        assert!(reasons.contains(&RejectionReason::Malformed));
    }

    #[test]
    fn reconciliation_enforces_threshold_dead_killer_side_and_ghost_cap() {
        let mut buf = RoundEvidenceBuffer::new(5);
        assert!(buf.ingest_kill(ev("ak", "alice", "bob", 0.9)));
        assert!(buf.ingest_kill(ev("m4", "alice", "bob", 0.9)));
        assert!(buf.ingest_kill(ev("awp", "alice", "carol", 0.9)));
        assert!(buf.ingest_kill(ev("deagle", "bob", "alice", 0.3))); // low conf
        assert!(buf.ingest_kill(ev("knife", "carol", "alice", 0.9))); // killer dead
        assert!(buf.ingest_kill(ev("usp", "alice", "bob", 0.9))); // extra > delta cap
        let anchors = GsiRoundAnchors {
            local_player: Some(IdentityRef::new("id-alice", None)),
            local_kills_delta: Some(3),
            local_deaths_delta: None,
            anchor_authoritative: true,
        };
        let sb = ScoreboardDeathDeltas {
            previous_deaths: BTreeMap::from([("id-bob".into(), 2), ("id-carol".into(), 0)]),
            current_deaths: BTreeMap::from([("id-bob".into(), 4), ("id-carol".into(), 1)]),
            previous_kills: BTreeMap::from([("id-alice".into(), 1)]),
            current_kills: BTreeMap::from([("id-alice".into(), 4)]),
        };
        let dead = vec![IdentityRef::new("id-carol", None)];
        let report = buf.reconcile(
            &anchors,
            Some(&sb),
            &dead,
            &sides(),
            &ReconcileConfig::default(),
        );
        assert_eq!(report.confirmed.len(), 3);
        let rejected: Vec<RejectionReason> =
            report.rejected.iter().filter_map(|r| r.rejection).collect();
        assert!(rejected.contains(&RejectionReason::LowConfidence));
        assert!(rejected.contains(&RejectionReason::DeadKiller));
        assert!(rejected.contains(&RejectionReason::DeathDeltaMismatch));
        // Death delta cap: bob allows 2 kills (not 3), carol allows 1.
        assert_eq!(report.per_victim_counts.get("id-bob"), Some(&2));
        assert_eq!(report.per_killer_counts.get("id-alice"), Some(&3));
        assert_eq!(
            report.cross_validation.quality,
            CrossValidationQuality::Matched
        );
    }

    #[test]
    fn gsi_anchor_inviolability_rejects_local_kill_when_delta_zero() {
        let mut buf = RoundEvidenceBuffer::new(5);
        assert!(buf.ingest_kill(ev("ak", "alice", "bob", 0.95)));
        let anchors = GsiRoundAnchors {
            local_player: Some(IdentityRef::new("id-alice", None)),
            local_kills_delta: Some(0),
            local_deaths_delta: Some(0),
            anchor_authoritative: true,
        };
        let report = buf.reconcile(&anchors, None, &[], &sides(), &ReconcileConfig::default());
        assert!(report.confirmed.is_empty());
        assert_eq!(
            report.rejected[0].rejection,
            Some(RejectionReason::GsiAnchorConflict)
        );
    }

    #[test]
    fn same_side_kill_is_rejected_as_side_mismatch() {
        let mut buf = RoundEvidenceBuffer::new(5);
        let mut record = ev("ak", "alice", "bob", 0.9);
        record.victim = Some(IdentityRef::new("id-alice2", None));
        record.victim_text = "alice2".into();
        let mut map = sides();
        map.insert("id-alice2".into(), "CT".into());
        assert!(buf.ingest_kill(record));
        let report = buf.reconcile(
            &GsiRoundAnchors::default(),
            None,
            &[],
            &map,
            &ReconcileConfig::default(),
        );
        assert_eq!(
            report.rejected[0].rejection,
            Some(RejectionReason::SideMismatch)
        );
    }

    #[test]
    fn scoreboard_counters_monotonic_and_regression_recorded() {
        let mut buf = RoundEvidenceBuffer::new(5);
        buf.observe_scoreboard_counters(
            &BTreeMap::from([("id-bob".into(), 2)]),
            &BTreeMap::from([("id-alice".into(), 3)]),
        );
        buf.observe_scoreboard_counters(
            &BTreeMap::from([("id-bob".into(), 1)]),
            &BTreeMap::from([("id-alice".into(), 3)]),
        );
        assert_eq!(buf.max_deaths_seen.get("id-bob"), Some(&2));
        assert_eq!(buf.counter_anomalies.len(), 1);
    }

    #[test]
    fn fixture_evidence_cases_reconcile_and_audit() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/vision/evidence_cases.json"))
                .unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let round = case["round"].as_u64().unwrap() as u32;
            let mut buffer = RoundEvidenceBuffer::new(round);
            for kill in case["kills"].as_array().unwrap() {
                let killer_text = kill["killer"].as_str().unwrap();
                let victim_text = kill["victim"].as_str().unwrap();
                let record = KillEvidence {
                    id: 0,
                    source: EvidenceSource::Synthetic,
                    round,
                    observed_at_ms: 1000,
                    killer_text: killer_text.to_string(),
                    victim_text: victim_text.to_string(),
                    killer: Some(IdentityRef::new(format!("id-{killer_text}"), None)),
                    victim: Some(IdentityRef::new(format!("id-{victim_text}"), None)),
                    weapon: kill["weapon"].as_str().map(ToString::to_string),
                    headshot: None,
                    confidence: kill["confidence"].as_f64().unwrap() as f32,
                };
                buffer.ingest_kill(record);
            }
            let anchors = if case["anchors"].is_null() {
                GsiRoundAnchors::default()
            } else {
                let a = &case["anchors"];
                GsiRoundAnchors {
                    local_player: a["localPlayer"]
                        .as_str()
                        .map(|s| IdentityRef::new(format!("id-{s}"), None)),
                    local_kills_delta: a["localKillsDelta"].as_i64().map(|v| v as i32),
                    local_deaths_delta: a["localDeathsDelta"].as_i64().map(|v| v as i32),
                    anchor_authoritative: a["anchorAuthoritative"].as_bool().unwrap_or(false),
                }
            };
            let scoreboard = if case["scoreboard"].is_null() {
                None
            } else {
                let s = &case["scoreboard"];
                let map_i32 = |field: &str| -> BTreeMap<String, i32> {
                    s[field]
                        .as_object()
                        .map(|obj| {
                            obj.iter()
                                .map(|(k, v)| (format!("id-{k}"), v.as_i64().unwrap() as i32))
                                .collect()
                        })
                        .unwrap_or_default()
                };
                Some(ScoreboardDeathDeltas {
                    previous_deaths: map_i32("previousDeaths"),
                    current_deaths: map_i32("currentDeaths"),
                    previous_kills: map_i32("previousKills"),
                    current_kills: map_i32("currentKills"),
                })
            };
            let dead: Vec<IdentityRef> = case["deadPlayers"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| IdentityRef::new(format!("id-{}", v.as_str().unwrap()), None))
                .collect();
            let sides: BTreeMap<String, String> = case["sides"]
                .as_object()
                .unwrap()
                .iter()
                .map(|(k, v)| (format!("id-{k}"), v.as_str().unwrap().to_string()))
                .collect();
            let report = buffer.reconcile(
                &anchors,
                scoreboard.as_ref(),
                &dead,
                &sides,
                &ReconcileConfig::default(),
            );
            let expect = &case["expect"];
            assert_eq!(
                report.confirmed.len() as u64,
                expect["confirmed"].as_u64().unwrap(),
                "case {}",
                case["name"]
            );
            let rejected: Vec<String> = report
                .rejected
                .iter()
                .filter_map(|r| r.rejection)
                .map(|reason| {
                    serde_json::to_value(reason)
                        .unwrap()
                        .as_str()
                        .unwrap()
                        .to_string()
                })
                .collect();
            for expected_reason in expect["rejections"].as_array().unwrap() {
                let expected_reason = expected_reason.as_str().unwrap();
                assert!(
                    rejected.iter().any(|r| r == expected_reason),
                    "case {}: expected rejection {expected_reason}, got {rejected:?}",
                    case["name"]
                );
            }
            if let Some(per_victim) = expect.get("perVictim") {
                for (k, v) in per_victim.as_object().unwrap() {
                    assert_eq!(
                        report.per_victim_counts.get(&format!("id-{k}")),
                        Some(&(v.as_i64().unwrap() as i32)),
                        "case {} victim {k}",
                        case["name"]
                    );
                }
            }
            if let Some(per_killer) = expect.get("perKiller") {
                for (k, v) in per_killer.as_object().unwrap() {
                    assert_eq!(
                        report.per_killer_counts.get(&format!("id-{k}")),
                        Some(&(v.as_i64().unwrap() as i32)),
                        "case {} killer {k}",
                        case["name"]
                    );
                }
            }
            if let Some(quality) = expect
                .get("crossQuality")
                .and_then(serde_json::Value::as_str)
            {
                let actual = serde_json::to_value(report.cross_validation.quality)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string();
                assert_eq!(actual, quality, "case {}", case["name"]);
            }
        }
        for case in fixture["crossValidation"].as_array().unwrap() {
            let map_i32 = |key: &str| -> BTreeMap<String, i32> {
                case[key]
                    .as_object()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.clone(), v.as_i64().unwrap() as i32))
                    .collect()
            };
            let feed = map_i32("killfeedCounts");
            let previous = map_i32("previousKills");
            let current = map_i32("currentKills");
            let report = cross_validate_killfeed_scoreboard(&feed, Some((previous, current)));
            let expect = &case["expect"];
            assert_eq!(
                report.matched.len() as u64,
                expect["matched"].as_u64().unwrap()
            );
            assert_eq!(
                report.mismatched.len() as u64,
                expect["mismatched"].as_u64().unwrap()
            );
            let quality = serde_json::to_value(report.quality)
                .unwrap()
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(quality, expect["quality"].as_str().unwrap());
        }
    }

    #[test]
    fn cross_validation_reports_matched_partial_unmatched() {
        let feed = BTreeMap::from([("id-alice".into(), 2), ("id-bob".into(), 1)]);
        let report = cross_validate_killfeed_scoreboard(
            &feed,
            Some((
                BTreeMap::from([("id-alice".into(), 1), ("id-bob".into(), 0)]),
                BTreeMap::from([("id-alice".into(), 3), ("id-bob".into(), 2)]),
            )),
        );
        assert_eq!(report.matched.len(), 1);
        assert_eq!(report.mismatched.len(), 1);
        assert_eq!(report.quality, CrossValidationQuality::Partial);
        let none = cross_validate_killfeed_scoreboard(&feed, None);
        assert_eq!(none.quality, CrossValidationQuality::Unmatched);
        assert_eq!(none.unmatched.len(), 2);
    }
}
