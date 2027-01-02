//! Color-space utilities and automatic palette extraction (`src/core/palette.js`).

use crate::js::round;

pub fn rgb_to_hsl(r: f64, g: f64, b: f64) -> [f64; 3] {
    let (r, g, b) = (r / 255.0, g / 255.0, b / 255.0);
    let mx = r.max(g).max(b);
    let mn = r.min(g).min(b);
    let l = (mx + mn) / 2.0;
    if mx == mn {
        return [0.0, 0.0, l];
    }
    let d = mx - mn;
    let s = if l > 0.5 { d / (2.0 - mx - mn) } else { d / (mx + mn) };
    let h = if mx == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if mx == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    [h * 60.0, s, l]
}

pub fn hsl_to_hex(h: f64, s: f64, l: f64) -> String {
    let a = s * l.min(1.0 - l);
    let f = |n: f64| -> u8 {
        let k = (n + h / 30.0) % 12.0;
        let v = l - a * (-1.0f64).max((k - 3.0).min(9.0 - k).min(1.0));
        round(v * 255.0).clamp(0.0, 255.0) as u8
    };
    format!("#{:02x}{:02x}{:02x}", f(0.0), f(8.0), f(4.0))
}

pub fn hex_to_hsl(hex: &str) -> [f64; 3] {
    let cleaned = hex.trim().strip_prefix('#').unwrap_or(hex.trim());
    let n = u32::from_str_radix(cleaned, 16).unwrap_or(0);
    rgb_to_hsl(((n >> 16) & 255) as f64, ((n >> 8) & 255) as f64, (n & 255) as f64)
}

pub fn normalize_primary(h: f64, s: f64) -> String {
    hsl_to_hex(h, (s * 0.8).clamp(0.36, 0.62), 0.62)
}

pub fn normalize_ink(h: f64, s: f64) -> String {
    let hue = h.rem_euclid(360.0);
    let sat = if s < 0.08 { 0.06 } else { (s * 1.05).clamp(0.48, 0.78) };
    let lit = if s < 0.08 {
        0.16
    } else if (35.0..=85.0).contains(&hue) {
        0.42
    } else if hue > 85.0 && hue <= 195.0 {
        0.36
    } else {
        0.41
    };
    hsl_to_hex(hue, sat, lit)
}

pub fn ink_from(hex: &str) -> String {
    let [h, s, _] = hex_to_hsl(hex);
    normalize_ink(h, s)
}

pub fn palette(r: &[f32], g: &[f32], b: &[f32], inside: &[u8], mono: bool) -> Vec<String> {
    let mut bins = [0f32; 36];
    let mut acc = [[0f64; 4]; 36];
    for i in 0..inside.len() {
        if inside[i] == 0 {
            continue;
        }
        let [h, s, l] = rgb_to_hsl(r[i] as f64, g[i] as f64, b[i] as f64);
        if s < 0.18 || l < 0.12 || l > 0.92 {
            continue;
        }
        let w = s * s * (1.0 - (2.0 * l - 1.0).abs());
        let bin = ((h / 10.0).floor() as usize) % 36;
        bins[bin] = (bins[bin] as f64 + w) as f32;
        acc[bin][0] += h * w;
        acc[bin][1] += s * w;
        acc[bin][2] += l * w;
        acc[bin][3] += w;
    }
    let mut order: Vec<(f64, usize)> = (0..36)
        .map(|i| {
            let sm = bins[i] as f64 + 0.5 * (bins[(i + 35) % 36] as f64 + bins[(i + 1) % 36] as f64);
            (sm, i)
        })
        .collect();
    order.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut picked: Vec<usize> = Vec::new();
    for (v, i) in order {
        if v <= 0.0 || acc[i][3] <= 0.0 {
            continue;
        }
        if picked.iter().any(|&p| {
            let d = p.abs_diff(i);
            d.min(36 - d) < 4
        }) {
            continue;
        }
        picked.push(i);
        if picked.len() == 3 {
            break;
        }
    }
    let mut cands: Vec<String> = picked
        .into_iter()
        .map(|i| {
            let (h, s) = (acc[i][0] / acc[i][3], acc[i][1] / acc[i][3]);
            if mono { normalize_ink(h, s) } else { normalize_primary(h, s) }
        })
        .collect();
    if cands.is_empty() {
        cands.push(if mono { "#232320" } else { "#7fc8b4" }.into());
    }
    cands
}
