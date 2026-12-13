//! Color-grading looks applied identically to YUV420p and packed RGBA/BGRA frames.
//!
//! Each look is defined by a 3×4 sRGB color matrix (row-major `[r, g, b, bias]`)
//! and an optional radial edge vignette. Applying the same specification in
//! [`apply_yuv`] and [`apply_packed`] guarantees pixel-consistent output across
//! desktop FFmpeg and mobile native pipelines.

use crate::compositor::PixelFormat;
use crate::error::{Error, Result};
use crate::frame::{planes_mut, rgb_to_yuv};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

/// Preset color-grading looks for video clips.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Look {
    /// Original, unmodified picture.
    #[default]
    None,
    /// Warm nostalgic home-movie film: amber highlights, soft contrast lift.
    WarmFilm,
    /// Sun-drenched golden warmth with rich midtones.
    GoldenHour,
    /// Theatrical filmic contrast with subtle cool shadows and warm highlights.
    Cinema,
    /// Classic analog home-tape look: lifted blacks, warm magenta shift, gentle vignette.
    VintageTape,
    /// Crisp, vibrant travel colors with boosted saturation and clarity.
    Vivid,
    /// Classic high-contrast black & white with subtle vignette.
    Noir,
    /// Luminous, soft romantic warmth with gently lifted shadows.
    SoftGlow,
    /// Bright, lively, warm celebration pop.
    Festive,
}

impl Look {
    pub const ALL: [Look; 9] = [
        Look::None,
        Look::WarmFilm,
        Look::GoldenHour,
        Look::Cinema,
        Look::VintageTape,
        Look::Vivid,
        Look::Noir,
        Look::SoftGlow,
        Look::Festive,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Look::None => "none",
            Look::WarmFilm => "warm_film",
            Look::GoldenHour => "golden_hour",
            Look::Cinema => "cinema",
            Look::VintageTape => "vintage_tape",
            Look::Vivid => "vivid",
            Look::Noir => "noir",
            Look::SoftGlow => "soft_glow",
            Look::Festive => "festive",
        }
    }

    /// 3×4 sRGB color matrix `[r, g, b, bias]` for each output channel in `0..=1`.
    pub const fn matrix(self) -> [[f32; 4]; 3] {
        match self {
            Look::None => [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
            ],
            // Warm nostalgic print: gentle amber lift, muted deep blues, soft blacks.
            Look::WarmFilm => [
                [1.08, 0.05, -0.02, 0.025],
                [0.02, 1.01, 0.01, 0.015],
                [-0.04, 0.02, 0.88, 0.015],
            ],
            // Golden sunset: rich warm reds/golds, soft amber midtones.
            Look::GoldenHour => [
                [1.14, 0.08, -0.04, 0.02],
                [0.04, 1.02, -0.02, 0.005],
                [-0.06, -0.02, 0.84, 0.0],
            ],
            // Theatrical cinema: deeper contrast, cool-tinted shadows, warm highlights.
            Look::Cinema => [
                [1.12, -0.02, -0.03, -0.035],
                [-0.02, 1.06, 0.02, -0.02],
                [-0.03, 0.04, 1.08, 0.005],
            ],
            // Analog home tape: lifted dusty blacks, slight magenta/warm cast, desaturated.
            Look::VintageTape => [
                [0.96, 0.08, 0.02, 0.055],
                [0.04, 0.90, 0.05, 0.040],
                [0.06, 0.05, 0.86, 0.060],
            ],
            // Vivid travel: crisp saturation and micro-contrast boost.
            Look::Vivid => [
                [1.22, -0.09, -0.04, -0.025],
                [-0.06, 1.18, -0.04, -0.020],
                [-0.04, -0.07, 1.20, -0.020],
            ],
            // Classic high-contrast B&W (BT.709 luma weighted with punchy contrast).
            Look::Noir => [
                [0.255, 0.822, 0.083, -0.065],
                [0.255, 0.822, 0.083, -0.065],
                [0.255, 0.822, 0.083, -0.065],
            ],
            // Luminous romantic pastel: airy lifted shadows, delicate rose-warmth.
            Look::SoftGlow => [
                [1.02, 0.04, 0.01, 0.045],
                [0.02, 0.99, 0.02, 0.040],
                [0.02, 0.03, 0.97, 0.045],
            ],
            // Festive celebration: bright, lively, warm pop.
            Look::Festive => [
                [1.15, 0.02, -0.04, 0.015],
                [-0.02, 1.10, -0.02, 0.010],
                [-0.05, -0.02, 1.08, 0.005],
            ],
        }
    }

    /// Subtle radial edge darkening (`0.0` = none, `1.0` = full black corners).
    pub const fn vignette(self) -> f32 {
        match self {
            Look::VintageTape => 0.22,
            Look::Cinema => 0.14,
            Look::Noir => 0.18,
            Look::WarmFilm => 0.08,
            _ => 0.0,
        }
    }
}

