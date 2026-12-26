//! Generic economy subjects (teams, players and local-relative roles) and
//! perspective resolution.
//!
//! The foundation distinguishes concrete CS2 subjects (a side team or a player
//! on a side) from user/UI-facing relative roles (`LocalPlayer`, `OwnTeam`,
//! `EnemyTeam`). A [`EconomyPerspective`] resolves relative roles to concrete
//! [`ResolvedSubject`] values without assuming the caller is always estimating
//! the enemy team.

use crate::rules::Side;
use serde::{Deserialize, Serialize};

/// Observer perspective used to resolve local/enemy roles and manual overrides.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct EconomyPerspective {
    /// Side of the local player/own team, when known.
    pub local_side: Option<Side>,
    /// Stable identity key (SteamID when known) of the local player.
    pub local_player_id: Option<String>,
    /// Display name of the local player when identity is not anchored.
    pub local_player_name: Option<String>,
    /// Explicit enemy side override (for manual-only contexts where the local
    /// side is still unknown).
    pub enemy_side: Option<Side>,
}

impl EconomyPerspective {
    /// Build a perspective from a known local side.
    pub fn with_local_side(local_side: Side) -> Self {
        Self {
            local_side: Some(local_side),
            ..Default::default()
        }
    }

    /// Resolve the local side if known.
    pub fn resolved_local_side(&self) -> Option<Side> {
        self.local_side
    }

    /// Resolve the enemy side (explicit override, otherwise opposite local).
    pub fn resolved_enemy_side(&self) -> Option<Side> {
        self.enemy_side
            .or_else(|| self.local_side.map(Side::opposite))
    }
}

/// User/UI-facing economy subject selector.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum EconomySubject {
    /// The local POV player.
    LocalPlayer,
    /// The local player's team.
    OwnTeam,
    /// The opposing team (opposite the local POV).
    EnemyTeam,
    /// A concrete side's team.
    Team {
        /// Team side.
        side: Side,
    },
    /// A concrete player on a side, optionally anchored by/id or name.
    Player {
        /// Player's side.
        side: Side,
        /// Stable identity key (SteamID64 when resolved).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        player_id: Option<String>,
        /// Display name when no stable identity is known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Optional zero-based team slot hint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<u8>,
    },
}

impl EconomySubject {
    /// Convenience constructor for a team subject.
    pub fn team(side: Side) -> Self {
        Self::Team { side }
    }

    /// Convenience constructor for a player subject.
    pub fn player(
        side: Side,
        player_id: Option<String>,
        name: Option<String>,
        slot: Option<u8>,
    ) -> Self {
        Self::Player {
            side,
            player_id,
            name,
            slot,
        }
    }

    /// Resolve relative roles into a concrete side/player subject.
    pub fn resolve(&self, perspective: &EconomyPerspective) -> Option<ResolvedSubject> {
        match self {
            Self::LocalPlayer => {
                let side = perspective.resolved_local_side()?;
                Some(ResolvedSubject::Player {
                    side,
                    player_id: perspective
                        .local_player_id
                        .clone()
                        .or_else(|| perspective.local_player_name.clone()),
                    name: perspective.local_player_name.clone(),
                    slot: None,
                })
            }
            Self::OwnTeam => Some(ResolvedSubject::Team {
                side: perspective.resolved_local_side()?,
            }),
            Self::EnemyTeam => Some(ResolvedSubject::Team {
                side: perspective.resolved_enemy_side()?,
            }),
            Self::Team { side } => Some(ResolvedSubject::Team { side: *side }),
            Self::Player {
                side,
                player_id,
                name,
                slot,
            } => Some(ResolvedSubject::Player {
                side: *side,
                player_id: player_id.clone(),
                name: name.clone(),
                slot: *slot,
            }),
        }
    }

