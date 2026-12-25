//! Pure weapon killfeed icon template matching seam.
//!
//! Extracted Valve icon textures are not committed to this repository (and
//! the local CS2 `pak01_dir.vpk` is incomplete). This module defines the
//! deterministic, model/image-crate-free scorer and a manifest/provider seam
//! so real extracted templates can be supplied later from a pinned local
//! manifest without touching the core.
//!
//! Matching uses alpha-masked, contrast-normalized zero-mean normalized
//! cross-correlation (ZNCC) with scale/aspect tolerances and explicit
//! confidence gates. No unsupported/blank patch can score high.

use serde::{Deserialize, Serialize};

/// 8-bit grayscale image/patch (no colour/decode dependencies in core).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GrayImage {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row-major luminance pixels (`width * height`).
    pub pixels: Vec<u8>,
}

impl GrayImage {
    /// Construct and validate pixel count.
    pub fn new(width: u32, height: u32, pixels: Vec<u8>) -> Result<Self, IconError> {
        let expected = width as usize * height as usize;
        if width == 0 || height == 0 || expected != pixels.len() {
            return Err(IconError::InvalidImage(format!(
                "dimensions {width}x{height} require {expected} pixels, got {}",
                pixels.len()
            )));
        }
        Ok(Self {
            width,
            height,
            pixels,
        })
    }

    /// Construct from a row-major closure (test/fixture helper).
    pub fn from_fn<F: FnMut(u32, u32) -> u8>(width: u32, height: u32, mut f: F) -> Self {
        let mut pixels = Vec::with_capacity(width as usize * height as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.push(f(x, y));
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    /// Pixel at `(x, y)` clamped to bounds.
    pub fn get_clamped(&self, x: i32, y: i32) -> u8 {
        let cx = x.clamp(0, self.width.saturating_sub(1) as i32) as u32;
        let cy = y.clamp(0, self.height.saturating_sub(1) as i32) as u32;
        self.pixels[(cy * self.width + cx) as usize]
    }

    /// Bilinear resample to a target size (deterministic, handles upscaling
    /// and downscaling for resolution-independent matching).
    pub fn resample(&self, width: u32, height: u32) -> Result<Self, IconError> {
        if width == 0 || height == 0 {
            return Err(IconError::InvalidImage("zero target size".to_string()));
        }
        if self.width == 0 || self.height == 0 {
            return Err(IconError::InvalidImage("empty source image".to_string()));
        }
        if self.width == width && self.height == height {
            return Ok(self.clone());
        }
        let mut out = Vec::with_capacity((width * height) as usize);
        let sx = (self.width as f32 - 1.0) / (width as f32 - 1.0).max(1.0);
        let sy = (self.height as f32 - 1.0) / (height as f32 - 1.0).max(1.0);
        for y in 0..height {
            let fy = y as f32 * sy;
            let y0 = fy.floor() as u32;
            let y1 = (y0 + 1).min(self.height - 1);
            let wy = fy - y0 as f32;
            for x in 0..width {
                let fx = x as f32 * sx;
                let x0 = fx.floor() as u32;
                let x1 = (x0 + 1).min(self.width - 1);
                let wx = fx - x0 as f32;
                let p00 = self.pixels[(y0 * self.width + x0) as usize] as f32;
                let p10 = self.pixels[(y0 * self.width + x1) as usize] as f32;
                let p01 = self.pixels[(y1 * self.width + x0) as usize] as f32;
                let p11 = self.pixels[(y1 * self.width + x1) as usize] as f32;
                let top = p00 * (1.0 - wx) + p10 * wx;
                let bottom = p01 * (1.0 - wx) + p11 * wx;
                let value = top * (1.0 - wy) + bottom * wy;
                out.push(value.round().clamp(0.0, 255.0) as u8);
            }
        }
        Ok(Self {
            width,
            height,
            pixels: out,
        })
    }
}

/// Icon template matching configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconMatchConfig {
    /// Global minimum normalized correlation score (0..=1).
    pub min_score: f32,
    /// Per-template minimum override map (weapon -> threshold).
    #[serde(default)]
    pub per_weapon_min_score: std::collections::BTreeMap<String, f32>,
    /// Minimum luminance standard deviation in the masked patch; flat/blank
    /// regions are rejected rather than normalized into noise.
    pub min_contrast_std: f32,
    /// Scale factors searched by [`IconTemplateSet::find_in_roi`].
    #[serde(default)]
    pub scales: Vec<f32>,
    /// Maximum match results returned.
    pub max_matches: usize,
    /// Allowed relative aspect ratio mismatch between patch and template.
    pub aspect_tolerance: f32,
    /// Sliding window step in ROI pixels.
    pub roi_step_px: u32,
    /// Minimum normalized correlation margin over the next-best distinct
    /// weapon before reporting confidence; lower values are flagged.
    pub min_weapon_margin: f32,
}

impl Default for IconMatchConfig {
    fn default() -> Self {
        Self {
            min_score: 0.72,
            per_weapon_min_score: Default::default(),
            min_contrast_std: 12.0,
            scales: vec![0.75, 0.9, 1.0, 1.1, 1.25],
            max_matches: 3,
            aspect_tolerance: 0.25,
            roi_step_px: 1,
            min_weapon_margin: 0.04,
        }
    }
}

/// One template (grayscale plus optional alpha mask, both same dimensions).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconTemplate {
    /// Canonical weapon key (e.g. `ak47`, `knife`, `awp`).
    pub weapon: String,
    /// Grayscale template pixels.
    pub image: GrayImage,
    /// Optional alpha mask (`0` = transparent/ignore, `255` = opaque).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alpha: Option<Vec<u8>>,
    /// Optional per-template provenance/note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl IconTemplate {
    /// Validate dimensions and alpha mask length.
    pub fn validate(&self) -> Result<(), IconError> {
        if self.weapon.trim().is_empty() {
            return Err(IconError::InvalidTemplate("empty weapon key".to_string()));
        }
        let expected = self.image.width as usize * self.image.height as usize;
        if expected == 0 {
            return Err(IconError::InvalidTemplate(
                "zero template image".to_string(),
            ));
        }
        if let Some(alpha) = &self.alpha {
            if alpha.len() != expected {
                return Err(IconError::InvalidTemplate(format!(
                    "{} alpha length {} != {}",
                    self.weapon,
                    alpha.len(),
                    expected
                )));
            }
        }
        Ok(())
    }
}

