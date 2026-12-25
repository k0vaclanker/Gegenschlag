//! Loadout canonicalization, buy templates, remaining-cost affordability and
//! team buy-tag classification.
//!
//! Affordability is kept separate from observed loadout/intent: live GSI only
//! exposes local weapons/money, and demo validation showed affordability does
//! not equal intent (all actual eco teams could afford a force template).

use crate::rules::{canonical_item_name, canonical_weapon_key, item_price, PriceTable, Side};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Coarse weapon/item class.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, Default)]
#[serde(rename_all = "lowercase")]
pub enum WeaponClass {
    /// Knife.
    Knife,
    /// Pistol.
    Pistol,
    /// Submachine gun.
    Smg,
    /// Rifle.
    Rifle,
    /// Sniper rifle.
    Sniper,
    /// Shotgun.
    Shotgun,
    /// Light machine gun.
    Lmg,
    /// Grenade.
    Grenade,
    /// Utility/gear (armor, helmet, defuse kit, zeus).
    Gear,
    /// C4 explosive.
    C4,
    /// Unknown category.
    #[default]
    Unknown,
}

/// Classify a raw GSI/demo weapon name.
pub fn weapon_class(raw: &str) -> WeaponClass {
    let key = canonical_weapon_key(raw);
    match key.as_str() {
        "knife" | "knife_t" | "knife_ct" => WeaponClass::Knife,
        "glock" | "usp_silencer" | "usp" | "elite" | "dual_berettas" | "p250" | "tec9"
        | "fiveseven" | "cz75a" | "deagle" | "revolver" => WeaponClass::Pistol,
        "mp9" | "mac10" | "mp7" | "mp5sd" | "ump45" | "p90" | "bizon" => WeaponClass::Smg,
        "ak47" | "m4a1_silencer" | "m4a1" | "galilar" | "famas" | "sg556" | "aug" => {
            WeaponClass::Rifle
        }
        "awp" | "ssg08" | "scar20" | "g3sg1" => WeaponClass::Sniper,
        "nova" | "xm1014" | "mag7" | "sawedoff" => WeaponClass::Shotgun,
        "negev" | "m249" => WeaponClass::Lmg,
        "hegrenade" | "flashbang" | "smokegrenade" | "molotov" | "incgrenade" | "decoy"
        | "inferno" => WeaponClass::Grenade,
        "taser" | "zeus" | "zeusx27" | "kevlar" | "helmet" | "defusekit" | "defuse_kit" => {
            WeaponClass::Gear
        }
        "c4" | "planted_c4" => WeaponClass::C4,
        _ => WeaponClass::Unknown,
    }
}

/// Buy/affordability tag.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum BuyTag {
    /// Full buy.
    Full,
    /// Half buy / gun round.
    Half,
    /// Force buy.
    Force,
    /// Eco/save.
    Eco,
    /// Unknown/unavailable.
    Unknown,
}

impl BuyTag {
    /// Human/UI label.
    pub fn as_str(self) -> &'static str {
        match self {
            BuyTag::Full => "full",
            BuyTag::Half => "half",
            BuyTag::Force => "force",
            BuyTag::Eco => "eco",
            BuyTag::Unknown => "unknown",
        }
    }

    /// Parse a tag string (accepts `gun` as alias for `half` from older notes).
    pub fn parse(value: &str) -> Option<BuyTag> {
        match value.trim().to_ascii_lowercase().as_str() {
            "full" | "full_buy" => Some(BuyTag::Full),
            "half" | "half_buy" | "gun" => Some(BuyTag::Half),
            "force" | "force_buy" => Some(BuyTag::Force),
            "eco" | "eco_save" | "save" => Some(BuyTag::Eco),
            "unknown" => Some(BuyTag::Unknown),
            _ => None,
        }
    }
}

/// Template tier (mapped to buy tags).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TemplateTier {
    /// Full buy template.
    Full,
    /// Gun/half-buy template.
    Gun,
    /// Force-buy template.
    Force,
}

impl TemplateTier {
    /// Corresponding individual buy tag.
    pub fn tag(self) -> BuyTag {
        match self {
            TemplateTier::Full => BuyTag::Full,
            TemplateTier::Gun => BuyTag::Half,
            TemplateTier::Force => BuyTag::Force,
        }
    }
}

