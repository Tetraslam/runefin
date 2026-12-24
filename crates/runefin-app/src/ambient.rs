//! Dominant artwork colour for ambient light.
//!
//! [`extract_image_tint`] reads a small mip of an image that is already decoded, so prefer it when
//! a handle exists. Everything here blocks or scans pixels: call it off the UI thread.

use std::f32::consts::TAU;
use std::sync::Arc;

use rune::{Color, Image, ImageCache};

const HUE_BINS: usize = 24;
/// Longest side of the mip that gets sampled.
const SAMPLE_SIDE: u32 = 64;
const TINT_LIGHTNESS: f32 = 0.62;

/// Dominant tint of encoded artwork (JPEG, PNG or WebP). Decodes and blocks.
/// `None` for undecodable bytes and for artwork without a meaningful colour.
pub fn extract_tint(bytes: &[u8]) -> Option<Color> {
    let cache = ImageCache::new(Arc::new(|| {}));
    extract_image_tint(&cache.load(bytes))
}

/// Dominant tint of an image handle, without a second decode. Blocks until it is decoded.
pub fn extract_image_tint(image: &Image) -> Option<Color> {
    let [w, h] = image.wait().ok()?;
    let mut level = 0;
    while (w.max(h) >> level) > SAMPLE_SIDE {
        level += 1;
    }
    let (_, _, rgba) = image.mip_to_rgba(level).or_else(|| image.mip_to_rgba(0))?;
    extract_rgba_tint(&rgba)
}

/// Dominant tint of decoded straight-alpha sRGB RGBA8 pixels.
pub fn extract_rgba_tint(rgba: &[u8]) -> Option<Color> {
    let lut: [f32; 256] = std::array::from_fn(|i| Color::srgb_u8(i as u8, 0, 0).r);
    // Per hue bin: weight, weighted Oklab a, weighted Oklab b.
    let mut bins = [[0.0_f32; 3]; HUE_BINS];
    let (mut seen, mut hits) = (0_usize, 0_usize);
    for px in rgba.as_chunks::<4>().0.iter().filter(|px| px[3] >= 128) {
        seen += 1;
        let [r, g, b] = [px[0], px[1], px[2]].map(|v| lut[usize::from(v)]);
        let [l, a, b, _] = Color { r, g, b, a: 1.0 }.to_oklab();
        let chroma = a.hypot(b);
        if !(0.12..=0.95).contains(&l) || chroma < 0.025 {
            continue;
        }
        let bin = (b.atan2(a).rem_euclid(TAU) * HUE_BINS as f32 / TAU) as usize % HUE_BINS;
        let weight = chroma.min(0.16);
        bins[bin][0] += weight;
        bins[bin][1] += a * weight;
        bins[bin][2] += b * weight;
        hits += 1;
    }
    // Under 2% coloured pixels is a neutral print, not a tint.
    if hits == 0 || hits * 50 < seen {
        return None;
    }
    // Neighbouring bins count together so a hue on a bin edge (or across red) is not split.
    let [w, a, b] = (0..HUE_BINS)
        .map(|i| -> [f32; 3] {
            std::array::from_fn(|k| {
                bins[(i + HUE_BINS - 1) % HUE_BINS][k] + bins[i][k] + bins[(i + 1) % HUE_BINS][k]
            })
        })
        .max_by(|x, y| x[0].total_cmp(&y[0]))?;
    Some(Color::from_oklab_mapped([
        TINT_LIGHTNESS,
        a / w,
        b / w,
        1.0,
    ]))
}

