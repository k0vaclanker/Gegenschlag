//! Transparent buy/drop suggestions and enemy-team estimates with provenance.
//!
//! Heuristics are intentionally conservative and explicit in slice 1:
//! affordability is not intent; enemy economy is usually unknown and manual
//! inputs feed calculations as marked manual/inferred values.

use crate::loadout::remaining_cost;
use crate::loadout::{classify_individual, classify_team, BuyTag};
use crate::overrides::{normalize_buy_tag_string, EnemyTeamOverride};
use crate::provenance::{Confidence, Source, Tracked};
use crate::rules::Side;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Inputs displayed alongside a suggestion.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionInputs {
    /// Enemy buy tag used as context (manual/inferred/unknown).
    pub enemy_buy_tag: Tracked<Option<String>>,
}

/// A transparent suggestion card payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// Stable id (e.g. `team-buy`, `team-drop`).
    pub id: String,
    /// `buy` or `drop`.
    pub kind: String,
    /// `team` or `local` (and later `enemy`).
    pub target: String,
    /// Human-readable English title.
    pub title: String,
    /// Recommendation value with provenance.
    pub recommendation: Tracked<Option<String>>,
    /// Explanation text.
    pub rationale: String,
    /// Assumptions used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Typed inputs feeding the suggestion.
    pub inputs: SuggestionInputs,
}

/// Enemy-team economy estimate (derived from manual overrides when present).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyEstimates {
    /// Estimated enemy buy tag.
    pub buy_tag: Tracked<Option<String>>,
    /// Estimated enemy average money.
    pub average_money: Tracked<Option<i32>>,
    /// Estimated enemy equipment value.
    pub equipment_value: Tracked<Option<i32>>,
    /// Assumptions/explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Snapshot areas that consume this estimate (marked inferred/manual inputs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds_into: Vec<String>,
}

/// Inputs for a local/team buy suggestion.
#[derive(Clone, Debug)]
pub struct BuySuggestionInput {
    /// Local player side.
    pub side: Option<Side>,
    /// Effective local money with provenance.
    pub money: Tracked<Option<i32>>,
    /// Owned items canonicalized.
    pub owned: BTreeSet<String>,
    /// Effective enemy buy-tag estimate.
    pub enemy_buy_tag: Tracked<Option<String>>,
    /// Number of known team players (local + observed + manual teammates).
    pub teammate_known: usize,
}

/// Build an enemy-team estimate from manual overrides (or explicit unknown).
pub fn estimate_enemy(
    manual: Option<&EnemyTeamOverride>,
    override_assumptions: &[String],
) -> EnemyEstimates {
    let mut assumptions = override_assumptions.to_vec();
    let feeds_into = vec!["suggestions".to_string(), "projection".to_string()];
    let Some(manual) = manual else {
        assumptions.push(
            "live GSI does not expose enemy economy; add a manual estimate to feed calculations"
                .to_string(),
        );
        return EnemyEstimates {
            buy_tag: Tracked::unknown(),
            average_money: Tracked::unknown(),
            equipment_value: Tracked::unknown(),
            assumptions,
            feeds_into,
        };
    };

    assumptions.push(
        "enemy estimate comes from manual input and is fed into suggestions/projection as an inferred input; direct GSI facts are never overwritten"
            .to_string(),
    );

    let players = manual.players.as_ref();
    let avg_from_players = |pick: fn(&crate::overrides::PlayerOverride) -> Option<i32>| {
        let values: Vec<i32> = players?.values().filter_map(pick).collect();
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum::<i32>() / values.len() as i32)
        }
    };

    let average_money = match manual.average_money() {
        Some(value) => {
            Tracked::manual(value).with_assumption("manual enemy average money estimate")
        }
        None => match avg_from_players(|p| p.money) {
            Some(value) => Tracked::inferred(value, Confidence::Low)
                .with_assumption("computed from manual enemy player money entries"),
            None => Tracked::unknown(),
        },
    };

    let equipment_value = match manual.equipment_value() {
        Some(value) => {
            Tracked::manual(value).with_assumption("manual enemy equipment value estimate")
        }
        None => match avg_from_players(|p| p.equipment_value) {
            Some(value) => Tracked::inferred(value, Confidence::Low)
                .with_assumption("computed from manual enemy equipment value entries"),
            None => Tracked::unknown(),
        },
    };

    let manual_tag = normalize_buy_tag_string(manual.buy_tag());
    let buy_tag = match manual_tag {
        Some(tag) => Tracked::manual(tag).with_assumption("manual enemy buy tag estimate"),
        None => {
            let tags: Vec<BuyTag> = players
                .map(|map| {
                    map.values()
                        .filter_map(|p| p.buy_tag.as_deref())
                        .filter_map(BuyTag::parse)
                        .collect()
                })
                .unwrap_or_default();
            if !tags.is_empty() {
                let tag = classify_team(&tags);
                Tracked::inferred(tag.as_str().to_string(), Confidence::Low)
                    .with_assumption("derived from manual enemy player buy tags")
            } else {
                Tracked::unknown().with_assumption(
                    "enemy buy tag unknown; add a manual enemy buy tag estimate".to_string(),
                )
            }
        }
    };

    EnemyEstimates {
        buy_tag,
        average_money,
        equipment_value,
        assumptions,
        feeds_into,
    }
}