/// One icon match candidate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconMatch {
    /// Matched weapon key.
    pub weapon: String,
    /// Correlation-derived confidence in `0..=1`.
    pub confidence: f32,
    /// Raw normalized correlation score (`-1..=1`).
    pub score: f32,
    /// Scale factor used.
    pub scale: f32,
    /// Patch/ROI rectangle the match applies to (pixels).
    pub x: u32,
    /// Top.
    pub y: u32,
    /// Width.
    pub w: u32,
    /// Height.
    pub h: u32,
    /// True when the margin over the next-best weapon is sufficient.
    pub unambiguous: bool,
    /// Non-fatal warnings (aspect mismatch, low margin).
    #[serde(default)]
    pub warnings: Vec<String>,
}

/// Icon matching errors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconError {
    /// Invalid grayscale image or dimensions.
    InvalidImage(String),
    /// Invalid template.
    InvalidTemplate(String),
    /// Empty template set.
    NoTemplates,
    /// Invalid configuration.
    InvalidConfig(String),
}

impl std::fmt::Display for IconError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            IconError::InvalidImage(m) => write!(f, "invalid icon image: {m}"),
            IconError::InvalidTemplate(m) => write!(f, "invalid icon template: {m}"),
            IconError::NoTemplates => write!(f, "no icon templates configured"),
            IconError::InvalidConfig(m) => write!(f, "invalid icon config: {m}"),
        }
    }
}

impl std::error::Error for IconError {}

/// Template source metadata for a local pinned icon manifest.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconTemplateManifest {
    /// Manifest format tag (unstable local format).
    pub format: u32,
    /// Source game/build description (e.g. `cs2-local-pak01`).
    pub game: String,
    /// Extraction method/script version.
    #[serde(default)]
    pub extractor: String,
    /// Source VPK/build fingerprint when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_vpk_hash: Option<String>,
    /// Extraction timestamp (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extracted_at_ms: Option<u64>,
    /// License/attribution note (Valve-derived assets are local-only, not
    /// redistributed by default).
    #[serde(default)]
    pub license_note: String,
    /// Entries; `file` is relative to the manifest directory.
    #[serde(default)]
    pub templates: Vec<IconManifestEntry>,
    /// Explicit notes/assumptions (e.g. placeholders, blocked extraction).
    #[serde(default)]
    pub notes: Vec<String>,
}