#[inline]
fn grade_rgb(m: &[[f32; 4]; 3], r: f32, g: f32, b: f32, vig: f32) -> (u8, u8, u8) {
    let ro = ((m[0][0] * r + m[0][1] * g + m[0][2] * b + m[0][3]) * vig).clamp(0.0, 1.0);
    let go = ((m[1][0] * r + m[1][1] * g + m[1][2] * b + m[1][3]) * vig).clamp(0.0, 1.0);
    let bo = ((m[2][0] * r + m[2][1] * g + m[2][2] * b + m[2][3]) * vig).clamp(0.0, 1.0);
    (
        (ro * 255.0).round() as u8,
        (go * 255.0).round() as u8,
        (bo * 255.0).round() as u8,
    )
}

#[inline]
fn vignette_factor(strength: f32, x: usize, y: usize, w: usize, h: usize) -> f32 {
    if strength <= 0.0 {
        return 1.0;
    }
    let nx = (x as f32 + 0.5) / (w as f32 * 0.5) - 1.0;
    let ny = (y as f32 + 0.5) / (h as f32 * 0.5) - 1.0;
    let d2 = (nx * nx + ny * ny) * 0.5;
    (1.0 - strength * d2).clamp(0.0, 1.0)
}

/// Apply `look` in-place to a BT.709 limited-range `yuv420p` frame (`width`×`height`, both even).
pub(crate) fn apply_yuv(look: Look, frame: &mut [u8], width: u32, height: u32) {
    if look == Look::None {
        return;
    }
    let (w, h) = (width as usize, height as usize);
    let m = look.matrix();
    let vig_strength = look.vignette();
    let (yp, up, vp) = planes_mut(frame, w, h);
    yp.par_chunks_mut(w * 2)
        .zip(up.par_chunks_mut(w / 2).zip(vp.par_chunks_mut(w / 2)))
        .enumerate()
        .for_each(|(cy, (yrows, (urow, vrow)))| {
            for cx in 0..w / 2 {
                let cb = (f32::from(urow[cx]) - 128.0) / 224.0;
                let cr = (f32::from(vrow[cx]) - 128.0) / 224.0;
                let (mut u_sum, mut v_sum) = (0u32, 0u32);
                for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let px = cx * 2 + dx;
                    let py = cy * 2 + dy;
                    let yi = dy * w + px;
                    let yy = (f32::from(yrows[yi]) - 16.0) / 219.0;
                    let r = (yy + 1.5748 * cr).clamp(0.0, 1.0);
                    let b = (yy + 1.8556 * cb).clamp(0.0, 1.0);
                    let g = ((yy - 0.2126 * r - 0.0722 * b) / 0.7152).clamp(0.0, 1.0);
                    let vig = vignette_factor(vig_strength, px, py, w, h);
                    let (ro, go, bo) = grade_rgb(&m, r, g, b, vig);
                    let yuv = rgb_to_yuv(ro, go, bo);
                    yrows[yi] = yuv[0];
                    u_sum += u32::from(yuv[1]);
                    v_sum += u32::from(yuv[2]);
                }
                urow[cx] = ((u_sum + 2) / 4) as u8;
                vrow[cx] = ((v_sum + 2) / 4) as u8;
            }
        });
}