/// A template slot: ordered alternatives; each alternative is a group of items
/// that must all be owned/bought (missing items are costed).
pub type TemplateSlot = Vec<Vec<&'static str>>;

/// Return buy template slots for `side` and `tier`.
pub fn template_slots(side: Side, tier: TemplateTier) -> Vec<TemplateSlot> {
    match (side, tier) {
        (Side::CT, TemplateTier::Full) => vec![
            vec![vec!["M4A1-S"], vec!["M4A4"], vec!["AUG"]],
            vec![vec!["Kevlar", "Helmet"]],
            vec![vec!["Smoke Grenade"]],
            vec![vec!["Flashbang"]],
            vec![vec!["High Explosive Grenade"], vec!["Incendiary Grenade"]],
        ],
        (Side::T, TemplateTier::Full) => vec![
            vec![vec!["AK-47"]],
            vec![vec!["Kevlar", "Helmet"]],
            vec![vec!["Smoke Grenade"]],
            vec![vec!["Flashbang"]],
            vec![vec!["High Explosive Grenade"], vec!["Molotov"]],
        ],
        (Side::CT, TemplateTier::Gun) => vec![
            vec![vec!["FAMAS"], vec!["MP9"], vec!["MP7"], vec!["MP5-SD"]],
            vec![vec!["Kevlar"]],
            vec![vec!["Smoke Grenade"], vec!["Flashbang"]],
        ],
        (Side::T, TemplateTier::Gun) => vec![
            vec![vec!["Galil AR"], vec!["MAC-10"], vec!["MP9"], vec!["MP7"]],
            vec![vec!["Kevlar"]],
            vec![vec!["Smoke Grenade"], vec!["Flashbang"]],
        ],
        (Side::CT, TemplateTier::Force) => vec![
            vec![
                vec!["P250"],
                vec!["Five-SeveN"],
                vec!["Desert Eagle"],
                vec!["MP9"],
                vec!["MAC-10"],
            ],
            vec![vec!["Kevlar"]],
            vec![vec!["Flashbang"], vec!["Smoke Grenade"]],
        ],
        (Side::T, TemplateTier::Force) => vec![
            vec![
                vec!["Tec-9"],
                vec!["P250"],
                vec!["Desert Eagle"],
                vec!["MAC-10"],
                vec!["MP9"],
            ],
            vec![vec!["Kevlar"]],
            vec![vec!["Flashbang"], vec!["Smoke Grenade"]],
        ],
    }
}

/// Build an owned item set (canonical display names) from observed weapons and
/// armor/helmet/kit fields.
pub fn owned_items(
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
    defuse_kit: Option<bool>,
) -> BTreeSet<String> {
    let mut owned = BTreeSet::new();
    for weapon in weapons {
        if let Some(canonical) = canonical_item_name(weapon) {
            owned.insert(canonical.to_string());
        }
    }
    if helmet.unwrap_or(false) {
        owned.insert("Kevlar".to_string());
        owned.insert("Helmet".to_string());
    } else if armor.unwrap_or(0) > 0 {
        owned.insert("Kevlar".to_string());
    }
    if defuse_kit.unwrap_or(false) {
        owned.insert("Defuse Kit".to_string());
    }
    owned
}

fn remaining_cost_using(
    side: Side,
    tier: TemplateTier,
    owned: &BTreeSet<String>,
    price: &dyn Fn(&str) -> Option<i32>,
) -> i32 {
    let slots = template_slots(side, tier);
    let mut total = 0;
    for slot in slots {
        let mut best: Option<i32> = None;
        for alternative in slot {
            let cost: i32 = alternative
                .iter()
                .filter(|item| !owned.contains(**item))
                .filter_map(|item| price(item))
                .sum();
            best = Some(match best {
                Some(current) => current.min(cost),
                None => cost,
            });
        }
        total += best.unwrap_or(0);
    }
    total
}

/// Remaining cost to complete a template, subtracting owned items (default prices).
pub fn remaining_cost(side: Side, tier: TemplateTier, owned: &BTreeSet<String>) -> i32 {
    remaining_cost_using(side, tier, owned, &|item| item_price(item))
}

