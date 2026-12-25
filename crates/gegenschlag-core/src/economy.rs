//! Pure next-round economy projection and basic ledger types.

use crate::provenance::{Confidence, Source, Tracked};
use crate::rules::{LossBonusTracker, RoundEndReason, RuleTable, Side};
use serde::{Deserialize, Serialize};

/// One line in a next-round projection branch.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionLine {
    /// Stable line code.
    pub code: String,
    /// Human-readable English label.
    pub label: String,
    /// Dollar amount with provenance.
    pub amount: Tracked<Option<i32>>,
    /// Line-specific assumptions (omitted when empty).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// One outcome branch (`win` or `loss`) of the next-round projection.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ProjectionBranch {
    /// `"win"` or `"loss"`.
    pub outcome: String,
    /// Local side.
    pub side: Tracked<Option<Side>>,
    /// Projected money at the next round start.
    pub total_money: Tracked<Option<i32>>,
    /// Income lines.
    pub lines: Vec<ProjectionLine>,
    /// Branch assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Next-round projection with win/loss branches and expected branch when known.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NextRoundProjection {
    /// Next round number (current + 1).
    pub round_number: Tracked<Option<u32>>,
    /// Whether the next round is a half start (1/13/25/28/...).
    pub is_half_start: Tracked<Option<bool>>,
    /// Half-start money if the next round is a half start (else known null).
    pub start_money: Tracked<Option<i32>>,
    /// Projection assuming local side wins the current round.
    pub if_win: ProjectionBranch,
    /// Projection assuming local side loses the current round.
    pub if_loss: ProjectionBranch,
    /// Selected branch when the current round is over and winner is known.
    pub expected: Tracked<Option<ProjectionBranch>>,
    /// Overall assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Observed/context details for the current round projection (all optional;
/// unavailable facts stay unknown instead of being invented).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RoundProjectionContext {
    /// Whether the bomb was planted in the current round.
    pub planted: Option<bool>,
    /// Whether the bomb was defused in the current round.
    pub defused: Option<bool>,
    /// Whether the local player was alive at round end.
    pub local_alive: Option<bool>,
    /// Local player `round_kills` observed in the current round.
    pub local_round_kills: Option<i32>,
    /// Unique T deaths observed in the current round (observer/manual).
    pub t_deaths: Option<u32>,
    /// Whether the local player defused the bomb (manual/observed).
    pub is_defuser: Option<bool>,
    /// Whether the local player planted the bomb (manual/observed).
    pub is_planter: Option<bool>,
    /// Round end reason if known/inferred.
    pub reason: Option<RoundEndReason>,
}

/// Input to [`project_next_round`].
#[derive(Clone, Debug, PartialEq)]
pub struct ProjectionInput {
    /// Current round number (1-based), if known.
    pub current_round: Option<u32>,
    /// Local player effective side.
    pub side: Tracked<Option<Side>>,
    /// Local player effective current money.
    pub current_money: Tracked<Option<i32>>,
    /// Current `round.phase` string, if known.
    pub current_round_phase: Option<String>,
    /// Current `round.win_team` as a side if known.
    pub current_winner: Option<Side>,
    /// Current `round.bomb` string (`""`/`none`/`planted`/`defused`/`exploded`).
    pub current_bomb_state: Option<String>,
    /// Loss-bonus tracker reflecting prior completed rounds.
    pub loss_tracker: LossBonusTracker,
    /// Observed current-round context (plant/defuse/kills/deaths).
    pub round_context: RoundProjectionContext,
}

fn next_round_assumption() -> String {
    "projection is a rules-based estimate; unknown kill awards/objective details are called out per line".to_string()
}

fn format_money_label(value: i32) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (index, ch) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    format!("{sign}${out}")
}

fn money_confidence_for_projection(input: &ProjectionInput) -> Confidence {
    match input.current_money.confidence {
        Confidence::High => Confidence::Medium,
        Confidence::Medium => Confidence::Low,
        _ => Confidence::Low,
    }
}

