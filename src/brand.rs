// The winMoos mark: an ink squircle, one ease curve, one resting dot.
//
// This file is included verbatim by `build.rs` to generate the Windows icon
// resource, so it must stay free of crate imports, inner attributes and egui
// types. Every surface (executable, window, settings header) draws from these
// numbers.

/// Squircle fill, sRGB with alpha.
pub const INK: [u8; 4] = [0x12, 0x17, 0x1C, 0xFF];
/// The single accent: the curve.
pub const ACCENT: [u8; 4] = [0x3D, 0xD6, 0xBD, 0xFF];
/// The resting point at the end of the curve.
pub const DOT: [u8; 4] = [0xF4, 0xFB, 0xF8, 0xFF];

/// Squircle half-extent and superellipse exponent, in unit coordinates.
pub const SQUIRCLE_HALF: f32 = 0.47;
pub const SQUIRCLE_POWER: f32 = 5.0;
/// Curve endpoints in unit coordinates (y grows downward).
pub const CURVE_START: (f32, f32) = (0.22, 0.78);
pub const CURVE_END: (f32, f32) = (0.78, 0.22);
/// Stroke width as a fraction of the icon size, with a pixel floor so the
/// 16 px tray icon keeps a legible line.
pub const STROKE: f32 = 0.075;
pub const MIN_STROKE_PX: f32 = 1.6;
pub const DOT_RADIUS: f32 = 0.062;

/// Cubic ease-in-out: flat, fast, flat.
pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

/// `segments + 1` points along the curve in unit coordinates.
pub fn curve_points(segments: usize) -> Vec<(f32, f32)> {
    let segments = segments.max(1);
    (0..=segments)
        .map(|i| {
            // Exact endpoints: interpolation would drift by a float ulp.
            if i == 0 {
                return CURVE_START;
            }
            if i == segments {
                return CURVE_END;
            }
            let t = i as f32 / segments as f32;
            (
                CURVE_START.0 + (CURVE_END.0 - CURVE_START.0) * t,
                CURVE_START.1 + (CURVE_END.1 - CURVE_START.1) * ease_in_out(t),
            )
        })
        .collect()
}

fn distance_to_segment(px: f32, py: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((px - a.0) * dx + (py - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (px - (a.0 + dx * t)).hypot(py - (a.1 + dy * t))
}

fn layer_at(x: f32, y: f32, curve: &[(f32, f32)], half_stroke: f32) -> Option<[u8; 4]> {
    let (dx, dy) = (x - CURVE_END.0, y - CURVE_END.1);
    if dx * dx + dy * dy <= DOT_RADIUS * DOT_RADIUS {
        return Some(DOT);
    }
    let margin = half_stroke + 0.01;
    if x >= CURVE_START.0 - margin
        && x <= CURVE_END.0 + margin
        && y >= CURVE_END.1 - margin
        && y <= CURVE_START.1 + margin
    {
        let nearest = curve
            .windows(2)
            .map(|pair| distance_to_segment(x, y, pair[0], pair[1]))
            .fold(f32::INFINITY, f32::min);
        if nearest <= half_stroke {
            return Some(ACCENT);
        }
    }
    let cx = (x - 0.5).abs();
    let cy = (y - 0.5).abs();
    if cx.powf(SQUIRCLE_POWER) + cy.powf(SQUIRCLE_POWER) <= SQUIRCLE_HALF.powf(SQUIRCLE_POWER) {
        return Some(INK);
    }
    None
}

/// Straight RGBA pixels of the mark at `size` x `size`, supersampled.
/// A zero size yields an empty buffer.
pub fn icon_rgba(size: u32) -> Vec<u8> {
    let n = size as usize;
    let mut out = vec![0u8; n * n * 4];
    if n == 0 {
        return out;
    }
    let samples = if n <= 64 { 4u32 } else { 3u32 };
    let curve = curve_points(40);
    let scale = size as f32;
    let half_stroke = (STROKE * scale).max(MIN_STROKE_PX) / scale / 2.0;
    let per_pixel = (samples * samples) as f32;
    for py in 0..n {
        for px in 0..n {
            let (mut r, mut g, mut b, mut covered) = (0f32, 0f32, 0f32, 0f32);
            for sy in 0..samples {
                for sx in 0..samples {
                    let x = (px as f32 + (sx as f32 + 0.5) / samples as f32) / scale;
                    let y = (py as f32 + (sy as f32 + 0.5) / samples as f32) / scale;
                    if let Some(color) = layer_at(x, y, &curve, half_stroke) {
                        r += color[0] as f32;
                        g += color[1] as f32;
                        b += color[2] as f32;
                        covered += 1.0;
                    }
                }
            }
            let index = (py * n + px) * 4;
            if covered > 0.0 {
                out[index] = (r / covered).round() as u8;
                out[index + 1] = (g / covered).round() as u8;
                out[index + 2] = (b / covered).round() as u8;
                out[index + 3] = (covered / per_pixel * 255.0).round() as u8;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pixel(rgba: &[u8], size: u32, x: u32, y: u32) -> [u8; 4] {
        let index = ((y * size + x) * 4) as usize;
        [
            rgba[index],
            rgba[index + 1],
            rgba[index + 2],
            rgba[index + 3],
        ]
    }

    #[test]
    fn ease_curve_is_flat_fast_flat() {
        assert_eq!(ease_in_out(0.0), 0.0);
        assert_eq!(ease_in_out(0.5), 0.5);
        assert_eq!(ease_in_out(1.0), 1.0);
        assert_eq!(ease_in_out(2.0), 1.0);
        assert!(ease_in_out(0.25) < 0.25);
        assert!(ease_in_out(0.75) > 0.75);
    }

    #[test]
    fn curve_runs_from_start_to_end() {
        let points = curve_points(32);
        assert_eq!(points.len(), 33);
        assert_eq!(points[0], CURVE_START);
        assert_eq!(points[32], CURVE_END);
        assert!(points
            .windows(2)
            .all(|p| p[0].0 < p[1].0 && p[0].1 > p[1].1));
    }

    #[test]
    fn icon_is_bounded_and_has_transparent_corners() {
        for size in [16u32, 32, 64, 128] {
            let rgba = icon_rgba(size);
            assert_eq!(rgba.len(), (size * size * 4) as usize);
            assert_eq!(pixel(&rgba, size, 0, 0)[3], 0);
            assert_eq!(pixel(&rgba, size, size - 1, size - 1)[3], 0);
            // Away from the curve and dot the body is solid ink.
            let body = pixel(&rgba, size, size / 4, size / 4);
            assert_eq!(body[3], 255);
            assert!(body[0] < 0x40 && body[1] < 0x40 && body[2] < 0x40);
        }
    }

    #[test]
    fn curve_and_dot_use_the_brand_colours() {
        let size = 128u32;
        let rgba = icon_rgba(size);
        let dot = pixel(&rgba, size, 100, 28);
        assert_eq!(dot, DOT);
        let on_curve = pixel(&rgba, size, 64, 64);
        assert_eq!(on_curve, ACCENT);
        assert!(icon_rgba(0).is_empty());
    }
}
