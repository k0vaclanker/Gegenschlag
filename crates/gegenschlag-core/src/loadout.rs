//! Loadout canonicalization, buy templates, remaining-cost affordability and
//! team buy-tag classification.
//!
//! Affordability is kept separate from observed loadout/intent: live GSI only
//! exposes local weapons/money, and demo validation showed affordability does
//! not equal intent (all actual eco teams could afford a force template).

use crate::rules::{canonical_item_name, canonical_weapon_key, item_price, Side};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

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

/// Remaining cost to complete a template, subtracting owned items.
pub fn remaining_cost(side: Side, tier: TemplateTier, owned: &BTreeSet<String>) -> i32 {
    let slots = template_slots(side, tier);
    let mut total = 0;
    for slot in slots {
        let mut best: Option<i32> = None;
        for alternative in slot {
            let cost: i32 = alternative
                .iter()
                .filter(|item| !owned.contains(**item))
                .filter_map(|item| item_price(item))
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

/// Classify individual affordability tag from money + owned items.
pub fn classify_individual(side: Side, money: i32, owned: &BTreeSet<String>) -> BuyTag {
    for tier in [TemplateTier::Full, TemplateTier::Gun, TemplateTier::Force] {
        if money >= remaining_cost(side, tier, owned) {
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