/// Remaining cost using an explicit versioned/calibrated price table.
pub fn remaining_cost_with_prices(
    side: Side,
    tier: TemplateTier,
    owned: &BTreeSet<String>,
    prices: &PriceTable,
) -> i32 {
    remaining_cost_using(side, tier, owned, &|item| prices.price(item))
}

/// Classify individual affordability tag from money + owned items (default prices).
pub fn classify_individual(side: Side, money: i32, owned: &BTreeSet<String>) -> BuyTag {
    classify_individual_with_prices(side, money, owned, &PriceTable::default())
}

/// Classify individual affordability tag using an explicit price table.
pub fn classify_individual_with_prices(
    side: Side,
    money: i32,
    owned: &BTreeSet<String>,
    prices: &PriceTable,
) -> BuyTag {
    for tier in [TemplateTier::Full, TemplateTier::Gun, TemplateTier::Force] {
        if money >= remaining_cost_with_prices(side, tier, owned, prices) {
            return tier.tag();
        }
    }
    BuyTag::Eco
}

/// Classify team tag from individual tags using the validated team heuristic.
pub fn classify_team(individual_tags: &[BuyTag]) -> BuyTag {
    if individual_tags.is_empty() {
        return BuyTag::Unknown;
    }
    let mut full = 0usize;
    let mut half = 0usize;
    let mut force = 0usize;
    for tag in individual_tags {
        match tag {
            BuyTag::Full => full += 1,
            BuyTag::Half => half += 1,
            BuyTag::Force => force += 1,
            BuyTag::Eco | BuyTag::Unknown => {}
        }
    }
    if full >= 4 {
        BuyTag::Full
    } else if full + half >= 3 {
        BuyTag::Half
    } else if full + half >= 1 || force >= 2 {
        BuyTag::Force
    } else {
        BuyTag::Eco
    }
}

/// Coarse observed-loadout tag heuristic (not intent; low confidence).
pub fn observed_loadout_tag(
    equipment_value: Option<i32>,
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
) -> BuyTag {
    let has_primary = weapons.iter().any(|w| {
        matches!(
            weapon_class(w),
            WeaponClass::Rifle
                | WeaponClass::Sniper
                | WeaponClass::Smg
                | WeaponClass::Shotgun
                | WeaponClass::Lmg
        )
    });
    let has_armor = armor.unwrap_or(0) > 0 || helmet.unwrap_or(false);
    if let Some(equip) = equipment_value {
        if equip >= 4000 || (has_primary && has_armor && equip >= 3500) {
            return BuyTag::Full;
        }
        if equip >= 2000 || (has_primary && has_armor) {
            return BuyTag::Half;
        }
        if equip >= 1000 {
            return BuyTag::Force;
        }
        return BuyTag::Eco;
    }
    if has_primary && has_armor {
        BuyTag::Half
    } else if has_primary {
        BuyTag::Force
    } else {
        BuyTag::Eco
    }
}

/// Observed loadout structure summary (actual observed gear, not buy intent).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ActualLoadoutSummary {
    /// Coarse observed loadout tag heuristic.
    pub tag: BuyTag,
    /// Weapons in slot order summarized with class.
    pub weapons: Vec<WeaponSummary>,
    /// Number of primary weapons (rifle/sniper/SMG/shotgun/LMG).
    pub primary_count: u32,
    /// Number of grenades observed.
    pub utility_count: u32,
    /// Whether armor is present.
    pub has_armor: bool,
    /// Whether a helmet is present.
    pub has_helmet: bool,
    /// Whether a defuse kit is present.
    pub has_defuse_kit: bool,
    /// Observed equipment value if available.
    pub equipment_value: Option<i32>,
    /// Transparent assumptions.
    pub assumptions: Vec<String>,
}

/// Affordability capability summary (template remaining cost vs money).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AffordabilitySummary {
    /// Affordability tag (`unknown` when side or money missing).
    pub tag: BuyTag,
    /// Known money.
    pub money: Option<i32>,
    /// Remaining full-buy template cost after owned gear.
    pub remaining_full_cost: i32,
    /// Remaining gun/half-buy template cost after owned gear.
    pub remaining_gun_cost: i32,
    /// Remaining force-buy template cost after owned gear.
    pub remaining_force_cost: i32,
    /// Canonical owned items used for deduction.
    pub owned_items: Vec<String>,
    /// Transparent assumptions.
    pub assumptions: Vec<String>,
}

