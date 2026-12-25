//! Transparent buy/force/drop suggestions and enemy-team estimates with
//! provenance, calibrated priors and manual-override feedback.
//!
//! Heuristics are intentionally explicit: affordability is not intent; enemy
//! economy is usually unknown and manual/prior inputs never overwrite direct
//! GSI facts.

use crate::calibration::{CalibrationProfile, EconomyModel};
use crate::loadout::{
    classify_individual_with_prices, classify_team, remaining_cost_with_prices, weapon_class,
    BuyTag, TemplateTier, WeaponClass,
};
use crate::overrides::{normalize_buy_tag_string, EnemyTeamOverride, PlayerOverride};
use crate::provenance::{Confidence, Source, Tracked};
use crate::rules::{PriceTable, RuleTable, Side};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Inputs displayed alongside a suggestion.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SuggestionInputs {
    /// Enemy buy tag used as context (manual/inferred/unknown legacy field).
    pub enemy_buy_tag: Tracked<Option<String>>,
    /// Enemy prior buy tag (inferred from calibration/round context).
    pub enemy_prior_buy_tag: Tracked<Option<String>>,
    /// Current round number if known.
    pub round: Tracked<Option<u32>>,
    /// Local side consecutive loss streak if known.
    pub loss_streak: Tracked<Option<u32>>,
    /// Team buy tag from known/manual entries.
    pub team_buy_tag: Tracked<Option<String>>,
    /// Team affordability tag (capability, not intent).
    pub team_affordability_tag: Tracked<Option<String>>,
    /// Team actual observed loadout tag.
    pub team_actual_tag: Tracked<Option<String>>,
    /// Known team player count.
    pub team_players_known: Tracked<Option<u32>>,
}

/// A transparent suggestion card payload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// Stable id (e.g. `team-buy`, `team-force`, `team-drop`).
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
    /// Optional drop donor identifier/label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub donor: Option<String>,
    /// Optional drop recipient identifier/label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipient: Option<String>,
    /// Optional safety buffer used for donor surplus.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub safety_buffer: Option<Tracked<Option<i32>>>,
    /// Weapon priority order/context for drops/force advice.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub weapon_priority: Vec<String>,
    /// Local/team side context.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<Tracked<Option<Side>>>,
    /// Short context facts (round/loss streak/bucket).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<String>,
}

/// Range estimate for enemy economy prior.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyPriorRange {
    /// Lower bound (inclusive).
    pub min: Tracked<Option<i32>>,
    /// Upper bound (inclusive).
    pub max: Tracked<Option<i32>>,
}

/// Enemy buy-tag probabilities from calibrated priors/manual context.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyBuyProbabilities {
    /// Probability of full buy.
    pub full: Tracked<Option<f64>>,
    /// Probability of half buy.
    pub half: Tracked<Option<f64>>,
    /// Probability of force buy.
    pub force: Tracked<Option<f64>>,
    /// Probability of eco/save.
    pub eco: Tracked<Option<f64>>,
}

impl Default for EnemyBuyProbabilities {
    fn default() -> Self {
        Self {
            full: Tracked::unknown(),
            half: Tracked::unknown(),
            force: Tracked::unknown(),
            eco: Tracked::unknown(),
        }
    }
}

/// Transparent enemy priors (always marked inferred/manual with low confidence
/// unless sourced from manual inputs).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyPriorEstimates {
    /// Prior buy tag.
    pub buy_tag: Tracked<Option<String>>,
    /// Prior average money.
    pub average_money: Tracked<Option<i32>>,
    /// Prior equipment value.
    pub equipment_value: Tracked<Option<i32>>,
    /// Prior money range.
    pub money_range: EnemyPriorRange,
    /// Prior equipment range.
    pub equipment_range: EnemyPriorRange,
    /// Prior buy-tag probabilities.
    pub buy_probabilities: EnemyBuyProbabilities,
    /// Context labels (bucket/round/manual).
    pub context: Vec<String>,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Calibration version used.
    pub model_version: String,
}

impl Default for EnemyPriorEstimates {
    fn default() -> Self {
        Self {
            buy_tag: Tracked::unknown(),
            average_money: Tracked::unknown(),
            equipment_value: Tracked::unknown(),
            money_range: EnemyPriorRange {
                min: Tracked::unknown(),
                max: Tracked::unknown(),
            },
            equipment_range: EnemyPriorRange {
                min: Tracked::unknown(),
                max: Tracked::unknown(),
            },
            buy_probabilities: EnemyBuyProbabilities::default(),
            context: Vec::new(),
            assumptions: Vec::new(),
            model_version: String::new(),
        }
    }
}

