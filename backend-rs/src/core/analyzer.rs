//! Alpha-channel geometry analysis, classification and dead-band planning.
//!
//! Pure functions over RGBA images. Thresholds and the dead-band formula are
//! frozen: `CORE_ALPHA=200` marks the meaningful core, `FULL_ALPHA=8` the outer
//! shadow halo; the ±2 percentage-point dead band preserves in-tolerance
//! vendor artwork untouched.

use image::RgbaImage;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{ProtocolError, Result};
pub use crate::policy::CLASSES;

pub const CORE_ALPHA: u8 = 200;
pub const FULL_ALPHA: u8 = 8;

/// Aspect-ratio and IoU gates kept in one table for the classifier.
pub const CIRCLE_ASPECT_RANGE: (f64, f64) = (0.95, 1.05);
pub const CIRCLE_IOU_MIN: f64 = 0.92;
pub const RECT_FILL_MIN: f64 = 0.86;
pub const RECT_RING_MIN: f64 = 0.75;

/// A plate whose corners stay this opaque is considered square-cornered.
pub const SHARP_CORNER_ALPHA: f64 = 0.5;

/// Convex-hull fill baseline (a superellipse squircle occupies ~92.7% of its box).
pub const SQUIRCLE_FILL_REF: f64 = 0.927;
pub const OPTICAL_FILL_MIN: f64 = 0.35;

/// Python-equivalent banker's rounding (round half to even).
#[inline]
pub fn py_round(value: f64) -> i64 {
    value.round_ties_even() as i64
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Classification {
    #[serde(rename = "class")]
    pub cls: String,
    pub reason: String,
    pub confidence: String,
}

fn default_core_alpha() -> u8 {
    CORE_ALPHA
}

fn default_full_alpha() -> u8 {
    FULL_ALPHA
}

fn default_corner_alpha() -> f64 {
    1.0
}

/// Measured geometry of one source image.
///
/// Field names match the frozen Python `IconMetrics` schema persisted inside
/// `manifest.json`'s analysis cache.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IconMetrics {
    pub core_bbox: [u32; 4],
    pub full_bbox: [u32; 4],
    pub source_ratio: f64,
    pub strict_ratio: Option<f64>,
    pub width_ratio: f64,
    pub height_ratio: f64,
    pub fill: f64,
    pub ring: f64,
    pub ellipse_iou: f64,
    pub aspect: f64,
    pub cx: f64,
    pub cy: f64,
    #[serde(default = "default_core_alpha")]
    pub core_alpha: u8,
    #[serde(default = "default_full_alpha")]
    pub full_alpha: u8,
    #[serde(default = "default_corner_alpha")]
    pub corner_alpha: f64,
    #[serde(default)]
    pub hull_fill: Option<f64>,
}

impl IconMetrics {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("IconMetrics serialization never fails")
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        serde_json::from_value(value.clone())
            .map_err(|e| ProtocolError::new("INVALID_REQUEST", format!("invalid IconMetrics: {e}")))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    pub action: String,
    pub reason: String,
    pub target_ratio: f64,
    pub inner_target_ratio: Option<f64>,
    pub scale: f64,
}

impl Plan {
    pub fn as_value(&self) -> Value {
        serde_json::to_value(self).expect("Plan serialization never fails")
    }
}