/// Combined loadout classification: actual observed vs affordability separately.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct LoadoutClassification {
    /// What the player actually carries (observed/estimated).
    pub actual: ActualLoadoutSummary,
    /// What the player can afford with known money/saved gear.
    pub affordability: AffordabilitySummary,
}

/// Refined observed loadout tag using structural evidence in addition to
/// equipment value. Still a heuristic based on observed gear, not buy intent.
pub fn classify_observed_loadout(
    equipment_value: Option<i32>,
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
) -> (BuyTag, u32, u32, bool, bool) {
    let classes: Vec<WeaponClass> = weapons.iter().map(|w| weapon_class(w)).collect();
    let primary_count = classes
        .iter()
        .filter(|class| {
            matches!(
                class,
                WeaponClass::Rifle
                    | WeaponClass::Sniper
                    | WeaponClass::Smg
                    | WeaponClass::Shotgun
                    | WeaponClass::Lmg
            )
        })
        .count() as u32;
    let utility_count = classes
        .iter()
        .filter(|class| matches!(class, WeaponClass::Grenade))
        .count() as u32;
    let has_armor = armor.unwrap_or(0) > 0 || helmet.unwrap_or(false);
    let has_helmet = helmet.unwrap_or(false);
    let has_equipment_signal = equipment_value.is_some() || !weapons.is_empty();
    if !has_equipment_signal {
        return (BuyTag::Unknown, 0, 0, false, false);
    }
    let tag = if let Some(equip) = equipment_value {
        if equip >= 4000 || (primary_count >= 1 && (has_armor || has_helmet) && equip >= 3500) {
            BuyTag::Full
        } else if equip >= 2000 || (primary_count >= 1 && (has_armor || has_helmet)) {
            BuyTag::Half
        } else if equip >= 1000 || primary_count >= 1 {
            BuyTag::Force
        } else {
            BuyTag::Eco
        }
    } else if primary_count >= 1 && has_armor {
        BuyTag::Half
    } else if primary_count >= 1 || utility_count >= 2 {
        BuyTag::Force
    } else {
        BuyTag::Eco
    };
    (tag, primary_count, utility_count, has_armor, has_helmet)
}

/// Classify actual observed loadout and affordability separately using an
/// explicit price table.
#[allow(clippy::too_many_arguments)]
pub fn classify_loadout_with_prices(
    side: Option<Side>,
    money: Option<i32>,
    equipment_value: Option<i32>,
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
    defuse_kit: Option<bool>,
    prices: &PriceTable,
) -> LoadoutClassification {
    let (actual_tag, primary_count, utility_count, has_armor, has_helmet) =
        classify_observed_loadout(equipment_value, weapons, armor, helmet);
    let owned = owned_items(weapons, armor, helmet, defuse_kit);
    let mut actual_assumptions = Vec::new();
    if equipment_value.is_some() {
        actual_assumptions
            .push("observed loadout tag is a structural heuristic, not buy intent".to_string());
    } else if weapons.is_empty() {
        actual_assumptions
            .push("no weapons/equipment value observed; actual loadout unknown".to_string());
    } else {
        actual_assumptions
            .push("equipment value unavailable; actual tag from weapons/armor only".to_string());
    }
    let (aff_tag, remaining_full, remaining_gun, remaining_force) = match (side, money) {
        (Some(side), Some(money)) => {
            let full = remaining_cost_with_prices(side, TemplateTier::Full, &owned, prices);
            let gun = remaining_cost_with_prices(side, TemplateTier::Gun, &owned, prices);
            let force = remaining_cost_with_prices(side, TemplateTier::Force, &owned, prices);
            let tag = if money >= full {
                BuyTag::Full
            } else if money >= gun {
                BuyTag::Half
            } else if money >= force {
                BuyTag::Force
            } else {
                BuyTag::Eco
            };
            (tag, full, gun, force)
        }
        (_, Some(_)) => (BuyTag::Unknown, 0, 0, 0),
        _ => (BuyTag::Unknown, 0, 0, 0),
    };
    let mut affordability_assumptions = vec![
        "affordability uses versioned template remaining cost; it does not predict intent"
            .to_string(),
    ];
    if side.is_none() {
        affordability_assumptions.push("side unknown; affordability unavailable".to_string());
    } else if money.is_none() {
        affordability_assumptions.push("money unknown; affordability unavailable".to_string());
    }
    LoadoutClassification {
        actual: ActualLoadoutSummary {
            tag: actual_tag,
            weapons: summarize_weapons(weapons),
            primary_count,
            utility_count,
            has_armor,
            has_helmet,
            has_defuse_kit: defuse_kit.unwrap_or(false),
            equipment_value,
            assumptions: actual_assumptions,
        },
        affordability: AffordabilitySummary {
            tag: aff_tag,
            money,
            remaining_full_cost: remaining_full,
            remaining_gun_cost: remaining_gun,
            remaining_force_cost: remaining_force,
            owned_items: owned.into_iter().collect(),
            assumptions: affordability_assumptions,
        },
    }
}

