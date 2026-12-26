//! Pure OCR token geometry, filtering and row grouping.
//!
//! The headless OCR CLI/probe produces raw boxes `(text, confidence, bbox)`;
//! these helpers turn them into deterministic top-to-bottom rows for killfeed
//! and scoreboard segmentation without any model/image dependencies.

use serde::{Deserialize, Serialize};

/// Pixel bounding box of one OCR text region (top-left origin, floats so ROI
/// scaling/translation stays exact).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OcrBbox {
    /// Left coordinate.
    pub x: f32,
    /// Top coordinate.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl OcrBbox {
    /// Create a box.
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Right edge.
    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge.
    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Center x.
    pub fn center_x(&self) -> f32 {
        self.x + self.w / 2.0
    }

    /// Center y.
    pub fn center_y(&self) -> f32 {
        self.y + self.h / 2.0
    }

    /// Translate by an offset (e.g. ROI origin into frame coordinates).
    pub fn translated(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: self.w,
            h: self.h,
        }
    }

    /// Scale box coordinates by a uniform factor (e.g. upscaled OCR crop).
    pub fn scaled(&self, factor: f32) -> Self {
        Self {
            x: self.x * factor,
            y: self.y * factor,
            w: self.w * factor,
            h: self.h * factor,
        }
    }

    /// Horizontal gap to the next box (negative when overlapping).
    pub fn gap_x(&self, next: &OcrBbox) -> f32 {
        next.x - self.right()
    }

    /// Intersection-over-union with another box.
    pub fn iou(&self, other: &OcrBbox) -> f32 {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        let inter = (x1 - x0).max(0.0) * (y1 - y0).max(0.0);
        let union = self.w * self.h + other.w * other.h - inter;
        if union <= 0.0 {
            0.0
        } else {
            inter / union
        }
    }

    /// Vertical overlap of two boxes relative to the smaller height.
    pub fn vertical_overlap_ratio(&self, other: &OcrBbox) -> f32 {
        let y0 = self.y.max(other.y);
        let y1 = self.bottom().min(other.bottom());
        let inter = (y1 - y0).max(0.0);
        let min_h = self.h.min(other.h);
        if min_h <= 0.0 {
            0.0
        } else {
            inter / min_h
        }
    }
}

/// One OCR text region.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct OcrToken {
    /// Recognized text.
    pub text: String,
    /// Recognition confidence 0..=1.
    pub confidence: f32,
    /// Pixel bounding box (frame or ROI coordinates; caller documents which).
    pub bbox: OcrBbox,
}

impl OcrToken {
    /// Construct a token.
    pub fn new(text: impl Into<String>, confidence: f32, bbox: OcrBbox) -> Self {
        Self {
            text: text.into(),
            confidence,
            bbox,
        }
    }

    /// Sanitized text (trimmed, collapsed internal whitespace).
    pub fn normalized_text(&self) -> String {
        normalize_ocr_text(&self.text)
    }

    /// Whether this token is usable under basic length/confidence rules.
    pub fn is_usable(&self, min_confidence: f32, max_chars: usize) -> bool {
        let text = self.normalized_text();
        self.confidence.is_finite()
            && self.confidence >= min_confidence
            && !text.is_empty()
            && text.chars().count() <= max_chars
            && self.bbox.w.is_finite()
            && self.bbox.h.is_finite()
            && self.bbox.w > 0.0
            && self.bbox.h > 0.0
    }
}

/// Trim, collapse whitespace and remove invisible OCR artifacts in text.
///
/// Unicode names/tags are preserved; only zero-width/BOM/control format
/// characters are dropped and non-breaking/odd spaces become normal spaces.
pub fn normalize_ocr_text(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !is_invisible_ocr_char(*c))
        .map(|c| {
            if c.is_whitespace() || is_unicode_space(c) {
                ' '
            } else {
                c
            }
        })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_invisible_ocr_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{200b}' | '\u{200c}' | '\u{200d}' | '\u{2060}' | '\u{feff}' | '\u{00ad}'
    ) || ch.is_control()
}

fn is_unicode_space(ch: char) -> bool {
    matches!(
        ch,
        '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{202f}' | '\u{205f}' | '\u{3000}'
    )
}

/// Filter usable tokens while preserving their original indices.
pub fn filter_tokens(
    tokens: &[OcrToken],
    min_confidence: f32,
    max_chars: usize,
) -> Vec<(usize, OcrToken)> {
    tokens
        .iter()
        .enumerate()
        .filter(|(_, token)| token.is_usable(min_confidence, max_chars))
        .map(|(index, token)| (index, token.clone()))
        .collect()
}

/// A group of tokens forming one visual text row.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RowGroup {
    /// Row center y (mean of token centers weighted by token height).
    pub y_center: f32,
    /// Topmost token edge.
    pub y_min: f32,
    /// Bottommost token edge.
    pub y_max: f32,
    /// Maximum token height in the row.
    pub max_height: f32,
    /// Median token height in the row.
    pub median_height: f32,
    /// Token indices (into the input slice) sorted left-to-right.
    pub token_indices: Vec<usize>,
}