fn build_branch(
    outcome: &str,
    input: &ProjectionInput,
    rules: &RuleTable,
    lines: Vec<ProjectionLine>,
    branch_assumptions: Vec<String>,
) -> ProjectionBranch {
    let side = input.side.clone();
    let income_sum: Option<i32> = if lines.is_empty() {
        None
    } else if lines.iter().all(|l| l.amount.is_known()) {
        Some(lines.iter().filter_map(|l| l.amount.value).sum())
    } else {
        None
    };
    let total_money = match (input.current_money.value, income_sum) {
        (Some(money), Some(income)) => {
            let (capped, was_capped) = rules.apply_money_cap(money, income);
            let mut assumptions = vec![
                "uses current GSI/manual money + projected income; unknown kill awards excluded"
                    .to_string(),
            ];
            if input.current_money.source == Source::Manual {
                assumptions.push("current money comes from a manual override".to_string());
            }
            if was_capped {
                assumptions.push(format!(
                    "money cap {} applied",
                    format_money_label(rules.money_cap)
                ));
            }
            let mut tracked = Tracked::inferred(capped, money_confidence_for_projection(input));
            tracked.assumptions.extend(assumptions);
            tracked
        }
        _ => {
            let mut tracked = Tracked::<Option<i32>>::unknown();
            tracked.assumptions.push(
                "current money or projected income is unknown; total cannot be projected"
                    .to_string(),
            );
            tracked
        }
    };
    ProjectionBranch {
        outcome: outcome.to_string(),
        side,
        total_money,
        lines,
        assumptions: branch_assumptions,
    }
}

fn inferred_round_reason(input: &ProjectionInput) -> Option<RoundEndReason> {
    if let Some(reason) = input.round_context.reason {
        return Some(reason);
    }
    let bomb = input.current_bomb_state.as_deref();
    let inferred = RoundEndReason::infer(input.current_winner, bomb);
    if inferred != RoundEndReason::Unknown {
        return Some(inferred);
    }
    if input.current_winner.is_some() && input.current_round_phase.as_deref() == Some("over") {
        // A CT/T win with no bomb event is elimination or time expiry; both
        // pay the same $3,250 reward, so keep the reason explicitly generic.
        return Some(RoundEndReason::Unknown);
    }
    None
}

/// Compute the transparent next-round projection using default rules.
pub fn project_next_round(input: &ProjectionInput) -> NextRoundProjection {
    project_next_round_with_rules(input, &RuleTable::default())
}