/// Convex-hull area over the core bounding box using pixel-cell outer corners.
fn convex_hull_fill(mask: &[bool], w: usize, h: usize) -> f64 {
    if w == 0 || h == 0 {
        return 0.0;
    }

    let mut row_bounds: Vec<(usize, i64, i64)> = Vec::with_capacity(h);
    for ry in 0..h {
        let row = &mask[ry * w..(ry + 1) * w];
        if let Some(lx) = row.iter().position(|&v| v) {
            let rx = row.iter().rposition(|&v| v).unwrap_or(lx);
            row_bounds.push((ry, lx as i64, rx as i64 + 1));
        }
    }
    if row_bounds.is_empty() {
        return 0.0;
    }

    #[inline]
    fn cross(o: (i64, i64), a: (i64, i64), b: (i64, i64)) -> i64 {
        (a.0 - o.0) * (b.1 - o.1) - (a.1 - o.1) * (b.0 - o.0)
    }

    let mut left_chain: Vec<(i64, i64)> = Vec::with_capacity(row_bounds.len() * 2);
    for &(ry, lx, _) in &row_bounds {
        let ry = ry as i64;
        for pt in [(lx, ry), (lx, ry + 1)] {
            while left_chain.len() >= 2
                && cross(
                    left_chain[left_chain.len() - 2],
                    left_chain[left_chain.len() - 1],
                    pt,
                ) >= 0
            {
                left_chain.pop();
            }
            left_chain.push(pt);
        }
    }

    let mut right_chain: Vec<(i64, i64)> = Vec::with_capacity(row_bounds.len() * 2);
    for &(ry, _, rx) in row_bounds.iter().rev() {
        let ry = ry as i64;
        for pt in [(rx, ry + 1), (rx, ry)] {
            while right_chain.len() >= 2
                && cross(
                    right_chain[right_chain.len() - 2],
                    right_chain[right_chain.len() - 1],
                    pt,
                ) >= 0
            {
                right_chain.pop();
            }
            right_chain.push(pt);
        }
    }

    left_chain.extend(right_chain);
    let n = left_chain.len();
    let mut area2: i64 = 0;
    for i in 0..n {
        let (xa, ya) = left_chain[i];
        let (xb, yb) = left_chain[(i + 1) % n];
        area2 += xa * yb - ya * xb;
    }
    ((area2.abs() as f64) / (2.0 * w as f64 * h as f64)).min(1.0)
}

/// Fast single-pass core bounding-box coverage ratio for the renderer's
/// size-convergence loop (avoids recomputing ellipse IoU, ring, and convex hull).
pub fn core_source_ratio(img: &RgbaImage) -> Option<f64> {
    let (img_w, img_h) = img.dimensions();
    if img_w == 0 || img_h == 0 {
        return None;
    }
    let raw = img.as_raw();
    let stride = img_w as usize * 4;
    let mut x0 = u32::MAX;
    let mut y0 = u32::MAX;
    let mut x1 = 0_u32;
    let mut y1 = 0_u32;
    for y in 0..img_h {
        let row = &raw[y as usize * stride..(y as usize + 1) * stride];
        for x in 0..img_w {
            if row[x as usize * 4 + 3] > CORE_ALPHA {
                if x < x0 {
                    x0 = x;
                }
                if y < y0 {
                    y0 = y;
                }
                if x + 1 > x1 {
                    x1 = x + 1;
                }
                if y + 1 > y1 {
                    y1 = y + 1;
                }
            }
        }
    }
    if x1 == 0 {
        return None;
    }
    Some((x1 - x0).max(y1 - y0) as f64 / img_w.max(img_h) as f64)
}

