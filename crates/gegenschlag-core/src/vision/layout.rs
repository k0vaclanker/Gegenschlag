//! Resolution-independent ROI/layout geometry for CS2 HUD overlays.
//!
//! ROIs are stored as normalized viewport fractions, not hardcoded 1366x768
//! pixel rectangles. Pixel boxes are derived per frame size; callers can
//! supply calibrated profiles for other aspect ratios/UI scales later.

use serde::{Deserialize, Serialize};

/// A rectangle expressed as fractions of frame width/height (all values in
/// `0.0..=1.0` and validated).
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedRect {
    /// Left edge fraction.
    pub x: f32,
    /// Top edge fraction.
    pub y: f32,
    /// Width fraction.
    pub w: f32,
    /// Height fraction.
    pub h: f32,
}

impl NormalizedRect {
    /// Construct a normalized rect.
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Validate bounds: finite, in range, non-empty.
    pub fn validate(&self) -> Result<(), String> {
        for (name, value) in [("x", self.x), ("y", self.y), ("w", self.w), ("h", self.h)] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(format!("normalized rect {name} out of range: {value}"));
            }
        }
        if self.w <= 0.0 || self.h <= 0.0 {
            return Err("normalized rect width/height must be positive".to_string());
        }
        if self.x + self.w > 1.0 + 1e-4 || self.y + self.h > 1.0 + 1e-4 {
            return Err("normalized rect extends outside viewport".to_string());
        }
        Ok(())
    }

    /// Convert to integer pixel coordinates for a frame size, clamping to the
    /// viewport and guaranteeing at least 1x1 pixel.
    pub fn to_pixels(&self, frame_width: u32, frame_height: u32) -> PixelRect {
        let fw = frame_width as f32;
        let fh = frame_height as f32;
        let x0 = (self.x.clamp(0.0, 1.0) * fw).floor() as i64;
        let y0 = (self.y.clamp(0.0, 1.0) * fh).floor() as i64;
        let x1 = ((self.x + self.w).clamp(0.0, 1.0) * fw).ceil() as i64;
        let y1 = ((self.y + self.h).clamp(0.0, 1.0) * fh).ceil() as i64;
        let x = x0.clamp(0, frame_width.saturating_sub(1) as i64) as u32;
        let y = y0.clamp(0, frame_height.saturating_sub(1) as i64) as u32;
        let right = x1.clamp((x + 1) as i64, frame_width as i64) as u32;
        let bottom = y1.clamp((y + 1) as i64, frame_height as i64) as u32;
        PixelRect {
            x,
            y,
            w: right - x,
            h: bottom - y,
        }
    }

    /// Build from a pixel rectangle and frame dimensions (for calibration
    /// import/export).
    pub fn from_pixels(rect: PixelRect, frame_width: u32, frame_height: u32) -> Self {
        let fw = frame_width.max(1) as f32;
        let fh = frame_height.max(1) as f32;
        Self {
            x: rect.x as f32 / fw,
            y: rect.y as f32 / fh,
            w: rect.w as f32 / fw,
            h: rect.h as f32 / fh,
        }
    }

    /// Scale this ROI around its center by a factor (e.g. tolerant expansion).
    pub fn expanded(&self, factor: f32) -> Self {
        let cx = self.x + self.w / 2.0;
        let cy = self.y + self.h / 2.0;
        let w = (self.w * factor.max(1.0)).min(1.0);
        let h = (self.h * factor.max(1.0)).min(1.0);
        Self {
            x: (cx - w / 2.0).clamp(0.0, 1.0 - w),
            y: (cy - h / 2.0).clamp(0.0, 1.0 - h),
            w,
            h,
        }
    }
}

/// Integer pixel rectangle.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PixelRect {
    /// Left pixel.
    pub x: u32,
    /// Top pixel.
    pub y: u32,
    /// Width in pixels.
    pub w: u32,
    /// Height in pixels.
    pub h: u32,
}

impl PixelRect {
    /// Construct a pixel rectangle.
    pub const fn new(x: u32, y: u32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// Right edge (exclusive).
    pub fn right(&self) -> u32 {
        self.x + self.w
    }

    /// Bottom edge (exclusive).
    pub fn bottom(&self) -> u32 {
        self.y + self.h
    }

    /// Whether a point (pixel center) is inside.
    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x as f32
            && y >= self.y as f32
            && x <= (self.x + self.w) as f32
            && y <= (self.y + self.h) as f32
    }

    /// Intersection of two rectangles (None when empty).
    pub fn intersect(&self, other: &PixelRect) -> Option<PixelRect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 <= x0 || y1 <= y0 {
            None
        } else {
            Some(PixelRect::new(x0, y0, x1 - x0, y1 - y0))
        }
    }
}

/// Default layout profile identifier.
pub const DEFAULT_LAYOUT_PROFILE: &str = "cs2-16x9-normalized-v1";

/// Normalized CS2 HUD ROI profile (versioned, calibrated from 1366x768
/// fixtures as normalized fractions; expected to transfer proportionally to
/// 1920x1080/2560x1440 16:9 captures, and can be recalibrated for other
/// aspect ratios/UI scales).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RoiProfile {
    /// Profile identifier.
    pub id: String,
    /// Normalized killfeed ROI (top-right).
    pub killfeed: NormalizedRect,
    /// Normalized full scoreboard overlay ROI (centered panel).
    pub scoreboard: NormalizedRect,
    /// Expected killfeed row height as a fraction of viewport height
    /// (used only as a prior for row spacing diagnostics; row grouping uses
    /// OCR box heights).
    pub killfeed_row_height: f32,
    /// Optional calibration notes.
    #[serde(default)]
    pub notes: Vec<String>,
}

