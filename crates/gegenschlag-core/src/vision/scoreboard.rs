//! Scoreboard overlay detection and table parsing from OCR tokens.
//!
//! Pure, resolution-independent: column anchors are discovered from OCR
//! column-header tokens when available (falling back to normalized fractions),
//! rows are grouped by OCR box geometry, and every numeric field is range
//! checked. No model/image/IO dependencies.

use super::layout::RoiProfile;
use super::ocr::{group_rows, normalize_ocr_text, OcrToken, RowGroup, RowGroupConfig};
use crate::identity::{IdentityResolution, IdentityResolver};
use serde::{Deserialize, Serialize};

/// Detection/parsing configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardConfig {
    /// Minimum token confidence.
    pub min_token_confidence: f32,
    /// Maximum token characters.
    pub max_token_chars: usize,
    /// Row grouping settings.
    pub row_group: RowGroupConfig,
    /// Minimum scoreboard evidence score to mark detected.
    pub min_detection_score: u32,
    /// Require at least this many player rows to consider a scoreboard parsed.
    pub min_player_rows: usize,
    /// Full-roster row count expected on a complete scoreboard (10 = 5v5);
    /// fewer parsed rows trigger a partial/occluded warning.
    pub expected_player_rows: usize,
    /// Fallback column centers (normalized `u` within scoreboard ROI) used
    /// when header tokens are not read.
    pub fallback_columns: ScoreboardColumns,
    /// Infer CT (top) / T (bottom) from the CS2 scoreboard layout convention.
    pub infer_sides_from_layout: bool,
}

impl Default for ScoreboardConfig {
    fn default() -> Self {
        Self {
            min_token_confidence: 0.30,
            max_token_chars: 96,
            row_group: RowGroupConfig {
                y_tolerance_factor: 0.38,
                min_tolerance_px: 2.0,
                max_tolerance_px: 40.0,
                min_vertical_overlap: 0.25,
            },
            min_detection_score: 4,
            min_player_rows: 2,
            expected_player_rows: 10,
            fallback_columns: ScoreboardColumns::default(),
            infer_sides_from_layout: true,
        }
    }
}

/// Normalized column center anchors within the scoreboard ROI (0..=1).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardColumns {
    /// Money column center `u`.
    pub money: f32,
    /// Kills column center `u`.
    pub kills: f32,
    /// Deaths column center `u`.
    pub deaths: f32,
    /// Assists column center `u`.
    pub assists: f32,
    /// HS% column center `u`.
    pub hs_percent: f32,
    /// DMG column center `u`.
    pub dmg: f32,
    /// Optional equipment-value column center `u` when the overlay exposes
    /// an explicit equipment/gear column (absent on standard CS2 scoreboards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equipment: Option<f32>,
}

impl Default for ScoreboardColumns {
    fn default() -> Self {
        Self {
            money: 0.575,
            kills: 0.645,
            deaths: 0.695,
            assists: 0.755,
            hs_percent: 0.815,
            dmg: 0.868,
            equipment: None,
        }
    }
}

/// Scoreboard overlay detection result.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardDetection {
    /// Whether the overlay appears to be present.
    pub detected: bool,
    /// Detection score (keyword + money-row evidence).
    pub score: u32,
    /// Matched evidence keywords.
    #[serde(default)]
    pub evidence: Vec<String>,
    /// Confidence 0..=1 derived from evidence.
    pub confidence: f32,
}

/// Per-half round wins shown in the scoreboard round-history column.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardHalfWins {
    /// Half labels in left-to-right order (e.g. `1st`, `2nd`).
    #[serde(default)]
    pub labels: Vec<String>,
    /// Top-team wins aligned with `labels` (`None` when unreadable).
    #[serde(default)]
    pub top: Vec<Option<i32>>,
    /// Bottom-team wins aligned with `labels` (`None` when unreadable).
    #[serde(default)]
    pub bottom: Vec<Option<i32>>,
}

/// Scoreboard header/metadata.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardHeader {
    /// Game mode (e.g. `Competitive`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    /// Map name as read (e.g. `Dust II`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub map: Option<String>,
    /// Round timer text (`13:04`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timer: Option<String>,
    /// Observed column header labels.
    #[serde(default)]
    pub columns: Vec<String>,
    /// Raw round-history / loss-bonus auxiliary tokens (bounded).
    #[serde(default)]
    pub aux_tokens: Vec<String>,
    /// Loss-bonus label/tokens if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loss_bonus: Option<String>,
    /// Observed round-history markers (ordinals like `1st`/`2nd`/`3rd`).
    #[serde(default)]
    pub round_history_labels: Vec<String>,
    /// Parsed per-half round-win numbers when visible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub half_wins: Option<ScoreboardHalfWins>,
}

/// One parsed player roster row.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardPlayerRow {
    /// Display name text as OCR read.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_text: Option<String>,
    /// Money in dollars.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub money: Option<i32>,
    /// Optional equipment value when an explicit equipment column was parsed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equipment_value: Option<i32>,
    /// Kills.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kills: Option<i32>,
    /// Deaths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deaths: Option<i32>,
    /// Assists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assists: Option<i32>,
    /// Headshot percentage (0..=100).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hs_percent: Option<f32>,
    /// Damage dealt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<i32>,
    /// Normalized row center `v` within scoreboard ROI.
    pub row_v: f32,
    /// Number of expected numeric fields + name found (0..=7).
    pub fields_found: u8,
    /// Row confidence 0..=1.
    pub confidence: f32,
    /// Optional resolved roster identity for the OCR display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<IdentityResolution>,
    /// Row warnings (missing/malformed columns).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// One team block in the scoreboard.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardTeam {
    /// Inferred side from layout convention (`CT` top / `T` bottom) when enabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side: Option<String>,
    /// Team name (e.g. `team_R3ZLOO`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Team round score (big digit on the left).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<i32>,
    /// Alive count read from `Alive: x/5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive: Option<u32>,
    /// Total alive slots read from `Alive: x/5`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alive_total: Option<u32>,
    /// Parsed roster rows in top-to-bottom order.
    #[serde(default)]
    pub players: Vec<ScoreboardPlayerRow>,
    /// Team-level warnings.
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Result of scoreboard extraction from one frame/ROI.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ScoreboardExtraction {
    /// Detection result.
    pub detection: ScoreboardDetection,
    /// Header/meta information.
    #[serde(default)]
    pub header: ScoreboardHeader,
    /// Two team blocks (top/bottom) in screen order.
    #[serde(default)]
    pub teams: Vec<ScoreboardTeam>,
    /// Column anchors used for parsing.
    pub columns: ScoreboardColumns,
    /// Frame width.
    pub frame_width: u32,
    /// Frame height.
    pub frame_height: u32,
    /// Layout profile identifier.
    pub layout_profile: Option<String>,
    /// Extraction warnings/failure notes.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// Explicit assumptions (e.g. layout side convention, recovered scores).
    #[serde(default)]
    pub assumptions: Vec<String>,
}

impl ScoreboardExtraction {
    /// Total parsed player rows across teams.
    pub fn player_row_count(&self) -> usize {
        self.teams.iter().map(|t| t.players.len()).sum()
    }

    /// Convert scoreboard rows into protocol `VisionObservation::ScoreboardRow`
    /// entries (name key = resolved/canonical if any, otherwise raw name).
    pub fn to_observations(&self) -> Vec<super::VisionObservation> {
        let mut observations = Vec::new();
        for team in &self.teams {
            let alive = team.alive.map(|a| a > 0);
            for row in &team.players {
                let Some(name) = row.name_text.clone() else {
                    continue;
                };
                let resolved = row.identity.as_ref().filter(|r| r.is_resolved());
                let identity_key = resolved.and_then(|r| r.key.clone());
                let canonical_name = resolved.and_then(|r| r.canonical_name.clone());
                observations.push(super::VisionObservation::ScoreboardRow {
                    steamid_or_name: identity_key.clone().unwrap_or(name),
                    side: team.side.clone(),
                    money: row.money,
                    kills: row.kills,
                    deaths: row.deaths,
                    equipment_value: row.equipment_value,
                    confidence: row.confidence,
                    assists: row.assists,
                    hs_percent: row.hs_percent,
                    damage: row.damage,
                    alive,
                    identity_key,
                    canonical_name,
                });
            }
        }
        observations
    }
}