/// Classify loadout using default prices.
pub fn classify_loadout(
    side: Option<Side>,
    money: Option<i32>,
    equipment_value: Option<i32>,
    weapons: &[String],
    armor: Option<i32>,
    helmet: Option<bool>,
    defuse_kit: Option<bool>,
) -> LoadoutClassification {
    classify_loadout_with_prices(
        side,
        money,
        equipment_value,
        weapons,
        armor,
        helmet,
        defuse_kit,
        &PriceTable::default(),
    )
}

/// Team buy metrics distinguishing actual observed tags from affordability.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamBuyMetrics {
    /// Number of known players contributing tags.
    pub known_players: u32,
    /// Actual observed individual tags.
    pub actual_tags: Vec<BuyTag>,
    /// Affordability individual tags.
    pub affordability_tags: Vec<BuyTag>,
    /// Team actual tag (from actual tags).
    pub actual_team_tag: BuyTag,
    /// Team affordability tag (from affordability tags).
    pub affordability_team_tag: BuyTag,
    /// Count of actual tags by tag string.
    pub actual_distribution: BTreeMap<String, u32>,
    /// Count of affordability tags by tag string.
    pub affordability_distribution: BTreeMap<String, u32>,
    /// Transparent assumptions.
    pub assumptions: Vec<String>,
}

fn tag_distribution(tags: &[BuyTag]) -> BTreeMap<String, u32> {
    let mut out = BTreeMap::new();
    for tag in tags {
        if *tag == BuyTag::Unknown {
            continue;
        }
        *out.entry(tag.as_str().to_string()).or_insert(0) += 1;
    }
    out
}

/// Compute team buy metrics from actual and affordability individual tags.
pub fn team_buy_metrics(actual_tags: &[BuyTag], affordability_tags: &[BuyTag]) -> TeamBuyMetrics {
    let known_players = actual_tags.len().max(affordability_tags.len()) as u32;
    let actual_team_tag = if actual_tags.iter().any(|t| *t != BuyTag::Unknown) {
        classify_team(actual_tags)
    } else {
        BuyTag::Unknown
    };
    let affordability_team_tag = if affordability_tags.iter().any(|t| *t != BuyTag::Unknown) {
        classify_team(affordability_tags)
    } else {
        BuyTag::Unknown
    };
    let mut assumptions = vec![
        "actual observed loadout and affordability are separate; affordability is not intent"
            .to_string(),
    ];
    if known_players < 5 {
        assumptions.push(format!(
            "only {known_players} of 5 team players known; team metrics are partial"
        ));
    }
    TeamBuyMetrics {
        known_players,
        actual_tags: actual_tags.to_vec(),
        affordability_tags: affordability_tags.to_vec(),
        actual_team_tag,
        affordability_team_tag,
        actual_distribution: tag_distribution(actual_tags),
        affordability_distribution: tag_distribution(affordability_tags),
        assumptions,
    }
}

/// Describe a weapon list for snapshots: canonical raw name + class.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WeaponSummary {
    /// Raw GSI/demo weapon name (e.g. `weapon_ak47`).
    pub name: String,
    /// Coarse class.
    pub class: WeaponClass,
}

