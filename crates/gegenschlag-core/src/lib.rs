//! Pure core for Gegenschlag: versioned CS2 economy rules/prices, loadout
//! classification, transparent projections/suggestions, provenance, manual
//! overrides and vision trait stubs. No IO/network/game access here.

#![warn(missing_docs)]
#![warn(rust_2018_idioms)]

pub mod economy;
pub mod loadout;
pub mod overrides;
pub mod provenance;
pub mod rules;
pub mod suggestions;
pub mod vision;
