//! Pure next-round economy projection and basic ledger types.

use crate::provenance::{Confidence, Source, Tracked};
use crate::rules::{
    is_half_start, start_money_for_round, LossBonusTracker, Side, MONEY_CAP, WIN_REWARD_ELIMINATION,
};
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
}

fn next_round_assumption() -> String {
    "projection is a rules-based estimate; unknown kill awards/objective details are called out per line".to_string()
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
    income_line: Option<ProjectionLine>,
    branch_assumptions: Vec<String>,
) -> ProjectionBranch {
    let side = input.side.clone();
    let mut lines = Vec::new();
    if let Some(line) = income_line {
        lines.push(line);
    }
    let income_sum: Option<i32> = if lines.is_empty() {
        None
    } else if lines.iter().all(|l| l.amount.is_known()) {
        Some(lines.iter().filter_map(|l| l.amount.value).sum())
    } else {
        None
    };
    let total_money = match (input.current_money.value, income_sum) {
        (Some(money), Some(income)) => {
            let uncapped = money + income;
            let capped = uncapped.min(MONEY_CAP);
            let mut assumptions = vec![
                "uses current GSI/manual money + projected income; unknown kill awards excluded"
                    .to_string(),
            ];
            if input.current_money.source == Source::Manual {
                assumptions.push("current money comes from a manual override".to_string());
            }
            if uncapped > MONEY_CAP {
                assumptions.push("money cap $16,000 applied".to_string());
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

/// Compute the transparent next-round projection from current live state.
pub fn project_next_round(input: &ProjectionInput) -> NextRoundProjection {
    let next_round = input.current_round.map(|r| r.saturating_add(1));
    let round_number = match next_round {
        Some(r) => Tracked::from_option(Some(r), Source::Rules, Confidence::High),
        None => Tracked::<Option<u32>>::unknown().with_assumption("current round number unknown"),
    };
    let is_half_start_tracked = match next_round {
        Some(r) => Tracked::from_option(Some(is_half_start(r)), Source::Rules, Confidence::High),
        None => Tracked::<Option<bool>>::unknown(),
    };
    let start_money = match next_round {
        Some(r) => Tracked::from_option(start_money_for_round(r), Source::Rules, Confidence::High),
        None => Tracked::<Option<i32>>::unknown(),
    };

    let mut overall_assumptions = vec![next_round_assumption()];
    let side_known = input.side.value;

    // Half start: everyone resets to fixed start money/loadout regardless of outcome.
    if let Some(next) = next_round {
        if let Some(amount) = start_money_for_round(next) {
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

    let win_line = ProjectionLine {
        code: "win.round".to_string(),
        label: "Round win (elimination/time)".to_string(),
        amount: Tracked::rules(WIN_REWARD_ELIMINATION),
        assumptions: vec![
            "assumes elimination/time win; objective (bomb detonated/defused) win pays $3,500"
                .to_string(),
        ],
    };
    let mut win_assumptions =
        vec!["kill awards/plant/defuse not observable from live GSI in slice 1".to_string()];
    if side_known == Some(Side::CT) {
        win_assumptions
            .push("defuser +$300 bonus not projected unless defuser identity is known".to_string());
    }
    let if_win = build_branch("win", input, Some(win_line), win_assumptions);

    let loss_line = match (side_known, input.current_round) {
        (Some(side), Some(round)) => {
            let paid = input.loss_tracker.preview_loss_paid(side, round);
            let half_start = is_half_start(round);
            let has_history = input.loss_tracker.has_history();
            let (confidence, assumptions) = if half_start {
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
            let mut amount = Tracked::of(paid, Source::Inferred, confidence);
            amount.assumptions.extend(assumptions);
            let mut line_assumptions =
                vec!["T planted+defused +$600 and CT $50/T-death bonus not projected".to_string()];
            if !has_history && !half_start {
                line_assumptions.push(
                    "loss state derived from GSI/observed history is incomplete in slice 1"
                        .to_string(),
                );
            }
            ProjectionLine {
                code: "loss.bonus".to_string(),
                label: "Loss bonus".to_string(),
                amount,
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
    let loss_assumptions = vec![
        "assumes loss with no observed plant/defuse context; CT team bonus not projected"
            .to_string(),
    ];
    let if_loss = build_branch("loss", input, Some(loss_line), loss_assumptions);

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

/// Basic observed ledger entry shape used in slice 1 snapshots.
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