/// The tint as a light source for one appearance: lightness is fixed and chroma capped, so ink
/// keeps its contrast whatever the artwork was. Alpha passes through.
pub fn tone(tint: Color, dark: bool) -> Color {
    let (lightness, cap) = if dark { (0.34, 0.070) } else { (0.92, 0.035) };
    let [_, a, b, alpha] = tint.to_oklab();
    let chroma = a.hypot(b);
    let k = if chroma > cap { cap / chroma } else { 1.0 };
    Color::from_oklab_mapped([lightness, a * k, b * k, alpha])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(px: [u8; 4], count: usize) -> Vec<u8> {
        px.repeat(count)
    }

    fn hue(c: Color) -> f32 {
        let [_, a, b, _] = c.to_oklab();
        b.atan2(a)
    }

    fn hue_gap(a: Color, b: Color) -> f32 {
        let d = (hue(a) - hue(b)).rem_euclid(TAU);
        d.min(TAU - d)
    }

    #[test]
    fn neutral_and_empty_art_has_no_tint() {
        for px in [
            [0, 0, 0, 255],
            [255, 255, 255, 255],
            [128, 128, 128, 255],
            [255, 0, 0, 0],
        ] {
            assert_eq!(extract_rgba_tint(&solid(px, 256)), None, "{px:?}");
        }
        assert_eq!(extract_rgba_tint(&[]), None);
    }

    #[test]
    fn a_tiny_red_patch_does_not_tint_grey_art() {
        let mut px = solid([128, 128, 128, 255], 990);
        px.extend(solid([220, 20, 20, 255], 10));
        assert_eq!(extract_rgba_tint(&px), None);
    }

    #[test]
    fn the_larger_colour_wins() {
        let mut px = solid([30, 80, 200, 255], 700);
        px.extend(solid([210, 40, 30, 255], 300));
        let tint = extract_rgba_tint(&px).unwrap();
        assert!(hue_gap(tint, Color::srgb_u8(30, 80, 200)) < 0.2);
    }

    #[test]
    fn hues_either_side_of_the_wrap_are_pooled() {
        // Oklab hue zero is a pink-red; both colours sit beside it.
        let near = |h: f32| Color::from_oklab_mapped([0.6, 0.12 * h.cos(), 0.12 * h.sin(), 1.0]);
        let mut px = Vec::new();
        for c in [near(-0.08), near(0.08)] {
            let hex = c.hex();
            let v = u32::from_str_radix(&hex[1..9], 16).unwrap();
            px.extend(solid(v.to_be_bytes(), 100));
        }
        let tint = extract_rgba_tint(&px).unwrap();
        assert!(hue_gap(tint, near(0.0)) < 0.05);
    }

    #[test]
    fn a_decoded_handle_gives_the_same_hue_as_its_pixels() {
        let cache = ImageCache::new(Arc::new(|| {}));
        let image = cache.rgba(200, 100, solid([200, 90, 30, 255], 200 * 100));
        let tint = extract_image_tint(&image).unwrap();
        assert!(hue_gap(tint, Color::srgb_u8(200, 90, 30)) < 0.05);
    }

    #[test]
    fn encoded_jpeg_is_decoded_and_garbage_is_not() {
        // 16x16 solid (200, 90, 30).
        const JPEG: &[u8] = &[
            255, 216, 255, 224, 0, 16, 74, 70, 73, 70, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, 255, 219, 0,
            67, 0, 13, 9, 10, 11, 10, 8, 13, 11, 10, 11, 14, 14, 13, 15, 19, 32, 21, 19, 18, 18,
            19, 39, 28, 30, 23, 32, 46, 41, 49, 48, 46, 41, 45, 44, 51, 58, 74, 62, 51, 54, 70, 55,
            44, 45, 64, 87, 65, 70, 76, 78, 82, 83, 82, 50, 62, 90, 97, 90, 80, 96, 74, 81, 82, 79,
            255, 219, 0, 67, 1, 14, 14, 14, 19, 17, 19, 38, 21, 21, 38, 79, 53, 45, 53, 79, 79, 79,
            79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79,
            79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79, 79,
            79, 79, 79, 255, 192, 0, 17, 8, 0, 16, 0, 16, 3, 1, 34, 0, 2, 17, 1, 3, 17, 1, 255,
            196, 0, 21, 0, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 255, 196, 0, 20,
            16, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 196, 0, 21, 1, 1, 1, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 5, 6, 255, 196, 0, 20, 17, 1, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 128, 0,
            212, 79, 255, 217,
        ];
        let tint = extract_tint(JPEG).unwrap();
        assert!(hue_gap(tint, Color::srgb_u8(200, 90, 30)) < 0.1);
        assert_eq!(extract_tint(b"not an image"), None);
        assert_eq!(extract_tint(&JPEG[..40]), None);
        assert_eq!(extract_tint(&[]), None);
    }

    #[test]
    fn tone_bounds_lightness_and_chroma_for_every_hue() {
        for deg in 0..360 {
            let h = (deg as f32).to_radians();
            let tint = Color::from_oklab_mapped([0.62, 0.2 * h.cos(), 0.2 * h.sin(), 0.5]);
            for (dark, light, cap) in [(true, 0.34, 0.070), (false, 0.92, 0.035)] {
                let out = tone(tint, dark);
                let [l, a, b, alpha] = out.to_oklab();
                assert!((l - light).abs() < 0.02, "{deg} {dark} {l}");
                assert!(a.hypot(b) <= cap + 0.002, "{deg} {dark}");
                assert_eq!(alpha, 0.5);
            }
        }
    }
}