struct NormToken<'a> {
    token: &'a OcrToken,
    u: f32,
    v: f32,
}

/// Extract scoreboard structure from OCR tokens in full-frame coordinates.
pub fn extract_scoreboard(
    tokens: &[OcrToken],
    frame_width: u32,
    frame_height: u32,
    profile: &RoiProfile,
    config: &ScoreboardConfig,
) -> ScoreboardExtraction {
    extract_scoreboard_with_resolver(tokens, frame_width, frame_height, profile, config, None)
}

/// Extract scoreboard structure and optionally resolve roster identities.
pub fn extract_scoreboard_with_resolver(
    tokens: &[OcrToken],
    frame_width: u32,
    frame_height: u32,
    profile: &RoiProfile,
    config: &ScoreboardConfig,
    resolver: Option<&IdentityResolver>,
) -> ScoreboardExtraction {
    let mut warnings = Vec::new();
    let mut assumptions = Vec::new();
    let roi = profile.scoreboard.to_pixels(frame_width, frame_height);
    let usable: Vec<&OcrToken> = tokens
        .iter()
        .filter(|t| {
            t.is_usable(config.min_token_confidence, config.max_token_chars)
                && roi.contains(t.bbox.center_x(), t.bbox.center_y())
        })
        .collect();
    let mut norm_tokens = Vec::new();
    for token in &usable {
        let u = (token.bbox.center_x() - roi.x as f32) / roi.w.max(1) as f32;
        let v = (token.bbox.center_y() - roi.y as f32) / roi.h.max(1) as f32;
        if (-0.02..=1.02).contains(&u) && (-0.02..=1.02).contains(&v) {
            norm_tokens.push(NormToken { token, u, v });
        }
    }
    let detection = detect_scoreboard(&norm_tokens, config);
    if !detection.detected {
        warnings.push("scoreboard overlay not detected in ROI".to_string());
        return ScoreboardExtraction {
            detection,
            header: ScoreboardHeader::default(),
            teams: Vec::new(),
            columns: config.fallback_columns.clone(),
            frame_width,
            frame_height,
            layout_profile: Some(profile.id.clone()),
            warnings,
            assumptions,
        };
    }
    // Discover column anchors from header tokens.
    let mut columns = config.fallback_columns.clone();
    let mut header = ScoreboardHeader::default();
    discover_columns_and_header(&norm_tokens, &mut columns, &mut header);

    // Group rows in ROI-local pixel space for stable adaptive tolerance.
    let local_roi_tokens: Vec<OcrToken> = usable
        .iter()
        .map(|t| {
            let mut local = (*t).clone();
            local.bbox.x -= roi.x as f32;
            local.bbox.y -= roi.y as f32;
            local
        })
        .collect();
    let local_indices: Vec<usize> = usable
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let u = (t.bbox.center_x() - roi.x as f32) / roi.w.max(1) as f32;
            let v = (t.bbox.center_y() - roi.y as f32) / roi.h.max(1) as f32;
            if (-0.02..=1.02).contains(&u) && (-0.02..=1.02).contains(&v) {
                Some(i)
            } else {
                None
            }
        })
        .collect();
    let row_groups = group_rows(&local_roi_tokens, &config.row_group);

    // Team label/score/aux metadata.
    let team_names = collect_team_names(&norm_tokens);
    collect_header_metadata(&norm_tokens, &mut header);
    header.half_wins = collect_half_wins(&norm_tokens);

    // Identify player rows.
    let mut player_rows: Vec<ParsedRow> = Vec::new();
    for group in &row_groups {
        if let Some(parsed) = parse_player_row(
            group,
            &local_roi_tokens,
            &local_indices,
            &usable,
            &roi,
            &columns,
            resolver,
            &mut warnings,
        ) {
            player_rows.push(parsed);
        }
    }
    player_rows.sort_by(|a, b| a.row_v.total_cmp(&b.row_v));

    if player_rows.len() < config.min_player_rows || player_rows.len() < config.expected_player_rows
    {
        warnings.push(format!(
            "only {} player rows parsed; scoreboard may be partial/occluded",
            player_rows.len()
        ));
    }

    // Partition rows into two team blocks using team label positions or the
    // largest vertical gap between rows.
    let midpoint = team_partition_midpoint(&player_rows, &team_names, &norm_tokens);
    let mut teams = vec![ScoreboardTeam::default(), ScoreboardTeam::default()];
    for parsed in player_rows {
        let team_idx = if parsed.row_v < midpoint { 0 } else { 1 };
        teams[team_idx].players.push(parsed.row);
    }
    // Assign team names/scores/alive counts by band.
    for (team_idx, team) in teams.iter_mut().take(2).enumerate() {
        let band_top = if team_idx == 0 { 0.0 } else { midpoint };
        let band_bottom = if team_idx == 0 { midpoint } else { 1.0 };
        assign_team_metadata(
            team,
            team_idx,
            band_top,
            band_bottom,
            &team_names,
            &norm_tokens,
        );
    }
    if config.infer_sides_from_layout {
        teams[0].side = Some("CT".to_string());
        teams[1].side = Some("T".to_string());
        assumptions.push(
            "team sides inferred from CS2 scoreboard layout convention (top block=CT, bottom block=T); verify/override with manual roster or colour cues".to_string(),
        );
    }
    if let Some(half_wins) = &header.half_wins {
        let sums = [
            sum_optional(&half_wins.top),
            sum_optional(&half_wins.bottom),
        ];
        for (idx, team) in teams.iter_mut().enumerate() {
            match (team.score, sums[idx]) {
                (None, Some(sum)) => {
                    team.score = Some(sum);
                    team.warnings.push(
                        "team score derived from round-history half wins (big score OCR missing)"
                            .to_string(),
                    );
                }
                (Some(ocr), Some(sum)) if ocr != sum => {
                    team.score = Some(sum);
                    team.warnings.push(format!(
                        "OCR team score {ocr} differs from round-history half-wins sum {sum}; using round-history sum"
                    ));
                }
                (None, None) => {
                    team.warnings.push(
                        "team score not parsed (big score OCR missing and round-history incomplete)"
                            .to_string(),
                    );
                }
                _ => {}
            }
        }
    }
    for (idx, team) in teams.iter_mut().enumerate() {
        if team.players.is_empty() && team.name.is_none() && team.score.is_none() {
            team.warnings
                .push(format!("team block {} not parsed", idx + 1));
        }
    }
    ScoreboardExtraction {
        detection,
        header,
        teams,
        columns,
        frame_width,
        frame_height,
        layout_profile: Some(profile.id.clone()),
        warnings,
        assumptions,
    }
}

fn sum_optional(values: &[Option<i32>]) -> Option<i32> {
    if values.is_empty() || values.iter().any(Option::is_none) {
        return None;
    }
    Some(values.iter().filter_map(|v| *v).sum())
}

struct ParsedRow {
    row: ScoreboardPlayerRow,
    row_v: f32,
}

struct TeamNameToken {
    text: String,
    v: f32,
}

