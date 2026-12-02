//! Rendering pipeline: squircle plates, adaptive contrast, shadow decay.
//!
//! Pure functions: images and metrics in, images and render metadata out. The
//! measure-correct loop in [`normalize`] always resamples from the original
//! crop (never from an already-resampled candidate), which keeps multi-size
//! output faithful to the source instead of accumulating resampling error.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use image::{
    codecs::png::PngEncoder, imageops, ExtendedColorType, GrayImage, ImageEncoder, Luma, Rgba,
    RgbaImage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::errors::{ProtocolError, Result};

use super::analyzer::{core_source_ratio, py_round, IconMetrics};

/// Squircle exponent (`n = 4`) and shadow strength behind glyph plates.
pub const SQUIRCLE_EXPONENT: u32 = 4;
pub const SHADOW_ALPHA: f64 = 0.28;

/// Metadata of one rendered candidate; key set frozen (persisted).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RenderInfo {
    pub plate_color: Option<String>,
    pub shadow_clamped: bool,
    pub effective_scale_native: f64,
    pub crop_bbox: [u32; 4],
    pub placement: [i32; 2],
    pub content_core_pixels: u32,
    pub desired_content_core_pixels: u32,
    pub pixel_target_error: i32,
}

impl RenderInfo {
    pub fn as_value(&self) -> Value {
        serde_json::to_value(self).expect("RenderInfo serialization never fails")
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        serde_json::from_value(value.clone())
            .map_err(|e| ProtocolError::new("INVALID_REQUEST", format!("invalid RenderInfo: {e}")))
    }
}

fn resize_rgba_lanczos(src: &RgbaImage, dst_w: u32, dst_h: u32) -> RgbaImage {
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    if src.dimensions() == (dst_w, dst_h) {
        return src.clone();
    }
    let mut dst = RgbaImage::new(dst_w, dst_h);
    let opts = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(true);
    Resizer::new()
        .resize(src, &mut dst, &opts)
        .expect("RgbaImage Lanczos3 resize never fails");
    dst
}

fn resize_gray_lanczos(src: &GrayImage, dst_w: u32, dst_h: u32) -> GrayImage {
    let dst_w = dst_w.max(1);
    let dst_h = dst_h.max(1);
    if src.dimensions() == (dst_w, dst_h) {
        return src.clone();
    }
    let mut dst = GrayImage::new(dst_w, dst_h);
    let opts = ResizeOptions::new()
        .resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3))
        .use_alpha(false);
    Resizer::new()
        .resize(src, &mut dst, &opts)
        .expect("GrayImage Lanczos3 resize never fails");
    dst
}

fn alpha_composite(dst: &mut RgbaImage, src: &RgbaImage, offset_x: i32, offset_y: i32) {
    let (dw, dh) = dst.dimensions();
    let (sw, sh) = src.dimensions();
    if dw == 0 || dh == 0 || sw == 0 || sh == 0 {
        return;
    }

    let x_start = offset_x.max(0);
    let y_start = offset_y.max(0);
    let x_end = (offset_x as i64 + sw as i64).min(dw as i64);
    let y_end = (offset_y as i64 + sh as i64).min(dh as i64);
    if x_start as i64 >= x_end || y_start as i64 >= y_end {
        return;
    }

    let dst_raw = dst.as_mut();
    let src_raw = src.as_raw();
    let dst_stride = dw as usize * 4;
    let src_stride = sw as usize * 4;

    for dy in y_start..y_end as i32 {
        let sy = (dy - offset_y) as usize;
        let dst_row = &mut dst_raw[dy as usize * dst_stride..];
        let src_row = &src_raw[sy * src_stride..];
        for dx in x_start..x_end as i32 {
            let sx = (dx - offset_x) as usize;
            let si = sx * 4;
            let sa = src_row[si + 3];
            if sa == 0 {
                continue;
            }
            let di = dx as usize * 4;
            if sa == 255 {
                dst_row[di..di + 4].copy_from_slice(&src_row[si..si + 4]);
                continue;
            }
            let da = dst_row[di + 3];
            if da == 0 {
                dst_row[di..di + 4].copy_from_slice(&src_row[si..si + 4]);
                continue;
            }
            let sa_f = sa as f64 / 255.0;
            let da_f = da as f64 / 255.0;
            let inv_sa = 1.0 - sa_f;
            let out_a = sa_f + da_f * inv_sa;
            for c in 0..3 {
                let numer = src_row[si + c] as f64 * sa_f + dst_row[di + c] as f64 * da_f * inv_sa;
                dst_row[di + c] = (numer / out_a).round_ties_even().clamp(0.0, 255.0) as u8;
            }
            dst_row[di + 3] = (out_a * 255.0).round_ties_even().clamp(0.0, 255.0) as u8;
        }
    }
}

