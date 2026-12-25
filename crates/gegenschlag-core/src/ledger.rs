//! Pure per-round/player ledger/history builder (slice 2).
//!
//! Consumes observable round facts derived from stored GSI payloads and maps
//! them through the versioned ruleset. Unobservable facts (kill weapons,
//! planter/defuser identity, T deaths without observer sections) are left
//! explicit as assumptions/unknowns instead of being fabricated.

use crate::economy::{
    IncomeReconciliation, LedgerEntry, LedgerSummary, LocalProjectionSummary, NextRoundProjection,
    PlayerIncomeLine, PlayerRoundLedger,
};
use crate::provenance::{Confidence, Source, Tracked};
use crate::rules::{compute_round_income_with, RoundEndReason, RoundIncomeInput, RuleTable, Side};

/// Reason label string used in ledger snapshots.
pub fn reason_label(reason: RoundEndReason) -> &'static str {
    match reason {
        RoundEndReason::TKilled | RoundEndReason::CtKilled => "elimination",
        RoundEndReason::BombExploded => "bomb_exploded",
        RoundEndReason::BombDefused => "bomb_defused",
        RoundEndReason::TimeRanOut => "time_ran_out",
        RoundEndReason::Unknown => "unknown",
    }
}

/// Infer a round end reason from winner/bomb observations (keeps ambiguity
/// explicit: no-bomb non-timeout wins map to `Unknown`, which shares the
/// elimination/time reward).
pub fn infer_reason(
    winner: Option<Side>,
    bomb_state: Option<&str>,
    explicit: Option<RoundEndReason>,
) -> Option<RoundEndReason> {
    if let Some(reason) = explicit {
        if reason != RoundEndReason::Unknown {
            return Some(reason);
        }
    }
    let bomb = bomb_state.unwrap_or("").trim().to_ascii_lowercase();
    match winner {
        Some(Side::T) if bomb == "exploded" => Some(RoundEndReason::BombExploded),
        Some(Side::CT) if bomb == "defused" => Some(RoundEndReason::BombDefused),
        _ => match explicit {
            Some(RoundEndReason::Unknown) | Some(_) => explicit,
            None => None,
        },
    }
}

/// Observed/manual input for one player in a completed round.
#[derive(Clone, Debug, Default)]
pub struct PlayerRoundLedgerInput {
    /// SteamID if known.
    pub steam_id: Option<String>,
    /// Display name if known.
    pub name: Option<String>,
    /// Side.
    pub side: Option<Side>,
    /// Alive at round end if observable.
    pub alive: Option<bool>,
    /// Provenance of the player entry.
    pub source: Source,
    /// Whether player's side won (derived when side+winner known).
    pub won: Option<bool>,
    /// Round kills observed if available.
    pub round_kills: Option<i32>,
    /// Money observed at round end (pre-income base).
    pub observed_money_at_over: Option<i32>,
    /// Money observed at next round first payload.
    pub observed_money_next: Option<i32>,
    /// Observed money delta across the round transition.
    pub observed_money_delta: Option<i32>,
    /// Whether this player defused (manual/observer only; live GSI lacks it).
    pub is_defuser: Option<bool>,
    /// Whether this player planted (manual/observer only; live GSI lacks it).
    pub is_planter: Option<bool>,
    /// Number of unique T deaths in the round if observable.
    pub t_deaths: Option<u32>,
    /// Sum of kill awards if directly known/observed.
    pub kill_awards: Option<i32>,
    /// Additional assumptions attached to this player.
    pub assumptions: Vec<String>,
}

/// Input for one completed round ledger entry.
#[derive(Clone, Debug, Default)]
pub struct RoundLedgerInput {
    /// Round number.
    pub round: u32,
    /// Winner if observed.
    pub winner: Option<Side>,
    /// Explicit reason if known.
    pub reason: Option<RoundEndReason>,
    /// Whether bomb was planted (if observable).
    pub planted: Option<bool>,
    /// Whether bomb was defused (if observable).
    pub defused: Option<bool>,
    /// Bomb state string at round end (`defused`/`exploded`/`none`/...).
    pub bomb_state: Option<String>,
    /// Unique T deaths if observable.
    pub t_deaths: Option<u32>,
    /// Loss bonus paid to CT in this round (if CT lost).
    pub ct_loss_paid: Option<i32>,
    /// Loss bonus paid to T in this round (if T lost).
    pub t_loss_paid: Option<i32>,
    /// Player observations (local first).
    pub players: Vec<PlayerRoundLedgerInput>,
    /// Extra round assumptions.
    pub assumptions: Vec<String>,
}

