//! Killfeed ROI segmentation and entity recognition from OCR tokens.
//!
//! Pure, model-independent parsing: takes OCR tokens (boxes/text/confidence)
//! plus optional per-row team-colour hints and produces structured killfeed
//! rows with killer/assists/victim/weapon/markers, row order and confidence.
//! Visual icon matching is handled separately in `vision::icon`.

use super::layout::RoiProfile;
use super::ocr::{
    group_rows, largest_horizontal_gap, normalize_ocr_text, OcrToken, RowGroupConfig,
};
use crate::identity::{IdentityResolution, IdentityResolver, IdentitySide};
use crate::rules::canonical_weapon_key;
use serde::{Deserialize, Serialize};

/// CS2 HUD name colour hint sampled from pixels.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum TeamColorHint {
    /// Blue-ish name (Counter-Terrorist in spectator/HUD colour convention).
    CtBlue,
    /// Yellow/orange-ish name (Terrorist convention).
    TYellow,
    /// Red/other/ambiguous (overlays, kill cards, unknown skin).
    Other,
    /// No reliable colour sample.
    #[default]
    Unknown,
}

impl TeamColorHint {
    /// Convert the HUD colour convention into an identity side hint.
    pub fn side_hint(self) -> Option<IdentitySide> {
        match self {
            TeamColorHint::CtBlue => Some(IdentitySide::CT),
            TeamColorHint::TYellow => Some(IdentitySide::T),
            TeamColorHint::Other | TeamColorHint::Unknown => None,
        }
    }
}

/// Classify an RGB pixel as a team colour hint (pure, conservative).
pub fn classify_team_color_rgb(r: u8, g: u8, b: u8) -> TeamColorHint {
    let (r, g, b) = (r as i32, g as i32, b as i32);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    if max < 70 || (max - min) < 25 {
        return TeamColorHint::Other;
    }
    if b >= r + 25 && b >= g + 5 {
        TeamColorHint::CtBlue
    } else if r >= b + 30 && g >= b + 15 && r >= 110 {
        TeamColorHint::TYellow
    } else {
        TeamColorHint::Other
    }
}

/// Majority-vote team colour from sampled RGB pixels.
pub fn classify_team_color_pixels(pixels: &[(u8, u8, u8)]) -> TeamColorHint {
    let mut blue = 0usize;
    let mut yellow = 0usize;
    let mut other = 0usize;
    for &(r, g, b) in pixels {
        match classify_team_color_rgb(r, g, b) {
            TeamColorHint::CtBlue => blue += 1,
            TeamColorHint::TYellow => yellow += 1,
            TeamColorHint::Other => other += 1,
            TeamColorHint::Unknown => {}
        }
    }
    let colored = blue + yellow + other;
    if colored == 0 {
        return TeamColorHint::Unknown;
    }
    if blue * 10 >= colored * 6 && blue > yellow {
        TeamColorHint::CtBlue
    } else if yellow * 10 >= colored * 6 && yellow > blue {
        TeamColorHint::TYellow
    } else if other * 10 >= colored * 8 {
        TeamColorHint::Other
    } else {
        TeamColorHint::Unknown
    }
}

/// Per-row visual hints computed outside the pure parser (colour sampling or
/// icon-match results).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RowVisualHints {
    /// Killer-side name colour.
    pub killer_color: TeamColorHint,
    /// Victim-side name colour.
    pub victim_color: TeamColorHint,
    /// Optional icon-recognised weapon key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon_icon_guess: Option<String>,
    /// Optional icon-match confidence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon_icon_confidence: Option<f32>,
}

/// Killfeed parser configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillfeedConfig {
    /// Minimum token confidence to include.
    pub min_token_confidence: f32,
    /// Minimum row confidence to emit a structured row.
    pub min_row_confidence: f32,
    /// Maximum characters kept per OCR token.
    pub max_token_chars: usize,
    /// Maximum rows processed per frame.
    pub max_rows: u32,
    /// Row grouping settings.
    pub row_group: RowGroupConfig,
    /// Minimum weapon-icon gap as a factor of median token height.
    pub weapon_gap_height_factor: f32,
    /// Minimum weapon-icon gap as a fraction of frame width.
    pub weapon_gap_width_fraction: f32,
    /// Maximum reasonable gap as a fraction of frame width (larger gaps are
    /// likely a missing half-row / HUD artifact; still split at largest gap).
    pub max_gap_width_fraction: f32,
}

impl Default for KillfeedConfig {
    fn default() -> Self {
        Self {
            min_token_confidence: 0.50,
            min_row_confidence: 0.35,
            max_token_chars: 128,
            max_rows: 8,
            row_group: RowGroupConfig::default(),
            weapon_gap_height_factor: 1.4,
            weapon_gap_width_fraction: 0.018,
            max_gap_width_fraction: 0.35,
        }
    }
}

/// Weapon markers/markers read from text or icons.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct KillfeedMarkers {
    /// Headshot marker observed (`Some(true)`), absent/unknown (`None`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headshot: Option<bool>,
    /// Penetration/wallbang marker observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub penetration: Option<bool>,
    /// Blind/flash assist marker observed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blinded: Option<bool>,
}

/// One structured killfeed row.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillfeedRow {
    /// Row order (0 = topmost).
    pub row_index: u32,
    /// Row center y in frame pixels.
    pub y_center: f32,
    /// Normalized row center y (`y_center / frame_height`).
    pub y_normalized: f32,
    /// Killer display text (raw/cleaned OCR).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killer_text: Option<String>,
    /// Assist display texts if present (`A + B`).
    #[serde(default)]
    pub assists_text: Vec<String>,
    /// Victim display text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_text: Option<String>,
    /// Weapon text if read (OCR) or guessed from icon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon_text: Option<String>,
    /// Canonical weapon key if recognized.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon_canonical: Option<String>,
    /// Marker flags.
    #[serde(default)]
    pub markers: KillfeedMarkers,
    /// Killer name colour hint.
    #[serde(default)]
    pub killer_color: TeamColorHint,
    /// Victim name colour hint.
    #[serde(default)]
    pub victim_color: TeamColorHint,
    /// Resolved killer identity (when resolver supplied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub killer_identity: Option<IdentityResolution>,
    /// Resolved victim identity (when resolver supplied).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub victim_identity: Option<IdentityResolution>,
    /// Resolved assist identities (when resolver supplied).
    #[serde(default)]
    pub assist_identities: Vec<IdentityResolution>,
    /// Row confidence 0..=1 (mean token confidence, penalized for missing
    /// name/weapon or split ambiguity).
    pub confidence: f32,
    /// Raw combined OCR text for the row names (audit evidence; omitted if
    /// not applicable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_text: Option<String>,
    /// Source OCR token indices.
    #[serde(default)]
    pub token_indices: Vec<usize>,
    /// Optional weapon icon-match confidence hint (when supplied externally).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weapon_icon_confidence: Option<f32>,
    /// Row-level warnings/failure-mode notes.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result of killfeed extraction from one frame/ROI.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KillfeedExtraction {
    /// Detected/parsed rows in top-to-bottom order.
    #[serde(default)]
    pub rows: Vec<KillfeedRow>,
    /// Frame width used for geometry.
    pub frame_width: u32,
    /// Frame height used for geometry.
    pub frame_height: u32,
    /// Layout profile identifier.
    pub layout_profile: Option<String>,
    /// Frame-level warnings/failure modes.
    #[serde(default)]
    pub warnings: Vec<String>,
}