pub fn analyze(img: &RgbaImage) -> Result<IconMetrics> {
    let (img_w, img_h) = img.dimensions();
    if img_w == 0 || img_h == 0 {
        return Err(ProtocolError::new("INVALID_REQUEST", "Icon has no opaque core"));
    }

    let raw = img.as_raw();
    let stride = img_w as usize * 4;

    let mut core_x0 = u32::MAX;
    let mut core_y0 = u32::MAX;
    let mut core_x1 = 0_u32;
    let mut core_y1 = 0_u32;

    let mut full_x0 = u32::MAX;
    let mut full_y0 = u32::MAX;
    let mut full_x1 = 0_u32;
    let mut full_y1 = 0_u32;

    let mut strict_x0 = u32::MAX;
    let mut strict_y0 = u32::MAX;
    let mut strict_x1 = 0_u32;
    let mut strict_y1 = 0_u32;

    for y in 0..img_h {
        let row = &raw[y as usize * stride..(y as usize + 1) * stride];
        for x in 0..img_w {
            let a = row[x as usize * 4 + 3];
            if a > FULL_ALPHA {
                if x < full_x0 {
                    full_x0 = x;
                }
                if y < full_y0 {
                    full_y0 = y;
                }
                if x + 1 > full_x1 {
                    full_x1 = x + 1;
                }
                if y + 1 > full_y1 {
                    full_y1 = y + 1;
                }
                if a > CORE_ALPHA {
                    if x < core_x0 {
                        core_x0 = x;
                    }
                    if y < core_y0 {
                        core_y0 = y;
                    }
                    if x + 1 > core_x1 {
                        core_x1 = x + 1;
                    }
                    if y + 1 > core_y1 {
                        core_y1 = y + 1;
                    }
                    if a > 250 {
                        if x < strict_x0 {
                            strict_x0 = x;
                        }
                        if y < strict_y0 {
                            strict_y0 = y;
                        }
                        if x + 1 > strict_x1 {
                            strict_x1 = x + 1;
                        }
                        if y + 1 > strict_y1 {
                            strict_y1 = y + 1;
                        }
                    }
                }
            }
        }
    }

    if core_x1 == 0 || full_x1 == 0 {
        return Err(ProtocolError::new("INVALID_REQUEST", "Icon has no opaque core"));
    }

    let core_bbox = [core_x0, core_y0, core_x1, core_y1];
    let full_bbox = [full_x0, full_y0, full_x1, full_y1];
    let w = (core_x1 - core_x0) as usize;
    let h = (core_y1 - core_y0) as usize;
    let wf = w as f64;
    let hf = h as f64;

    let mut mask = vec![false; w * h];
    let mut mask_sum: usize = 0;

    let hx: Vec<f64> = (0..w)
        .map(|x| {
            let d = (x as f64 + 0.5 - wf / 2.0) / (wf / 2.0);
            d * d
        })
        .collect();
    let hy: Vec<f64> = (0..h)
        .map(|y| {
            let d = (y as f64 + 0.5 - hf / 2.0) / (hf / 2.0);
            d * d
        })
        .collect();

    let mut inter: usize = 0;
    let mut uni: usize = 0;

    for dy in 0..h {
        let src_row = &raw[(core_y0 as usize + dy) * stride..];
        let hy_val = hy[dy];
        let mask_row = &mut mask[dy * w..(dy + 1) * w];
        for dx in 0..w {
            let a = src_row[(core_x0 as usize + dx) * 4 + 3];
            let m = a > CORE_ALPHA;
            mask_row[dx] = m;
            if m {
                mask_sum += 1;
            }
            let e = (hy_val + hx[dx]) <= 1.0;
            if m && e {
                inter += 1;
            }
            if m || e {
                uni += 1;
            }
        }
    }

    let ellipse_iou = if uni > 0 { inter as f64 / uni as f64 } else { 0.0 };
    let fill = mask_sum as f64 / (wf * hf);

    let ix = py_round(wf * 0.08).clamp(0, w as i64 - 1) as usize;
    let iy = py_round(hf * 0.08).clamp(0, h as i64 - 1) as usize;
    let x_end = (w - ix).max(ix + 1);
    let y_end = (h - iy).max(iy + 1);

    let mut ring_sum: usize = 0;
    let mut ring_len: usize = 0;
    for dx in ix..x_end {
        if mask[iy * w + dx] {
            ring_sum += 1;
        }
        if mask[(h - 1 - iy) * w + dx] {
            ring_sum += 1;
        }
        ring_len += 2;
    }
    for dy in iy..y_end {
        if mask[dy * w + ix] {
            ring_sum += 1;
        }
        if mask[dy * w + (w - 1 - ix)] {
            ring_sum += 1;
        }
        ring_len += 2;
    }
    let ring = ring_sum as f64 / ring_len as f64;

    let canvas = img_w.max(img_h) as f64;
    let strict_ratio = if strict_x1 > 0 {
        Some((strict_x1 - strict_x0).max(strict_y1 - strict_y0) as f64 / canvas)
    } else {
        None
    };

    let patch = py_round((w.min(h) as f64) * 0.02).max(1) as u32;
    let corner_ranges = [
        (core_x0, core_x0.saturating_add(patch).min(core_x1), core_y0, core_y0.saturating_add(patch).min(core_y1)),
        (core_x1.saturating_sub(patch).max(core_x0), core_x1, core_y0, core_y0.saturating_add(patch).min(core_y1)),
        (core_x0, core_x0.saturating_add(patch).min(core_x1), core_y1.saturating_sub(patch).max(core_y0), core_y1),
        (core_x1.saturating_sub(patch).max(core_x0), core_x1, core_y1.saturating_sub(patch).max(core_y0), core_y1),
    ];
    let mut corner_sum: u64 = 0;
    let mut corner_count: u64 = 0;
    for (rx0, rx1, ry0, ry1) in corner_ranges {
        for y in ry0..ry1 {
            let row = &raw[y as usize * stride..];
            for x in rx0..rx1 {
                corner_sum += row[x as usize * 4 + 3] as u64;
                corner_count += 1;
            }
        }
    }
    let corner_alpha = if corner_count > 0 {
        (corner_sum as f64 / corner_count as f64) / 255.0
    } else {
        1.0
    };

    Ok(IconMetrics {
        core_bbox,
        full_bbox,
        source_ratio: w.max(h) as f64 / canvas,
        strict_ratio,
        width_ratio: wf / canvas,
        height_ratio: hf / canvas,
        fill,
        ring,
        ellipse_iou,
        aspect: wf / hf,
        cx: (core_x0 + core_x1) as f64 / 2.0,
        cy: (core_y0 + core_y1) as f64 / 2.0,
        core_alpha: CORE_ALPHA,
        full_alpha: FULL_ALPHA,
        corner_alpha,
        hull_fill: Some(convex_hull_fill(&mask, w, h)),
    })
}