fn build_player_ledger(
    rules: &RuleTable,
    round: &RoundLedgerInput,
    input: &PlayerRoundLedgerInput,
    reason: Option<RoundEndReason>,
) -> PlayerRoundLedger {
    let mut assumptions = input.assumptions.clone();
    let side = input.side;
    let won = input.won.or_else(|| match (side, round.winner) {
        (Some(side), Some(winner)) => Some(side == winner),
        _ => None,
    });
    if side.is_none() {
        assumptions.push("player side unknown; income cannot be estimated".to_string());
    }
    if won.is_none() {
        assumptions
            .push("round outcome unknown for player; income cannot be estimated".to_string());
    }

    let alive = input.alive;
    if alive.is_none() {
        assumptions
            .push("alive state unknown; assumes alive at round end for timeout rule".to_string());
    }
    let planted = round.planted;
    let defused = round.defused;
    if planted.is_none() {
        assumptions.push(
            "plant context not observable from default live GSI; assumes no plant for income lines"
                .to_string(),
        );
    }
    if defused.is_none() {
        assumptions.push(
            "defuse context not observable from default live GSI; assumes not defused".to_string(),
        );
    }
    let is_defuser = input.is_defuser;
    if is_defuser.is_none() && side == Some(Side::CT) && won == Some(true) {
        assumptions.push(
            "defuser identity not observable from live GSI; defuser +$300 excluded unless manual/observed"
                .to_string(),
        );
    }
    let is_planter = input.is_planter;
    if is_planter.is_none() {
        assumptions.push(
            "planter identity not observable from live GSI; planter +$300 excluded unless manual/observed"
                .to_string(),
        );
    }
    let t_deaths = input.t_deaths.or(round.t_deaths);
    if side == Some(Side::CT) && t_deaths.is_none() {
        assumptions.push(
            "T deaths not observable from default live GSI; CT $50/death bonus excluded"
                .to_string(),
        );
    }
    let kill_awards = input.kill_awards;
    let estimated_kill_awards = match (kill_awards, input.round_kills) {
        (Some(value), _) => Some(value),
        (None, Some(kills)) if kills > 0 => {
            assumptions.push(format!(
                "{kills} round kill(s) observed; kill award estimated at $300 average (weapon-specific awards not observable)"
            ));
            Some(300 * kills)
        }
        _ => Some(0),
    };

    let loss_bonus = match side {
        Some(Side::CT) if won == Some(false) => round.ct_loss_paid,
        Some(Side::T) if won == Some(false) => round.t_loss_paid,
        _ => None,
    };
    let known_timeout_zero = side == Some(Side::T)
        && won == Some(false)
        && reason == Some(RoundEndReason::TimeRanOut)
        && planted != Some(true)
        && alive == Some(true);
    if won == Some(false) && loss_bonus.is_none() && side.is_some() && !known_timeout_zero {
        assumptions.push(
            "loss-bonus history unavailable for this round; loss bonus is unknown".to_string(),
        );
    }

    let mut income_lines: Vec<PlayerIncomeLine> = Vec::new();
    let mut estimated_income = Tracked::<Option<i32>>::unknown();
    let mut estimated_next_money = Tracked::<Option<i32>>::unknown();

    if let (Some(side), Some(won)) = (side, won) {
        let timeout_zero_unknown = side == Side::T
            && !won
            && reason == Some(RoundEndReason::TimeRanOut)
            && planted != Some(true)
            && alive.is_none();
        let timeout_zero_known = side == Side::T
            && !won
            && reason == Some(RoundEndReason::TimeRanOut)
            && planted != Some(true)
            && alive == Some(true);
        if won || loss_bonus.is_some() || timeout_zero_unknown || timeout_zero_known {
            if timeout_zero_unknown {
                assumptions.push(
                    "timeout without plant but alive state unknown; income lines not computed"
                        .to_string(),
                );
            } else {
                let reason_value = reason.unwrap_or(RoundEndReason::Unknown);
                if reason.is_none() {
                    assumptions.push(
                        "round end reason unknown; uses elimination/time win reward ($3,250) assumption"
                            .to_string(),
                    );
                }
                let income_input = RoundIncomeInput {
                    side,
                    alive: alive.unwrap_or(true),
                    won,
                    reason: reason_value,
                    planted: planted.unwrap_or(false),
                    defused: defused.unwrap_or(false),
                    is_defuser: is_defuser.unwrap_or(false),
                    is_planter: is_planter.unwrap_or(false),
                    t_deaths: t_deaths.unwrap_or(0),
                    loss_bonus: loss_bonus.unwrap_or(0),
                    kill_awards: estimated_kill_awards.unwrap_or(0),
                };
                let computed = compute_round_income_with(&income_input, rules);
                let mut has_estimated_kill = false;
                for line in computed.lines {
                    let tracked_amount = match line.code.as_str() {
                        "loss.bonus" => {
                            let confidence = if round.ct_loss_paid.is_some() || round.t_loss_paid.is_some() {
                                Confidence::Medium
                            } else {
                                Confidence::Low
                            };
                            Tracked::inferred(line.amount, confidence).with_assumption(
                                "loss bonus derived from recorded/observed loss-bonus history",
                            )
                        }
                        "kill.awards" if input.kill_awards.is_none() && input.round_kills.unwrap_or(0) > 0 => {
                            has_estimated_kill = true;
                            Tracked::inferred(line.amount, Confidence::Low).with_assumption(
                                "estimated from observed round_kills * $300 average; weapon-specific awards unknown",
                            )
                        }
                        "kill.awards" => Tracked::gsi(line.amount),
                        "win.round" if reason.is_none() => {
                            Tracked::inferred(line.amount, Confidence::Medium).with_assumption(
                                "objective vs elimination/time inferred from available bomb/winner context",
                            )
                        }
                        _ => Tracked::rules(line.amount),
                    };
                    let mut line_assumptions = Vec::new();
                    if line.code == "loss.bonus" && loss_bonus.is_none() {
                        line_assumptions.push("loss bonus fallback unavailable".to_string());
                    }
                    income_lines.push(PlayerIncomeLine {
                        code: line.code,
                        label: line.label,
                        amount: tracked_amount,
                        assumptions: line_assumptions,
                    });
                }
                let total = computed.total;
                let confidence = if has_estimated_kill {
                    Confidence::Low
                } else {
                    Confidence::Medium
                };
                let mut tracked_total = Tracked::inferred(total, confidence);
                tracked_total.assumptions.push(
                    "sum of versioned rules income lines; unobserved optional bonuses may be excluded"
                        .to_string(),
                );
                estimated_income = tracked_total;
                if let Some(base) = input.observed_money_at_over {
                    let (next, capped) = rules.apply_money_cap(base, total);
                    let mut next_tracked = Tracked::inferred(next, confidence);
                    if capped {
                        next_tracked
                            .assumptions
                            .push(format!("money cap ${} applied", rules.money_cap));
                    }
                    estimated_next_money = next_tracked;
                } else if let Some(observed_next) = input.observed_money_next {
                    estimated_next_money =
                        Tracked::of(observed_next, Source::Gsi, Confidence::High)
                            .with_assumption("observed next-round money (not a rules projection)");
                }
            }
        }
    }

    // Observed delta may be passed directly or computed from over/next observations.
    let observed_delta = input.observed_money_delta.or_else(|| {
        match (input.observed_money_at_over, input.observed_money_next) {
            (Some(before), Some(after)) => Some(after - before),
            _ => None,
        }
    });
    let observed_money_delta = match observed_delta {
        Some(delta) => Tracked::of(delta, Source::Gsi, Confidence::Medium).with_assumption(
            "computed from observed money at round end and next round first payload",
        ),
        None => Tracked::unknown(),
    };
    let reconciliation = match (estimated_income.value, observed_delta) {
        (Some(expected), Some(observed)) => {
            let diff = observed - expected;
            let note = if diff == 0 {
                "observed money delta matches rules-estimated income".to_string()
            } else {
                "residual may reflect kill awards, planter/defuser bonuses, timing, manual overrides or GSI section gaps"
                    .to_string()
            };
            Some(IncomeReconciliation {
                expected_income: estimated_income.clone(),
                observed_delta: observed_money_delta.clone(),
                difference: Tracked::inferred(diff, Confidence::Low).with_assumption(note.clone()),
                note,
            })
        }
        _ => None,
    };

    PlayerRoundLedger {
        steam_id: input.steam_id.clone(),
        name: match &input.name {
            Some(name) => Tracked::gsi(name.clone()),
            None => Tracked::unknown(),
        },
        side: match side {
            Some(side) => Tracked::gsi(side),
            None => Tracked::unknown(),
        },
        alive: match alive {
            Some(value) => Tracked::gsi(value),
            None => Tracked::unknown(),
        },
        source: input.source,
        won: match won {
            Some(value) => Tracked::inferred(value, Confidence::Medium)
                .with_assumption("derived from observed round winner and player side"),
            None => Tracked::unknown(),
        },
        round_kills: match input.round_kills {
            Some(kills) => Tracked::gsi(kills),
            None => Tracked::unknown(),
        },
        income_lines,
        estimated_income,
        observed_money_delta,
        estimated_next_money,
        reconciliation,
        assumptions,
    }
}