impl KillfeedExtraction {
    /// Convert rows to protocol `VisionObservation::KillfeedKill` entries.
    pub fn to_observations(&self) -> Vec<super::VisionObservation> {
        self.rows
            .iter()
            .map(|row| {
                let killer_key = row
                    .killer_identity
                    .as_ref()
                    .filter(|r| r.is_resolved())
                    .and_then(|r| r.key.clone());
                let victim_key = row
                    .victim_identity
                    .as_ref()
                    .filter(|r| r.is_resolved())
                    .and_then(|r| r.key.clone());
                let mut assists = Vec::new();
                let mut assist_keys = Vec::new();
                for (idx, text) in row.assists_text.iter().enumerate() {
                    let identity = row.assist_identities.get(idx);
                    let resolved = identity.filter(|r| r.is_resolved());
                    assists.push(
                        resolved
                            .and_then(|r| r.canonical_name.clone())
                            .unwrap_or_else(|| text.clone()),
                    );
                    if let Some(key) = resolved.and_then(|r| r.key.clone()) {
                        assist_keys.push(key);
                    }
                }
                super::VisionObservation::KillfeedKill {
                    killer: row
                        .killer_identity
                        .as_ref()
                        .filter(|r| r.is_resolved())
                        .and_then(|r| r.canonical_name.clone())
                        .or_else(|| row.killer_text.clone()),
                    victim: row
                        .victim_identity
                        .as_ref()
                        .filter(|r| r.is_resolved())
                        .and_then(|r| r.canonical_name.clone())
                        .or_else(|| row.victim_text.clone()),
                    weapon: row
                        .weapon_canonical
                        .clone()
                        .or_else(|| row.weapon_text.clone()),
                    headshot: row.markers.headshot,
                    confidence: row.confidence,
                    assists,
                    killer_identity_key: killer_key,
                    victim_identity_key: victim_key,
                    assist_identity_keys: assist_keys,
                    penetration: row.markers.penetration,
                    blinded: row.markers.blinded,
                    weapon_icon_confidence: row.weapon_icon_confidence,
                    raw_text: row.raw_text.clone(),
                }
            })
            .collect()
    }
}