fn gaussian_blur_1d_separable(buf: &[u8], w: usize, h: usize, sigma: f64) -> Vec<u8> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let radius = (3.0 * sigma).ceil().max(1.0) as isize;
    let klen = (radius * 2 + 1) as usize;
    let mut kernel = Vec::with_capacity(klen);
    let mut ksum = 0.0_f64;
    for k in -radius..=radius {
        let v = (-0.5 * (k as f64 / sigma).powi(2)).exp();
        kernel.push(v);
        ksum += v;
    }
    for v in &mut kernel {
        *v /= ksum;
    }

    let mut horiz = vec![0.0_f64; w * h];
    for y in 0..h {
        let row_off = y * w;
        for x in 0..w {
            let mut acc = 0.0_f64;
            for (ki, weight) in kernel.iter().enumerate() {
                let sx = (x as isize + ki as isize - radius).clamp(0, w as isize - 1) as usize;
                acc += buf[row_off + sx] as f64 * weight;
            }
            horiz[row_off + x] = acc;
        }
    }

    let mut out = vec![0_u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let mut acc = 0.0_f64;
            for (ki, weight) in kernel.iter().enumerate() {
                let sy = (y as isize + ki as isize - radius).clamp(0, h as isize - 1) as usize;
                acc += horiz[sy * w + x] * weight;
            }
            out[y * w + x] = py_round(acc).clamp(0, 255) as u8;
        }
    }
    out
}

/// Center-fit the source into a transparent square canvas.
pub fn fit_original(img: &RgbaImage, size: u32) -> RgbaImage {
    let mut out = RgbaImage::new(size, size);
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 || size == 0 {
        return out;
    }
    let scale = size as f64 / iw.max(ih) as f64;
    let nw = py_round(iw as f64 * scale).max(1) as u32;
    let nh = py_round(ih as f64 * scale).max(1) as u32;
    let ox = (size as i32 - nw as i32).div_euclid(2);
    let oy = (size as i32 - nh as i32).div_euclid(2);
    if (iw, ih) == (nw, nh) {
        alpha_composite(&mut out, img, ox, oy);
    } else {
        let resized = resize_rgba_lanczos(img, nw, nh);
        alpha_composite(&mut out, &resized, ox, oy);
    }
    out
}

fn _superellipse_mask_cached(size: u32) -> GrayImage {
    static CACHE: OnceLock<Mutex<HashMap<u32, GrayImage>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));

    if let Some(hit) = cache.lock().unwrap_or_else(|e| e.into_inner()).get(&size).cloned() {
        return hit;
    }

    if size == 0 {
        return GrayImage::new(0, 0);
    }

    let res = (size * 4).max(256);
    let half = res as f64 / 2.0;
    let half_res = res as usize / 2;
    let mut axis = vec![0.0_f64; res as usize];
    for i in 0..half_res {
        let v = ((i as f64 + 0.5 - half) / half).abs().powi(SQUIRCLE_EXPONENT as i32);
        axis[i] = v;
        axis[res as usize - 1 - i] = v;
    }

    let mut hi = GrayImage::new(res, res);
    {
        let raw = hi.as_mut();
        let w = res as usize;
        for y in 0..half_res {
            let ay = axis[y];
            let mirror_y = w - 1 - y;
            for x in 0..half_res {
                let val = if ay + axis[x] <= 1.0 { 255_u8 } else { 0_u8 };
                let mirror_x = w - 1 - x;
                raw[y * w + x] = val;
                raw[y * w + mirror_x] = val;
                raw[mirror_y * w + x] = val;
                raw[mirror_y * w + mirror_x] = val;
            }
        }
    }

    let mask = resize_gray_lanczos(&hi, size, size);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    guard.entry(size).or_insert_with(|| mask.clone());
    mask
}