pub fn classify(metrics: &IconMetrics) -> Classification {
    if CIRCLE_ASPECT_RANGE.0 <= metrics.aspect
        && metrics.aspect <= CIRCLE_ASPECT_RANGE.1
        && metrics.ellipse_iou >= CIRCLE_IOU_MIN
    {
        return Classification {
            cls: "plate-circle".to_string(),
            reason: "ellipse_silhouette".to_string(),
            confidence: "high".to_string(),
        };
    }
    if metrics.fill >= RECT_FILL_MIN && metrics.ring >= RECT_RING_MIN {
        return Classification {
            cls: "plate-rect".to_string(),
            reason: "filled_silhouette".to_string(),
            confidence: "medium".to_string(),
        };
    }
    Classification {
        cls: "artwork".to_string(),
        reason: "ambiguous_preserve_artwork".to_string(),
        confidence: "review".to_string(),
    }
}

pub fn suggest_class(metrics: &IconMetrics) -> Option<&'static str> {
    if metrics.fill >= RECT_FILL_MIN
        && metrics.ring >= RECT_RING_MIN
        && metrics.corner_alpha >= SHARP_CORNER_ALPHA
        && (0.85..=1.18).contains(&metrics.aspect)
    {
        Some("plate-rounded")
    } else {
        None
    }
}

pub fn optical_target(metrics: &IconMetrics, cls: &str, target: f64) -> f64 {
    if cls == "glyph" || cls == "plate-rounded" {
        return target;
    }
    let fill_val = metrics.hull_fill.unwrap_or(metrics.fill);
    if fill_val <= 0.0 {
        return target;
    }
    let raw = target * (SQUIRCLE_FILL_REF / fill_val.max(OPTICAL_FILL_MIN)).powf(0.28);
    let lo = (target * 0.985).max(0.50);
    let hi = (target * 1.045).min(target.max(0.90));
    raw.max(lo).min(hi)
}