/// Compute the transparent next-round projection using an explicit rule table.
pub fn project_next_round_with_rules(
    input: &ProjectionInput,
    rules: &RuleTable,
) -> NextRoundProjection {
    let next_round = input.current_round.map(|r| r.saturating_add(1));
    let round_number = match next_round {
        Some(r) => Tracked::from_option(Some(r), Source::Rules, Confidence::High),
        None => Tracked::<Option<u32>>::unknown().with_assumption("current round number unknown"),
    };
    let is_half_start_tracked = match next_round {
        Some(r) => Tracked::from_option(
            Some(rules.is_half_start(r)),
            Source::Rules,
            Confidence::High,
        ),
        None => Tracked::<Option<bool>>::unknown(),
    };
    let start_money = match next_round {
        Some(r) => Tracked::from_option(
            rules.start_money_for_round(r),
            Source::Rules,
            Confidence::High,
        ),
        None => Tracked::<Option<i32>>::unknown(),
    };

    let mut overall_assumptions = vec![next_round_assumption()];
    let side_known = input.side.value;

    // Half start: everyone resets to fixed start money/loadout regardless of outcome.
    if let Some(next) = next_round {
        if let Some(amount) = rules.start_money_for_round(next) {
            let make_branch = |outcome: &str| {
                let line = ProjectionLine {
                    code: "start.money".to_string(),
                    label: "Half-start money".to_string(),
                    amount: Tracked::rules(amount),
                    assumptions: vec!["half start resets money and loadout".to_string()],
                };
                ProjectionBranch {
                    outcome: outcome.to_string(),
                    side: input.side.clone(),
                    total_money: Tracked::rules(amount)
                        .with_assumption("half start resets money to fixed start amount"),
                    lines: vec![line],
                    assumptions: vec![
                        "round outcome does not affect half-start money".to_string(),
                        "half start resets money and loadout".to_string(),
                    ],
                }
            };
            let if_win = make_branch("win");
            let if_loss = make_branch("loss");
            let expected = match (input.current_round_phase.as_deref(), input.current_winner) {
                (Some(phase), Some(_)) if phase.eq_ignore_ascii_case("over") => {
                    Tracked::of(if_win.clone(), Source::Rules, Confidence::Medium)
                        .with_assumption("half start makes win/loss branch identical")
                }
                _ => Tracked::<Option<ProjectionBranch>>::unknown()
                    .with_assumption("no round outcome observed yet"),
            };
            return NextRoundProjection {
                round_number,
                is_half_start: is_half_start_tracked,
                start_money,
                if_win,
                if_loss,
                expected,
                assumptions: overall_assumptions,
            };
        }
    }

    let context = &input.round_context;
    let inferred_reason = inferred_round_reason(input);
    let objective = matches!(
        inferred_reason,
        Some(RoundEndReason::BombExploded | RoundEndReason::BombDefused)
    );
    let win_amount = if objective {
        rules.win_reward_objective
    } else {
        rules.win_reward_elimination
    };
    let mut win_lines = vec![ProjectionLine {
        code: "win.round".to_string(),
        label: if objective {
            "Round win (bomb objective)".to_string()
        } else {
            "Round win (elimination/time)".to_string()
        },
        amount: Tracked::rules(win_amount),
        assumptions: vec![if objective {
            "objective win reward inferred from observed bomb state/win reason".to_string()
        } else {
            "assumes elimination/time win; objective (bomb detonated/defused) win pays $3,500"
                .to_string()
        }],
    }];
    let mut win_assumptions = Vec::new();
    if side_known == Some(Side::CT) {
        if context.is_defuser == Some(true) {
            win_lines.push(ProjectionLine {
                code: "win.defuser".to_string(),
                label: "Defuser bonus".to_string(),
                amount: Tracked::rules(rules.defuser_bonus),
                assumptions: vec!["local player defuser identity provided/observed".to_string()],
            });
        } else {
            win_assumptions.push(
                "defuser +$300 bonus not projected unless defuser identity is known".to_string(),
            );
        }
    }
    if context.is_planter == Some(true) {
        win_lines.push(ProjectionLine {
            code: "plant.bonus".to_string(),
            label: "Bomb plant bonus".to_string(),
            amount: Tracked::rules(rules.planter_bonus),
            assumptions: vec!["local player planter identity provided/observed".to_string()],
        });
    }
    if let Some(t_deaths) = context.t_deaths {
        if side_known == Some(Side::CT) && t_deaths > 0 {
            win_lines.push(ProjectionLine {
                code: "ct.team_kill_bonus".to_string(),
                label: "CT teamkill-participation bonus".to_string(),
                amount: Tracked::rules(rules.ct_team_kill_bonus_per_death * t_deaths as i32),
                assumptions: vec![format!("{t_deaths} T death(s) observed in round")],
            });
        }
    } else if side_known == Some(Side::CT) {
        win_assumptions
            .push("CT $50/T-death bonus not projected: T deaths not observable".to_string());
    }
    if let Some(kills) = context.local_round_kills {
        if kills > 0 {
            win_lines.push(ProjectionLine {
                code: "kill.awards".to_string(),
                label: "Kill awards (estimated)".to_string(),
                amount: Tracked::inferred(300 * kills, Confidence::Low).with_assumption(
                    "assumes $300/kill average; weapon-specific awards not observable from GSI",
                ),
                assumptions: vec![format!("{kills} round kill(s) observed for local player")],
            });
        }
    } else {
        win_assumptions
            .push("kill awards not observable from live GSI default sections".to_string());
    }
    win_assumptions.push("assumes local side wins the current round".to_string());
    let if_win = build_branch("win", input, rules, win_lines, win_assumptions);

    let loss_line = match (side_known, input.current_round) {
        (Some(side), Some(round)) => {
            let timeout_zero = side == Side::T
                && inferred_reason == Some(RoundEndReason::TimeRanOut)
                && context.planted == Some(false)
                && context.local_alive == Some(true);
            let paid = input
                .loss_tracker
                .preview_loss_paid_with(rules, side, round);
            let half_start = rules.is_half_start(round);
            let has_history = input.loss_tracker.has_history();
            let (confidence, assumptions) = if timeout_zero {
                (
                    Confidence::Medium,
                    vec!["T alive timeout with no plant gives $0 round-end income".to_string()],
                )
            } else if half_start {
                (
                    Confidence::High,
                    vec!["first loss of half pays $1,900 override".to_string()],
                )
            } else if has_history {
                (
                    Confidence::Medium,
                    vec!["derived from observed completed-round loss-bonus tracker".to_string()],
                )
            } else {
                (
                    Confidence::Low,
                    vec![
                        "no completed-round history observed; uses reset-state loss-bonus fallback"
                            .to_string(),
                    ],
                )
            };
            let amount = if timeout_zero { 0 } else { paid };
            let mut tracked = Tracked::of(amount, Source::Inferred, confidence);
            tracked.assumptions.extend(assumptions);
            let mut line_assumptions = Vec::new();
            if context.planted.is_none() {
                line_assumptions.push(
                    "plant/defuse context not observable from live GSI default sections"
                        .to_string(),
                );
            }
            if !has_history && !half_start && !timeout_zero {
                line_assumptions.push(
                    "loss state derived from GSI/observed history may be incomplete".to_string(),
                );
            }
            ProjectionLine {
                code: if timeout_zero {
                    "loss.timeout_zero".to_string()
                } else {
                    "loss.bonus".to_string()
                },
                label: if timeout_zero {
                    "Alive T timeout with no plant ($0 round-end income)".to_string()
                } else {
                    "Loss bonus".to_string()
                },
                amount: tracked,
                assumptions: line_assumptions,
            }
        }
        _ => {
            let mut amount = Tracked::<Option<i32>>::unknown();
            amount.assumptions.push(
                "local side or round number unknown; loss bonus cannot be projected".to_string(),
            );
            ProjectionLine {
                code: "loss.bonus".to_string(),
                label: "Loss bonus".to_string(),
                amount,
                assumptions: vec!["assumes loss".to_string()],
            }
        }
    };
    let mut loss_lines = vec![loss_line];
    let mut loss_assumptions = vec!["assumes local side loses the current round".to_string()];
    if side_known == Some(Side::T) && context.planted == Some(true) && context.defused == Some(true)
    {
        loss_lines.push(ProjectionLine {
            code: "loss.t_defused".to_string(),
            label: "T planted, defused bonus".to_string(),
            amount: Tracked::rules(rules.t_defused_bonus),
            assumptions: vec!["observed T planted and CT defused".to_string()],
        });
    } else {
        loss_assumptions.push(
            "T planted+defused +$600 and CT $50/T-death bonus not projected unless observed"
                .to_string(),
        );
    }
    if let Some(t_deaths) = context.t_deaths {
        if side_known == Some(Side::CT) && t_deaths > 0 {
            loss_lines.push(ProjectionLine {
                code: "ct.team_kill_bonus".to_string(),
                label: "CT teamkill-participation bonus".to_string(),
                amount: Tracked::rules(rules.ct_team_kill_bonus_per_death * t_deaths as i32),
                assumptions: vec![format!("{t_deaths} T death(s) observed in round")],
            });
        }
    } else if side_known == Some(Side::CT) {
        loss_assumptions
            .push("CT $50/T-death bonus not projected: T deaths not observable".to_string());
    }
    if let Some(kills) = context.local_round_kills {
        if kills > 0 {
            loss_lines.push(ProjectionLine {
                code: "kill.awards".to_string(),
                label: "Kill awards (estimated)".to_string(),
                amount: Tracked::inferred(300 * kills, Confidence::Low).with_assumption(
                    "assumes $300/kill average; weapon-specific awards not observable from GSI",
                ),
                assumptions: vec![format!("{kills} round kill(s) observed for local player")],
            });
        }
    }
    if let Some(true) = context.is_planter {
        loss_lines.push(ProjectionLine {
            code: "plant.bonus".to_string(),
            label: "Bomb plant bonus".to_string(),
            amount: Tracked::rules(rules.planter_bonus),
            assumptions: vec!["local player planter identity provided/observed".to_string()],
        });
    }
    let if_loss = build_branch("loss", input, rules, loss_lines, loss_assumptions);

    if side_known.is_none() {
        overall_assumptions.push("local side unknown; branches are incomplete".to_string());
    }
    if input.current_bomb_state.is_some() {
        overall_assumptions.push(
            "round.bomb may be absent for live players with default GSI sections".to_string(),
        );
    }

    let expected = match (
        input.current_round_phase.as_deref(),
        input.current_winner,
        side_known,
    ) {
        (Some(phase), Some(winner), Some(side)) if phase.eq_ignore_ascii_case("over") => {
            let branch = if winner == side {
                if_win.clone()
            } else {
                if_loss.clone()
            };
            Tracked::of(branch, Source::Rules, Confidence::Medium)
                .with_assumption("current round outcome observed via round.phase=over/win_team")
        }
        _ => Tracked::<Option<ProjectionBranch>>::unknown()
            .with_assumption("no round outcome observed yet"),
    };

    NextRoundProjection {
        round_number,
        is_half_start: is_half_start_tracked,
        start_money,
        if_win,
        if_loss,
        expected,
        assumptions: overall_assumptions,
    }
}