/// Enemy-team economy estimate (derived from manual overrides when present,
/// plus transparent calibrated priors).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct EnemyEstimates {
    /// Estimated enemy buy tag (manual/unknown legacy field).
    pub buy_tag: Tracked<Option<String>>,
    /// Estimated enemy average money (manual/unknown legacy field).
    pub average_money: Tracked<Option<i32>>,
    /// Estimated enemy equipment value (manual/unknown legacy field).
    pub equipment_value: Tracked<Option<i32>>,
    /// Assumptions/explicit unknowns.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Snapshot areas that consume this estimate (marked inferred/manual inputs).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds_into: Vec<String>,
    /// Calibrated prior range/probability estimates (additive slice 2).
    #[serde(default)]
    pub priors: EnemyPriorEstimates,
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
    /// Effective enemy buy-tag estimate (manual/unknown).
    pub enemy_buy_tag: Tracked<Option<String>>,
    /// Number of known team players (local + observed + manual teammates).
    pub teammate_known: usize,
    /// Current round if known.
    pub round: Option<u32>,
    /// Local side consecutive loss streak if known.
    pub loss_streak: Option<u32>,
    /// Team effective buy tag (manual/observed/inferred).
    pub team_buy_tag: Tracked<Option<String>>,
    /// Team affordability tag.
    pub team_affordability_tag: Tracked<Option<String>>,
    /// Team actual loadout tag.
    pub team_actual_tag: Tracked<Option<String>>,
    /// Enemy prior buy tag.
    pub enemy_prior_buy_tag: Tracked<Option<String>>,
}

/// Known player state used for drop suggestions.
#[derive(Clone, Debug, Default)]
pub struct DropPlayerState {
    /// SteamID or label.
    pub steam_id: Option<String>,
    /// Display name.
    pub name: Option<String>,
    /// Entry provenance.
    pub source: Source,
    /// Current money.
    pub money: Option<i32>,
    /// Equipment value.
    pub equipment_value: Option<i32>,
    /// Effective/manual buy tag.
    pub buy_tag: Option<String>,
    /// Observed/estimated actual loadout tag.
    pub actual_tag: Option<String>,
    /// Weapon names.
    pub weapons: Vec<String>,
    /// Alive state.
    pub alive: Option<bool>,
}

/// Input for a real team drop suggestion.
#[derive(Clone, Debug)]
pub struct DropSuggestionInput {
    /// Local side.
    pub side: Option<Side>,
    /// Local player state.
    pub local: Option<DropPlayerState>,
    /// Known teammate states (manual/observed).
    pub teammates: Vec<DropPlayerState>,
    /// Enemy buy-tag estimate (manual/unknown).
    pub enemy_buy_tag: Tracked<Option<String>>,
    /// Enemy prior buy tag.
    pub enemy_prior_buy_tag: Tracked<Option<String>>,
    /// Current round.
    pub round: Option<u32>,
    /// Local side consecutive loss streak.
    pub loss_streak: Option<u32>,
    /// Team effective buy tag.
    pub team_buy_tag: Tracked<Option<String>>,
    /// Team affordability tag.
    pub team_affordability_tag: Tracked<Option<String>>,
    /// Team actual loadout tag.
    pub team_actual_tag: Tracked<Option<String>>,
    /// Known player count.
    pub teammate_known: usize,
}

fn unknown_side_tracked() -> Tracked<Option<Side>> {
    Tracked::unknown()
}

#[allow(clippy::too_many_arguments)]
fn suggestion_inputs(
    enemy_buy_tag: Tracked<Option<String>>,
    enemy_prior_buy_tag: Tracked<Option<String>>,
    round: Option<u32>,
    loss_streak: Option<u32>,
    team_buy_tag: Tracked<Option<String>>,
    team_affordability_tag: Tracked<Option<String>>,
    team_actual_tag: Tracked<Option<String>>,
    teammate_known: usize,
) -> SuggestionInputs {
    SuggestionInputs {
        enemy_buy_tag,
        enemy_prior_buy_tag,
        round: match round {
            Some(value) => Tracked::gsi(value),
            None => Tracked::unknown(),
        },
        loss_streak: match loss_streak {
            Some(value) => Tracked::gsi(value),
            None => Tracked::unknown(),
        },
        team_buy_tag,
        team_affordability_tag,
        team_actual_tag,
        team_players_known: Tracked::of(
            teammate_known as u32,
            Source::Inferred,
            Confidence::Medium,
        ),
    }
}

fn context_labels(
    round: Option<u32>,
    loss_streak: Option<u32>,
    extra: Option<String>,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(round) = round {
        out.push(format!("round={round}"));
        if crate::rules::is_half_start(round) {
            out.push("half_start=true".to_string());
        }
    }
    if let Some(streak) = loss_streak {
        out.push(format!("loss_streak={streak}"));
    }
    if let Some(extra) = extra {
        out.push(extra);
    }
    out
}