fn detect_scoreboard(tokens: &[NormToken<'_>], config: &ScoreboardConfig) -> ScoreboardDetection {
    let mut score = 0u32;
    let mut evidence = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let keywords: &[(&str, &[&str])] = &[
        ("money", &["money", "monay"]),
        ("kills", &["kills", "kill", "klls"]),
        ("deaths", &["deaths", "death", "deatha"]),
        ("assists", &["assists", "assist", "asslsts"]),
        ("hs%", &["hs%", "hs", "h5%", "hs96", "hs9"]),
        ("dmg", &["dmg", "omg", "dmq"]),
        ("alive", &["alive", "alive:"]),
        ("loss bonus", &["loss bonus", "loss", "bonus"]),
        ("competitive", &["competitive", "premier", "wingman"]),
    ];
    for token in tokens {
        let lower = normalize_ocr_text(&token.token.text).to_ascii_lowercase();
        for (name, aliases) in keywords {
            if aliases.iter().any(|a| lower == *a || lower.starts_with(a)) && seen.insert(*name) {
                score += 2;
                evidence.push((*name).to_string());
            }
        }
        if is_money_text(&lower) && token.u > 0.45 && token.u < 0.7 {
            if seen.insert("money-values") {
                score += 2;
                evidence.push("money-values".to_string());
            } else {
                score += 0;
            }
        }
    }
    let detected = score >= config.min_detection_score;
    let confidence = ((score as f32) / 10.0).clamp(0.0, 1.0);
    ScoreboardDetection {
        detected,
        score,
        evidence,
        confidence,
    }
}

fn discover_columns_and_header(
    tokens: &[NormToken<'_>],
    columns: &mut ScoreboardColumns,
    header: &mut ScoreboardHeader,
) {
    let mut found_money = None;
    let mut found_kills = None;
    let mut found_deaths = None;
    let mut found_assists = None;
    let mut found_hs = None;
    let mut found_dmg = None;
    let mut found_equipment = None;
    let mut header_words = Vec::new();
    for token in tokens {
        let lower = normalize_ocr_text(&token.token.text).to_ascii_lowercase();
        // Header column labels live in the upper half of the overlay.
        let is_header_zone = token.v < 0.35;
        if is_header_zone {
            if matches!(lower.as_str(), "money" | "monay") {
                found_money = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(lower.as_str(), "kills" | "kill" | "klls") {
                found_kills = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(lower.as_str(), "deaths" | "death" | "deatha") {
                found_deaths = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(lower.as_str(), "assists" | "assist" | "asslsts") {
                found_assists = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(lower.as_str(), "hs%" | "hs" | "h5%" | "hs96" | "hs9") {
                found_hs = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(lower.as_str(), "dmg" | "omg" | "dmq") {
                found_dmg = Some(token.u);
                header_words.push(token.token.normalized_text());
            } else if matches!(
                lower.as_str(),
                "equip" | "equipment" | "equipvalue" | "equipmentvalue" | "gear"
            ) {
                found_equipment = Some(token.u);
                header_words.push(token.token.normalized_text());
            }
        }
    }
    if let Some(u) = found_money {
        columns.money = u;
    }
    if let Some(u) = found_kills {
        columns.kills = u;
    }
    if let Some(u) = found_deaths {
        columns.deaths = u;
    }
    if let Some(u) = found_assists {
        columns.assists = u;
    }
    if let Some(u) = found_hs {
        columns.hs_percent = u;
    }
    if let Some(u) = found_dmg {
        columns.dmg = u;
    }
    columns.equipment = found_equipment;
    // Enforce monotonic column anchors (OCR misread guard): if discovered
    // anchors collide/out-of-order, keep fallback for the affected column.
    let fallback = ScoreboardColumns::default();
    let ordered = |a: f32, b: f32| a.is_finite() && b.is_finite() && a < b;
    if !(ordered(columns.money, columns.kills)
        && ordered(columns.kills, columns.deaths)
        && ordered(columns.deaths, columns.assists)
        && ordered(columns.assists, columns.hs_percent)
        && ordered(columns.hs_percent, columns.dmg))
    {
        // Keep any discovered anchors that are consistent; otherwise fallback.
        if !ordered(columns.money, columns.kills) {
            columns.kills = columns.money.max(fallback.kills);
        }
        if !ordered(columns.kills, columns.deaths) {
            columns.deaths = columns.kills + (fallback.deaths - fallback.kills);
        }
        if !ordered(columns.deaths, columns.assists) {
            columns.assists = columns.deaths + (fallback.assists - fallback.deaths);
        }
        if !ordered(columns.assists, columns.hs_percent) {
            columns.hs_percent = columns.assists + (fallback.hs_percent - fallback.assists);
        }
        if !ordered(columns.hs_percent, columns.dmg) {
            columns.dmg = (columns.hs_percent + (fallback.dmg - fallback.hs_percent)).min(0.99);
        }
    }
    // Optional equipment anchor must be in range and not collide with any
    // standard column (otherwise ignore it and leave equipment unparsed).
    if let Some(e) = columns.equipment {
        let collides = [
            columns.money,
            columns.kills,
            columns.deaths,
            columns.assists,
            columns.hs_percent,
            columns.dmg,
        ]
        .iter()
        .any(|u| (u - e).abs() < 0.025);
        if !e.is_finite() || !(0.0..=1.0).contains(&e) || collides {
            columns.equipment = None;
        }
    }
    header.columns.extend(header_words);
    header.columns.sort();
    header.columns.dedup();
}

fn collect_header_metadata(tokens: &[NormToken<'_>], header: &mut ScoreboardHeader) {
    let mut top_tokens: Vec<&NormToken<'_>> = tokens.iter().filter(|t| t.v < 0.22).collect();
    top_tokens.sort_by(|a, b| a.token.bbox.x.total_cmp(&b.token.bbox.x));
    let top_text = top_tokens
        .iter()
        .map(|t| t.token.normalized_text())
        .collect::<Vec<_>>()
        .join(" ");
    let lower = top_text.to_ascii_lowercase();
    let mode_aliases: [(&str, &[&str]); 4] = [
        ("Competitive", &["competitive", "premier"]),
        ("Wingman", &["wingman"]),
        ("Casual", &["casual"]),
        ("Deathmatch", &["deathmatch"]),
    ];
    for (mode, aliases) in mode_aliases {
        if aliases.iter().any(|a| lower.contains(a)) {
            header.mode = Some(mode.to_string());
            break;
        }
    }
    for map in [
        "Dust II", "Dust2", "Mirage", "Inferno", "Nuke", "Overpass", "Ancient", "Anubis", "Train",
        "Cache", "Office", "Italy",
    ] {
        if lower.contains(&map.to_ascii_lowercase()) {
            header.map = Some(if map == "Dust2" {
                "Dust II".to_string()
            } else {
                map.to_string()
            });
            break;
        }
    }
    // Timer: prefer top-right token matching mm:ss.
    for token in tokens {
        let text = token.token.normalized_text();
        if is_timer_text(&text) {
            header.timer = Some(text);
            break;
        }
    }
    let mut aux = Vec::new();
    let mut labels = Vec::new();
    for token in tokens {
        let text = token.token.normalized_text();
        let lower = text.to_ascii_lowercase();
        if lower.contains("loss bonus") {
            header.loss_bonus = Some(text.clone());
            aux.push(text);
        } else if matches!(
            lower.as_str(),
            "1st" | "lst" | "2nd" | "3rd" | "4th" | "5th"
        ) {
            labels.push(text.clone());
        }
    }
    aux.sort();
    aux.dedup();
    header.aux_tokens = aux;
    header.round_history_labels = labels;
}

fn parse_small_non_negative_int(text: &str, max: i32) -> Option<i32> {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.len() > 3 {
        return None;
    }
    if !trimmed.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let value = trimmed.parse::<i32>().ok()?;
    (0..=max).contains(&value).then_some(value)
}

fn collect_half_wins(tokens: &[NormToken<'_>]) -> Option<ScoreboardHalfWins> {
    // Half labels are small left-column tokens (`1st`, `2nd`, ...); OCR may
    // read `1st` as `lst`/`Ist`.
    let mut labels: Vec<(f32, f32, String)> = Vec::new();
    for token in tokens {
        let text = normalize_ocr_text(&token.token.text);
        let lower = text.to_ascii_lowercase();
        let normalized = match lower.as_str() {
            "1st" | "lst" | "ist" => Some("1st"),
            "2nd" => Some("2nd"),
            "3rd" | "3th" => Some("3rd"),
            "4th" => Some("4th"),
            "5th" => Some("5th"),
            _ => None,
        };
        if let Some(label) = normalized {
            if token.u < 0.18 {
                labels.push((token.u, token.v, label.to_string()));
            }
        }
    }
    if labels.is_empty() {
        return None;
    }
    labels.sort_by(|a, b| a.0.total_cmp(&b.0));
    labels.dedup_by(|a, b| a.2 == b.2);
    let label_v_min = labels.iter().map(|l| l.1).fold(f32::INFINITY, f32::min);
    let label_v_max = labels.iter().map(|l| l.1).fold(f32::NEG_INFINITY, f32::max);
    let parse_line = |v_lo: f32, v_hi: f32, target: &mut Vec<Option<i32>>| {
        for token in tokens {
            if token.u >= 0.18 || token.v < v_lo || token.v > v_hi {
                continue;
            }
            let Some(value) = parse_small_non_negative_int(&token.token.text, 99) else {
                continue;
            };
            // Assign to nearest half label column when x positions align.
            let mut best: Option<(f32, usize)> = None;
            for (idx, (label_u, _, _)) in labels.iter().enumerate() {
                let dist = (token.u - *label_u).abs();
                if dist <= 0.06 && best.map(|(d, _)| dist < d).unwrap_or(true) {
                    best = Some((dist, idx));
                }
            }
            if let Some((_, idx)) = best {
                if target[idx].is_none() {
                    target[idx] = Some(value);
                }
            }
        }
    };
    let mut top = vec![None; labels.len()];
    let mut bottom = vec![None; labels.len()];
    parse_line(label_v_min - 0.11, label_v_min - 0.012, &mut top);
    parse_line(label_v_max + 0.012, label_v_max + 0.11, &mut bottom);
    if top.iter().all(Option::is_none) && bottom.iter().all(Option::is_none) {
        return None;
    }
    Some(ScoreboardHalfWins {
        labels: labels.into_iter().map(|l| l.2).collect(),
        top,
        bottom,
    })
}

fn collect_team_names(tokens: &[NormToken<'_>]) -> Vec<TeamNameToken> {
    let mut names = Vec::new();
    for token in tokens {
        let text = token.token.normalized_text();
        let lower = text.to_ascii_lowercase();
        if lower.contains("team") && token.u < 0.4 && !lower.contains("loss bonus") {
            // Exclude headers that merely mention team? Scoreboard uses
            // `team_<name>` tokens.
            if lower.starts_with("team") || lower.contains("team_") {
                names.push(TeamNameToken { text, v: token.v });
            }
        }
    }
    names.sort_by(|a, b| a.v.total_cmp(&b.v));
    names
}

fn team_partition_midpoint(
    rows: &[ParsedRow],
    team_names: &[TeamNameToken],
    _tokens: &[NormToken<'_>],
) -> f32 {
    if team_names.len() >= 2 {
        let first = team_names[0].v;
        let second = team_names[1].v;
        if (second - first).abs() > 0.05 {
            return (first + second) / 2.0;
        }
    }
    if let Some(first) = team_names.first() {
        // If only one label found, use it as approximate boundary.
        let has_before = rows.iter().any(|r| r.row_v < first.v);
        if has_before {
            return first.v.clamp(0.15, 0.85);
        }
    }
    if rows.len() >= 2 {
        // Largest gap between consecutive rows.
        let mut best_gap = 0.0f32;
        let mut split = 1usize;
        for i in 1..rows.len() {
            let gap = rows[i].row_v - rows[i - 1].row_v;
            if gap > best_gap {
                best_gap = gap;
                split = i;
            }
        }
        if best_gap > 0.08 {
            return (rows[split - 1].row_v + rows[split].row_v) / 2.0;
        }
    }
    0.5
}

#[allow(clippy::too_many_arguments)]
fn parse_player_row(
    group: &RowGroup,
    local_roi_tokens: &[OcrToken],
    local_indices: &[usize],
    original_tokens: &[&OcrToken],
    roi: &super::layout::PixelRect,
    columns: &ScoreboardColumns,
    resolver: Option<&IdentityResolver>,
    warnings: &mut Vec<String>,
) -> Option<ParsedRow> {
    let tokens: Vec<(usize, OcrToken)> = group
        .token_indices
        .iter()
        .filter_map(|&local_idx| {
            let original_idx = *local_indices.get(local_idx)?;
            local_roi_tokens
                .get(local_idx)
                .cloned()
                .map(|t| (original_idx, t))
        })
        .collect();
    if tokens.is_empty() {
        return None;
    }
    let mean_v = group.y_center / roi.h.max(1) as f32;
    // Header row or metadata rows are not player rows.
    let lower_texts: Vec<String> = tokens
        .iter()
        .map(|(_, t)| t.normalized_text().to_ascii_lowercase())
        .collect();
    let is_header = lower_texts.iter().any(|t| {
        matches!(
            t.as_str(),
            "money"
                | "kills"
                | "kill"
                | "deaths"
                | "assists"
                | "hs%"
                | "dmg"
                | "omg"
                | "equip"
                | "equipment"
                | "equipvalue"
                | "equipmentvalue"
        )
    });
    if is_header {
        return None;
    }
    // Must have a money token or >= 4 numeric values and a name-ish token.
    let token_u = |t: &OcrToken| t.bbox.center_x() / roi.w.max(1) as f32;
    let money_candidates: Vec<(usize, i32)> = tokens
        .iter()
        .enumerate()
        .filter_map(|(i, (_, t))| {
            let lower = t.normalized_text().to_ascii_lowercase();
            parse_money(&lower).map(|value| (i, value))
        })
        .collect();
    let explicit_money = !money_candidates.is_empty();
    let numeric_count = tokens
        .iter()
        .filter(|(_, t)| parse_numeric_parts(&t.normalized_text()).is_some())
        .count();
    // Exclude scoreboard metadata rows: team name/alive rows have no money.
    let has_alive_or_team = lower_texts
        .iter()
        .any(|t| t.starts_with("alive") || t.contains("team_"));
    let mut row_warnings = Vec::new();
    let mut money = None;
    let mut equipment_value = None;
    let mut money_token_idx: Option<usize> = None;
    let mut equip_token_idx: Option<usize> = None;
    let mut kills = None;
    let mut deaths = None;
    let mut assists = None;
    let mut hs_percent = None;
    let mut damage = None;
    let mut name_tokens: Vec<String> = Vec::new();

    if !money_candidates.is_empty() {
        // Pick the money token closest to the money column anchor; a second
        // explicit currency-like token near an optional equipment anchor is
        // parsed as equipment rather than discarded/duplicated.
        if let Some((idx, value)) = money_candidates.iter().copied().min_by(|a, b| {
            (token_u(&tokens[a.0].1) - columns.money)
                .abs()
                .total_cmp(&(token_u(&tokens[b.0].1) - columns.money).abs())
                .then_with(|| a.0.cmp(&b.0))
        }) {
            money = Some(value);
            money_token_idx = Some(idx);
        }
        if let Some(equip_anchor) = columns.equipment {
            if let Some((idx, value)) = money_candidates
                .iter()
                .copied()
                .filter(|(i, _)| Some(*i) != money_token_idx)
                .map(|(i, v)| (i, v, (token_u(&tokens[i].1) - equip_anchor).abs()))
                .filter(|(_, _, dist)| *dist <= 0.09)
                .min_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)))
                .map(|(i, v, _)| (i, v))
            {
                equipment_value = Some(value);
                equip_token_idx = Some(idx);
            }
        }
    }
    // OCR sometimes drops the `$`/`S` currency prefix: accept a bare integer
    // when it sits tightly on the calibrated money column.
    if money_token_idx.is_none() {
        let bare = tokens
            .iter()
            .enumerate()
            .filter_map(|(i, (_, t))| {
                let u = token_u(t);
                let dist = (u - columns.money).abs();
                if dist > 0.045 {
                    return None;
                }
                // Do not reinterpret another column's numeric cell as bare
                // money when it is closer to that column's anchor.
                let other_dist = [
                    columns.kills,
                    columns.deaths,
                    columns.assists,
                    columns.hs_percent,
                    columns.dmg,
                ]
                .iter()
                .chain(columns.equipment.iter())
                .map(|anchor| (u - anchor).abs())
                .fold(f32::INFINITY, f32::min);
                if other_dist <= dist + 0.005 {
                    return None;
                }
                let lower = t.normalized_text().to_ascii_lowercase();
                parse_bare_money(&lower).map(|value| (i, value, dist))
            })
            .min_by(|a, b| a.2.total_cmp(&b.2).then_with(|| a.0.cmp(&b.0)))
            .map(|(i, value, _)| (i, value));
        if let Some((idx, value)) = bare {
            money = Some(value);
            money_token_idx = Some(idx);
        }
    }
    let money_u = money_token_idx
        .map(|i| token_u(&tokens[i].1))
        .unwrap_or(columns.money);
    let name_column_limit = (money_u.min(columns.money) - 0.055).max(0.05);

    // Collect name-side tokens left of the money/name boundary.
    for (i, (_, token)) in tokens.iter().enumerate() {
        if Some(i) == money_token_idx || Some(i) == equip_token_idx {
            continue;
        }
        let text = token.normalized_text();
        let u = token_u(token);
        if u < name_column_limit {
            let lower = text.to_ascii_lowercase();
            let is_meta = lower.starts_with("alive")
                || lower.contains("team_")
                || lower.starts_with("team")
                || lower.contains("loss bonus");
            if !is_meta && is_name_like(&text) && text.chars().count() >= 2 {
                name_tokens.push(text);
            }
        }
    }
    let name_text = clean_scoreboard_name(&name_tokens.join(" "));
    if name_text.is_none() {
        warnings.push(format!("row v={mean_v:.2}: skipped (no player name token)"));
        return None;
    }
    if money_token_idx.is_none() && numeric_count < 4 {
        return None;
    }
    if has_alive_or_team && money_token_idx.is_none() {
        return None;
    }
    // Assign numeric fields to columns by nearest anchor, resolving collisions
    // by keeping the nearest and marking duplicate column values.
    let mut anchors: Vec<(&str, f32)> = vec![
        ("kills", columns.kills),
        ("deaths", columns.deaths),
        ("assists", columns.assists),
        ("hs", columns.hs_percent),
        ("dmg", columns.dmg),
    ];
    if let Some(equip) = columns.equipment {
        anchors.push(("equipment", equip));
    }
    anchors.sort_by(|a, b| a.1.total_cmp(&b.1));
    // Expand multi-number tokens into sequential columns starting at nearest.
    let mut used = std::collections::BTreeSet::new();
    // Re-collect with raw text to know percent / multi-part.
    for (i, (_, token)) in tokens.iter().enumerate() {
        if Some(i) == money_token_idx || Some(i) == equip_token_idx {
            continue;
        }
        let text = token.normalized_text();
        let u = token_u(token);
        if u < name_column_limit {
            continue;
        }
        let Some(parts) = parse_numeric_parts(&text) else {
            continue;
        };
        let start_idx = nearest_column_index(u, &anchors);
        for (offset, (value, is_percent)) in parts.into_iter().enumerate() {
            let col_idx = (start_idx + offset).min(anchors.len() - 1);
            if used.insert(col_idx) {
                let int_in_range = |lo: i32, hi: i32| -> Option<i32> {
                    is_valid_int(&value, lo, hi)
                        .then(|| value.parse::<i32>().ok())
                        .flatten()
                };
                let _ = is_percent;
                match anchors[col_idx].0 {
                    "kills" => kills = int_in_range(0, 999),
                    "deaths" => deaths = int_in_range(0, 999),
                    "assists" => assists = int_in_range(0, 999),
                    "hs" => {
                        hs_percent = value
                            .parse::<f32>()
                            .ok()
                            .filter(|v| (0.0..=100.0).contains(v));
                    }
                    "dmg" => damage = int_in_range(0, 10_000),
                    "equipment" => equipment_value = int_in_range(0, 16_000),
                    _ => {}
                }
            }
        }
    }
    if [
        kills,
        deaths,
        assists,
        hs_percent.map(|v| v as i32),
        damage,
        equipment_value,
    ]
    .iter()
    .all(|v| v.is_none())
    {
        row_warnings.push("column anchors matched no numeric fields".to_string());
    }
    let expected_fields: u8 = if columns.equipment.is_some() { 8 } else { 7 };
    let fields_found = [
        name_text.is_some(),
        money.is_some(),
        kills.is_some(),
        deaths.is_some(),
        assists.is_some(),
        hs_percent.is_some(),
        damage.is_some(),
        equipment_value.is_some(),
    ]
    .iter()
    .take(expected_fields as usize)
    .filter(|x| **x)
    .count() as u8;
    if fields_found < 3 && money.is_none() {
        return None;
    }
    // A bare (no `$`/`S`) money token needs corroborating stat cells so
    // half-win/aux rows cannot turn into bogus two-field player rows.
    if !explicit_money {
        let stat_fields = [
            kills.is_some(),
            deaths.is_some(),
            assists.is_some(),
            hs_percent.is_some(),
            damage.is_some(),
            equipment_value.is_some(),
        ]
        .iter()
        .filter(|x| **x)
        .count();
        if stat_fields < 2 {
            warnings.push(format!(
                "row v={mean_v:.2}: skipped (bare money token without enough stat cells)"
            ));
            return None;
        }
    }
    let mean_conf = tokens.iter().map(|(_, t)| t.confidence).sum::<f32>() / tokens.len() as f32;
    let mut confidence = mean_conf * (0.55 + 0.45 * (fields_found as f32 / expected_fields as f32));
    if money.is_none() {
        confidence *= 0.85;
        row_warnings.push("money column missing".to_string());
    }
    if name_text.is_none() {
        confidence *= 0.8;
        row_warnings.push("name not parsed".to_string());
    }
    if fields_found < expected_fields {
        row_warnings.push(format!(
            "only {fields_found}/{expected_fields} fields parsed"
        ));
    }
    warnings.extend(
        row_warnings
            .iter()
            .map(|w| format!("row v={mean_v:.2}: {w}")),
    );
    let _ = original_tokens;
    let identity = resolver.and_then(|r| {
        name_text
            .as_deref()
            .map(|name| r.resolve_with_tag_fallback(name, None))
    });
    Some(ParsedRow {
        row_v: mean_v,
        row: ScoreboardPlayerRow {
            name_text,
            money,
            equipment_value,
            kills,
            deaths,
            assists,
            hs_percent,
            damage,
            row_v: mean_v,
            fields_found,
            confidence: confidence.clamp(0.0, 1.0),
            identity,
            warnings: row_warnings,
        },
    })
}

fn nearest_column_index(u: f32, anchors: &[(&str, f32)]) -> usize {
    let mut best_idx = 0usize;
    let mut best_dist = f32::INFINITY;
    for (idx, (_, anchor)) in anchors.iter().enumerate() {
        let dist = (u - anchor).abs();
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    best_idx
}

fn assign_team_metadata(
    team: &mut ScoreboardTeam,
    team_idx: usize,
    band_top: f32,
    band_bottom: f32,
    team_names: &[TeamNameToken],
    tokens: &[NormToken<'_>],
) {
    // Team name: closest label within band.
    if let Some(name) = team_names
        .iter()
        .find(|n| n.v >= band_top && n.v <= band_bottom)
        .or_else(|| team_names.get(team_idx))
    {
        team.name = Some(clean_team_name(&name.text));
    }
    // Score: largest-height integer token in left area of band. Team score
    // digits are visibly larger than roster/half-win numbers; require the
    // token height to stand out from the median so half-win digits near the
    // boundary are not mistaken for the team score.
    let mut heights: Vec<f32> = tokens.iter().map(|t| t.token.bbox.h).collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_height = heights
        .get(heights.len() / 2)
        .copied()
        .unwrap_or(12.0)
        .max(1.0);
    let score_height_floor = (median_height * 1.15).max(median_height + 3.0);
    let mut score_best: Option<(f32, i32)> = None;
    let mut alive: Option<(u32, u32)> = None;
    for token in tokens {
        if token.v < band_top || token.v > band_bottom {
            continue;
        }
        let text = token.token.normalized_text();
        let lower = text.to_ascii_lowercase();
        if let Some((a, total)) = parse_alive(&lower) {
            alive = Some((a, total));
            continue;
        }
        if token.u < 0.15 {
            if let Ok(value) = text.trim_matches('|').parse::<i32>() {
                if (0..=99).contains(&value) {
                    let height = token.token.bbox.h;
                    if height >= score_height_floor
                        && score_best.map(|(h, _)| height > h).unwrap_or(true)
                    {
                        score_best = Some((height, value));
                    }
                }
            }
        }
    }
    team.score = score_best.map(|(_, v)| v);
    if let Some((a, total)) = alive {
        team.alive = Some(a);
        team.alive_total = Some(total);
    }
}

fn clean_team_name(raw: &str) -> String {
    normalize_ocr_text(raw)
        .trim_matches(|c: char| c == ':' || c == '|' || c.is_whitespace())
        .to_string()
}

fn clean_scoreboard_name(raw: &str) -> Option<String> {
    let mut text = normalize_ocr_text(raw);
    // Remove leading/trailing stray punctuation (but keep clan tags/brackets).
    text = text
        .trim_matches(|c: char| c == ':' || c == ';' || c == ',' || c == '|' || c.is_whitespace())
        .to_string();
    if text.is_empty() || text.chars().count() > 64 {
        return None;
    }
    if !text.chars().any(|c| c.is_alphabetic()) {
        return None;
    }
    Some(text)
}

fn is_name_like(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count == 0 {
        return false;
    }
    // Exclude column labels and metadata labels.
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "money"
            | "kills"
            | "kill"
            | "deaths"
            | "assists"
            | "hs%"
            | "dmg"
            | "omg"
            | "alive"
            | "equip"
            | "equipment"
            | "equipvalue"
            | "equipmentvalue"
    ) {
        return false;
    }
    // Single-letter emblem noise (except inside brackets or part of a name).
    if trimmed.chars().count() == 1 && !matches!(trimmed, "I" | "V" | "X") {
        return false;
    }
    true
}

fn is_money_text(lower: &str) -> bool {
    strip_money_prefix(lower)
        .and_then(parse_money_digits)
        .is_some()
}

fn strip_money_prefix(lower: &str) -> Option<&str> {
    let trimmed = lower.trim();
    trimmed
        .strip_prefix('$')
        .or_else(|| trimmed.strip_prefix("\\$"))
        .or_else(|| trimmed.strip_prefix('§'))
        .or_else(|| {
            trimmed
                .strip_prefix('s')
                .filter(|r| r.chars().next().is_some_and(|c| c.is_ascii_digit()))
        })
}

fn parse_money_digits(rest: &str) -> Option<i32> {
    let rest = rest.trim_start();
    let mut digits = String::new();
    for ch in rest.chars() {
        match ch {
            '0'..='9' => digits.push(ch),
            'o' | 'O' => digits.push('0'),
            ',' => {}
            c if c.is_whitespace() || c == '.' || c == '%' => {
                if digits.is_empty() {
                    return None;
                }
                break;
            }
            _ => {
                if digits.is_empty() {
                    return None;
                }
                break;
            }
        }
    }
    if digits.len() < 2 || digits.len() > 6 {
        return None;
    }
    let value = digits.parse::<i32>().ok()?;
    (0..=16_000).contains(&value).then_some(value)
}

fn parse_money(lower: &str) -> Option<i32> {
    let rest = strip_money_prefix(lower)?;
    parse_money_digits(rest)
}

fn parse_bare_money(lower: &str) -> Option<i32> {
    let trimmed = lower.trim();
    if trimmed.is_empty()
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || c == 'o' || c == 'O' || c == ',')
    {
        return None;
    }
    parse_money_digits(trimmed)
}

/// Normalize an OCR numeric cell token (`1O`, `7O%`, `S0%`) conservatively.
/// Only applies letter->digit confusables when the token already contains a
/// digit or percent sign, so plain names/words are never treated as numbers.
fn normalize_numeric_token(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_digit_or_percent = trimmed.chars().any(|c| c.is_ascii_digit() || c == '%');
    let mut out = String::new();
    for ch in trimmed.chars() {
        let mapped = match ch {
            '0'..='9' | '.' | '-' | '+' | '%' => ch,
            'o' | 'O' | 'Q' => {
                if !has_digit_or_percent {
                    return None;
                }
                '0'
            }
            'l' | 'I' | '|' => {
                if !has_digit_or_percent {
                    return None;
                }
                '1'
            }
            's' | 'S' => {
                if !has_digit_or_percent {
                    return None;
                }
                '5'
            }
            ',' => {
                if !has_digit_or_percent {
                    return None;
                }
                ','
            }
            _ => return None,
        };
        out.push(mapped);
    }
    Some(out)
}

/// Parse one or more numeric parts from an OCR token (e.g. `"6 60"`).
/// Returns `(numeric_text, has_percent)` pairs.
fn parse_numeric_parts(text: &str) -> Option<Vec<(String, bool)>> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut parts = Vec::new();
    for raw in trimmed.split_whitespace() {
        let has_percent = raw.contains('%');
        let normalized = normalize_numeric_token(raw)?;
        let cleaned: String = normalized
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '%')
            .collect();
        let cleaned = cleaned.replace(['%', ','], "");
        if cleaned.is_empty() {
            continue;
        }
        if cleaned.parse::<f64>().is_err() {
            return None;
        }
        parts.push((cleaned, has_percent));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts)
    }
}

fn is_valid_int(text: &str, min: i32, max: i32) -> bool {
    text.parse::<i32>()
        .map(|v| (min..=max).contains(&v))
        .unwrap_or(false)
}

fn parse_alive(lower: &str) -> Option<(u32, u32)> {
    let idx = lower.find("alive")?;
    let rest = &lower[idx + 5..];
    let cleaned: String = rest
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '/' || *c == ':' || *c == ' ')
        .collect();
    let mut parts = Vec::new();
    let mut current = String::new();
    for ch in cleaned.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            parts.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    if parts.len() >= 2 {
        let a = parts[0].parse::<u32>().ok()?;
        let b = parts[1].parse::<u32>().ok()?;
        // Handle `Alive: 0/5` as well as recovered separators if token split.
        if a <= 5 && b <= 5 {
            Some((a, b))
        } else {
            None
        }
    } else if parts.len() == 1 {
        // Handles split `Alive:` + `2/5`? not available here; return None.
        None
    } else {
        None
    }
}

fn is_timer_text(text: &str) -> bool {
    let trimmed = text.trim();
    let Some((a, b)) = trimmed.split_once(':') else {
        return false;
    };
    !a.is_empty()
        && !b.is_empty()
        && a.chars().all(|c| c.is_ascii_digit())
        && b.chars().all(|c| c.is_ascii_digit())
        && a.len() <= 2
        && b.len() == 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vision::ocr::OcrBbox;

    fn tok(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrToken {
        OcrToken::new(text, 0.92, OcrBbox::new(x, y, w, h))
    }

    /// Build a synthetic 1366x768 scoreboard OCR token set matching the
    /// normalized layout of the committed fixtures (without copying names).
    fn synthetic_scoreboard_tokens() -> Vec<OcrToken> {
        let mut tokens = Vec::new();
        // Top header: mode/map + timer.
        tokens.push(tok("Competitive | Dust II", 300.0, 205.0, 200.0, 14.0));
        tokens.push(tok("13:04", 1000.0, 205.0, 60.0, 14.0));
        // Column headers.
        for (text, x) in [
            ("Money", 740.0),
            ("Kills", 790.0),
            ("Deaths", 845.0),
            ("Assists", 900.0),
            ("HS%", 955.0),
            ("DMG", 1010.0),
        ] {
            tokens.push(tok(text, x, 225.0, 50.0, 12.0));
        }
        // Team labels + scores + alive.
        tokens.push(tok("team_ALPHA", 240.0, 325.0, 90.0, 13.0));
        tokens.push(tok("3", 255.0, 300.0, 30.0, 30.0));
        tokens.push(tok("Alive: 4/5", 250.0, 350.0, 85.0, 11.0));
        tokens.push(tok("team_BETA", 240.0, 475.0, 85.0, 13.0));
        tokens.push(tok("5", 255.0, 450.0, 30.0, 30.0));
        tokens.push(tok("Alive: 2/5", 250.0, 500.0, 85.0, 11.0));
        // Loss bonus + round history aux.
        tokens.push(tok("1st", 260.0, 400.0, 24.0, 10.0));
        tokens.push(tok("2nd", 300.0, 400.0, 24.0, 10.0));
        tokens.push(tok("Loss Bonus", 1000.0, 400.0, 90.0, 11.0));
        // Roster rows: 5 top + 5 bottom.
        let top_names = [
            "alpha_one",
            "alpha_two",
            "alpha_three",
            "alpha_four",
            "alpha_five",
        ];
        let bottom_names = [
            "beta_one",
            "beta_two",
            "beta_three",
            "beta_four",
            "beta_five",
        ];
        for (i, name) in top_names.iter().enumerate() {
            let y = 275.0 + i as f32 * 25.0;
            tokens.extend(player_row_tokens(
                name,
                y,
                2500 - i as i32 * 100,
                10 + i as i32,
                3 + i as i32,
                1,
                60 - i as i32 * 10,
                800 - i as i32 * 50,
            ));
        }
        for (i, name) in bottom_names.iter().enumerate() {
            let y = 430.0 + i as f32 * 25.0;
            tokens.extend(player_row_tokens(
                name,
                y,
                3000 + i as i32 * 200,
                8 + i as i32,
                5 + i as i32,
                2,
                50 + i as i32 * 5,
                700 + i as i32 * 40,
            ));
        }
        tokens
    }

    #[allow(clippy::too_many_arguments)]
    fn player_row_tokens(
        name: &str,
        y: f32,
        money: i32,
        kills: i32,
        deaths: i32,
        assists: i32,
        hs: i32,
        dmg: i32,
    ) -> Vec<OcrToken> {
        vec![
            tok(name, 390.0, y, 90.0, 11.0),
            tok(&format!("${money}"), 735.0, y, 55.0, 11.0),
            tok(&kills.to_string(), 790.0, y, 18.0, 11.0),
            tok(&deaths.to_string(), 845.0, y, 18.0, 11.0),
            tok(&assists.to_string(), 900.0, y, 18.0, 11.0),
            tok(&format!("{hs}%"), 950.0, y, 28.0, 11.0),
            tok(&dmg.to_string(), 1010.0, y, 25.0, 11.0),
        ]
    }

    #[test]
    fn detects_and_parses_full_scoreboard() {
        let tokens = synthetic_scoreboard_tokens();
        let profile = RoiProfile::cs2_default();
        let out = extract_scoreboard(&tokens, 1366, 768, &profile, &ScoreboardConfig::default());
        assert!(out.detection.detected, "{:?}", out.detection);
        assert_eq!(out.teams.len(), 2);
        assert_eq!(out.player_row_count(), 10, "{:#?}", out.teams);
        assert_eq!(out.header.mode.as_deref(), Some("Competitive"));
        assert_eq!(out.header.map.as_deref(), Some("Dust II"));
        assert_eq!(out.header.timer.as_deref(), Some("13:04"));
        assert_eq!(out.teams[0].name.as_deref(), Some("team_ALPHA"));
        assert_eq!(out.teams[0].score, Some(3));
        assert_eq!(out.teams[0].alive, Some(4));
        assert_eq!(
            out.teams[0].players[0].name_text.as_deref(),
            Some("alpha_one")
        );
        assert_eq!(out.teams[0].players[0].money, Some(2500));
        assert_eq!(out.teams[0].players[0].kills, Some(10));
        assert_eq!(out.teams[0].players[0].deaths, Some(3));
        assert_eq!(out.teams[0].players[0].assists, Some(1));
        assert_eq!(out.teams[0].players[0].hs_percent, Some(60.0));
        assert_eq!(out.teams[0].players[0].damage, Some(800));
        assert_eq!(out.teams[1].name.as_deref(), Some("team_BETA"));
        assert_eq!(out.teams[1].score, Some(5));
        assert_eq!(out.teams[1].players[4].money, Some(3800));
        assert!(out.header.loss_bonus.is_some());
        assert!(!out.header.round_history_labels.is_empty());
    }

    #[test]
    fn scoreboard_parsing_is_resolution_independent() {
        let base = synthetic_scoreboard_tokens();
        let base_out = extract_scoreboard(
            &base,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        assert_eq!(base_out.player_row_count(), 10);
        for (w, h) in [(1920u32, 1080u32), (2560u32, 1440u32)] {
            let sx = w as f32 / 1366.0;
            let sy = h as f32 / 768.0;
            let scaled: Vec<OcrToken> = base
                .iter()
                .map(|t| {
                    OcrToken::new(
                        t.text.clone(),
                        t.confidence,
                        OcrBbox::new(t.bbox.x * sx, t.bbox.y * sy, t.bbox.w * sx, t.bbox.h * sy),
                    )
                })
                .collect();
            let out = extract_scoreboard(
                &scaled,
                w,
                h,
                &RoiProfile::cs2_default(),
                &ScoreboardConfig::default(),
            );
            assert_eq!(
                out.player_row_count(),
                10,
                "res {w}x{h}: {:#?}",
                out.warnings
            );
            assert_eq!(out.teams[0].players[0].money, Some(2500));
            assert_eq!(out.teams[0].players[0].kills, Some(10));
            assert_eq!(out.teams[1].players[4].damage, Some(860));
            assert_eq!(out.header.timer.as_deref(), Some("13:04"));
        }
    }

    #[test]
    fn normal_hud_killfeed_is_not_detected_as_scoreboard() {
        let killfeed = vec![
            tok("certa1n", 1050.0, 55.0, 55.0, 12.0),
            tok("Shten1k", 1240.0, 55.0, 60.0, 12.0),
            tok("Kazior1", 1060.0, 80.0, 50.0, 12.0),
            tok("ant3k--", 1230.0, 80.0, 60.0, 12.0),
        ];
        let out = extract_scoreboard(
            &killfeed,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        assert!(!out.detection.detected);
        assert_eq!(out.player_row_count(), 0);
    }

    #[test]
    fn scoreboard_occlusion_missing_columns_are_reported() {
        let mut tokens = synthetic_scoreboard_tokens();
        // Drop bottom team rows to simulate partial occlusion.
        tokens.retain(|t| !(t.bbox.y > 420.0 && t.text.starts_with("beta_")));
        let out = extract_scoreboard(
            &tokens,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        assert_eq!(out.player_row_count(), 5);
        assert!(out
            .warnings
            .iter()
            .any(|w| w.contains("only 5 player rows")));
    }

    #[test]
    fn team_score_recovers_from_half_wins_and_surfaces_conflicts() {
        let mut tokens = synthetic_scoreboard_tokens();
        // Bottom big score digit omitted by OCR; top big digit misread 3 -> 7.
        tokens.retain(|t| !(t.text == "5" && t.bbox.x == 255.0 && t.bbox.y == 450.0));
        for t in &mut tokens {
            if t.text == "3" && t.bbox.x == 255.0 && t.bbox.y == 300.0 {
                t.text = "7".to_string();
            }
        }
        for (text, x, y) in [
            ("2", 260.0, 370.0),
            ("1", 300.0, 370.0),
            ("3", 260.0, 420.0),
            ("0", 300.0, 420.0),
        ] {
            tokens.push(tok(text, x, y, 24.0, 10.0));
        }
        let out = extract_scoreboard(
            &tokens,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        let hw = out.header.half_wins.as_ref().unwrap();
        assert_eq!(hw.labels, vec!["1st", "2nd"]);
        assert_eq!(hw.top, vec![Some(2), Some(1)]);
        assert_eq!(hw.bottom, vec![Some(3), Some(0)]);
        assert_eq!(out.teams[0].score, Some(3));
        assert!(out.teams[0]
            .warnings
            .iter()
            .any(|w| w.contains("using round-history sum")));
        assert_eq!(out.teams[1].score, Some(3));
        assert!(out.teams[1]
            .warnings
            .iter()
            .any(|w| w.contains("derived from round-history")));
        assert_eq!(out.teams[0].side.as_deref(), Some("CT"));
        assert_eq!(out.teams[1].side.as_deref(), Some("T"));
        assert!(out.assumptions.iter().any(|a| a.contains("top block=CT")));
    }

    #[test]
    fn ocr_numeric_variants_bare_money_and_equipment_column() {
        let mut tokens = vec![
            tok("Competitive | Dust II", 300.0, 205.0, 200.0, 14.0),
            tok("13:04", 1000.0, 205.0, 60.0, 14.0),
            tok("Money", 740.0, 225.0, 50.0, 12.0),
            tok("Kills", 805.0, 225.0, 30.0, 12.0),
            tok("Deaths", 845.0, 225.0, 40.0, 12.0),
            tok("Assists", 900.0, 225.0, 40.0, 12.0),
            tok("HS%", 955.0, 225.0, 30.0, 12.0),
            tok("DMG", 1010.0, 225.0, 30.0, 12.0),
            tok("Equipment", 1030.0, 225.0, 70.0, 12.0),
        ];
        // Row 1: OCR confusables in numeric cells, `S` money prefix, comma,
        // explicit `$` equipment value.
        tokens.extend([
            tok("alpha_one", 390.0, 275.0, 80.0, 12.0),
            tok("S2,500", 735.0, 275.0, 40.0, 12.0),
            tok("1O", 805.0, 275.0, 30.0, 12.0),
            tok("6", 861.0, 275.0, 12.0, 12.0),
            tok("3", 900.0, 275.0, 12.0, 12.0),
            tok("7O%", 955.0, 275.0, 30.0, 12.0),
            tok("8S8", 1010.0, 275.0, 30.0, 12.0),
            tok("$4200", 1035.0, 275.0, 60.0, 12.0),
        ]);
        // Row 2: bare money token (no currency prefix), bare equipment value,
        // ambiguous `O` assist is not fabricated as a number.
        tokens.extend([
            tok("bravo_two", 390.0, 300.0, 80.0, 12.0),
            tok("1900", 735.0, 300.0, 40.0, 12.0),
            tok("7", 805.0, 300.0, 30.0, 12.0),
            tok("3", 861.0, 300.0, 12.0, 12.0),
            tok("O", 900.0, 300.0, 12.0, 12.0),
            tok("5O%", 955.0, 300.0, 30.0, 12.0),
            tok("439", 1010.0, 300.0, 30.0, 12.0),
            tok("3100", 1038.0, 300.0, 54.0, 12.0),
        ]);
        let out = extract_scoreboard(
            &tokens,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        assert!(out.detection.detected, "{:?}", out.detection);
        assert!(out.columns.equipment.is_some(), "{:?}", out.columns);
        let rows: Vec<&ScoreboardPlayerRow> =
            out.teams.iter().flat_map(|t| t.players.iter()).collect();
        assert_eq!(rows.len(), 2, "{:#?}", out.warnings);
        assert_eq!(rows[0].name_text.as_deref(), Some("alpha_one"));
        assert_eq!(rows[0].money, Some(2500));
        assert_eq!(rows[0].kills, Some(10));
        assert_eq!(rows[0].deaths, Some(6));
        assert_eq!(rows[0].assists, Some(3));
        assert_eq!(rows[0].hs_percent, Some(70.0));
        assert_eq!(rows[0].damage, Some(858));
        assert_eq!(rows[0].equipment_value, Some(4200));
        assert_eq!(rows[0].fields_found, 8);

        assert_eq!(rows[1].name_text.as_deref(), Some("bravo_two"));
        assert_eq!(rows[1].money, Some(1900));
        assert_eq!(rows[1].kills, Some(7));
        assert_eq!(rows[1].deaths, Some(3));
        assert_eq!(rows[1].assists, None);
        assert_eq!(rows[1].hs_percent, Some(50.0));
        assert_eq!(rows[1].damage, Some(439));
        assert_eq!(rows[1].equipment_value, Some(3100));
        assert!(rows[1].warnings.iter().any(|w| w.contains("only")));
    }

    #[test]
    fn scoreboard_unknown_malformed_fields_stay_none() {
        let mut tokens = synthetic_scoreboard_tokens();
        // Corrupt/remove fields on the first roster row; unknown data must stay
        // explicit None with warnings, never fabricated from nearby columns.
        tokens.retain(|t| !(t.bbox.y == 275.0 && t.text == "$2500"));
        for t in &mut tokens {
            if t.bbox.y == 275.0 && t.text == "10" {
                t.text = "9999".to_string();
            }
            if t.bbox.y == 275.0 && t.text == "800" {
                t.text = "??".to_string();
            }
        }
        let out = extract_scoreboard(
            &tokens,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        let row = &out.teams[0].players[0];
        assert_eq!(row.name_text.as_deref(), Some("alpha_one"));
        assert_eq!(row.money, None);
        assert_eq!(row.kills, None);
        assert_eq!(row.hs_percent, Some(60.0));
        assert_eq!(row.damage, None);
        assert_eq!(row.equipment_value, None);
        assert!(row
            .warnings
            .iter()
            .any(|w| w.contains("money column missing")));
        assert!(row.fields_found < 7);
    }

    #[test]
    fn cross_screen_split_tokens_and_multi_number_cells() {
        let tokens = vec![
            tok("Competitive", 300.0, 205.0, 80.0, 12.0),
            tok("Dust II", 390.0, 205.0, 60.0, 12.0),
            tok("Money", 740.0, 225.0, 50.0, 12.0),
            tok("Kills", 790.0, 225.0, 30.0, 12.0),
            tok("Deaths", 845.0, 225.0, 40.0, 12.0),
            tok("Assists", 900.0, 225.0, 40.0, 12.0),
            tok("HS%", 955.0, 225.0, 30.0, 12.0),
            tok("DMG", 1010.0, 225.0, 30.0, 12.0),
            tok("alice", 390.0, 275.0, 50.0, 12.0),
            tok("$2500", 735.0, 275.0, 50.0, 12.0),
            tok("10 6", 810.0, 275.0, 45.0, 12.0),
            tok("3", 900.0, 275.0, 10.0, 12.0),
            tok("60%", 950.0, 275.0, 30.0, 12.0),
            tok("858", 1010.0, 275.0, 30.0, 12.0),
            tok("bob", 390.0, 310.0, 40.0, 12.0),
            tok("$1500", 735.0, 310.0, 50.0, 12.0),
            tok("4", 790.0, 310.0, 10.0, 12.0),
            tok("5", 845.0, 310.0, 10.0, 12.0),
            tok("2", 900.0, 310.0, 10.0, 12.0),
            tok("40", 950.0, 310.0, 20.0, 12.0),
            tok("400", 1010.0, 310.0, 25.0, 12.0),
        ];
        let out = extract_scoreboard(
            &tokens,
            1366,
            768,
            &RoiProfile::cs2_default(),
            &ScoreboardConfig::default(),
        );
        assert!(out.detection.detected, "{:?}", out.detection);
        assert_eq!(out.player_row_count(), 2, "{:#?}", out.teams);
        assert_eq!(out.header.map.as_deref(), Some("Dust II"));
    }
}