/// One line of a player's historical round ledger.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerIncomeLine {
    /// Stable line code.
    pub code: String,
    /// Human-readable label.
    pub label: String,
    /// Dollar amount with provenance/unknown.
    pub amount: Tracked<Option<i32>>,
    /// Transparent line assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Reconciliation between rules-estimated income and observed money delta.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IncomeReconciliation {
    /// Rules-estimated income.
    pub expected_income: Tracked<Option<i32>>,
    /// Observed next-round money delta.
    pub observed_delta: Tracked<Option<i32>>,
    /// `observed - expected`.
    pub difference: Tracked<Option<i32>>,
    /// Human-readable note.
    pub note: String,
}

/// Per-player historical round ledger entry.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRoundLedger {
    /// SteamID if known.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Tracked<Option<String>>,
    /// Player side.
    pub side: Tracked<Option<Side>>,
    /// Whether alive at round end.
    pub alive: Tracked<Option<bool>>,
    /// Primary provenance source for this entry.
    pub source: Source,
    /// Whether player's side won.
    pub won: Tracked<Option<bool>>,
    /// Observed round kills if available.
    pub round_kills: Tracked<Option<i32>>,
    /// Rules income lines.
    pub income_lines: Vec<PlayerIncomeLine>,
    /// Estimated total income (sum of known lines) if computable.
    pub estimated_income: Tracked<Option<i32>>,
    /// Observed money delta across the round if measured.
    pub observed_money_delta: Tracked<Option<i32>>,
    /// Estimated next-round money if money base known.
    pub estimated_next_money: Tracked<Option<i32>>,
    /// Optional reconciliation between estimate and observed delta.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation: Option<IncomeReconciliation>,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Local economy projection summary (saved value / purchasing power).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LocalProjectionSummary {
    /// Saved equipment value carried into next round (if known).
    pub saved_equipment_value: Tracked<Option<i32>>,
    /// Cash + saved equipment value purchasing power if both known.
    pub purchasing_power: Tracked<Option<i32>>,
    /// Next-round money if local side wins current round.
    pub next_round_money_if_win: Tracked<Option<i32>>,
    /// Next-round money if local side loses current round.
    pub next_round_money_if_loss: Tracked<Option<i32>>,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