impl RoiProfile {
    /// Built-in normalized std/16:9 profile derived from the committed
    /// 1366x768 captured fixtures.
    pub fn cs2_default() -> Self {
        Self {
            id: DEFAULT_LAYOUT_PROFILE.to_string(),
            // 1366x768: x=930,y=40,w=436,h=195 normalized. Wider than the
            // original manifest hint (1000..1366) because some captured rows
            // extend left of x=1000 at 1366x768 (s2_09/s2_17 clipped starts),
            // while excluding top HUD/economy panels above/left of the feed.
            killfeed: NormalizedRect::new(930.0 / 1366.0, 40.0 / 768.0, 436.0 / 1366.0, 195.0 / 768.0),
            // 1366x768: x=220,y=185,w=930,h=390 normalized.
            scoreboard: NormalizedRect::new(220.0 / 1366.0, 185.0 / 768.0, 930.0 / 1366.0, 390.0 / 768.0),
            killfeed_row_height: 0.036,
            notes: vec![
                "ROIs are normalized viewport fractions derived from committed 1366x768 fixtures".to_string(),
                "killfeed ROI widened to x=930,y=40..235 at 1366x768 so right-aligned rows with long killer+assist text are not clipped while HUD noise remains outside".to_string(),
                "16:9 captures (1920x1080/2560x1440) scale proportionally; other aspect ratios or UI scales need a calibrated profile override".to_string(),
            ],
        }
    }

    /// Validate all normalized rects.
    pub fn validate(&self) -> Result<(), String> {
        if self.id.trim().is_empty() {
            return Err("roi profile id must not be empty".to_string());
        }
        self.killfeed
            .validate()
            .map_err(|e| format!("killfeed: {e}"))?;
        self.scoreboard
            .validate()
            .map_err(|e| format!("scoreboard: {e}"))?;
        if !self.killfeed_row_height.is_finite()
            || !(0.005..=0.2).contains(&self.killfeed_row_height)
        {
            return Err("killfeed_row_height out of expected range".to_string());
        }
        Ok(())
    }

    /// Approximate uniform scale relative to the 1366x768 calibration frame.
    /// Useful for diagnostics and template scaling; 16:9 targets should be
    /// close to 1.0 after min-axis normalization.
    pub fn uniform_scale(&self, frame_width: u32, frame_height: u32) -> f32 {
        let ref_w = 1366.0;
        let ref_h = 768.0;
        let scale_x = frame_width as f32 / ref_w;
        let scale_y = frame_height as f32 / ref_h;
        // Geometric mean keeps aspect-ratio assumptions explicit.
        (scale_x * scale_y).sqrt()
    }

    /// Whether a frame is treated as 16:9 within tolerance.
    pub fn is_widescreen_16_9(frame_width: u32, frame_height: u32) -> bool {
        if frame_width == 0 || frame_height == 0 {
            return false;
        }
        let aspect = frame_width as f32 / frame_height as f32;
        (aspect - 16.0 / 9.0).abs() < 0.06
    }
}

impl Default for RoiProfile {
    fn default() -> Self {
        Self::cs2_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalized_roi_scales_to_multiple_resolutions() {
        let profile = RoiProfile::cs2_default();
        profile.validate().unwrap();
        let r768 = profile.killfeed.to_pixels(1366, 768);
        assert_eq!(r768, PixelRect::new(930, 40, 436, 195));
        let r1080 = profile.killfeed.to_pixels(1920, 1080);
        // 1920/1366 = 1.4056, 1080/768 = 1.40625.
        assert!((r1080.x as f32 - 1307.2).abs() < 2.0);
        assert!((r1080.w as f32 - 612.8).abs() < 2.0);
        assert!((r1080.y as f32 - 56.25).abs() < 2.0);
        let qhd = profile.killfeed.to_pixels(2560, 1440);
        assert!((qhd.x as f32 - 1742.9).abs() < 2.0);
        let sb1440 = profile.scoreboard.to_pixels(2560, 1440);
        assert!(sb1440.x > 400 && sb1440.w > 1700);
        assert!(RoiProfile::is_widescreen_16_9(1920, 1080));
        assert!(!RoiProfile::is_widescreen_16_9(1024, 768));
    }

    #[test]
    fn invalid_normalized_rect_rejected() {
        assert!(NormalizedRect::new(-0.1, 0.0, 0.2, 0.2).validate().is_err());
        assert!(NormalizedRect::new(0.9, 0.0, 0.2, 0.2).validate().is_err());
        assert!(NormalizedRect::new(0.1, 0.1, 0.0, 0.2).validate().is_err());
    }

    #[test]
    fn pixel_round_trip_and_expansion() {
        let rect = PixelRect::new(220, 185, 930, 390);
        let norm = NormalizedRect::from_pixels(rect, 1366, 768);
        let back = norm.to_pixels(1366, 768);
        assert_eq!(back, rect);
        let expanded = norm.expanded(1.1);
        assert!(expanded.w > norm.w && expanded.h > norm.h);
        expanded.validate().unwrap();
    }
}