/// Build a full round ledger entry from observable round/player facts.
pub fn build_ledger_entry(rules: &RuleTable, round: &RoundLedgerInput) -> LedgerEntry {
    let reason = infer_reason(round.winner, round.bomb_state.as_deref(), round.reason);
    let mut round_assumptions = round.assumptions.clone();
    if reason.is_none() && round.winner.is_some() {
        round_assumptions.push(
            "round end reason not observable from default live GSI; elimination/time reward assumption applied"
                .to_string(),
        );
    }
    if round.t_deaths.is_none() {
        round_assumptions
            .push("T deaths per round not observable from default live GSI sections".to_string());
    }

    let players: Vec<PlayerRoundLedger> = round
        .players
        .iter()
        .map(|player| build_player_ledger(rules, round, player, reason))
        .collect();

    let local = players.first();
    let local_side = local.and_then(|p| p.side.value);
    let local_won = local.and_then(|p| p.won.value);
    let local_outcome = local_won.map(|won| if won { "win" } else { "loss" }.to_string());
    let local_estimated = local
        .map(|p| p.estimated_income.clone())
        .unwrap_or_else(Tracked::unknown);
    let local_delta = local
        .map(|p| p.observed_money_delta.clone())
        .unwrap_or_else(Tracked::unknown);
    let local_lines = local.map(|p| p.income_lines.clone()).unwrap_or_default();
    let reconciliation = local.and_then(|p| p.reconciliation.clone());

    let mut notes = vec![
        "derived deterministically from stored raw GSI payloads via the versioned ruleset"
            .to_string(),
    ];
    notes.extend(round_assumptions.iter().cloned());

    LedgerEntry {
        round: round.round,
        winner: match round.winner {
            Some(side) => {
                Tracked::gsi(side).with_assumption("observed from round.phase=over/win_team")
            }
            None => Tracked::unknown(),
        },
        local_side: match local_side {
            Some(side) => Tracked::of(side, Source::Gsi, Confidence::Medium),
            None => Tracked::unknown(),
        },
        local_outcome: match local_outcome {
            Some(outcome) => Tracked::of(outcome, Source::Gsi, Confidence::Medium)
                .with_assumption("observed from round winner and local side"),
            None => Tracked::unknown(),
        },
        observed_money_delta: local_delta,
        estimated_income: local_estimated,
        notes,
        reason: match reason {
            Some(value) => Tracked::inferred(reason_label(value).to_string(), Confidence::Medium)
                .with_assumption("inferred/observed from round winner and bomb state"),
            None if round.winner.is_some() => {
                Tracked::inferred("elimination_or_time".to_string(), Confidence::Low)
                    .with_assumption(
                        "bomb/objective context unavailable; elimination or time expiry",
                    )
            }
            None => Tracked::unknown(),
        },
        planted: match round.planted {
            Some(value) => Tracked::inferred(value, Confidence::Medium)
                .with_assumption("observed from bomb/round state when present"),
            None => Tracked::unknown(),
        },
        defused: match round.defused {
            Some(value) => Tracked::inferred(value, Confidence::Medium)
                .with_assumption("observed from bomb/round state when present"),
            None => Tracked::unknown(),
        },
        bomb_state: match &round.bomb_state {
            Some(state) => Tracked::gsi(state.clone()),
            None => Tracked::unknown(),
        },
        income_lines: local_lines,
        players,
        reconciliation,
        assumptions: round_assumptions,
    }
}