/// Parse killfeed rows from OCR tokens.
///
/// `tokens` are assumed to be already restricted to the killfeed ROI but in
/// full-frame pixel coordinates (use `OcrBbox::translated` if OCR ran on a
/// cropped image).
pub fn extract_killfeed(
    tokens: &[OcrToken],
    frame_width: u32,
    frame_height: u32,
    config: &KillfeedConfig,
    visual_hints: &[RowVisualHints],
    resolver: Option<&IdentityResolver>,
    layout_profile: Option<&RoiProfile>,
) -> KillfeedExtraction {
    let mut warnings = Vec::new();
    if frame_width == 0 || frame_height == 0 {
        return KillfeedExtraction {
            rows: Vec::new(),
            frame_width,
            frame_height,
            layout_profile: layout_profile.map(|p| p.id.clone()),
            warnings: vec!["invalid frame dimensions".to_string()],
        };
    }
    let usable: Vec<(usize, OcrToken)> = tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| t.is_usable(config.min_token_confidence, config.max_token_chars))
        .map(|(i, t)| (i, t.clone()))
        .collect();
    if usable.is_empty() {
        warnings.push("no usable OCR tokens in killfeed ROI; rows dropped".to_string());
        return KillfeedExtraction {
            rows: Vec::new(),
            frame_width,
            frame_height,
            layout_profile: layout_profile.map(|p| p.id.clone()),
            warnings,
        };
    }
    let indices: Vec<usize> = usable.iter().map(|(i, _)| *i).collect();
    let local_tokens: Vec<OcrToken> = usable.iter().map(|(_, t)| t.clone()).collect();
    let row_groups = group_rows(&local_tokens, &config.row_group);
    if row_groups.is_empty() {
        warnings.push("no OCR rows grouped in killfeed ROI".to_string());
    }
    let mut rows = Vec::new();
    for (row_index, group) in row_groups.iter().take(config.max_rows as usize).enumerate() {
        let group_tokens: Vec<(usize, OcrToken)> = group
            .token_indices
            .iter()
            .filter_map(|&local_idx| {
                local_tokens
                    .get(local_idx)
                    .cloned()
                    .map(|t| (indices[local_idx], t))
            })
            .collect();
        let original_indices: Vec<usize> = group_tokens.iter().map(|(i, _)| *i).collect();
        let row_tokens: Vec<OcrToken> = group_tokens.iter().map(|(_, t)| t.clone()).collect();
        let mut warnings_row = Vec::new();
        let parsed = parse_row(
            &row_tokens,
            row_index as u32,
            group,
            frame_width,
            frame_height,
            config,
            visual_hints.get(row_index),
            resolver,
            &mut warnings_row,
        );
        if parsed.confidence < config.min_row_confidence {
            warnings.push(format!(
                "killfeed row {} dropped: confidence {:.2} below threshold",
                row_index + 1,
                parsed.confidence
            ));
            continue;
        }
        let mut row = parsed;
        row.token_indices = original_indices;
        let _ = warnings_row;
        rows.push(row);
    }
    if rows.is_empty() && !row_groups.is_empty() {
        warnings.push("all grouped rows rejected by confidence gate".to_string());
    }
    KillfeedExtraction {
        rows,
        frame_width,
        frame_height,
        layout_profile: layout_profile.map(|p| p.id.clone()),
        warnings,
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_row(
    tokens: &[OcrToken],
    row_index: u32,
    group: &super::ocr::RowGroup,
    frame_width: u32,
    frame_height: u32,
    config: &KillfeedConfig,
    visual: Option<&RowVisualHints>,
    resolver: Option<&IdentityResolver>,
    warnings: &mut Vec<String>,
) -> KillfeedRow {
    let mean_conf = if tokens.is_empty() {
        0.0
    } else {
        tokens.iter().map(|t| t.confidence).sum::<f32>() / tokens.len() as f32
    };

    // Extract explicit weapon text tokens and marker tokens from the row.
    let mut weapon_text: Option<String> = None;
    let mut markers = KillfeedMarkers::default();
    let mut remaining: Vec<OcrToken> = Vec::new();
    for token in tokens {
        let text = token.normalized_text();
        let lower = text.to_ascii_lowercase();
        let canonical = canonical_weapon_text(&lower);
        let is_marker = detect_marker_token(&lower, &mut markers);
        if is_marker {
            continue;
        }
        if let Some(canon) = canonical {
            // Only treat as weapon text when the token is primarily the
            // weapon alias (not a player name containing it as substring).
            if is_weapon_like_token(&lower, &canon) {
                if weapon_text.is_none() {
                    weapon_text = Some(text);
                }
                continue;
            }
        }
        if is_noise_token(&text) {
            continue;
        }
        remaining.push(token.clone());
    }
    if let Some(hint) = visual {
        if weapon_text.is_none() {
            if let Some(guess) = &hint.weapon_icon_guess {
                weapon_text = Some(guess.clone());
            }
        }
    }
    let weapon_canonical = weapon_text.as_deref().and_then(canonical_weapon_text);

    let raw_text: Option<String> = if remaining.is_empty() {
        None
    } else {
        let mut ordered = remaining.clone();
        ordered.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
        Some(
            ordered
                .iter()
                .map(|t| t.normalized_text())
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" "),
        )
    };
    let roster_split = if remaining.is_empty() {
        None
    } else {
        let mut ordered = remaining.clone();
        ordered.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
        let combined = ordered
            .iter()
            .map(|t| t.normalized_text())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        resolver.and_then(|r| roster_mention_split(&combined, r))
    };
    let (killer_text, assists_text, victim_text) = if let Some((k, a, v)) = roster_split {
        warnings.push("roster mention split of merged OCR text".to_string());
        if v.is_none() {
            warnings.push("assist marker present but victim name unread in OCR".to_string());
        }
        (k, a, v)
    } else if remaining.is_empty() {
        warnings.push("row had no name tokens after filtering".to_string());
        (None, Vec::new(), None)
    } else if remaining.len() == 1 {
        let combined = remaining[0].normalized_text();
        warnings.push("merged single-token row split heuristically".to_string());
        parse_combined_text(&combined, resolver, warnings)
    } else {
        let mut sorted = remaining.clone();
        sorted.sort_by(|a, b| a.bbox.x.total_cmp(&b.bbox.x));
        let median_height = median_of(sorted.iter().map(|t| t.bbox.h).collect());
        let gap_threshold = (median_height * config.weapon_gap_height_factor)
            .max(frame_width as f32 * config.weapon_gap_width_fraction);
        let max_gap = frame_width as f32 * config.max_gap_width_fraction;
        match largest_horizontal_gap(&sorted) {
            Some((gap, split)) if gap >= gap_threshold && gap <= max_gap && split >= 1 => {
                let left_text = sorted[..split]
                    .iter()
                    .map(|t| t.normalized_text())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let right_text = sorted[split..]
                    .iter()
                    .map(|t| t.normalized_text())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                let (killer, assists) = parse_killer_side_text(&left_text, warnings);
                let victim = clean_name(&right_text);
                if killer.is_none() {
                    warnings.push("weapon-gap split produced no killer".to_string());
                }
                if victim.is_none() {
                    warnings.push("weapon-gap split produced no victim".to_string());
                }
                (killer, assists, victim)
            }
            _ => {
                let combined = sorted
                    .iter()
                    .map(|t| t.normalized_text())
                    .filter(|t| !t.is_empty())
                    .collect::<Vec<_>>()
                    .join(" ");
                warnings.push("row OCR merged across weapon icon (no usable gap)".to_string());
                parse_combined_text(&combined, resolver, warnings)
            }
        }
    };

    let killer_color = visual.map(|v| v.killer_color).unwrap_or_default();
    let victim_color = visual.map(|v| v.victim_color).unwrap_or_default();

    let killer_identity = match (&killer_text, resolver) {
        (Some(text), Some(resolver)) => {
            Some(resolver.resolve_with_tag_fallback(text, killer_color.side_hint()))
        }
        _ => None,
    };
    let victim_identity = match (&victim_text, resolver) {
        (Some(text), Some(resolver)) => {
            Some(resolver.resolve_with_tag_fallback(text, victim_color.side_hint()))
        }
        _ => None,
    };
    let assist_identities: Vec<IdentityResolution> = match resolver {
        Some(resolver) => assists_text
            .iter()
            .map(|text| resolver.resolve_with_tag_fallback(text, killer_color.side_hint()))
            .collect(),
        None => Vec::new(),
    };

    let mut confidence = mean_conf;
    if killer_text.is_none() || victim_text.is_none() {
        confidence *= 0.6;
    }
    if killer_text.is_some()
        && victim_text.is_some()
        && *killer_text.as_ref().unwrap() == *victim_text.as_ref().unwrap()
    {
        warnings.push("killer and victim text are identical".to_string());
        confidence *= 0.5;
        // Common kill-card / duplicated-token artifact.
        return KillfeedRow {
            row_index,
            y_center: group.y_center,
            y_normalized: group.y_center / frame_height.max(1) as f32,
            killer_text,
            assists_text,
            victim_text: None,
            weapon_text,
            weapon_canonical,
            markers,
            killer_color,
            victim_color,
            killer_identity: None,
            victim_identity: None,
            assist_identities: Vec::new(),
            confidence,
            weapon_icon_confidence: visual.and_then(|v| v.weapon_icon_confidence),
            raw_text: None,
            token_indices: Vec::new(),
            warnings: std::mem::take(warnings),
        };
    }
    // Penalize rows whose OCR token boxes contain only one merged token: name
    // boundaries rely more on text heuristics (and may be wrong).
    if tokens.len() == 1 {
        confidence *= 0.85;
    }
    KillfeedRow {
        row_index,
        y_center: group.y_center,
        y_normalized: group.y_center / frame_height.max(1) as f32,
        killer_text,
        assists_text,
        victim_text,
        weapon_text,
        weapon_canonical,
        markers,
        killer_color,
        victim_color,
        killer_identity,
        victim_identity,
        assist_identities,
        confidence,
        weapon_icon_confidence: visual.and_then(|v| v.weapon_icon_confidence),
        raw_text,
        token_indices: Vec::new(),
        warnings: std::mem::take(warnings),
    }
}