/// Build a local/team buy suggestion from known/estimated money and owned gear.
pub fn suggest_buy(input: &BuySuggestionInput) -> Suggestion {
    let mut assumptions = vec![
        "affordability heuristic uses versioned template prices; it does not predict buy intent"
            .to_string(),
        "observed loadout and affordability are separate; manual overrides can correct unknown inputs"
            .to_string(),
    ];
    if input.teammate_known < 5 {
        assumptions.push(format!(
            "only {} of 5 team players known; team suggestion uses known local player only",
            input.teammate_known
        ));
    }
    if input.money.source == Source::Manual {
        assumptions.push("local money comes from a manual override".to_string());
    }
    if !input.enemy_buy_tag.is_known() {
        assumptions
            .push("enemy economy unknown; add a manual enemy estimate to feed context".to_string());
    }

    let inputs = SuggestionInputs {
        enemy_buy_tag: input.enemy_buy_tag.clone(),
    };

    let (side, money) = match (input.side, input.money.value) {
        (Some(side), Some(money)) => (side, money),
        _ => {
            let mut recommendation = Tracked::<Option<String>>::unknown();
            recommendation
                .assumptions
                .push("local side/money unknown; waiting for GSI or manual input".to_string());
            return Suggestion {
                id: "team-buy".to_string(),
                kind: "buy".to_string(),
                target: "team".to_string(),
                title: "Team buy guidance".to_string(),
                recommendation,
                rationale: "Local side or money is unknown; cannot classify buy affordability yet."
                    .to_string(),
                assumptions,
                inputs,
            };
        }
    };

    let tag = classify_individual(side, money, &input.owned);
    let remaining_full = remaining_cost(side, crate::loadout::TemplateTier::Full, &input.owned);
    let recommendation_value = match tag {
        BuyTag::Full => "full_buy",
        BuyTag::Half => "half_buy",
        BuyTag::Force => "force_buy",
        BuyTag::Eco | BuyTag::Unknown => "eco_save",
    };
    let confidence = match input.money.source {
        Source::Gsi | Source::Manual => Confidence::Medium,
        Source::Rules | Source::Inferred => Confidence::Low,
        _ => Confidence::Low,
    };
    let mut recommendation = Tracked::inferred(recommendation_value.to_string(), confidence);
    recommendation.assumptions.push(format!(
        "classify_individual() affordability tag={}; remaining full-buy template cost=${}",
        tag.as_str(),
        remaining_full
    ));
    let enemy_note = match input.enemy_buy_tag.value.as_deref() {
        Some(tag) => format!(" Enemy buy tag estimate: {tag}."),
        None => " Enemy economy is unknown.".to_string(),
    };
    let rationale = format!(
        "Local player money ${money} supports a {} suggestion based on remaining-cost templates.{}",
        recommendation_value.replace('_', " "),
        enemy_note
    );

    Suggestion {
        id: "team-buy".to_string(),
        kind: "buy".to_string(),
        target: "team".to_string(),
        title: "Team buy guidance".to_string(),
        recommendation,
        rationale,
        assumptions,
        inputs,
    }
}