    /// Whether this subject resolves to a team in the given perspective.
    pub fn resolves_to_team(&self, perspective: &EconomyPerspective) -> bool {
        matches!(
            self.resolve(perspective),
            Some(ResolvedSubject::Team { .. })
        )
    }
}

/// Concrete resolved subject used internally by strategies and forecasts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ResolvedSubject {
    /// A concrete team side.
    Team {
        /// Team side.
        side: Side,
    },
    /// A concrete player on a side.
    Player {
        /// Player side.
        side: Side,
        /// Stable identity key (SteamID64 when resolved).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        player_id: Option<String>,
        /// Display name when known.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Optional zero-based team slot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<u8>,
    },
}

impl ResolvedSubject {
    /// Team side of the subject.
    pub fn side(&self) -> Side {
        match self {
            Self::Team { side } | Self::Player { side, .. } => *side,
        }
    }

    /// Whether this subject is a team rather than an individual player.
    pub fn is_team(&self) -> bool {
        matches!(self, Self::Team { .. })
    }

    /// Stable lookup key for a player subject.
    pub fn player_key(&self) -> Option<String> {
        match self {
            Self::Player {
                player_id, name, ..
            } => normalize_identity_key(player_id.as_deref().or(name.as_deref())),
            Self::Team { .. } => None,
        }
    }

    /// Convert back to a concrete selector.
    pub fn to_subject(&self) -> EconomySubject {
        match self {
            Self::Team { side } => EconomySubject::Team { side: *side },
            Self::Player {
                side,
                player_id,
                name,
                slot,
            } => EconomySubject::Player {
                side: *side,
                player_id: player_id.clone(),
                name: name.clone(),
                slot: *slot,
            },
        }
    }
}

/// Normalize an identity key/name for matching (trimmed lowercase).
pub fn normalize_identity_key(raw: Option<&str>) -> Option<String> {
    raw.map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subjects_resolve_relative_roles_and_preserve_concrete_ones() {
        let perspective = EconomyPerspective {
            local_side: Some(Side::CT),
            local_player_id: Some("local".into()),
            local_player_name: Some("alice".into()),
            enemy_side: None,
        };
        assert_eq!(
            EconomySubject::LocalPlayer.resolve(&perspective),
            Some(ResolvedSubject::Player {
                side: Side::CT,
                player_id: Some("local".into()),
                name: Some("alice".into()),
                slot: None,
            })
        );
        assert_eq!(
            EconomySubject::OwnTeam.resolve(&perspective),
            Some(ResolvedSubject::Team { side: Side::CT })
        );
        assert_eq!(
            EconomySubject::EnemyTeam.resolve(&perspective),
            Some(ResolvedSubject::Team { side: Side::T })
        );
        let explicit = EconomySubject::team(Side::T);
        assert_eq!(
            explicit.resolve(&perspective),
            Some(ResolvedSubject::Team { side: Side::T })
        );
        let manual_only = EconomyPerspective {
            enemy_side: Some(Side::T),
            ..Default::default()
        };
        assert_eq!(
            EconomySubject::EnemyTeam.resolve(&manual_only),
            Some(ResolvedSubject::Team { side: Side::T })
        );
        assert!(EconomySubject::OwnTeam.resolve(&manual_only).is_none());
        assert!(EconomySubject::LocalPlayer.resolve(&manual_only).is_none());
    }

    #[test]
    fn subject_serde_round_trip() {
        let subject = EconomySubject::player(
            Side::T,
            Some("76561198000000003".into()),
            Some("bob".into()),
            Some(2),
        );
        let json = serde_json::to_value(&subject).unwrap();
        assert_eq!(json["kind"], "player");
        assert_eq!(json["side"], "T");
        let round_trip: EconomySubject = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, subject);
        let resolved = subject
            .resolve(&EconomyPerspective::default())
            .expect("concrete subject resolves");
        assert_eq!(resolved.side(), Side::T);
        assert_eq!(resolved.player_key().as_deref(), Some("76561198000000003"));
    }
}