/// Anti-aliased squircle alpha mask (`exponent = 4`).
pub fn superellipse_mask(size: u32) -> GrayImage {
    _superellipse_mask_cached(size)
}

pub fn glyph_is_dark_plate(glyph: &RgbaImage) -> bool {
    let mut weighted_lum = 0.0_f64;
    let mut weight_sum = 0.0_f64;
    for px in glyph.pixels() {
        let w = px[3] as f64 / 255.0;
        let r = px[0] as f64 / 255.0;
        let g = px[1] as f64 / 255.0;
        let b = px[2] as f64 / 255.0;
        weighted_lum += (0.2126 * r + 0.7152 * g + 0.0722 * b) * w;
        weight_sum += w;
    }
    (weighted_lum / weight_sum.max(1.0)) > 0.55
}

/// Frosted squircle plate whose tone adapts to the glyph's luminance.
pub fn make_plate(size: u32, glyph: &RgbaImage, dark: Option<bool>) -> (RgbaImage, &'static str) {
    let is_dark = dark.unwrap_or_else(|| glyph_is_dark_plate(glyph));
    let (top, bottom) = if is_dark {
        ([58_u8, 58, 62], [32_u8, 32, 36])
    } else {
        ([248_u8, 248, 250], [228_u8, 228, 232])
    };

    let mask = _superellipse_mask_cached(size);
    let mut plate = RgbaImage::new(size, size);
    if size > 0 {
        let denom = size.saturating_sub(1).max(1) as f64;
        for y in 0..size {
            let t = y as f64 / denom;
            let r = py_round(top[0] as f64 + (bottom[0] as f64 - top[0] as f64) * t)
                .clamp(0, 255) as u8;
            let g = py_round(top[1] as f64 + (bottom[1] as f64 - top[1] as f64) * t)
                .clamp(0, 255) as u8;
            let b = py_round(top[2] as f64 + (bottom[2] as f64 - top[2] as f64) * t)
                .clamp(0, 255) as u8;
            for x in 0..size {
                let Luma([a]) = *mask.get_pixel(x, y);
                plate.put_pixel(x, y, Rgba([r, g, b, a]));
            }
        }
    }

    (plate, if is_dark { "dark" } else { "light" })
}