fn median_of(mut values: Vec<f32>) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    values[values.len() / 2]
}

fn is_noise_token(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return true;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
    {
        // Standalone '+' is handled by parse_killer_side_text/combined parser;
        // a lone punctuation artifact like '|' or ']' is noise.
        return trimmed != "+";
    }
    // Single-character OCR noise (weapon-icon fragments / row-edge junk);
    // real CS2 names and markers are never a lone letter/digit.
    if trimmed.chars().count() == 1 {
        return true;
    }
    // HUD/scoreboard numeric noise (money values, statistics) can overlap the
    // killfeed ROI geometry; names are not pure digits or `$1234` values.
    if trimmed.starts_with('$') || trimmed.starts_with('€') || trimmed.starts_with('£') {
        return true;
    }
    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    !compact.is_empty()
        && compact
            .chars()
            .all(|c| c.is_ascii_digit() || matches!(c, '%' | ':' | '.'))
}

fn detect_marker_token(lower: &str, markers: &mut KillfeedMarkers) -> bool {
    match normalize_marker_token(lower).as_str() {
        "hs" | "headshot" | "hshot" => {
            markers.headshot = Some(true);
            true
        }
        "pen" | "penetrated" | "wallbang" => {
            markers.penetration = Some(true);
            true
        }
        "blind" | "blinded" | "flashed" | "flash" => {
            markers.blinded = Some(true);
            true
        }
        _ => false,
    }
}