/// One entry in [`IconTemplateManifest`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconManifestEntry {
    /// Canonical weapon key.
    pub weapon: String,
    /// Grayscale PGM or PNG path relative to manifest.
    pub file: String,
    /// SHA-256 of the template file.
    pub sha256: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Optional human-readable source note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Manifest validation (pure, deterministic).
pub fn validate_icon_manifest(manifest: &IconTemplateManifest) -> Result<(), IconError> {
    if manifest.game.trim().is_empty() {
        return Err(IconError::InvalidConfig(
            "manifest game must not be empty".to_string(),
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for entry in &manifest.templates {
        if entry.weapon.trim().is_empty() || entry.file.trim().is_empty() {
            return Err(IconError::InvalidConfig(
                "manifest entry requires weapon and file".to_string(),
            ));
        }
        if !seen.insert(entry.weapon.clone()) {
            return Err(IconError::InvalidConfig(format!(
                "duplicate manifest weapon: {}",
                entry.weapon
            )));
        }
        if entry.width == 0 || entry.height == 0 || entry.width > 512 || entry.height > 512 {
            return Err(IconError::InvalidConfig(format!(
                "manifest dimension out of range for {}",
                entry.weapon
            )));
        }
        if entry.sha256.len() != 64 || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(IconError::InvalidConfig(format!(
                "manifest sha256 malformed for {}",
                entry.weapon
            )));
        }
        if entry.file.contains("..") || entry.file.starts_with('/') || entry.file.starts_with('\\')
        {
            return Err(IconError::InvalidConfig(format!(
                "manifest path must be relative and traversal-free: {}",
                entry.file
            )));
        }
    }
    Ok(())
}

/// Input template provider seam (core is IO-free; callers load pinned local
/// templates/manifest and pass them in).
pub trait IconTemplateProvider {
    /// Return validated templates.
    fn templates(&self) -> Result<Vec<IconTemplate>, IconError>;
    /// Return safe source/version description (never secrets/paths).
    fn describe(&self) -> String;
}

/// In-memory template provider implementation.
#[derive(Clone, Debug, Default)]
pub struct StaticIconTemplates {
    /// Templates supplied by caller.
    pub templates: Vec<IconTemplate>,
    /// Safe source label.
    pub description: String,
}

impl IconTemplateProvider for StaticIconTemplates {
    fn templates(&self) -> Result<Vec<IconTemplate>, IconError> {
        for template in &self.templates {
            template.validate()?;
        }
        Ok(self.templates.clone())
    }

    fn describe(&self) -> String {
        self.description.clone()
    }
}

/// Pure icon matcher over a set of templates.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IconTemplateSet {
    /// Templates.
    pub templates: Vec<IconTemplate>,
    /// Matching configuration.
    pub config: IconMatchConfig,
    /// Safe source description (e.g. manifest id/version).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provenance: Option<String>,
}

impl IconTemplateSet {
    /// Construct and validate a template set.
    pub fn new(
        templates: Vec<IconTemplate>,
        config: IconMatchConfig,
        provenance: Option<String>,
    ) -> Result<Self, IconError> {
        if templates.is_empty() {
            return Err(IconError::NoTemplates);
        }
        if !config.min_score.is_finite() || !(0.0..=1.0).contains(&config.min_score) {
            return Err(IconError::InvalidConfig(
                "min_score out of range".to_string(),
            ));
        }
        if !config.min_contrast_std.is_finite() || config.min_contrast_std < 0.0 {
            return Err(IconError::InvalidConfig(
                "min_contrast_std out of range".to_string(),
            ));
        }
        if config.scales.iter().any(|s| !s.is_finite() || *s <= 0.0) {
            return Err(IconError::InvalidConfig("invalid scale factor".to_string()));
        }
        for template in &templates {
            template.validate()?;
        }
        Ok(Self {
            templates,
            config,
            provenance,
        })
    }

    /// Match a tight candidate patch against every template (resolution
    /// normalized by resampling both to a canonical comparison size;
    /// multi-scale ROI search is available via [`Self::find_in_roi`]).
    pub fn match_patch(&self, patch: &GrayImage) -> Vec<IconMatch> {
        let mut out = Vec::new();
        for template in &self.templates {
            if let Some(best) = self.match_one(patch, template, 0, 0, 1.0) {
                out.push(best);
            }
        }
        self.finish_candidates(out)
    }

    /// Sliding multi-scale search for a template inside a larger ROI.
    pub fn find_in_roi(&self, roi: &GrayImage) -> Vec<IconMatch> {
        let mut best_per_weapon: std::collections::BTreeMap<String, IconMatch> =
            std::collections::BTreeMap::new();
        let scales: Vec<f32> = if self.config.scales.is_empty() {
            vec![1.0]
        } else {
            self.config.scales.clone()
        };
        for template in &self.templates {
            for &scale in &scales {
                let win_w = ((template.image.width as f32 * scale).round() as u32).max(2);
                let win_h = ((template.image.height as f32 * scale).round() as u32).max(2);
                if win_w > roi.width || win_h > roi.height {
                    continue;
                }
                let step = self.config.roi_step_px.max(1);
                let mut y = 0u32;
                while y + win_h <= roi.height {
                    let mut x = 0u32;
                    while x + win_w <= roi.width {
                        if let Some(mut m) =
                            self.match_window(roi, template, x, y, win_w, win_h, scale)
                        {
                            let replace = best_per_weapon
                                .get(&m.weapon)
                                .map(|old| m.score > old.score)
                                .unwrap_or(true);
                            if replace {
                                m.warnings.clear();
                                best_per_weapon.insert(m.weapon.clone(), m);
                            }
                        }
                        x += step;
                    }
                    y += step;
                }
            }
        }
        let candidates: Vec<IconMatch> = best_per_weapon.into_values().collect();
        self.finish_candidates(candidates)
    }

    fn finish_candidates(&self, mut matches: Vec<IconMatch>) -> Vec<IconMatch> {
        matches.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| a.weapon.cmp(&b.weapon))
        });
        let scores: Vec<f32> = matches.iter().map(|m| m.score).collect();
        let top_score = scores.first().copied().unwrap_or(0.0);
        for (idx, m) in matches.iter_mut().enumerate() {
            let threshold = self
                .config
                .per_weapon_min_score
                .get(&m.weapon)
                .copied()
                .unwrap_or(self.config.min_score);
            m.confidence = if m.score >= threshold {
                ((m.score - threshold) / (1.0 - threshold).max(1e-3)).clamp(0.0, 1.0) * 0.5 + 0.5
            } else {
                0.0
            };
            let next = scores.get(idx + 1).copied().unwrap_or(0.0);
            if idx == 0 {
                m.unambiguous = top_score - next >= self.config.min_weapon_margin;
            } else {
                m.unambiguous = false;
            }
        }
        matches.retain(|m| m.confidence > 0.0);
        matches.truncate(self.config.max_matches.max(1));
        matches
    }

    fn match_one(
        &self,
        patch: &GrayImage,
        template: &IconTemplate,
        x: u32,
        y: u32,
        scale: f32,
    ) -> Option<IconMatch> {
        let aspect_p = patch.width as f32 / patch.height as f32;
        let aspect_t = template.image.width as f32 / template.image.height as f32;
        let relative = (aspect_p - aspect_t).abs() / aspect_t.max(1e-3);
        if relative > self.config.aspect_tolerance {
            return None;
        }
        self.match_window(patch, template, x, y, patch.width, patch.height, scale)
    }

    #[allow(clippy::too_many_arguments)]
    fn match_window(
        &self,
        source: &GrayImage,
        template: &IconTemplate,
        x: u32,
        y: u32,
        win_w: u32,
        win_h: u32,
        scale: f32,
    ) -> Option<IconMatch> {
        let patch = if x == 0 && y == 0 && win_w == source.width && win_h == source.height {
            source.clone()
        } else {
            let mut pixels = Vec::with_capacity((win_w * win_h) as usize);
            for row in 0..win_h {
                let sy = y + row;
                for col in 0..win_w {
                    pixels.push(source.pixels[((sy * source.width) + x + col) as usize]);
                }
            }
            GrayImage {
                width: win_w,
                height: win_h,
                pixels,
            }
        };
        // Normalize both to the template's canonical comparison dimensions so
        // 1080p/1440p crops match identically-sized templates.
        let tw = template.image.width.clamp(2, 96);
        let th = template.image.height.clamp(2, 96);
        let patch_norm = patch.resample(tw, th).ok()?;
        let template_norm = template.image.resample(tw, th).ok()?;
        let alpha_norm = template.alpha.as_ref().map(|alpha| {
            resample_alpha(alpha, template.image.width, template.image.height, tw, th)
        });
        let score = masked_zncc(
            &patch_norm,
            &template_norm,
            alpha_norm.as_deref(),
            self.config.min_contrast_std,
        )?;
        let min = self
            .config
            .per_weapon_min_score
            .get(&template.weapon)
            .copied()
            .unwrap_or(self.config.min_score);
        let mut warnings = Vec::new();
        if scale != 1.0 {
            warnings.push(format!("scale {scale:.2}"));
        }
        if score < min {
            return Some(IconMatch {
                weapon: template.weapon.clone(),
                confidence: 0.0,
                score,
                scale,
                x,
                y,
                w: win_w,
                h: win_h,
                unambiguous: false,
                warnings,
            });
        }
        Some(IconMatch {
            weapon: template.weapon.clone(),
            confidence: 0.0,
            score,
            scale,
            x,
            y,
            w: win_w,
            h: win_h,
            unambiguous: false,
            warnings,
        })
    }
}