fn build_enemy_priors(
    round: Option<u32>,
    manual: Option<&EnemyTeamOverride>,
    calibration: &CalibrationProfile,
) -> EnemyPriorEstimates {
    let (bucket_name, bucket) = match round {
        Some(round) => calibration.enemy_priors.bucket_for_round(round),
        None => ("mid", &calibration.enemy_priors.mid),
    };
    let mut assumptions = vec![
        format!(
            "enemy economy is not exposed by live GSI; prior bucket '{}' from {} is transparent/inferred",
            bucket_name, calibration.version
        ),
    ];
    let mut context = vec![format!("bucket={bucket_name}")];
    if let Some(round) = round {
        context.push(format!("round={round}"));
    } else {
        assumptions.push("round unknown; using mid-half default prior".to_string());
    }
    for note in &bucket.notes {
        assumptions.push(note.clone());
    }

    let probs = bucket.probabilities();
    let prob_tracked =
        Tracked::of(probs[0], Source::Inferred, Confidence::Low).with_assumption(format!(
            "prior probability from calibration bucket {bucket_name} ({})",
            calibration.version
        ));
    let buy_probabilities = EnemyBuyProbabilities {
        full: prob_tracked.clone(),
        half: Tracked {
            value: Some(probs[1]),
            ..prob_tracked.clone()
        },
        force: Tracked {
            value: Some(probs[2]),
            ..prob_tracked.clone()
        },
        eco: Tracked {
            value: Some(probs[3]),
            ..prob_tracked
        },
    };

    let bucket_average =
        Tracked::inferred(bucket.average_money, Confidence::Low).with_assumption(format!(
            "prior mean money from calibration bucket {bucket_name} ({})",
            calibration.version
        ));
    let bucket_equipment = Tracked::inferred(bucket.equipment_value, Confidence::Low)
        .with_assumption(format!(
            "prior mean equipment value from calibration bucket {bucket_name} ({})",
            calibration.version
        ));
    let mut money_min = (bucket.average_money - bucket.money_spread).max(0);
    let mut money_max = bucket.average_money + bucket.money_spread;
    let mut equip_min = (bucket.equipment_value - bucket.equipment_spread).max(0);
    let mut equip_max = bucket.equipment_value + bucket.equipment_spread;

    let players = manual.and_then(|m| m.players.as_ref());
    let avg_from_players = |pick: fn(&PlayerOverride) -> Option<i32>| -> Option<i32> {
        let values: Vec<i32> = players?.values().filter_map(pick).collect();
        if values.is_empty() {
            None
        } else {
            Some(values.iter().sum::<i32>() / values.len() as i32)
        }
    };

    let manual_avg_money = manual
        .and_then(|m| m.average_money())
        .or_else(|| avg_from_players(|p| p.money));
    let manual_equipment = manual
        .and_then(|m| m.equipment_value())
        .or_else(|| avg_from_players(|p| p.equipment_value));
    let manual_tag = normalize_buy_tag_string(manual.and_then(|m| m.buy_tag()));

    let mut average_money = bucket_average;
    if let Some(value) = manual_avg_money {
        average_money = Tracked::manual(value)
            .with_assumption("manual enemy average money estimate fed into priors");
        money_min = (value - bucket.money_spread).max(0);
        money_max = value + bucket.money_spread;
        context.push("manual_money=true".to_string());
    }
    let mut equipment_value = bucket_equipment;
    if let Some(value) = manual_equipment {
        equipment_value = Tracked::manual(value)
            .with_assumption("manual enemy equipment value estimate fed into priors");
        equip_min = (value - bucket.equipment_spread).max(0);
        equip_max = value + bucket.equipment_spread;
        context.push("manual_equipment=true".to_string());
    }

    let buy_tag = if let Some(tag) = &manual_tag {
        context.push("manual_buy_tag=true".to_string());
        Tracked::manual(tag.clone())
            .with_assumption("manual enemy buy tag estimate fed into priors")
    } else {
        let best = [
            ("full", probs[0]),
            ("half", probs[1]),
            ("force", probs[2]),
            ("eco", probs[3]),
        ]
        .into_iter()
        .max_by(|a, b| a.1.partial_cmp(&b.1).unwrap_or(std::cmp::Ordering::Equal))
        .map(|(tag, _)| tag.to_string())
        .unwrap_or_else(|| "eco".to_string());
        Tracked::inferred(best, Confidence::Low)
            .with_assumption(format!("most likely tag from bucket {bucket_name} prior"))
    };

    let buy_probabilities = if let Some(tag) = &manual_tag {
        let normalized = BuyTag::parse(tag)
            .map(|t| t.as_str().to_string())
            .unwrap_or_else(|| tag.to_ascii_lowercase());
        let mut adjusted = [0.25f64, 0.25, 0.25, 0.25];
        for (index, candidate) in ["full", "half", "force", "eco"].iter().enumerate() {
            adjusted[index] = if *candidate == normalized { 0.55 } else { 0.15 };
        }
        let assumption =
            "probabilities shifted toward manual enemy buy tag; still inferred/low confidence"
                .to_string();
        EnemyBuyProbabilities {
            full: Tracked::inferred(adjusted[0], Confidence::Low)
                .with_assumption(assumption.clone()),
            half: Tracked::inferred(adjusted[1], Confidence::Low)
                .with_assumption(assumption.clone()),
            force: Tracked::inferred(adjusted[2], Confidence::Low)
                .with_assumption(assumption.clone()),
            eco: Tracked::inferred(adjusted[3], Confidence::Low).with_assumption(assumption),
        }
    } else {
        buy_probabilities
    };

    EnemyPriorEstimates {
        buy_tag,
        average_money,
        equipment_value,
        money_range: EnemyPriorRange {
            min: Tracked::inferred(money_min, Confidence::Low)
                .with_assumption("prior range mean -/+ spread (not a measured bound)"),
            max: Tracked::inferred(money_max, Confidence::Low)
                .with_assumption("prior range mean -/+ spread (not a measured bound)"),
        },
        equipment_range: EnemyPriorRange {
            min: Tracked::inferred(equip_min, Confidence::Low)
                .with_assumption("prior range mean -/+ spread (not a measured bound)"),
            max: Tracked::inferred(equip_max, Confidence::Low)
                .with_assumption("prior range mean -/+ spread (not a measured bound)"),
        },
        buy_probabilities,
        context,
        assumptions,
        model_version: calibration.version.clone(),
    }
}