impl RowGroup {
    /// Row text joined with single spaces in left-to-right order.
    pub fn text(&self, tokens: &[OcrToken]) -> String {
        self.token_indices
            .iter()
            .filter_map(|&i| tokens.get(i))
            .map(|t| t.normalized_text())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// Tokens in left-to-right order.
    pub fn ordered_tokens<'a>(&self, tokens: &'a [OcrToken]) -> Vec<&'a OcrToken> {
        self.token_indices
            .iter()
            .filter_map(|&i| tokens.get(i))
            .collect()
    }
}

/// Row grouping configuration. Tolerance is derived from token heights
/// (resolution-independent) with optional pixel floor/ceiling clamps.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RowGroupConfig {
    /// Fraction of median token height allowed between token center and the
    /// row center.
    pub y_tolerance_factor: f32,
    /// Minimum pixel tolerance (returned OCR is often tiny at 768p).
    pub min_tolerance_px: f32,
    /// Maximum pixel tolerance clamp.
    pub max_tolerance_px: f32,
    /// Legacy overlap hint retained for JSON compatibility; center-distance
    /// clustering is authoritative so tall outlier boxes cannot bridge rows.
    pub min_vertical_overlap: f32,
}

impl Default for RowGroupConfig {
    fn default() -> Self {
        Self {
            y_tolerance_factor: 0.38,
            min_tolerance_px: 2.0,
            max_tolerance_px: 40.0,
            min_vertical_overlap: 0.25,
        }
    }
}