/// Render one normalized candidate of `size` pixels.
pub fn normalize(
    img: &RgbaImage,
    metrics: &IconMetrics,
    cls: &str,
    size: u32,
    target: f64,
    inner: f64,
    plate_dark: Option<bool>,
) -> (RgbaImage, RenderInfo) {
    let mut out = RgbaImage::new(size, size);
    let core = metrics.core_bbox;
    let full = metrics.full_bbox;
    let extent = (core[2] - core[0]).max(core[3] - core[1]).max(1) as f64;
    let target_px = py_round(size as f64 * target).max(1) as u32;
    let desired = if cls == "glyph" {
        py_round(target_px as f64 * inner).max(1)
    } else {
        target_px as i64
    };
    let mut scale = desired as f64 / extent;

    let half_extent = [
        metrics.cx - full[0] as f64,
        full[2] as f64 - metrics.cx,
        metrics.cy - full[1] as f64,
        full[3] as f64 - metrics.cy,
    ]
    .into_iter()
    .fold(0.0_f64, f64::max);
    let safe = if half_extent > 0.0 {
        (size as f64 / 2.0 - 0.5) / half_extent
    } else {
        scale
    };
    let clamped = scale > safe;
    scale = scale.min(safe);

    let mut plate_color: Option<String> = None;
    if cls == "glyph" {
        let (plate, plate_kind) = make_plate(target_px, img, plate_dark);
        plate_color = Some(plate_kind.to_string());
        let origin = (size as i32 - target_px as i32).div_euclid(2);
        let shadow_dy = py_round(size as f64 * 0.01).max(1) as i32;
        let plate_mask = _superellipse_mask_cached(target_px);
        let mut alpha_buf = vec![0_u8; size as usize * size as usize];
        for my in 0..target_px {
            let dy = origin + shadow_dy + my as i32;
            if dy < 0 || dy >= size as i32 {
                continue;
            }
            for mx in 0..target_px {
                let dx = origin + mx as i32;
                if dx < 0 || dx >= size as i32 {
                    continue;
                }
                let a = plate_mask.get_pixel(mx, my)[0];
                if a > 0 {
                    alpha_buf[dy as usize * size as usize + dx as usize] =
                        py_round(a as f64 * SHADOW_ALPHA).clamp(0, 255) as u8;
                }
            }
        }
        let sigma = (size as f64 * 0.012).max(0.5);
        let blurred = gaussian_blur_1d_separable(&alpha_buf, size as usize, size as usize, sigma);
        let mut shadow = RgbaImage::new(size, size);
        for (px, a) in shadow.pixels_mut().zip(blurred) {
            *px = Rgba([0, 0, 0, a]);
        }
        alpha_composite(&mut out, &shadow, 0, 0);
        alpha_composite(&mut out, &plate, origin, origin);
    }

    let mut crop = imageops::crop_imm(img, full[0], full[1], full[2] - full[0], full[3] - full[1])
        .to_image();

    if cls == "plate-rounded" {
        let cw = (core[2] - core[0]).max(1);
        let ch = (core[3] - core[1]).max(1);
        let sq = _superellipse_mask_cached(cw.max(ch));
        let core_mask = if (cw, ch) != sq.dimensions() {
            resize_gray_lanczos(&sq, cw, ch)
        } else {
            sq
        };
        let rel_x0 = core[0].saturating_sub(full[0]);
        let rel_y0 = core[1].saturating_sub(full[1]);
        let rel_x1 = rel_x0 + cw;
        let rel_y1 = rel_y0 + ch;
        let (crop_w, crop_h) = crop.dimensions();
        for y in 0..crop_h {
            for x in 0..crop_w {
                let px = crop.get_pixel_mut(x, y);
                if x >= rel_x0 && x < rel_x1 && y >= rel_y0 && y < rel_y1 {
                    let m = core_mask.get_pixel(x - rel_x0, y - rel_y0)[0] as u32;
                    px[3] = ((px[3] as u32 * m + 127) / 255) as u8;
                } else {
                    px[3] = 0;
                }
            }
        }
    }

    struct Candidate {
        error: i64,
        layer: RgbaImage,
        scale: f64,
        offset: [i32; 2],
        measured: i64,
    }

    let mut best: Option<Candidate> = None;
    let (crop_w, crop_h) = crop.dimensions();
    for _ in 0..4 {
        let sw = py_round(crop_w as f64 * scale).max(1) as u32;
        let sh = py_round(crop_h as f64 * scale).max(1) as u32;
        let scaled = resize_rgba_lanczos(&crop, sw, sh);
        let ox = py_round(size as f64 / 2.0 - (metrics.cx - full[0] as f64) * scale) as i32;
        let oy = py_round(size as f64 / 2.0 - (metrics.cy - full[1] as f64) * scale) as i32;
        let mut layer = RgbaImage::new(size, size);
        alpha_composite(&mut layer, &scaled, ox, oy);
        let measured = core_source_ratio(&layer)
            .map(|r| py_round(r * size as f64))
            .unwrap_or(0);
        let error = (measured - desired).abs();
        let is_better = best.as_ref().is_none_or(|b| error < b.error);
        if is_better {
            best = Some(Candidate {
                error,
                layer,
                scale,
                offset: [ox, oy],
                measured,
            });
        }
        if error == 0 || measured == 0 {
            break;
        }
        let proposed = (scale * desired as f64 / measured as f64).min(safe);
        if (proposed - scale).abs() < 1e-12 {
            break;
        }
        scale = proposed;
    }

    let chosen = best.expect("at least one normalization trial runs");
    alpha_composite(&mut out, &chosen.layer, 0, 0);

    let info = RenderInfo {
        plate_color,
        shadow_clamped: clamped,
        effective_scale_native: chosen.scale,
        crop_bbox: full,
        placement: chosen.offset,
        content_core_pixels: chosen.measured.max(0) as u32,
        desired_content_core_pixels: desired.max(0) as u32,
        pixel_target_error: (chosen.measured - desired) as i32,
    };
    (out, info)
}