/// Build enemy priors with calibration/round context.
pub fn estimate_enemy_priors_with_context(
    round: Option<u32>,
    manual: Option<&EnemyTeamOverride>,
    calibration: &CalibrationProfile,
) -> EnemyPriorEstimates {
    build_enemy_priors(round, manual, calibration)
}

/// Build an enemy-team estimate from manual overrides plus transparent priors.
pub fn estimate_enemy_with_context(
    round: Option<u32>,
    manual: Option<&EnemyTeamOverride>,
    calibration: &CalibrationProfile,
    override_assumptions: &[String],
) -> EnemyEstimates {
    let mut assumptions = override_assumptions.to_vec();
    let feeds_into = vec!["suggestions".to_string(), "projection".to_string()];
    let priors = build_enemy_priors(round, manual, calibration);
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
            priors,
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
        priors,
    }
}

/// Backwards-compatible wrapper using default calibration/no round context.
pub fn estimate_enemy(
    manual: Option<&EnemyTeamOverride>,
    override_assumptions: &[String],
) -> EnemyEstimates {
    estimate_enemy_with_context(
        None,
        manual,
        &CalibrationProfile::default(),
        override_assumptions,
    )
}

/// Build a local/team buy suggestion using the built-in/default model.
pub fn suggest_buy(input: &BuySuggestionInput) -> Suggestion {
    suggest_buy_with_model(input, &EconomyModel::builtin())
}

/// Build a local/team buy suggestion with an explicit calibrated model.
pub fn suggest_buy_with_model(input: &BuySuggestionInput, model: &EconomyModel) -> Suggestion {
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
    if let Some(prior) = &input.enemy_prior_buy_tag.value {
        assumptions.push(format!(
            "enemy prior buy tag '{}' (inferred, never overrides GSI/manual facts)",
            prior
        ));
    }

    let inputs = suggestion_inputs(
        input.enemy_buy_tag.clone(),
        input.enemy_prior_buy_tag.clone(),
        input.round,
        input.loss_streak,
        input.team_buy_tag.clone(),
        input.team_affordability_tag.clone(),
        input.team_actual_tag.clone(),
        input.teammate_known,
    );
    let side_tracked = match input.side {
        Some(side) => Some(Tracked::gsi(side)),
        None => Some(unknown_side_tracked()),
    };
    let context = context_labels(
        input.round,
        input.loss_streak,
        input
            .enemy_prior_buy_tag
            .value
            .as_ref()
            .map(|tag| format!("enemy_prior={tag}")),
    );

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
                donor: None,
                recipient: None,
                safety_buffer: None,
                weapon_priority: Vec::new(),
                side: side_tracked,
                context,
            };
        }
    };

    let tag = classify_individual_with_prices(side, money, &input.owned, &model.prices);
    let remaining_full =
        remaining_cost_with_prices(side, TemplateTier::Full, &input.owned, &model.prices);
    let remaining_force =
        remaining_cost_with_prices(side, TemplateTier::Force, &input.owned, &model.prices);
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
        "classify_individual() affordability tag={}; remaining full-buy template cost=${}; remaining force template cost=${}",
        tag.as_str(),
        remaining_full,
        remaining_force
    ));
    if let Some(team_tag) = input.team_buy_tag.value.as_deref() {
        recommendation.assumptions.push(format!(
            "team buy tag context='{}' (known/manual entries only)",
            team_tag
        ));
    }
    if let Some(actual) = input.team_actual_tag.value.as_deref() {
        recommendation.assumptions.push(format!(
            "team observed loadout context='{}' (actual != intent)",
            actual
        ));
    }
    let enemy_note = match input.enemy_buy_tag.value.as_deref() {
        Some(tag) => format!(" Enemy buy tag estimate: {tag}."),
        None => match input.enemy_prior_buy_tag.value.as_deref() {
            Some(prior) => format!(" Enemy economy unknown; inferred prior: {prior}."),
            None => " Enemy economy is unknown.".to_string(),
        },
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
        donor: None,
        recipient: None,
        safety_buffer: None,
        weapon_priority: Vec::new(),
        side: side_tracked,
        context,
    }
}

