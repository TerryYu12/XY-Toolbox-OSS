//! Lettering for the words style: Bodoni Moda Italic (`src/core/font.js`).

use crate::{bodoni, js::hypot};

pub fn has_non_ascii(s: &str) -> bool {
    s.bytes().any(|b| b >= 0x80)
}

fn subdivide_loop(poly: &[[f64; 2]], max_seg_len: f64) -> Vec<[f64; 2]> {
    let n = poly.len();
    if n < 3 {
        return poly.to_vec();
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let a = poly[i];
        let b = poly[(i + 1) % n];
        out.push(a);
        let d = hypot(b[0] - a[0], b[1] - a[1]);
        if d > max_seg_len {
            let steps = (d / max_seg_len).ceil() as usize;
            for k in 1..steps {
                let t = k as f64 / steps as f64;
                out.push([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            }
        }
    }
    out
}

pub struct WordLayout {
    pub polys: Vec<Vec<[f64; 2]>>,
    pub width: f64,
}

/// Outlines of a word, height 1, to be bent along a ribbon (fill nonzero).
pub fn layout_bodoni(text: &str, letter_spacing: f64, max_seg_len: f64) -> WordLayout {
    let mut polys = Vec::new();
    let mut cursor = 0.0;
    let mut x0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    for ch in text.to_uppercase().chars() {
        let Some(g) = bodoni::lookup(ch) else {
            cursor += 0.35;
            continue;
        };
        for &flat in g.contours {
            let mut c = Vec::with_capacity(flat.len() / 2);
            let mut i = 0;
            while i + 1 < flat.len() {
                let x = flat[i] + cursor;
                x0 = x0.min(x);
                x1 = x1.max(x);
                c.push([x, flat[i + 1]]);
                i += 2;
            }
            polys.push(subdivide_loop(&c, max_seg_len));
        }
        cursor += g.advance + letter_spacing;
    }
    if polys.is_empty() {
        return WordLayout { polys, width: 0.2 };
    }
    for c in &mut polys {
        for q in c {
            q[0] -= x0;
        }
    }
    WordLayout { polys, width: x1 - x0 }
}

pub fn layout_bodoni_default(text: &str) -> WordLayout {
    layout_bodoni(text, 0.02, 0.06)
}