pub fn plan(
    metrics: &IconMetrics,
    cls: &str,
    target: f64,
    deadband: f64,
    inner: f64,
) -> Plan {
    let src = metrics.source_ratio;
    if cls == "glyph" {
        return Plan {
            action: "add_plate".to_string(),
            reason: "reviewed_glyph".to_string(),
            target_ratio: target,
            inner_target_ratio: Some(target * inner),
            scale: target * inner / src,
        };
    }
    let eff = optical_target(metrics, cls, target);
    let in_band = eff - deadband - 1e-9 <= src && src <= eff + deadband + 1e-9;
    if in_band && cls != "plate-rounded" {
        return Plan {
            action: "keep".to_string(),
            reason: "within_deadband".to_string(),
            target_ratio: eff,
            inner_target_ratio: None,
            scale: 1.0,
        };
    }
    let action = if src > eff + 1e-9 { "shrink" } else { "enlarge" };
    let reason = if in_band && cls == "plate-rounded" {
        "round_plate"
    } else {
        "outside_deadband"
    };
    Plan {
        action: action.to_string(),
        reason: reason.to_string(),
        target_ratio: eff,
        inner_target_ratio: None,
        scale: eff / src,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::{DEFAULT_DEADBAND, DEFAULT_INNER, DEFAULT_TARGET};
    use image::Rgba;

    fn make_rect_icon(extent: u32) -> RgbaImage {
        let mut img = RgbaImage::new(256, 256);
        let off = (256 - extent) / 2;
        for y in off..off + extent {
            for x in off..off + extent {
                img.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        img
    }

    fn make_circle_icon(diameter: u32) -> RgbaImage {
        let mut img = RgbaImage::new(256, 256);
        let off = (256 - diameter) as f64 / 2.0;
        let r = diameter as f64 / 2.0;
        let cx = off + r;
        let cy = off + r;
        for y in 0..256 {
            for x in 0..256 {
                let dx = x as f64 + 0.5 - cx;
                let dy = y as f64 + 0.5 - cy;
                if dx * dx + dy * dy <= r * r {
                    img.put_pixel(x, y, Rgba([0, 0, 255, 255]));
                }
            }
        }
        img
    }

    fn make_sparse_glyph() -> RgbaImage {
        let mut img = RgbaImage::new(256, 256);
        for y in 90..166 {
            for x in 118..138 {
                img.put_pixel(x, y, Rgba([255, 255, 0, 255]));
            }
        }
        for y in 118..138 {
            for x in 90..166 {
                img.put_pixel(x, y, Rgba([255, 255, 0, 255]));
            }
        }
        img
    }

    #[test]
    fn py_round_ties_to_even() {
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
        assert_eq!(py_round(-2.5), -2);
        assert_eq!(py_round(256.0 * 0.83), 212);
    }

    #[test]
    fn empty_image_errors() {
        let img = RgbaImage::new(64, 64);
        assert!(analyze(&img).is_err());
    }

    #[test]
    fn classify_rect_circle_and_glyph() {
        let rect_m = analyze(&make_rect_icon(200)).unwrap();
        let rect_c = classify(&rect_m);
        assert_eq!(rect_c.cls, "plate-rect");
        assert_eq!(rect_c.confidence, "medium");
        assert_eq!(suggest_class(&rect_m), Some("plate-rounded"));

        let circ_m = analyze(&make_circle_icon(200)).unwrap();
        let circ_c = classify(&circ_m);
        assert_eq!(circ_c.cls, "plate-circle");
        assert_eq!(circ_c.confidence, "high");

        let glyph_m = analyze(&make_sparse_glyph()).unwrap();
        let glyph_c = classify(&glyph_m);
        assert_eq!(glyph_c.cls, "artwork");
        assert_eq!(glyph_c.confidence, "review");
    }

    #[test]
    fn suggest_class_guards_aspect() {
        let mut banner = RgbaImage::new(256, 256);
        for y in 72..184 {
            for x in 8..248 {
                banner.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        let m = analyze(&banner).unwrap();
        assert_eq!(suggest_class(&m), None);
    }

    #[test]
    fn metrics_value_round_trip() {
        let m = analyze(&make_rect_icon(200)).unwrap();
        let v = m.to_value();
        let restored = IconMetrics::from_value(&v).unwrap();
        assert_eq!(restored, m);
    }

    #[test]
    fn plan_deadband_and_optical_target() {
        let circ_m = analyze(&make_circle_icon(200)).unwrap();
        let circ_opt = optical_target(&circ_m, "plate-circle", DEFAULT_TARGET);
        assert!(circ_opt > 0.855 && circ_opt < 0.875);

        let rect_m = analyze(&make_rect_icon(208)).unwrap();
        let p_keep = plan(&rect_m, "plate-rect", DEFAULT_TARGET, DEFAULT_DEADBAND, DEFAULT_INNER);
        assert_eq!(p_keep.action, "keep");
        assert_eq!(p_keep.reason, "within_deadband");

        let p_round = plan(&rect_m, "plate-rounded", DEFAULT_TARGET, DEFAULT_DEADBAND, DEFAULT_INNER);
        assert_eq!(p_round.reason, "round_plate");
        assert!((p_round.target_ratio - DEFAULT_TARGET).abs() < 1e-12);

        let glyph_m = analyze(&make_sparse_glyph()).unwrap();
        let p_glyph = plan(&glyph_m, "glyph", DEFAULT_TARGET, DEFAULT_DEADBAND, DEFAULT_INNER);
        assert_eq!(p_glyph.action, "add_plate");
        assert!((p_glyph.inner_target_ratio.unwrap() - DEFAULT_TARGET * DEFAULT_INNER).abs() < 1e-12);
    }
}