/// Build a team force/save suggestion from local/known team economy context.
pub fn suggest_force_with_model(input: &BuySuggestionInput, model: &EconomyModel) -> Suggestion {
    let mut assumptions = vec![
        "force vs save guidance is an affordability/context heuristic, not buy intent prediction"
            .to_string(),
        "enemy prior/context is inferred and never overrides GSI or manual facts".to_string(),
    ];
    if input.teammate_known < 5 {
        assumptions.push(format!(
            "only {} of 5 team players known; force advice uses known local player economy",
            input.teammate_known
        ));
    }
    if input.money.source == Source::Manual {
        assumptions.push("local money comes from a manual override".to_string());
    }
    let inputs = suggestion_inputs(
        input.enemy_buy_tag.clone(),
        input.enemy_prior_buy_tag.clone(),
        input.round,
        input.loss_streak,
        input.team_buy_tag.clone(),
        input.team_affordability_tag.clone(),
        input.team_actual_tag.clone(),
        input.teammate_known,
    );
    let side_tracked = Some(match input.side {
        Some(side) => Tracked::gsi(side),
        None => unknown_side_tracked(),
    });
    let context = context_labels(
        input.round,
        input.loss_streak,
        input
            .team_affordability_tag
            .value
            .as_ref()
            .map(|tag| format!("team_affordability={tag}")),
    );
    let (side, money) = match (input.side, input.money.value) {
        (Some(side), Some(money)) => (side, money),
        _ => {
            let mut recommendation = Tracked::<Option<String>>::unknown();
            recommendation
                .assumptions
                .push("local side/money unknown; force/save advice unavailable".to_string());
            return Suggestion {
                id: "team-force".to_string(),
                kind: "buy".to_string(),
                target: "team".to_string(),
                title: "Team force / save guidance".to_string(),
                recommendation,
                rationale: "Local side or money is unknown; cannot judge force vs save."
                    .to_string(),
                assumptions,
                inputs,
                donor: None,
                recipient: None,
                safety_buffer: None,
                weapon_priority: Vec::new(),
                side: side_tracked,
                context,
            };
        }
    };
    let affordability = classify_individual_with_prices(side, money, &input.owned, &model.prices);
    let recommendation_value = match affordability {
        BuyTag::Full => "full_buy",
        BuyTag::Half => "half_buy",
        BuyTag::Force => "force_buy",
        BuyTag::Eco | BuyTag::Unknown => "eco_save",
    };
    // Round/loss-streak context can nudge a borderline force into a save note,
    // but never flips observed/manual facts silently.
    let mut notes = Vec::new();
    if let Some(streak) = input.loss_streak {
        if streak >= 3 {
            notes.push(format!(
                "loss streak {streak}: loss bonus ladder is high; saving may preserve next-round buy"
            ));
        }
    }
    if let (Some(round), Some(team_afford)) =
        (input.round, input.team_affordability_tag.value.as_deref())
    {
        notes.push(format!(
            "round {round} team affordability='{team_afford}' (capability, not intent)"
        ));
    }
    if let Some(tag) = input.enemy_buy_tag.value.as_deref() {
        notes.push(format!("manual enemy buy tag='{tag}'"));
    } else if let Some(prior) = input.enemy_prior_buy_tag.value.as_deref() {
        notes.push(format!("inferred enemy prior buy tag='{prior}'"));
    }
    let mut recommendation = Tracked::inferred(recommendation_value.to_string(), Confidence::Low);
    recommendation.assumptions.push(format!(
        "affordability tag={} money=${money}; force template remaining cost=${}",
        affordability.as_str(),
        remaining_cost_with_prices(side, TemplateTier::Force, &input.owned, &model.prices)
    ));
    recommendation.assumptions.extend(notes.iter().cloned());
    let rationale = format!(
        "Local player money ${money} supports {} ({} capability); {} known team player(s).",
        recommendation_value.replace('_', " "),
        affordability.as_str(),
        input.teammate_known
    );
    assumptions.extend(notes);
    Suggestion {
        id: "team-force".to_string(),
        kind: "buy".to_string(),
        target: "team".to_string(),
        title: "Team force / save guidance".to_string(),
        recommendation,
        rationale,
        assumptions,
        inputs,
        donor: None,
        recipient: None,
        safety_buffer: None,
        weapon_priority: Vec::new(),
        side: side_tracked,
        context,
    }
}

/// Placeholder drop suggestion (kept for slice-1/API compatibility and used
/// when no teammate economy is known).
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
        inputs: SuggestionInputs {
            enemy_buy_tag,
            enemy_prior_buy_tag: Tracked::unknown(),
            round: Tracked::unknown(),
            loss_streak: Tracked::unknown(),
            team_buy_tag: Tracked::unknown(),
            team_affordability_tag: Tracked::unknown(),
            team_actual_tag: Tracked::unknown(),
            team_players_known: Tracked::unknown(),
        },
        donor: None,
        recipient: None,
        safety_buffer: None,
        weapon_priority: Vec::new(),
        side: None,
        context: Vec::new(),
    }
}

fn player_label(player: &DropPlayerState, fallback: &str) -> String {
    player
        .name
        .clone()
        .or_else(|| player.steam_id.clone())
        .unwrap_or_else(|| fallback.to_string())
}

fn player_has_primary(weapons: &[String]) -> bool {
    weapons.iter().any(|weapon| {
        matches!(
            weapon_class(weapon),
            WeaponClass::Rifle
                | WeaponClass::Sniper
                | WeaponClass::Smg
                | WeaponClass::Shotgun
                | WeaponClass::Lmg
        )
    })
}