/// Build the local projection summary from current effective values.
pub fn build_local_projection_summary(
    money: &Tracked<Option<i32>>,
    equipment_value: &Tracked<Option<i32>>,
    projection: &NextRoundProjection,
) -> LocalProjectionSummary {
    let mut assumptions = vec![
        "saved equipment value uses observed/effective equipment value; CS2 equip-value quirks may differ from buy prices"
            .to_string(),
    ];
    let saved_equipment_value = match equipment_value.value {
        Some(value) => {
            let mut tracked = Tracked {
                value: Some(value),
                source: equipment_value.source,
                confidence: Confidence::Low,
                assumptions: Vec::new(),
            };
            tracked.assumptions.push(
                "treated as saved equipment value carried into next round (observed/effective)"
                    .to_string(),
            );
            tracked
        }
        None => Tracked::unknown(),
    };
    let purchasing_power = match (money.value, equipment_value.value) {
        (Some(cash), Some(saved)) => Tracked::inferred(cash.saturating_add(saved), Confidence::Low)
            .with_assumption("cash + saved equipment value; not a guarantee of buy capacity"),
        _ => Tracked::unknown(),
    };
    if purchasing_power.value.is_none() {
        assumptions
            .push("purchasing power unknown until money and equipment value are known".to_string());
    }
    LocalProjectionSummary {
        saved_equipment_value,
        purchasing_power,
        next_round_money_if_win: projection.if_win.total_money.clone(),
        next_round_money_if_loss: projection.if_loss.total_money.clone(),
        assumptions,
    }
}