pub fn encode_png(img: &RgbaImage) -> Result<Vec<u8>> {
    let mut buf = Vec::new();
    let encoder = PngEncoder::new(&mut buf);
    encoder
        .write_image(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8)
        .map_err(|e| ProtocolError::new("IO_ERROR", format!("PNG encoding failed: {e}")))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::analyzer::analyze;
    use crate::policy::{DEFAULT_INNER, DEFAULT_TARGET};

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

    #[test]
    fn superellipse_mask_shape_and_antialiasing() {
        let mask = superellipse_mask(128);
        assert_eq!(mask.get_pixel(64, 64)[0], 255);
        assert_eq!(mask.get_pixel(0, 0)[0], 0);
        assert_eq!(mask.get_pixel(2, 64)[0], 255);

        let mask64 = superellipse_mask(64);
        let partial = mask64.pixels().filter(|p| p[0] > 0 && p[0] < 255).count();
        assert!(partial > 10);
    }

    #[test]
    fn make_plate_adapts_contrast() {
        let light_glyph = RgbaImage::from_pixel(64, 64, Rgba([255, 255, 255, 255]));
        let (plate_d, kind_d) = make_plate(128, &light_glyph, None);
        assert_eq!(kind_d, "dark");
        let center_d = plate_d.get_pixel(64, 64);
        assert!(center_d[0] < 128);
        assert_eq!(center_d[3], 255);
        assert_eq!(plate_d.get_pixel(0, 0)[3], 0);

        let dark_glyph = RgbaImage::from_pixel(64, 64, Rgba([10, 10, 30, 255]));
        let (plate_l, kind_l) = make_plate(128, &dark_glyph, None);
        assert_eq!(kind_l, "light");
        assert!(plate_l.get_pixel(64, 64)[0] > 128);
    }

    #[test]
    fn normalize_converges_and_clips_plate_rounded() {
        for extent in [198, 224, 252] {
            let src = make_rect_icon(extent);
            let m = analyze(&src).unwrap();
            let (out, info) = normalize(&src, &m, "plate-rect", 256, DEFAULT_TARGET, DEFAULT_INNER, None);
            let measured = analyze(&out).unwrap().source_ratio;
            assert!((measured - DEFAULT_TARGET).abs() <= 0.01);
            assert!(info.pixel_target_error.abs() <= 1);
        }

        let mut square_with_halo = RgbaImage::new(256, 256);
        for x in 8..248 {
            square_with_halo.put_pixel(x, 8, Rgba([0, 0, 0, 24]));
            square_with_halo.put_pixel(x, 247, Rgba([0, 0, 0, 24]));
        }
        for y in 24..232 {
            for x in 24..232 {
                square_with_halo.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        let m = analyze(&square_with_halo).unwrap();
        let (rounded, _) = normalize(&square_with_halo, &m, "plate-rounded", 256, 0.88, DEFAULT_INNER, None);
        let out_m = analyze(&rounded).unwrap();
        assert!(out_m.corner_alpha < 0.1);
    }

    #[test]
    fn fit_original_and_encode_png_work() {
        let src = make_rect_icon(224);
        let fitted = fit_original(&src, 256);
        assert_eq!(fitted.dimensions(), (256, 256));
        let png = encode_png(&fitted).unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    }
}