/// Placeholder drop suggestion (slice 1 has no teammate economy unless manual;
/// deeper donor/recipient logic lands in slice 2).
pub fn suggest_drop_placeholder(
    local_money: Option<i32>,
    teammate_known: usize,
    enemy_buy_tag: Tracked<Option<String>>,
) -> Suggestion {
    let mut assumptions = vec![
        "drop suggestions require teammate economy data (manual teammate overrides now, vision later)"
            .to_string(),
    ];
    if teammate_known <= 1 {
        assumptions.push("no known teammate recipients in slice 1".to_string());
    }
    let mut recommendation = Tracked::<Option<String>>::unknown();
    recommendation
        .assumptions
        .push("no teammate donor/recipient pairing available".to_string());
    Suggestion {
        id: "team-drop".to_string(),
        kind: "drop".to_string(),
        target: "team".to_string(),
        title: "Team drop guidance".to_string(),
        recommendation,
        rationale: match local_money {
            Some(money) => format!(
                "Local player has ${money}; teammate economy is not observed by default live GSI, so no drop is suggested yet."
            ),
            None => "Local player money and teammate economy are unknown; no drop is suggested yet."
                .to_string(),
        },
        assumptions,
        inputs: SuggestionInputs { enemy_buy_tag },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overrides::{EnemyTeamOverride, TeamAggregateOverride};
    use crate::provenance::Source;

    #[test]
    fn enemy_estimate_unknown_by_default() {
        let estimates = estimate_enemy(None, &[]);
        assert_eq!(estimates.buy_tag.value, None);
        assert_eq!(estimates.buy_tag.source, Source::Unknown);
        assert_eq!(estimates.average_money.value, None);
        assert!(estimates.feeds_into.contains(&"suggestions".to_string()));
        assert!(estimates.assumptions.iter().any(|a| a.contains("manual")));
    }

    #[test]
    fn enemy_estimate_from_manual_inputs_is_marked_manual() {
        let manual = EnemyTeamOverride {
            aggregate: TeamAggregateOverride {
                average_money: Some(4500),
                equipment_value: Some(5100),
                buy_tag: Some("full".to_string()),
                ..Default::default()
            },
            players: None,
        };
        let estimates = estimate_enemy(Some(&manual), &["guessed".to_string()]);
        assert_eq!(estimates.average_money.value, Some(4500));
        assert_eq!(estimates.average_money.source, Source::Manual);
        assert_eq!(estimates.buy_tag.value.as_deref(), Some("full"));
        assert!(estimates.assumptions.contains(&"guessed".to_string()));
    }

    #[test]
    fn enemy_estimate_derives_averages_from_manual_players() {
        use crate::overrides::PlayerOverride;
        let mut players = std::collections::BTreeMap::new();
        let p1 = PlayerOverride {
            money: Some(4000),
            buy_tag: Some("full".to_string()),
            ..Default::default()
        };
        let p2 = PlayerOverride {
            money: Some(5000),
            buy_tag: Some("full".to_string()),
            ..Default::default()
        };
        let p3 = PlayerOverride {
            buy_tag: Some("full".to_string()),
            ..Default::default()
        };
        let p4 = PlayerOverride {
            buy_tag: Some("full".to_string()),
            ..Default::default()
        };
        players.insert("a".into(), p1);
        players.insert("b".into(), p2);
        players.insert("c".into(), p3);
        players.insert("d".into(), p4);
        let manual = EnemyTeamOverride {
            aggregate: TeamAggregateOverride::default(),
            players: Some(players),
        };
        let estimates = estimate_enemy(Some(&manual), &[]);
        assert_eq!(estimates.average_money.value, Some(4500));
        assert_eq!(estimates.average_money.source, Source::Inferred);
        assert_eq!(estimates.buy_tag.value.as_deref(), Some("full"));
        assert_eq!(estimates.buy_tag.source, Source::Inferred);
    }

    #[test]
    fn buy_suggestion_uses_affordability_and_enemy_context() {
        let owned = BTreeSet::new();
        let input = BuySuggestionInput {
            side: Some(Side::T),
            money: Tracked::gsi(4500),
            owned,
            enemy_buy_tag: Tracked::manual("full".to_string()),
            teammate_known: 1,
        };
        let suggestion = suggest_buy(&input);
        assert_eq!(suggestion.kind, "buy");
        assert_eq!(suggestion.recommendation.value.as_deref(), Some("full_buy"));
        assert_eq!(suggestion.recommendation.source, Source::Inferred);
        assert_eq!(suggestion.recommendation.confidence, Confidence::Medium);
        assert_eq!(
            suggestion.inputs.enemy_buy_tag.value.as_deref(),
            Some("full")
        );
        assert!(suggestion
            .rationale
            .contains("Enemy buy tag estimate: full"));
        assert!(suggestion
            .assumptions
            .iter()
            .any(|a| a.contains("team players known")));
    }

    #[test]
    fn buy_suggestion_unknown_when_money_missing() {
        let input = BuySuggestionInput {
            side: Some(Side::CT),
            money: Tracked::unknown(),
            owned: BTreeSet::new(),
            enemy_buy_tag: Tracked::unknown(),
            teammate_known: 1,
        };
        let suggestion = suggest_buy(&input);
        assert_eq!(suggestion.recommendation.value, None);
        assert_eq!(suggestion.recommendation.source, Source::Unknown);
    }

    #[test]
    fn drop_placeholder_is_honest_unknown() {
        let suggestion = suggest_drop_placeholder(Some(4000), 1, Tracked::unknown());
        assert_eq!(suggestion.kind, "drop");
        assert_eq!(suggestion.recommendation.value, None);
        assert_eq!(suggestion.recommendation.source, Source::Unknown);
    }
}