/// Normalize a potential marker token for punctuation/case-insensitive
/// matching (`HS!`, `Pen.`, `HEADSHOT`, `wall-bang` -> compact aliases).
fn normalize_marker_token(lower: &str) -> String {
    lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn is_marker_text(text: &str) -> bool {
    let mut markers = KillfeedMarkers::default();
    detect_marker_token(text, &mut markers)
}

/// Map common CS2 weapon aliases (including OCR-confusable spellings) to
/// canonical keys.
pub fn canonical_weapon_text(raw: &str) -> Option<String> {
    let cleaned = raw
        .trim()
        .to_ascii_lowercase()
        .replace(['_', ' '], "-")
        .replace("—", "-");
    let compact: String = cleaned
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact.is_empty() {
        return None;
    }
    // OCR-confusable replacements only when the compact token is short and
    // matches a known alias set below.
    let alias = match compact.as_str() {
        "ak47" | "ak" | "ak74" | "akm" => "ak47",
        "m4a4" | "m4" => "m4a4",
        "m4a1s" | "m4a1" | "m4a1silencer" | "ma1s" => "m4a1_s",
        "awp" | "avp" => "awp",
        "deagle" | "deserteagle" => "deagle",
        "usp" | "usps" | "uspsilencer" => "usp_s",
        "glock" | "glock18" => "glock",
        "p2000" => "p2000",
        "p250" => "p250",
        "fiveseven" | "fivesevn" | "57" => "fiveseven",
        "tec9" => "tec9",
        "dualberettas" | "elite" | "berettas" => "dualberettas",
        "cz75" | "cz75a" | "cz75auto" => "cz75_auto",
        "revolver" | "r8" | "r8revolver" => "revolver",
        "mp9" => "mp9",
        "mac10" => "mac10",
        "mp7" => "mp7",
        "mp5sd" | "mp5" => "mp5sd",
        "ump45" | "ump" => "ump45",
        "p90" => "p90",
        "bizon" => "bizon",
        "galil" | "galilar" => "galil",
        "famas" => "famas",
        "aug" => "aug",
        "sg556" | "sg553" | "sg" => "sg556",
        "scout" | "ssg08" => "ssg08",
        "g3sg1" => "g3sg1",
        "scar20" => "scar20",
        "xm1014" => "xm1014",
        "mag7" => "mag7",
        "nova" => "nova",
        "sawedoff" => "sawedoff",
        "m249" => "m249",
        "negev" => "negev",
        "taser" | "zeus" | "zeusx27" => "taser",
        "knife" | "melee" | "knifet" | "knifect" => "knife",
        "knifebayonet" | "bayonet" => "knife_bayonet",
        "knifekarambit" | "karambit" => "knife_karambit",
        "knifebutterfly" | "butterfly" => "knife_butterfly",
        "knifem9" | "knifem9bayonet" | "m9bayonet" => "knife_m9_bayonet",
        "knifeursus" | "ursus" => "knife_ursus",
        "c4" | "bomb" => "c4",
        "flashbang" | "flash" => "flashbang",
        "smoke" | "smokegrenade" => "smokegrenade",
        "hegrenade" | "he" | "frag" => "hegrenade",
        "molotov" => "molotov",
        "incendiary" | "incgrenade" | "inc" => "incendiary",
        "decoy" => "decoy",
        _ => {
            // Fallback to the shared rules canonicalizer only for exact ASCII
            // weapon-like tokens, not arbitrary player names.
            if compact.len() <= 18
                && compact.chars().all(|c| c.is_ascii_alphanumeric())
                && (compact.contains("knife") || compact.contains("weapon"))
            {
                let key = canonical_weapon_key(&cleaned);
                if !key.is_empty() {
                    return Some(key);
                }
            }
            return None;
        }
    };
    Some(alias.to_string())
}

fn is_weapon_like_token(lower: &str, canonical: &str) -> bool {
    // Single-token exact alias or common separator variants; avoid names such
    // as "ak47pro" or "KnifeGod".
    let compact: String = lower
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let canon_compact: String = canonical
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    if compact == canon_compact {
        return true;
    }
    matches!(
        lower.trim(),
        "ak-47"
            | "m4a1-s"
            | "m4a1-silencer"
            | "desert eagle"
            | "mp5-sd"
            | "galil ar"
            | "mag-7"
            | "sawed-off"
            | "knife"
            | "knife bayonet"
            | "knife karambit"
            | "knife butterfly"
            | "knife m9 bayonet"
            | "knife ursus"
            | "usp-s"
            | "p2000"
            | "cz75"
            | "cz75-auto"
    )
}

fn clean_name(raw: &str) -> Option<String> {
    let mut text = normalize_ocr_text(raw);
    // Strip dangling '+' separators and punctuation-only edges.
    while text.starts_with('+') || text.starts_with('|') {
        text = text.trim_start_matches(['+', '|', ' ']).to_string();
    }
    while text.ends_with('+') || text.ends_with('|') {
        text = text.trim_end_matches(['+', '|', ' ']).to_string();
    }
    let trimmed = text.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .all(|c| c.is_ascii_punctuation() || c.is_whitespace())
        || trimmed.chars().count() > 64
    {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn parse_killer_side_text(text: &str, warnings: &mut Vec<String>) -> (Option<String>, Vec<String>) {
    let normalized = normalize_ocr_text(text);
    let plus_count = normalized.matches('+').count();
    if plus_count == 0 {
        return (clean_name(&normalized), Vec::new());
    }
    let parts: Vec<&str> = normalized.split('+').collect();
    let killer = clean_name(parts[0]);
    let mut assists = Vec::new();
    for part in parts.iter().skip(1) {
        if let Some(name) = clean_name(part) {
            if Some(&name) == killer.as_ref() {
                warnings.push("duplicate assist text equal to killer".to_string());
                continue;
            }
            assists.push(name);
        }
    }
    (killer, assists)
}

/// Parse a row merged into a single OCR text string.
///
/// Heuristics (conservative, auditable):
/// - `+` splits killer from assists;
/// - trailing name unit = victim (a leading `[TAG]` token attaches to the
///   following name token);
/// - remaining middle name unit(s) = assists.
fn parse_combined_text(
    raw: &str,
    resolver: Option<&IdentityResolver>,
    warnings: &mut Vec<String>,
) -> (Option<String>, Vec<String>, Option<String>) {
    let mut text = normalize_ocr_text(raw);
    if text.is_empty() {
        return (None, Vec::new(), None);
    }
    // Remove explicit marker words from the merged text.
    let mut tokens: Vec<String> = text.split_whitespace().map(ToString::to_string).collect();
    // Remove weapon-looking words (only if not the only token).
    if tokens.len() > 2 {
        let mut filtered = Vec::new();
        for token in tokens.drain(..) {
            let lower = token.to_ascii_lowercase();
            if is_marker_text(&lower) {
                continue;
            }
            if let Some(canon) = canonical_weapon_text(&lower) {
                if is_weapon_like_token(&lower, &canon) {
                    continue;
                }
            }
            filtered.push(token);
        }
        tokens = filtered;
    }
    text = tokens.join(" ");
    if text.is_empty() {
        return (None, Vec::new(), None);
    }

    if let Some(resolver) = resolver {
        if let Some((killer, assists, victim)) = roster_mention_split(raw, resolver) {
            warnings.push("roster mention split of merged OCR text".to_string());
            return (killer, assists, victim);
        }
    }
    let (killer_part, rest_part) = match text.split_once('+') {
        Some((left, right)) => (left.trim().to_string(), right.trim().to_string()),
        None => (String::new(), text.clone()),
    };

    if killer_part.is_empty() {
        // No '+': split into display-name units; last unit = victim, first =
        // killer, middle = assists.
        let units = split_name_units(&rest_part);
        if units.is_empty() {
            return (None, Vec::new(), None);
        }
        if units.len() == 1 {
            // Single name cannot be both killer and victim.
            warnings
                .push("single merged name token cannot be split into killer/victim".to_string());
            return (None, Vec::new(), None);
        }
        let victim = clean_name(&units[units.len() - 1]);
        let killer = clean_name(&units[0]);
        let assists = if units.len() > 2 {
            units[1..units.len() - 1]
                .iter()
                .filter_map(|u| clean_name(u))
                .collect()
        } else {
            Vec::new()
        };
        return (killer, assists, victim);
    }

    let killer = clean_name(&killer_part);
    let units = split_name_units(&rest_part);
    if units.is_empty() {
        // Maybe "+ [TAG] Victim" only? no assist, rest is victim.
        return (killer, Vec::new(), clean_name(&rest_part));
    }
    let victim = clean_name(&units[units.len() - 1]);
    let mut assists = Vec::new();
    for unit in &units[..units.len().saturating_sub(1)] {
        if let Some(name) = clean_name(unit) {
            if Some(&name) == killer.as_ref() {
                continue;
            }
            assists.push(name);
        }
    }
    (killer, assists, victim)
}

/// Split merged OCR text using known roster mentions (first -> killer,
/// middle -> assists, last -> victim). Requires at least two distinct known
/// profiles; otherwise returns None so the generic heuristic runs.
fn has_unexplained_name_content(raw: &str, mentions: &[crate::identity::NameMention]) -> bool {
    let chars: Vec<char> = raw.chars().collect();
    let mut covered = vec![false; chars.len()];
    let mut cursor = 0usize;
    for m in mentions {
        let needle: Vec<char> = m.raw_text.chars().collect();
        if needle.is_empty() {
            continue;
        }
        let mut found = None;
        let mut start = cursor;
        while start + needle.len() <= chars.len() {
            if chars[start..start + needle.len()] == needle[..] {
                found = Some(start);
                break;
            }
            start += 1;
        }
        if let Some(pos) = found {
            for flag in covered.iter_mut().skip(pos).take(needle.len()) {
                *flag = true;
            }
            cursor = pos + needle.len();
        }
    }
    // Uncovered characters retaining their raw indices so attached tag/noise
    // fragments can be distinguished from independent unknown names.
    let mut leftover: Vec<(usize, char)> = Vec::new();
    for (idx, ch) in chars.iter().copied().enumerate() {
        if !covered[idx] {
            leftover.push((idx, ch));
        }
    }
    // Strip complete `[...]` tags from leftover while keeping unmatched `]`
    // or unclosed `[` fragments as visible noise tokens.
    let mut without_tags: Vec<(usize, char)> = Vec::new();
    let mut in_tag_buf: Vec<(usize, char)> = Vec::new();
    let mut in_tag = false;
    for (idx, ch) in leftover {
        if in_tag {
            in_tag_buf.push((idx, ch));
            if ch == ']' {
                in_tag_buf.clear();
                in_tag = false;
            }
            continue;
        }
        if ch == '[' {
            in_tag = true;
            in_tag_buf.clear();
            in_tag_buf.push((idx, ch));
            continue;
        }
        without_tags.push((idx, ch));
    }
    if in_tag {
        without_tags.extend(in_tag_buf);
    }
    // Split into whitespace-separated tokens with their raw index ranges.
    // Covered mentions break tokens too, so `donk666` between `+]` and
    // `MBAPPEEEK` never glues the leftover fragments into one token.
    let mut token: Vec<(usize, char)> = Vec::new();
    let mut tokens: Vec<Vec<(usize, char)>> = Vec::new();
    let mut last_idx: Option<usize> = None;
    for item in without_tags {
        let gap = last_idx.map(|p| p + 1 != item.0).unwrap_or(false);
        if (item.1.is_whitespace() || gap) && !token.is_empty() {
            tokens.push(std::mem::take(&mut token));
        }
        if item.1.is_whitespace() {
            last_idx = None;
        } else {
            token.push(item);
            last_idx = Some(item.0);
        }
    }
    if !token.is_empty() {
        tokens.push(token);
    }
    for token in tokens {
        let token_text: String = token.iter().map(|(_, c)| *c).collect();
        let lower = token_text.to_ascii_lowercase();
        let lower = lower.trim_matches(|c: char| !c.is_alphanumeric());
        if lower.is_empty() {
            continue;
        }
        if lower.chars().all(|c| c == '+') || lower == "|" {
            continue;
        }
        if is_marker_text(lower) {
            continue;
        }
        if canonical_weapon_text(lower).is_some() {
            continue;
        }
        if lower.chars().filter(|c| c.is_alphanumeric()).count() < 2 {
            continue;
        }
        // Attached OCR tag/pipe noise glued to a covered roster mention (e.g.
        // `Ex3rciceopNok]` or `donk666MBAPPEEEK|`) is not an independent name.
        let start = token.first().map(|(i, _)| *i).unwrap_or(0);
        let end = token.last().map(|(i, _)| *i).unwrap_or(start);
        let has_tag_noise = token_text
            .chars()
            .any(|c| matches!(c, '[' | ']' | '|' | '(' | ')'));
        if has_tag_noise {
            let adjacent_strict =
                (start > 0 && covered[start - 1]) || (end + 1 < chars.len() && covered[end + 1]);
            let mut prev = start;
            let mut adjacent_prev = false;
            while prev > 0 {
                prev -= 1;
                if chars[prev].is_whitespace() {
                    continue;
                }
                adjacent_prev = covered[prev];
                break;
            }
            let mut next = end + 1;
            let mut adjacent_next = false;
            while next < chars.len() {
                if chars[next].is_whitespace() {
                    next += 1;
                    continue;
                }
                adjacent_next = covered[next];
                break;
            }
            if adjacent_strict || adjacent_prev || adjacent_next {
                continue;
            }
        }
        // Remaining alphanumeric name-like content is unexplained.
        return true;
    }
    false
}

fn roster_mention_split(
    raw: &str,
    resolver: &IdentityResolver,
) -> Option<(Option<String>, Vec<String>, Option<String>)> {
    let mentions = resolver.find_mentions(raw);
    if mentions.len() < 2 {
        return None;
    }
    let mut distinct = std::collections::BTreeSet::new();
    for m in &mentions {
        distinct.insert(m.profile_key.clone());
    }
    if distinct.len() < 2 {
        return None;
    }
    // Require the mentions to explain all name-like OCR content (tags,
    // separators and weapon/marker aliases are allowed leftovers). Otherwise
    // an unknown player/assist would be silently dropped or misassigned.
    if has_unexplained_name_content(raw, &mentions) {
        return None;
    }
    let clean = |m: &crate::identity::NameMention| -> Option<String> {
        let t = normalize_ocr_text(&m.raw_text);
        let t = t.trim().trim_matches(['+', '|', ' ']).trim();
        if t.is_empty() {
            Some(m.canonical_name.clone())
        } else {
            Some(t.to_string())
        }
    };
    let killer = clean(mentions.first()?)?;
    // A `+` denotes an assist; with only two mentions after OCR loss the
    // second is the assist and the victim was not read — do not promote the
    // assist to victim.
    if mentions.len() == 2 && raw.contains('+') {
        let assist = clean(mentions.last()?)?;
        if assist == killer {
            return None;
        }
        return Some((Some(killer), vec![assist], None));
    }
    let victim = clean(mentions.last()?)?;
    let mut assists = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    seen.insert(mentions.first()?.profile_key.clone());
    for m in &mentions[1..mentions.len() - 1] {
        if let Some(name) = clean(m) {
            if seen.insert(m.profile_key.clone()) {
                assists.push(name);
            }
        }
    }
    if killer == victim {
        return None;
    }
    Some((Some(killer), assists, Some(victim)))
}

/// Split a name sequence into display-name units, attaching leading `[TAG]`
/// and small symbol/emblem tokens to the following name.
fn split_name_units(text: &str) -> Vec<String> {
    let raw_tokens: Vec<&str> = text.split_whitespace().collect();
    let mut units: Vec<String> = Vec::new();
    let mut prefix: Vec<&str> = Vec::new();
    for token in raw_tokens {
        let is_tag_start = token.starts_with('[') && !token.contains(']');
        let is_tag_complete = token.starts_with('[') && token.ends_with(']');
        let is_symbol = token
            .chars()
            .all(|c| !c.is_alphanumeric() && !matches!(c, '[' | ']'));
        if is_tag_start || is_tag_complete || is_symbol {
            prefix.push(token);
            if is_tag_complete && token.contains(']') {
                // Keep as prefix; next alphanumeric token completes the unit.
            }
            continue;
        }
        let mut unit = String::new();
        for p in prefix.drain(..) {
            if !unit.is_empty() {
                unit.push(' ');
            }
            unit.push_str(p);
        }
        if !unit.is_empty() {
            unit.push(' ');
        }
        unit.push_str(token);
        units.push(unit);
    }
    if !prefix.is_empty() {
        // Trailing tag-only fragment attaches to previous unit or becomes its
        // own unit (usually OCR noise).
        if let Some(last) = units.last_mut() {
            for p in prefix {
                last.push(' ');
                last.push_str(p);
            }
        } else {
            units.push(prefix.join(" "));
        }
    }
    units
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::ocr::OcrBbox;

    fn tok(text: &str, conf: f32, x: f32, y: f32, w: f32, h: f32) -> OcrToken {
        OcrToken::new(text, conf, OcrBbox::new(x, y, w, h))
    }

    fn test_resolver() -> IdentityResolver {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "certa1n", Some(IdentitySide::CT));
        resolver.add_gsi_profile("2", "Ex3rcice", Some(IdentitySide::CT));
        resolver.add_gsi_profile("3", "Shten1k", Some(IdentitySide::T));
        resolver.add_gsi_profile("4", "donk666", Some(IdentitySide::T));
        resolver.add_gsi_profile("5", "Kazior1", Some(IdentitySide::T));
        resolver.add_gsi_profile("6", "ant3k--", Some(IdentitySide::T));
        resolver
    }

    #[test]
    fn color_classification_works_for_cs2_hud_colors() {
        assert_eq!(
            classify_team_color_rgb(100, 150, 210),
            TeamColorHint::CtBlue
        );
        assert_eq!(
            classify_team_color_rgb(225, 196, 105),
            TeamColorHint::TYellow
        );
        assert_eq!(classify_team_color_rgb(40, 40, 40), TeamColorHint::Other);
        let blue = classify_team_color_pixels(&[(100, 150, 210), (90, 140, 200), (10, 10, 10)]);
        assert_eq!(blue, TeamColorHint::CtBlue);
    }

    #[test]
    fn parses_rows_with_weapon_gap_and_assist() {
        let tokens = vec![
            tok("certa1n", 0.95, 80.0, 60.0, 50.0, 12.0),
            tok("+", 0.9, 135.0, 60.0, 8.0, 12.0),
            tok("Ex3rcice", 0.9, 148.0, 60.0, 55.0, 12.0),
            tok("Shten1k", 0.92, 310.0, 60.0, 55.0, 12.0),
            tok("Kazior1", 0.9, 60.0, 95.0, 50.0, 12.0),
            tok("ant3k--", 0.9, 300.0, 95.0, 60.0, 12.0),
        ];
        let hints = vec![
            RowVisualHints {
                killer_color: TeamColorHint::CtBlue,
                victim_color: TeamColorHint::TYellow,
                weapon_icon_guess: None,
                weapon_icon_confidence: None,
            },
            RowVisualHints {
                killer_color: TeamColorHint::TYellow,
                victim_color: TeamColorHint::TYellow,
                weapon_icon_guess: None,
                weapon_icon_confidence: None,
            },
        ];
        let resolver = test_resolver();
        let out = extract_killfeed(
            &tokens,
            1366,
            768,
            &KillfeedConfig::default(),
            &hints,
            Some(&resolver),
            None,
        );
        assert_eq!(out.rows.len(), 2);
        assert_eq!(out.rows[0].killer_text.as_deref(), Some("certa1n"));
        assert_eq!(out.rows[0].assists_text, vec!["Ex3rcice"]);
        assert_eq!(out.rows[0].victim_text.as_deref(), Some("Shten1k"));
        assert_eq!(out.rows[0].killer_color, TeamColorHint::CtBlue);
        assert_eq!(
            out.rows[0]
                .killer_identity
                .as_ref()
                .and_then(|r| r.canonical_name.as_deref()),
            Some("certa1n")
        );
        assert!(out.rows[1].killer_text.is_some());
        assert!(out.rows[1].victim_text.is_some());
        // Row 2 has same T/T colour, which is fine for an unfamiliar
        // frame (no side gating if both same? resolver CT/T gating applies).
    }

    #[test]
    fn roster_mention_split_tolerates_attached_ocr_tag_noise() {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "certa1n", Some(IdentitySide::CT));
        resolver.add_gsi_profile("2", "[MBAPPEEEK] Ex3rcice", Some(IdentitySide::CT));
        resolver.add_gsi_profile("3", "[добрячок] Shten1k", Some(IdentitySide::T));
        resolver.add_gsi_profile("4", "[..♥] donk666", Some(IdentitySide::T));
        resolver.add_gsi_profile("5", "Kazior1", Some(IdentitySide::T));

        let (k, a, v) =
            roster_mention_split("certa1n + [MBAPPEEEK] Ex3rciceopNok] Shten1k", &resolver)
                .expect("attached tag noise should not block roster split");
        assert_eq!(k.as_deref(), Some("certa1n"));
        assert_eq!(a, vec!["[MBAPPEEEK] Ex3rcice"]);
        assert_eq!(v.as_deref(), Some("Shten1k"));

        let (k, a, v) = roster_mention_split("Kazior1 +]donk666MBAPPEEEK| Ex3rcice", &resolver)
            .expect("attached pipe/tag noise should not block roster split");
        assert_eq!(k.as_deref(), Some("Kazior1"));
        assert_eq!(a, vec!["donk666"]);
        assert_eq!(v.as_deref(), Some("Ex3rcice"));

        // Unknown independent name content still blocks the roster split.
        assert!(roster_mention_split("certa1n + UnknownPlayer Shten1k", &resolver).is_none());
    }

    #[test]
    fn parses_merged_single_token_row() {
        let tokens = vec![tok(
            "certa1n + [MBAPPEE] Ex3rcice [paok] Shten1k",
            0.88,
            100.0,
            60.0,
            200.0,
            12.0,
        )];
        let resolver = test_resolver();
        let out = extract_killfeed(
            &tokens,
            1366,
            768,
            &KillfeedConfig::default(),
            &[],
            Some(&resolver),
            None,
        );
        assert_eq!(out.rows.len(), 1);
        let row = &out.rows[0];
        assert_eq!(row.killer_text.as_deref(), Some("certa1n"));
        assert_eq!(row.assists_text, vec!["[MBAPPEE] Ex3rcice"]);
        assert_eq!(row.victim_text.as_deref(), Some("[paok] Shten1k"));
        assert!(row.warnings.iter().any(|w| w.contains("merged")));
    }

    #[test]
    fn parses_merged_without_plus() {
        let (k, a, v) = parse_combined_text("Kazior1 [MBAPPEE] Ex3rcice", None, &mut Vec::new());
        assert_eq!(k.as_deref(), Some("Kazior1"));
        assert!(a.is_empty());
        assert_eq!(v.as_deref(), Some("[MBAPPEE] Ex3rcice"));
    }

    #[test]
    fn weapon_text_aliases_and_markers() {
        assert_eq!(canonical_weapon_text("AK-47").as_deref(), Some("ak47"));
        assert_eq!(canonical_weapon_text("M4A1-S").as_deref(), Some("m4a1_s"));
        assert_eq!(
            canonical_weapon_text("Desert Eagle").as_deref(),
            Some("deagle")
        );
        assert_eq!(canonical_weapon_text("P2000").as_deref(), Some("p2000"));
        assert_eq!(
            canonical_weapon_text("CZ75-Auto").as_deref(),
            Some("cz75_auto")
        );
        assert_eq!(canonical_weapon_text("knife").as_deref(), Some("knife"));
        assert_eq!(
            canonical_weapon_text("Knife M9 Bayonet").as_deref(),
            Some("knife_m9_bayonet")
        );
        let tokens = vec![
            tok("certa1n", 0.95, 100.0, 60.0, 50.0, 12.0),
            tok("AK-47", 0.9, 170.0, 60.0, 30.0, 12.0),
            tok("HS!", 0.9, 205.0, 60.0, 14.0, 12.0),
            tok("donk666", 0.95, 280.0, 60.0, 55.0, 12.0),
        ];
        let out = extract_killfeed(
            &tokens,
            1366,
            768,
            &KillfeedConfig::default(),
            &[],
            None,
            None,
        );
        assert_eq!(out.rows.len(), 1);
        assert_eq!(out.rows[0].weapon_canonical.as_deref(), Some("ak47"));
        assert_eq!(out.rows[0].markers.headshot, Some(true));
        assert_eq!(out.rows[0].victim_text.as_deref(), Some("donk666"));
        // Punctuation-tolerant marker aliases and weapon names are not names.
        for (token, pump) in [("PEN.", true), ("Wall-bang", true), ("Blinded!", false)] {
            let toks = vec![
                tok("certa1n", 0.95, 100.0, 60.0, 50.0, 12.0),
                tok(token, 0.9, 170.0, 60.0, 30.0, 12.0),
                tok("donk666", 0.95, 280.0, 60.0, 55.0, 12.0),
            ];
            let row = extract_killfeed(
                &toks,
                1366,
                768,
                &KillfeedConfig::default(),
                &[],
                None,
                None,
            )
            .rows
            .remove(0);
            assert_eq!(row.victim_text.as_deref(), Some("donk666"));
            if pump {
                assert_eq!(row.markers.penetration, Some(true));
            } else {
                assert_eq!(row.markers.blinded, Some(true));
            }
        }
    }

    #[test]
    fn unknown_names_stay_unresolved_and_are_never_fabricated() {
        let tokens = vec![
            tok("MysteryPlayer", 0.95, 100.0, 60.0, 70.0, 12.0),
            tok("OtherUnknown", 0.94, 300.0, 60.0, 70.0, 12.0),
        ];
        let resolver = test_resolver();
        let out = extract_killfeed(
            &tokens,
            1366,
            768,
            &KillfeedConfig::default(),
            &[],
            Some(&resolver),
            None,
        );
        assert_eq!(out.rows.len(), 1);
        let row = &out.rows[0];
        assert_eq!(row.killer_text.as_deref(), Some("MysteryPlayer"));
        assert_eq!(row.victim_text.as_deref(), Some("OtherUnknown"));
        for identity in [&row.killer_identity, &row.victim_identity] {
            let identity = identity.as_ref().expect("resolver result present");
            assert!(!identity.is_resolved());
            assert!(identity.key.is_none());
            assert!(identity.canonical_name.is_none());
        }
        let observations = out.to_observations();
        assert_eq!(observations.len(), 1);
        match &observations[0] {
            crate::vision::VisionObservation::KillfeedKill {
                killer,
                victim,
                killer_identity_key,
                victim_identity_key,
                ..
            } => {
                assert_eq!(killer.as_deref(), Some("MysteryPlayer"));
                assert_eq!(victim.as_deref(), Some("OtherUnknown"));
                assert!(killer_identity_key.is_none());
                assert!(victim_identity_key.is_none());
            }
            other => panic!("unexpected observation: {other:?}"),
        }
    }

    #[test]
    fn low_confidence_rows_are_gated() {
        let tokens = vec![tok("a + b", 0.1, 100.0, 60.0, 60.0, 12.0)];
        let out = extract_killfeed(
            &tokens,
            1366,
            768,
            &KillfeedConfig::default(),
            &[],
            None,
            None,
        );
        assert!(out.rows.is_empty());
        assert!(out.warnings.iter().any(|w| w.contains("dropped")));
    }

    #[test]
    fn resolution_independent_pixel_rows_produce_same_text() {
        let base = vec![
            tok("certa1n", 0.95, 80.0, 60.0, 50.0, 12.0),
            tok("+", 0.9, 135.0, 60.0, 8.0, 12.0),
            tok("Ex3rcice", 0.9, 148.0, 60.0, 55.0, 12.0),
            tok("Shten1k", 0.92, 310.0, 60.0, 55.0, 12.0),
        ];
        let scaled: Vec<OcrToken> = base
            .iter()
            .map(|t| {
                tok(
                    &t.text,
                    t.confidence,
                    t.bbox.x * 2.0,
                    t.bbox.y * 2.0,
                    t.bbox.w * 2.0,
                    t.bbox.h * 2.0,
                )
            })
            .collect();
        let a = extract_killfeed(
            &base,
            1366,
            768,
            &KillfeedConfig::default(),
            &[],
            None,
            None,
        );
        let b = extract_killfeed(
            &scaled,
            2732,
            1536,
            &KillfeedConfig::default(),
            &[],
            None,
            None,
        );
        assert_eq!(a.rows.len(), 1);
        assert_eq!(b.rows.len(), 1);
        assert_eq!(a.rows[0].killer_text, b.rows[0].killer_text);
        assert_eq!(a.rows[0].victim_text, b.rows[0].victim_text);
        assert_eq!(a.rows[0].assists_text, b.rows[0].assists_text);
    }
}