/// Map weapon names to snapshot summaries preserving order.
pub fn summarize_weapons(weapons: &[String]) -> Vec<WeaponSummary> {
    weapons
        .iter()
        .map(|name| WeaponSummary {
            name: name.clone(),
            class: weapon_class(name),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn remaining_cost_respects_owned_and_alternatives() {
        let side = Side::T;
        let full_cost = remaining_cost(side, TemplateTier::Full, &BTreeSet::new());
        // AK 2700 + Kevlar+Helmet 1000 + Smoke 300 + Flash 200 + HE 300 = 4500.
        assert_eq!(full_cost, 4500);
        let with_ak = owned(&["AK-47"]);
        assert_eq!(remaining_cost(side, TemplateTier::Full, &with_ak), 1800);
        let full_gear = owned(&["AK-47", "Kevlar", "Helmet", "Smoke Grenade", "Flashbang"]);
        // Cheapest last slot: HE 300 vs Molotov 400 => 300.
        assert_eq!(remaining_cost(side, TemplateTier::Full, &full_gear), 300);
        let all = owned(&[
            "AK-47",
            "Kevlar",
            "Helmet",
            "Smoke Grenade",
            "Flashbang",
            "High Explosive Grenade",
        ]);
        assert_eq!(remaining_cost(side, TemplateTier::Full, &all), 0);
        assert_eq!(classify_individual(side, 0, &all), BuyTag::Full);
    }

    #[test]
    fn individual_affordability_tags() {
        let empty = BTreeSet::new();
        assert_eq!(classify_individual(Side::CT, 5000, &empty), BuyTag::Full);
        // CT gun template: FAMAS 2050 + Kevlar 650 + smoke/flash 200 = 2900.
        assert_eq!(classify_individual(Side::CT, 2900, &empty), BuyTag::Half);
        assert_eq!(classify_individual(Side::CT, 1500, &empty), BuyTag::Force);
        assert_eq!(classify_individual(Side::CT, 100, &empty), BuyTag::Eco);
    }

    #[test]
    fn team_tag_heuristics() {
        assert_eq!(
            classify_team(&[
                BuyTag::Full,
                BuyTag::Full,
                BuyTag::Full,
                BuyTag::Full,
                BuyTag::Eco
            ]),
            BuyTag::Full
        );
        assert_eq!(
            classify_team(&[
                BuyTag::Full,
                BuyTag::Full,
                BuyTag::Half,
                BuyTag::Eco,
                BuyTag::Eco
            ]),
            BuyTag::Half
        );
        assert_eq!(
            classify_team(&[
                BuyTag::Full,
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco
            ]),
            BuyTag::Force
        );
        assert_eq!(
            classify_team(&[
                BuyTag::Force,
                BuyTag::Force,
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco
            ]),
            BuyTag::Force
        );
        assert_eq!(
            classify_team(&[
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco,
                BuyTag::Eco
            ]),
            BuyTag::Eco
        );
        assert_eq!(classify_team(&[]), BuyTag::Unknown);
    }

    #[test]
    fn weapon_classes_and_owned_gear() {
        assert_eq!(weapon_class("weapon_ak47"), WeaponClass::Rifle);
        assert_eq!(weapon_class("weapon_awp"), WeaponClass::Sniper);
        assert_eq!(weapon_class("weapon_mp9"), WeaponClass::Smg);
        assert_eq!(weapon_class("weapon_hegrenade"), WeaponClass::Grenade);
        assert_eq!(weapon_class("weapon_knife"), WeaponClass::Knife);
        assert_eq!(weapon_class("weapon_unknown"), WeaponClass::Unknown);
        let set = owned_items(
            &["weapon_ak47".to_string(), "weapon_smokegrenade".to_string()],
            Some(100),
            Some(true),
            Some(true),
        );
        assert!(set.contains("AK-47"));
        assert!(set.contains("Smoke Grenade"));
        assert!(set.contains("Kevlar"));
        assert!(set.contains("Helmet"));
        assert!(set.contains("Defuse Kit"));
    }

    #[test]
    fn observed_tag_is_coarse_not_intent() {
        assert_eq!(
            observed_loadout_tag(Some(5000), &["weapon_ak47".into()], Some(100), Some(true)),
            BuyTag::Full
        );
        assert_eq!(
            observed_loadout_tag(Some(1000), &["weapon_p250".into()], Some(0), Some(false)),
            BuyTag::Force
        );
        assert_eq!(observed_loadout_tag(Some(0), &[], None, None), BuyTag::Eco);
    }
}