fn resample_alpha(alpha: &[u8], width: u32, height: u32, target_w: u32, target_h: u32) -> Vec<u8> {
    let img = GrayImage {
        width,
        height,
        pixels: alpha.to_vec(),
    };
    img.resample(target_w, target_h)
        .map(|i| i.pixels)
        .unwrap_or_else(|_| alpha.to_vec())
}

/// Alpha-masked zero-mean normalized cross-correlation.
///
/// Returns `None` when either weighted variance is too small (blank/flat
/// patch or template), avoiding false matches from contrast noise.
pub fn masked_zncc(
    patch: &GrayImage,
    template: &GrayImage,
    alpha: Option<&[u8]>,
    min_contrast_std: f32,
) -> Option<f32> {
    if patch.width != template.width || patch.height != template.height {
        return None;
    }
    let n = patch.pixels.len();
    if n == 0 {
        return None;
    }
    let weights: Vec<f32> = match alpha {
        Some(a) if a.len() == n => a
            .iter()
            .map(|&v| (v as f32 / 255.0).clamp(0.0, 1.0))
            .collect(),
        _ => vec![1.0; n],
    };
    let wsum: f32 = weights.iter().sum();
    if wsum < 1.0 {
        return None;
    }
    let (mut mp, mut mt) = (0.0f32, 0.0f32);
    for i in 0..n {
        mp += weights[i] * patch.pixels[i] as f32;
        mt += weights[i] * template.pixels[i] as f32;
    }
    mp /= wsum;
    mt /= wsum;
    let (mut vp, mut vt, mut cov) = (0.0f32, 0.0f32, 0.0f32);
    for i in 0..n {
        let dp = patch.pixels[i] as f32 - mp;
        let dt = template.pixels[i] as f32 - mt;
        let w = weights[i];
        vp += w * dp * dp;
        vt += w * dt * dt;
        cov += w * dp * dt;
    }
    let std_p = (vp / wsum).sqrt();
    let std_t = (vt / wsum).sqrt();
    if std_p < min_contrast_std || std_t < min_contrast_std {
        return None;
    }
    let score = cov / (vp.sqrt() * vt.sqrt()).max(1e-6);
    if score.is_finite() {
        Some(score.clamp(-1.0, 1.0))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diagonal_icon(w: u32, h: u32) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| {
            if x == y || x + y == w - 1 {
                240
            } else if x < w / 2 {
                40
            } else {
                160
            }
        })
    }

    fn checker_icon(w: u32, h: u32) -> GrayImage {
        GrayImage::from_fn(w, h, |x, y| if (x / 4 + y / 4) % 2 == 0 { 220 } else { 30 })
    }

    fn template(weapon: &str, image: GrayImage) -> IconTemplate {
        IconTemplate {
            weapon: weapon.to_string(),
            image,
            alpha: None,
            source: None,
        }
    }

    #[test]
    fn gray_resample_preserves_shape_and_scale_invariant_match() {
        let small = diagonal_icon(16, 16);
        let large = small.resample(32, 32).unwrap();
        let set = IconTemplateSet::new(
            vec![template("diag", small.clone())],
            IconMatchConfig::default(),
            Some("synthetic-test".to_string()),
        )
        .unwrap();
        let m = set.match_patch(&large);
        assert_eq!(m.len(), 1);
        assert!(m[0].score > 0.9, "{m:?}");
        assert!(m[0].confidence >= 0.5);
    }

    #[test]
    fn distinguishes_templates_and_rejects_wrong_icon() {
        let set = IconTemplateSet::new(
            vec![
                template("diag", diagonal_icon(16, 16)),
                template("checker", checker_icon(16, 16)),
            ],
            IconMatchConfig::default(),
            None,
        )
        .unwrap();
        let patch = diagonal_icon(16, 16);
        let m = set.match_patch(&patch);
        let best = &m[0];
        assert_eq!(best.weapon, "diag");
        assert!(best.unambiguous, "{m:?}");
        assert!(m
            .iter()
            .all(|other| other.weapon == "diag" || other.confidence == 0.0));
    }

    #[test]
    fn blank_or_low_contrast_patch_is_rejected() {
        let set = IconTemplateSet::new(
            vec![template("diag", diagonal_icon(16, 16))],
            IconMatchConfig::default(),
            None,
        )
        .unwrap();
        let blank = GrayImage::from_fn(16, 16, |_, _| 128);
        assert!(set.match_patch(&blank).is_empty());
        let noisy = GrayImage::from_fn(16, 16, |x, _| 128 + (x % 2) as u8);
        assert!(set.match_patch(&noisy).is_empty());
    }

    #[test]
    fn alpha_mask_ignores_transparent_background() {
        let mut masked = diagonal_icon(16, 16);
        // Fill corners with random high contrast but mark alpha 0.
        for y in 0..4 {
            for x in 0..4 {
                masked.pixels[(y * 16 + x) as usize] = if (x + y) % 2 == 0 { 255 } else { 0 };
            }
        }
        let mut alpha = vec![255u8; 16 * 16];
        for y in 0..4 {
            for x in 0..4 {
                alpha[(y * 16 + x) as usize] = 0;
            }
        }
        let base = diagonal_icon(16, 16);
        let t = IconTemplate {
            weapon: "diag".to_string(),
            image: base,
            alpha: Some(alpha.clone()),
            source: None,
        };
        let set = IconTemplateSet::new(vec![t], IconMatchConfig::default(), None).unwrap();
        let matches = set.match_patch(&masked);
        assert_eq!(matches.len(), 1);
        assert!(matches[0].score > 0.95, "{matches:?}");
        let _ = alpha;
    }

    #[test]
    fn roi_scale_search_finds_icon() {
        let t = diagonal_icon(16, 16);
        let mut roi = GrayImage::from_fn(48, 48, |_, _| 60);
        let icon = t.resample(24, 24).unwrap();
        for y in 0..24 {
            for x in 0..24 {
                roi.pixels[((y + 12) * 48 + (x + 10)) as usize] =
                    icon.pixels[(y * 24 + x) as usize];
            }
        }
        let set = IconTemplateSet::new(
            vec![template("diag", t)],
            IconMatchConfig {
                scales: vec![0.75, 1.0, 1.25, 1.5],
                roi_step_px: 1,
                ..IconMatchConfig::default()
            },
            None,
        )
        .unwrap();
        let matches = set.find_in_roi(&roi);
        assert_eq!(matches.len(), 1, "{matches:?}");
        let m = &matches[0];
        assert!(m.score > 0.75, "{m:?}");
        assert!(m.w == 24 && m.h == 24, "{m:?}");
        assert!(
            (m.x as i32 - 10).abs() <= 1 && (m.y as i32 - 12).abs() <= 1,
            "{m:?}"
        );
    }

    #[test]
    fn manifest_validation_rejects_bad_entries() {
        let ok = IconTemplateManifest {
            format: 0,
            game: "cs2-local-test".to_string(),
            extractor: "test".to_string(),
            source_vpk_hash: None,
            extracted_at_ms: None,
            license_note: "synthetic".to_string(),
            templates: vec![IconManifestEntry {
                weapon: "ak47".to_string(),
                file: "ak47.pgm".to_string(),
                sha256: "a".repeat(64),
                width: 32,
                height: 32,
                source: None,
            }],
            notes: vec![],
        };
        validate_icon_manifest(&ok).unwrap();
        let mut bad = ok.clone();
        bad.templates[0].file = "../escape.pgm".to_string();
        assert!(validate_icon_manifest(&bad).is_err());
    }
}