/// Apply `look` in-place to a tightly packed opaque RGBA or BGRA frame.
pub fn apply_packed(
    look: Look,
    pixels: &mut [u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<()> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4));
    if width < 2
        || height < 2
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
        || width > 8192
        || height > 8192
        || expected != Some(pixels.len())
    {
        return Err(Error::InvalidProject(
            "look frames must have even dimensions and packed RGBA/BGRA buffers".into(),
        ));
    }
    if look == Look::None {
        return Ok(());
    }
    let (w, h) = (width as usize, height as usize);
    let m = look.matrix();
    let vig_strength = look.vignette();
    pixels
        .par_chunks_mut(w * 4)
        .enumerate()
        .for_each(|(y, row)| {
            for (x, p) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let (r, g, b) = match format {
                    PixelFormat::Rgba => (
                        f32::from(p[0]) / 255.0,
                        f32::from(p[1]) / 255.0,
                        f32::from(p[2]) / 255.0,
                    ),
                    PixelFormat::Bgra => (
                        f32::from(p[2]) / 255.0,
                        f32::from(p[1]) / 255.0,
                        f32::from(p[0]) / 255.0,
                    ),
                };
                let vig = vignette_factor(vig_strength, x, y, w, h);
                let (ro, go, bo) = grade_rgb(&m, r, g, b, vig);
                match format {
                    PixelFormat::Rgba => p.copy_from_slice(&[ro, go, bo, 255]),
                    PixelFormat::Bgra => p.copy_from_slice(&[bo, go, ro, 255]),
                }
            }
        });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{planes, solid};

    #[test]
    fn none_is_identity() {
        let mut yuv = solid(8, 8, rgb_to_yuv(120, 180, 90));
        let original = yuv.clone();
        apply_yuv(Look::None, &mut yuv, 8, 8);
        assert_eq!(yuv, original);

        let mut rgba = [120, 180, 90, 255].repeat(64);
        let original_rgba = rgba.clone();
        apply_packed(Look::None, &mut rgba, 8, 8, PixelFormat::Rgba).unwrap();
        assert_eq!(rgba, original_rgba);
    }

    #[test]
    fn noir_produces_neutral_monochrome() {
        let mut yuv = solid(8, 8, rgb_to_yuv(200, 80, 40));
        apply_yuv(Look::Noir, &mut yuv, 8, 8);
        let (_, u, v) = planes(&yuv, 8, 8);
        assert!(u.iter().all(|&b| b == 128));
        assert!(v.iter().all(|&b| b == 128));

        for format in [PixelFormat::Rgba, PixelFormat::Bgra] {
            let mut buf = [200, 80, 40, 255].repeat(64);
            apply_packed(Look::Noir, &mut buf, 8, 8, format).unwrap();
            for p in buf.as_chunks::<4>().0 {
                assert_eq!(p[0], p[1]);
                assert_eq!(p[1], p[2]);
                assert_eq!(p[3], 255);
            }
        }
    }

    #[test]
    fn every_look_stays_within_valid_bounds_and_changes_color() {
        for look in Look::ALL {
            let mut yuv = solid(8, 8, rgb_to_yuv(140, 120, 160));
            let original = yuv.clone();
            apply_yuv(look, &mut yuv, 8, 8);
            let (y, u, v) = planes(&yuv, 8, 8);
            assert!(y.iter().all(|&b| (16..=235).contains(&b)));
            assert!(u.iter().all(|&b| (16..=240).contains(&b)));
            assert!(v.iter().all(|&b| (16..=240).contains(&b)));
            if look != Look::None {
                assert_ne!(yuv, original, "{look:?} did not modify frame");
            }
        }
    }

    #[test]
    fn rejects_invalid_packed_buffers() {
        assert!(apply_packed(Look::WarmFilm, &mut [0; 64], 3, 4, PixelFormat::Rgba).is_err());
        assert!(apply_packed(Look::WarmFilm, &mut [0; 32], 4, 4, PixelFormat::Rgba).is_err());
    }

    #[test]
    fn json_round_trip() {
        for look in Look::ALL {
            let json = serde_json::to_string(&look).unwrap();
            assert_eq!(json, format!("\"{}\"", look.name()));
            let parsed: Look = serde_json::from_str(&json).unwrap();
            assert_eq!(parsed, look);
        }
    }
}