/// Summarize recorded ledger entries.
pub fn summarize_ledger(entries: &[LedgerEntry]) -> LedgerSummary {
    let rounds = entries.len() as u32;
    let mut wins = 0u32;
    let mut losses = 0u32;
    let mut total_estimated = 0i32;
    let mut estimated_count = 0u32;
    let mut total_delta = 0i32;
    let mut delta_count = 0u32;
    for entry in entries {
        if let Some(outcome) = entry.local_outcome.value.as_deref() {
            if outcome == "win" {
                wins += 1;
            } else if outcome == "loss" {
                losses += 1;
            }
        }
        if let Some(value) = entry.estimated_income.value {
            total_estimated += value;
            estimated_count += 1;
        }
        if let Some(value) = entry.observed_money_delta.value {
            total_delta += value;
            delta_count += 1;
        }
    }
    LedgerSummary {
        rounds_recorded: Tracked::of(rounds, Source::Gsi, Confidence::Medium)
            .with_assumption("count of completed rounds observed in stored payload history"),
        wins: Tracked::of(wins, Source::Gsi, Confidence::Medium)
            .with_assumption("counted from recorded local outcomes"),
        losses: Tracked::of(losses, Source::Gsi, Confidence::Medium)
            .with_assumption("counted from recorded local outcomes"),
        total_estimated_income: if estimated_count == rounds && rounds > 0 {
            Tracked::inferred(total_estimated, Confidence::Medium)
                .with_assumption("sum of per-round rules-estimated local income")
        } else if estimated_count > 0 {
            Tracked::inferred(total_estimated, Confidence::Low)
                .with_assumption("partial sum; some rounds have unknown estimated income")
        } else {
            Tracked::unknown()
        },
        total_observed_money_delta: if delta_count == rounds && rounds > 0 {
            Tracked::of(total_delta, Source::Gsi, Confidence::Medium)
                .with_assumption("sum of observed local money deltas across recorded rounds")
        } else if delta_count > 0 {
            Tracked::of(total_delta, Source::Gsi, Confidence::Low)
                .with_assumption("partial sum; some rounds lack observed money deltas")
        } else {
            Tracked::unknown()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules() -> RuleTable {
        RuleTable::default()
    }

    #[test]
    fn builds_full_ledger_for_ct_win_with_observed_delta() {
        let round = RoundLedgerInput {
            round: 5,
            winner: Some(Side::CT),
            bomb_state: Some("defused".to_string()),
            planted: Some(true),
            defused: Some(true),
            ct_loss_paid: None,
            t_loss_paid: Some(2400),
            players: vec![
                PlayerRoundLedgerInput {
                    steam_id: Some("local".to_string()),
                    name: Some("alice".to_string()),
                    side: Some(Side::CT),
                    alive: Some(true),
                    source: Source::Gsi,
                    observed_money_at_over: Some(3500),
                    observed_money_next: Some(7000),
                    round_kills: Some(1),
                    is_defuser: Some(true),
                    ..Default::default()
                },
                PlayerRoundLedgerInput {
                    steam_id: Some("t1".to_string()),
                    name: Some("bob".to_string()),
                    side: Some(Side::T),
                    alive: Some(false),
                    source: Source::Gsi,
                    observed_money_at_over: Some(1000),
                    observed_money_next: Some(4000),
                    round_kills: None,
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let entry = build_ledger_entry(&rules(), &round);
        assert_eq!(entry.round, 5);
        assert_eq!(entry.reason.value.as_deref(), Some("bomb_defused"));
        assert_eq!(entry.players.len(), 2);
        let local = &entry.players[0];
        // CT objective win 3500 + defuser 300 + 1 estimated kill 300 = 4100.
        assert_eq!(local.estimated_income.value, Some(4100));
        assert_eq!(local.observed_money_delta.value, Some(3500));
        assert!(local.income_lines.iter().any(|l| l.code == "win.defuser"));
        assert!(entry.reconciliation.is_some());
        let t = &entry.players[1];
        // T loss: loss bonus 2400 + t_defused 600 = 3000 (dead gets bonus).
        assert_eq!(t.estimated_income.value, Some(3000));
        assert!(t.income_lines.iter().any(|l| l.code == "loss.t_defused"));
    }

    #[test]
    fn timeout_zero_and_unknowns_are_honest() {
        let round = RoundLedgerInput {
            round: 8,
            winner: Some(Side::CT),
            reason: Some(RoundEndReason::TimeRanOut),
            planted: Some(false),
            defused: Some(false),
            players: vec![PlayerRoundLedgerInput {
                steam_id: Some("local".to_string()),
                side: Some(Side::T),
                alive: Some(true),
                source: Source::Gsi,
                ..Default::default()
            }],
            ..Default::default()
        };
        let entry = build_ledger_entry(&rules(), &round);
        let local = &entry.players[0];
        assert_eq!(local.estimated_income.value, Some(0));
        assert!(local
            .income_lines
            .iter()
            .any(|l| l.code == "loss.timeout_zero"));
        assert_eq!(local.estimated_income.source, Source::Inferred);
    }

    #[test]
    fn summary_and_local_projection() {
        let round = RoundLedgerInput {
            round: 1,
            winner: Some(Side::T),
            reason: Some(RoundEndReason::TKilled),
            planted: Some(false),
            defused: Some(false),
            ct_loss_paid: Some(1900),
            t_loss_paid: None,
            players: vec![PlayerRoundLedgerInput {
                steam_id: Some("local".to_string()),
                side: Some(Side::CT),
                alive: Some(false),
                source: Source::Gsi,
                observed_money_at_over: Some(800),
                observed_money_next: Some(2700),
                ..Default::default()
            }],
            ..Default::default()
        };
        let entry = build_ledger_entry(&rules(), &round);
        let summary = summarize_ledger(&[entry]);
        assert_eq!(summary.rounds_recorded.value, Some(1));
        assert_eq!(summary.losses.value, Some(1));
        assert_eq!(summary.total_estimated_income.value, Some(1900));
        assert_eq!(summary.total_observed_money_delta.value, Some(1900));

        let projection = crate::economy::project_next_round(&crate::economy::ProjectionInput {
            current_round: Some(5),
            side: Tracked::gsi(Side::CT),
            current_money: Tracked::gsi(3500),
            current_round_phase: Some("live".to_string()),
            current_winner: None,
            current_bomb_state: Some("none".to_string()),
            loss_tracker: crate::rules::LossBonusTracker::new(),
            round_context: crate::economy::RoundProjectionContext::default(),
        });
        let local =
            build_local_projection_summary(&Tracked::gsi(3500), &Tracked::gsi(5000), &projection);
        assert_eq!(local.saved_equipment_value.value, Some(5000));
        assert_eq!(local.purchasing_power.value, Some(8500));
        assert_eq!(local.next_round_money_if_win.value, Some(6750));
    }
}