fn choose_weapon_priority(
    donor: &DropPlayerState,
    priority: &[String],
) -> (Vec<String>, Option<String>) {
    let mut ordered: Vec<String> = priority.to_vec();
    let mut chosen = None;
    for preferred in priority {
        for weapon in &donor.weapons {
            let matches = crate::rules::canonical_item_name(preferred)
                .zip(crate::rules::canonical_item_name(weapon))
                .map(|(a, b)| a == b)
                .unwrap_or_else(|| {
                    crate::rules::canonical_weapon_key(preferred)
                        == crate::rules::canonical_weapon_key(weapon)
                });
            if matches {
                chosen = Some(weapon.clone());
                if let Some(pos) = ordered.iter().position(|p| p == preferred) {
                    let item = ordered.remove(pos);
                    ordered.insert(0, item);
                }
                return (ordered, chosen);
            }
        }
    }
    (ordered, chosen)
}

/// Build a real team drop suggestion from known/estimated player states.
pub fn suggest_drop_with_model(input: &DropSuggestionInput, model: &EconomyModel) -> Suggestion {
    let drop_cfg = &model.calibration.drop;
    let inputs = suggestion_inputs(
        input.enemy_buy_tag.clone(),
        input.enemy_prior_buy_tag.clone(),
        input.round,
        input.loss_streak,
        input.team_buy_tag.clone(),
        input.team_affordability_tag.clone(),
        input.team_actual_tag.clone(),
        input.teammate_known,
    );
    let side_tracked = Some(match input.side {
        Some(side) => Tracked::gsi(side),
        None => unknown_side_tracked(),
    });
    let local_money = input.local.as_ref().and_then(|p| p.money);
    if input.teammates.is_empty() {
        let mut suggestion = suggest_drop_placeholder(
            local_money,
            input.teammate_known,
            input.enemy_buy_tag.clone(),
        );
        suggestion.inputs = inputs;
        suggestion.side = side_tracked;
        suggestion.safety_buffer = Some(
            Tracked::inferred(drop_cfg.safety_buffer, Confidence::Medium).with_assumption(format!(
                "safety buffer from {} (${})",
                model.calibration.version, drop_cfg.safety_buffer
            )),
        );
        suggestion.weapon_priority = drop_cfg.weapon_priority.clone();
        suggestion.context = context_labels(
            input.round,
            input.loss_streak,
            input
                .enemy_prior_buy_tag
                .value
                .as_ref()
                .map(|tag| format!("enemy_prior={tag}")),
        );
        return suggestion;
    }

    let mut all_players: Vec<(String, DropPlayerState)> = Vec::new();
    if let Some(local) = &input.local {
        all_players.push((player_label(local, "local"), local.clone()));
    }
    for (index, teammate) in input.teammates.iter().enumerate() {
        all_players.push((
            player_label(teammate, &format!("teammate-{index}")),
            teammate.clone(),
        ));
    }

    let mut assumptions = vec![
        "drop heuristic uses calibrated safety buffer/weapon priority and known/manual player economy"
            .to_string(),
        "drop requires donor surplus above buffer and a recipient with lower affordability; intent is not predicted"
            .to_string(),
    ];
    if input.teammate_known < 5 {
        assumptions.push(format!(
            "only {} of 5 team players known; drop advice uses available entries",
            input.teammate_known
        ));
    }
    if let Some(prior) = input.enemy_prior_buy_tag.value.as_deref() {
        assumptions.push(format!(
            "enemy prior buy tag '{}' (inferred context only)",
            prior
        ));
    }
    let safety_buffer = Tracked::inferred(drop_cfg.safety_buffer, Confidence::Medium)
        .with_assumption(format!(
            "safety buffer from {} (${})",
            model.calibration.version, drop_cfg.safety_buffer
        ));
    let context = context_labels(
        input.round,
        input.loss_streak,
        Some(format!("known_players={}", all_players.len())),
    );

    let recipient = all_players
        .iter()
        .filter_map(|(label, player)| {
            let money = player.money?;
            let tag = player
                .buy_tag
                .as_deref()
                .or(player.actual_tag.as_deref())
                .and_then(BuyTag::parse);
            let needs_weapon = !player_has_primary(&player.weapons);
            let need_score = if money < drop_cfg.recipient_need_below
                || matches!(tag, Some(BuyTag::Eco | BuyTag::Force))
                || needs_weapon
            {
                (drop_cfg.recipient_need_below - money).max(0)
                    + if matches!(tag, Some(BuyTag::Eco | BuyTag::Force)) {
                        1000
                    } else {
                        0
                    }
                    + if needs_weapon { 500 } else { 0 }
            } else {
                return None;
            };
            Some((need_score, label.clone(), player.clone()))
        })
        .max_by_key(|(score, _, _)| *score);

    let Some((_, recipient_label, recipient_player)) = recipient else {
        let mut recommendation = Tracked::inferred("no_drop_needed".to_string(), Confidence::Low);
        recommendation
            .assumptions
            .push("no known teammate/player clearly needs a drop".to_string());
        return Suggestion {
            id: "team-drop".to_string(),
            kind: "drop".to_string(),
            target: "team".to_string(),
            title: "Team drop guidance".to_string(),
            recommendation,
            rationale:
                "Known players do not show an affordability/loadout gap that warrants a drop."
                    .to_string(),
            assumptions,
            inputs,
            donor: None,
            recipient: None,
            safety_buffer: Some(safety_buffer),
            weapon_priority: drop_cfg.weapon_priority.clone(),
            side: side_tracked,
            context,
        };
    };

    let donor = all_players
        .iter()
        .filter(|(label, _)| label != &recipient_label)
        .filter_map(|(label, player)| {
            let money = player.money?;
            let surplus = money
                .saturating_sub(drop_cfg.safety_buffer)
                .saturating_sub(drop_cfg.min_surplus);
            if surplus < 0 {
                return None;
            }
            Some((surplus, label.clone(), player.clone()))
        })
        .max_by_key(|(surplus, _, _)| *surplus);

    let Some((surplus, donor_label, donor_player)) = donor else {
        let mut recommendation = Tracked::inferred("no_drop_needed".to_string(), Confidence::Low);
        recommendation.assumptions.push(format!(
            "no known player has surplus above safety buffer ${} + min surplus ${}",
            drop_cfg.safety_buffer, drop_cfg.min_surplus
        ));
        return Suggestion {
            id: "team-drop".to_string(),
            kind: "drop".to_string(),
            target: "team".to_string(),
            title: "Team drop guidance".to_string(),
            recommendation,
            rationale: format!(
                "Recipient {} needs support, but no known donor has cash surplus above ${}.",
                recipient_label, drop_cfg.safety_buffer
            ),
            assumptions,
            inputs,
            donor: None,
            recipient: Some(recipient_label),
            safety_buffer: Some(safety_buffer),
            weapon_priority: drop_cfg.weapon_priority.clone(),
            side: side_tracked,
            context,
        };
    };

    let (weapon_priority, chosen_weapon) =
        choose_weapon_priority(&donor_player, &drop_cfg.weapon_priority);
    if let Some(weapon) = &chosen_weapon {
        assumptions.push(format!(
            "donor carries {weapon}; choose drop weapon by calibrated priority order"
        ));
    } else {
        assumptions
            .push("donor weapon list unavailable; weapon priority is advisory only".to_string());
    }
    let mut recommendation = Tracked::inferred("drop_to_recipient".to_string(), Confidence::Low);
    recommendation.assumptions.push(format!(
        "donor surplus ${surplus} above buffer ${}/min ${}; recipient money ${}",
        drop_cfg.safety_buffer,
        drop_cfg.min_surplus,
        recipient_player.money.unwrap_or(0)
    ));
    if let Some(prior) = input.enemy_prior_buy_tag.value.as_deref() {
        recommendation
            .assumptions
            .push(format!("enemy prior context '{prior}'"));
    }
    let rationale = format!(
        "{} has cash ${} (surplus ${} above ${} buffer) and can support {} who has ${}.{}{}",
        donor_label,
        donor_player.money.unwrap_or(0),
        surplus,
        drop_cfg.safety_buffer,
        recipient_label,
        recipient_player.money.unwrap_or(0),
        chosen_weapon
            .as_ref()
            .map(|w| format!(" Preferred drop weapon: {w}."))
            .unwrap_or_default(),
        match input.enemy_buy_tag.value.as_deref() {
            Some(tag) => format!(" Manual enemy buy estimate: {tag}."),
            None => String::new(),
        }
    );
    Suggestion {
        id: "team-drop".to_string(),
        kind: "drop".to_string(),
        target: "team".to_string(),
        title: "Team drop guidance".to_string(),
        recommendation,
        rationale,
        assumptions,
        inputs,
        donor: Some(donor_label),
        recipient: Some(recipient_label),
        safety_buffer: Some(safety_buffer),
        weapon_priority,
        side: side_tracked,
        context,
    }
}