/// Aggregate historical ledger summary.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LedgerSummary {
    /// Number of recorded rounds.
    pub rounds_recorded: Tracked<Option<u32>>,
    /// Local side wins in recorded history.
    pub wins: Tracked<Option<u32>>,
    /// Local side losses in recorded history.
    pub losses: Tracked<Option<u32>>,
    /// Sum of rules-estimated local income across recorded rounds.
    pub total_estimated_income: Tracked<Option<i32>>,
    /// Sum of observed local money deltas across recorded rounds.
    pub total_observed_money_delta: Tracked<Option<i32>>,
}

/// Per-round ledger/history entry (slice 2 extends the slice-1 shape additively).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct LedgerEntry {
    /// Round number.
    pub round: u32,
    /// Observed winner.
    pub winner: Tracked<Option<Side>>,
    /// Local player's side in that round.
    pub local_side: Tracked<Option<Side>>,
    /// Local outcome (`win`/`loss`) if known.
    pub local_outcome: Tracked<Option<String>>,
    /// Observed money delta across the round if measured between payloads.
    pub observed_money_delta: Tracked<Option<i32>>,
    /// Estimated/projected income (rules/inferred) where available.
    pub estimated_income: Tracked<Option<i32>>,
    /// Transparent notes/assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
    /// Inferred/observed round end reason label.
    #[serde(default)]
    pub reason: Tracked<Option<String>>,
    /// Whether the bomb was planted (observed/inferred/unknown).
    #[serde(default)]
    pub planted: Tracked<Option<bool>>,
    /// Whether the bomb was defused (observed/inferred/unknown).
    #[serde(default)]
    pub defused: Tracked<Option<bool>>,
    /// Bomb state label at round end.
    #[serde(default)]
    pub bomb_state: Tracked<Option<String>>,
    /// Local player income line breakdown.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub income_lines: Vec<PlayerIncomeLine>,
    /// Per-player ledgers (local first, then observed/manual teammates/enemies).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<PlayerRoundLedger>,
    /// Optional local income reconciliation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconciliation: Option<IncomeReconciliation>,
    /// Transparent assumptions for this round.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provenance::{Confidence, Source};

    fn base_input() -> ProjectionInput {
        ProjectionInput {
            current_round: Some(5),
            side: Tracked::gsi(Side::CT),
            current_money: Tracked::gsi(3500),
            current_round_phase: Some("live".to_string()),
            current_winner: None,
            current_bomb_state: Some("none".to_string()),
            loss_tracker: {
                let mut tracker = LossBonusTracker::new();
                for round in 1..=4 {
                    tracker.record_round(round, Side::CT);
                }
                tracker
            },
            round_context: RoundProjectionContext::default(),
        }
    }

    #[test]
    fn live_projection_branches_and_expected_unknown() {
        let input = base_input();
        let projection = project_next_round(&input);
        assert_eq!(projection.round_number.value, Some(6));
        assert_eq!(projection.is_half_start.value, Some(false));
        assert_eq!(projection.start_money.value, None);
        assert_eq!(projection.start_money.source, Source::Rules);
        assert_eq!(projection.if_win.total_money.value, Some(6750));
        assert_eq!(projection.if_win.lines[0].code, "win.round");
        assert_eq!(projection.if_win.lines[0].amount.value, Some(3250));
        // CT won rounds 1-4, never lost -> T last_paid 3400? Wait CT wins -> T lost all four:
        // round1 1900, round2 2400, round3 2900, round4 3400. CT loss preview:
        // CT last_paid None -> 1400.
        assert_eq!(projection.if_loss.lines[0].code, "loss.bonus");
        assert_eq!(projection.if_loss.lines[0].amount.value, Some(1400));
        assert_eq!(projection.if_loss.total_money.value, Some(4900));
        assert_eq!(projection.expected.value, None);
        assert_eq!(projection.expected.source, Source::Unknown);
    }

    #[test]
    fn half_start_projection_resets_money() {
        let mut input = base_input();
        input.current_round = Some(12);
        let projection = project_next_round(&input);
        assert_eq!(projection.round_number.value, Some(13));
        assert_eq!(projection.is_half_start.value, Some(true));
        assert_eq!(projection.start_money.value, Some(800));
        assert_eq!(projection.if_win.total_money.value, Some(800));
        assert_eq!(projection.if_loss.total_money.value, Some(800));
        assert_eq!(projection.start_money.source, Source::Rules);
    }

    #[test]
    fn overtime_half_start_uses_12500() {
        let mut input = base_input();
        input.current_round = Some(25); // next 26 not half start
        assert_eq!(project_next_round(&input).start_money.value, None);
        input.current_round = Some(27); // next 28 half start OT
        let projection = project_next_round(&input);
        assert_eq!(projection.start_money.value, Some(12_500));
        assert_eq!(projection.if_win.total_money.value, Some(12_500));
    }

    #[test]
    fn expected_branch_selected_when_round_over() {
        let mut input = base_input();
        input.current_round_phase = Some("over".to_string());
        input.current_winner = Some(Side::CT);
        let projection = project_next_round(&input);
        let expected = projection.expected.value.unwrap();
        assert_eq!(expected.outcome, "win");
        assert_eq!(projection.expected.source, Source::Rules);
        input.current_winner = Some(Side::T);
        let projection = project_next_round(&input);
        assert_eq!(projection.expected.value.unwrap().outcome, "loss");
    }

    #[test]
    fn manual_money_updates_projection_source_and_cap() {
        let mut input = base_input();
        input.current_money = Tracked::manual(15000);
        let projection = project_next_round(&input);
        assert_eq!(projection.if_win.total_money.value, Some(16000));
        assert!(projection
            .if_win
            .total_money
            .assumptions
            .iter()
            .any(|a| a.contains("$16,000")));
        assert_eq!(projection.if_win.total_money.confidence, Confidence::Medium);
    }
}