/// Group tokens into visual rows using adaptive y tolerance.
///
/// Deterministic: rows sorted top-to-bottom, tokens left-to-right; tokens
/// whose boxes are degenerate are skipped. Clustering is based on token center
/// distance from the row's current center (derived from the median token
/// height), with a bounded overlap assist only for similarly-sized tokens.
/// Large outlier boxes (e.g. scoreboard big score digits) cannot bridge two
/// adjacent player rows.
pub fn group_rows(tokens: &[OcrToken], config: &RowGroupConfig) -> Vec<RowGroup> {
    let mut order: Vec<usize> = tokens
        .iter()
        .enumerate()
        .filter(|(_, t)| t.bbox.w > 0.0 && t.bbox.h > 0.0 && !t.normalized_text().is_empty())
        .map(|(i, _)| i)
        .collect();
    if order.is_empty() {
        return Vec::new();
    }
    let mut heights: Vec<f32> = order.iter().map(|&i| tokens[i].bbox.h).collect();
    heights.sort_by(|a, b| a.total_cmp(b));
    let median_height = heights[heights.len() / 2].max(1.0);
    let tolerance = (median_height * config.y_tolerance_factor)
        .clamp(config.min_tolerance_px, config.max_tolerance_px);
    // Sort by vertical center then x (index tiebreak for determinism).
    order.sort_by(|&a, &b| {
        tokens[a]
            .bbox
            .center_y()
            .total_cmp(&tokens[b].bbox.center_y())
            .then_with(|| tokens[a].bbox.x.total_cmp(&tokens[b].bbox.x))
            .then_with(|| a.cmp(&b))
    });

    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut centers: Vec<f32> = Vec::new();
    for index in order {
        let token = &tokens[index];
        let center = token.bbox.center_y();
        let mut matched: Option<usize> = None;
        for (row_idx, row_center) in centers.iter().enumerate() {
            let diff = (center - *row_center).abs();
            if diff <= tolerance {
                matched = Some(row_idx);
                break;
            }
        }
        match matched {
            Some(row_idx) => {
                groups[row_idx].push(index);
                let members = &groups[row_idx];
                // Use the mean of member centers (unweighted by token height)
                // so tall outlier boxes cannot drag a row center.
                let mean = members
                    .iter()
                    .map(|&i| tokens[i].bbox.center_y())
                    .sum::<f32>()
                    / members.len() as f32;
                centers[row_idx] = mean;
            }
            None => {
                groups.push(vec![index]);
                centers.push(center);
            }
        }
    }

    let mut rows: Vec<RowGroup> = groups
        .into_iter()
        .map(|mut members| {
            members.sort_by(|&a, &b| {
                tokens[a]
                    .bbox
                    .x
                    .total_cmp(&tokens[b].bbox.x)
                    .then_with(|| a.cmp(&b))
            });
            let mut ys: Vec<f32> = members.iter().map(|&i| tokens[i].bbox.h).collect();
            ys.sort_by(|a, b| a.total_cmp(b));
            let med = ys[ys.len() / 2];
            let max_h = ys.last().copied().unwrap_or(0.0);
            let y_min = members
                .iter()
                .map(|&i| tokens[i].bbox.y)
                .fold(f32::INFINITY, f32::min);
            let y_max = members
                .iter()
                .map(|&i| tokens[i].bbox.bottom())
                .fold(f32::NEG_INFINITY, f32::max);
            let y_center = members
                .iter()
                .map(|&i| tokens[i].bbox.center_y())
                .sum::<f32>()
                / members.len() as f32;
            RowGroup {
                y_center,
                y_min,
                y_max,
                max_height: max_h,
                median_height: med,
                token_indices: members,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        a.y_center
            .total_cmp(&b.y_center)
            .then_with(|| a.y_min.total_cmp(&b.y_min))
    });
    rows
}

/// Largest horizontal gap between adjacent tokens in a row, returning
/// `(gap_px, split_index)` where split_index is the index of the first token
/// after the gap.
pub fn largest_horizontal_gap(tokens: &[OcrToken]) -> Option<(f32, usize)> {
    if tokens.len() < 2 {
        return None;
    }
    let mut best: Option<(f32, usize)> = None;
    for i in 1..tokens.len() {
        let gap = tokens[i - 1].bbox.gap_x(&tokens[i].bbox);
        if best.map(|(g, _)| gap > g).unwrap_or(true) {
            best = Some((gap, i));
        }
    }
    best
}

/// Split token bounds (min x, max right) in sorted order.
pub fn row_x_bounds(tokens: &[OcrToken]) -> Option<(f32, f32)> {
    let first = tokens.first()?;
    let last = tokens.last()?;
    Some((
        first.bbox.x.min(last.bbox.x),
        first.bbox.right().max(last.bbox.right()),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tok(text: &str, conf: f32, x: f32, y: f32, w: f32, h: f32) -> OcrToken {
        OcrToken::new(text, conf, OcrBbox::new(x, y, w, h))
    }

    #[test]
    fn row_grouping_groups_by_y_and_sorts_left_to_right() {
        let tokens = vec![
            tok("row1-left", 0.9, 100.0, 50.0, 50.0, 12.0),
            tok("row1-right", 0.9, 200.0, 52.0, 60.0, 12.0),
            tok("row2", 0.9, 120.0, 80.0, 80.0, 12.0),
        ];
        let rows = group_rows(&tokens, &RowGroupConfig::default());
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].text(&tokens), "row1-left row1-right");
        assert_eq!(rows[1].text(&tokens), "row2");
    }

    #[test]
    fn row_grouping_scales_with_resolution() {
        // Same layout at 2x scale must produce the same grouping/text order.
        let base = vec![
            tok("a", 0.9, 10.0, 20.0, 30.0, 10.0),
            tok("b", 0.9, 50.0, 21.0, 30.0, 10.0),
            tok("c", 0.9, 10.0, 40.0, 30.0, 10.0),
        ];
        let scaled: Vec<OcrToken> = base
            .iter()
            .map(|t| OcrToken::new(t.text.clone(), t.confidence, t.bbox.scaled(2.0)))
            .collect();
        let r1 = group_rows(&base, &RowGroupConfig::default());
        let r2 = group_rows(&scaled, &RowGroupConfig::default());
        assert_eq!(r1.len(), 2);
        assert_eq!(r2.len(), 2);
        assert_eq!(r1[0].text(&base), r2[0].text(&scaled));
    }

    #[test]
    fn filters_low_confidence_and_bad_boxes() {
        let tokens = vec![
            tok("ok", 0.8, 0.0, 0.0, 10.0, 10.0),
            tok("low", 0.1, 0.0, 0.0, 10.0, 10.0),
            tok("badbox", 0.8, 0.0, 0.0, 0.0, 10.0),
            tok("   ", 0.8, 0.0, 0.0, 10.0, 10.0),
            tok(&"x".repeat(300), 0.8, 0.0, 0.0, 10.0, 10.0),
        ];
        let usable = filter_tokens(&tokens, 0.5, 128);
        assert_eq!(usable.len(), 1);
        assert_eq!(usable[0].1.text, "ok");
    }

    #[test]
    fn gap_detection_finds_weapon_divider() {
        let tokens = vec![
            tok("killer", 0.9, 100.0, 50.0, 60.0, 12.0),
            tok("victim", 0.9, 230.0, 50.0, 60.0, 12.0),
        ];
        let (gap, split) = largest_horizontal_gap(&tokens).unwrap();
        assert_eq!(split, 1);
        assert!((gap - 70.0).abs() < 0.01);
        assert_eq!(
            normalize_ocr_text("  certa1n   +  [TAG]   Name "),
            "certa1n + [TAG] Name"
        );
        assert_eq!(
            normalize_ocr_text("\u{feff}certa1n\u{200b}\u{00a0}+\u{2009}[добрячок]  Shten1k\n"),
            "certa1n + [добрячок] Shten1k"
        );
    }
}