/// Rule constants helper for tests/snapshot convenience.
pub fn rules_price<'a>(table: &'a RuleTable, _prices: &'a PriceTable) -> &'a str {
    &table.ruleset_version
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::overrides::{EnemyTeamOverride, TeamAggregateOverride};
    use crate::provenance::Source;

    fn base_input() -> BuySuggestionInput {
        BuySuggestionInput {
            side: Some(Side::T),
            money: Tracked::gsi(4500),
            owned: BTreeSet::new(),
            enemy_buy_tag: Tracked::manual("full".to_string()),
            teammate_known: 1,
            round: Some(5),
            loss_streak: Some(0),
            team_buy_tag: Tracked::unknown(),
            team_affordability_tag: Tracked::unknown(),
            team_actual_tag: Tracked::unknown(),
            enemy_prior_buy_tag: Tracked::unknown(),
        }
    }

    #[test]
    fn enemy_estimate_unknown_by_default() {
        let estimates = estimate_enemy(None, &[]);
        assert_eq!(estimates.buy_tag.value, None);
        assert_eq!(estimates.buy_tag.source, Source::Unknown);
        assert_eq!(estimates.average_money.value, None);
        assert!(estimates.feeds_into.contains(&"suggestions".to_string()));
        assert!(estimates.assumptions.iter().any(|a| a.contains("manual")));
        // Prior estimates are additive and explicitly inferred/low confidence.
        assert!(estimates.priors.average_money.is_known());
        assert_eq!(estimates.priors.average_money.source, Source::Inferred);
        assert_eq!(estimates.priors.average_money.confidence, Confidence::Low);
        assert!(estimates.priors.money_range.min.is_known());
        assert_eq!(
            estimates.priors.buy_probabilities.full.source,
            Source::Inferred
        );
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
        assert_eq!(estimates.priors.buy_tag.value.as_deref(), Some("full"));
        assert_eq!(estimates.priors.buy_tag.source, Source::Manual);
        assert_eq!(estimates.priors.average_money.value, Some(4500));
        assert_eq!(estimates.priors.average_money.source, Source::Manual);
        assert_eq!(estimates.priors.buy_probabilities.full.value, Some(0.55));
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
        assert_eq!(estimates.priors.average_money.value, Some(4500));
        assert_eq!(estimates.priors.average_money.source, Source::Manual);
    }

    #[test]
    fn enemy_priors_follow_round_bucket_without_manual() {
        let calibration = CalibrationProfile::default();
        let pistol = estimate_enemy_priors_with_context(Some(1), None, &calibration);
        let mid = estimate_enemy_priors_with_context(Some(7), None, &calibration);
        assert!(pistol.context.iter().any(|c| c == "bucket=pistol"));
        assert!(mid.context.iter().any(|c| c == "bucket=mid"));
        assert!(pistol.average_money.value.unwrap() < mid.average_money.value.unwrap());
        assert_eq!(pistol.buy_probabilities.force.source, Source::Inferred);
        assert_eq!(pistol.model_version, "calibration-2025.12");
    }

    #[test]
    fn buy_suggestion_uses_affordability_and_enemy_context() {
        let input = base_input();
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
        assert_eq!(suggestion.inputs.round.value, Some(5));
        assert_eq!(suggestion.inputs.team_players_known.value, Some(1));
    }

    #[test]
    fn buy_suggestion_unknown_when_money_missing() {
        let mut input = base_input();
        input.side = Some(Side::CT);
        input.money = Tracked::unknown();
        input.enemy_buy_tag = Tracked::unknown();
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

    #[test]
    fn drop_suggestion_finds_donor_and_recipient_with_priority() {
        let local = DropPlayerState {
            steam_id: Some("local".to_string()),
            name: Some("alice".to_string()),
            source: Source::Gsi,
            money: Some(6500),
            equipment_value: Some(5000),
            buy_tag: Some("full".to_string()),
            actual_tag: Some("full".to_string()),
            weapons: vec!["weapon_ak47".to_string()],
            alive: Some(true),
        };
        let teammate = DropPlayerState {
            steam_id: Some("bob".to_string()),
            name: Some("bob".to_string()),
            source: Source::Manual,
            money: Some(900),
            equipment_value: Some(200),
            buy_tag: Some("eco".to_string()),
            actual_tag: Some("eco".to_string()),
            weapons: vec!["weapon_glock".to_string()],
            alive: Some(true),
        };
        let input = DropSuggestionInput {
            side: Some(Side::T),
            local: Some(local),
            teammates: vec![teammate],
            enemy_buy_tag: Tracked::unknown(),
            enemy_prior_buy_tag: Tracked::inferred("eco".to_string(), Confidence::Low),
            round: Some(4),
            loss_streak: Some(1),
            team_buy_tag: Tracked::unknown(),
            team_affordability_tag: Tracked::unknown(),
            team_actual_tag: Tracked::unknown(),
            teammate_known: 2,
        };
        let suggestion = suggest_drop_with_model(&input, &EconomyModel::builtin());
        assert_eq!(
            suggestion.recommendation.value.as_deref(),
            Some("drop_to_recipient")
        );
        assert_eq!(suggestion.donor.as_deref(), Some("alice"));
        assert_eq!(suggestion.recipient.as_deref(), Some("bob"));
        assert_eq!(suggestion.safety_buffer.as_ref().unwrap().value, Some(4000));
        assert_eq!(
            suggestion.weapon_priority.first().map(String::as_str),
            Some("AK-47")
        );
        assert!(suggestion.rationale.contains("alice"));
        assert!(suggestion.rationale.contains("bob"));
    }

    #[test]
    fn force_suggestion_when_unknown_and_affordable() {
        let mut input = base_input();
        input.money = Tracked::gsi(1300);
        let suggestion = suggest_force_with_model(&input, &EconomyModel::builtin());
        assert_eq!(suggestion.id, "team-force");
        assert_eq!(
            suggestion.recommendation.value.as_deref(),
            Some("force_buy")
        );
        let mut broke = base_input();
        broke.money = Tracked::gsi(500);
        let suggestion = suggest_force_with_model(&broke, &EconomyModel::builtin());
        assert_eq!(suggestion.recommendation.value.as_deref(), Some("eco_save"));
    }
}
