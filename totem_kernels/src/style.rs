//! Redraw a picture before it is traced: flat, clean colour areas under thin lines.
use crate::{gaussian_blur, kuwahara, par::join, sample::Image};
use std::borrow::Cow;

type Planes = [Vec<f32>; 3];

fn each(p: Planes, f: impl Fn(&mut Vec<f32>) + Sync) -> Planes {
    let [mut a, mut b, mut c] = p;
    join(|| f(&mut a), || join(|| f(&mut b), || f(&mut c)));
    [a, b, c]
}

fn luma(p: &Planes, i: usize) -> f32 {
    0.299 * p[0][i] + 0.587 * p[1][i] + 0.114 * p[2][i]
}

fn smooth(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// How a style treats the picture.
struct Look {
    /// Radii of the flattening filter for a picture 1000 cells wide.
    flat: [f64; 2],
    /// Light steps per unit of brightness, and how hard they are.
    steps: f32,
    hard: f32,
    colour: f32,
    gamma: f32,
    /// Line strength and the ink it tends to.
    line: f32,
    ink: [f32; 3],
}

const ANIME: Look = Look { flat: [8.0, 5.0], steps: 6.0, hard: 5.0, colour: 1.3, gamma: 0.95, line: 1.0, ink: [30.0, 20.0, 22.0] };
const MANHWA: Look = Look { flat: [9.0, 5.0], steps: 7.0, hard: 4.0, colour: 1.15, gamma: 0.9, line: 0.8, ink: [38.0, 22.0, 20.0] };

/// `drawn` pictures already have flat colours and lines: keep more of both.
fn paint(img: &Image, k: &Look, drawn: bool) -> Image<'static> {
    let ease = if drawn { 0.4 } else { 1.0 };
    // Small pictures are drawn larger, so lines can be thinner than a cell of the source
    let z = (1100.0 / img.w.min(img.h) as f64).clamp(1.0, 2.5);
    let (w, h) = ((img.w as f64 * z).round() as usize, (img.h as f64 * z).round() as usize);
    let map = crate::toon::Map { a: 1.0 / z, b: 0.0, t: [0.0; 2] };
    let rgb = img.warp(&map, w, h, None);
    let src: Planes = [0, 1, 2].map(|j| rgb.iter().skip(j).step_by(3).copied().collect());
    drop(rgb);
    let unit = w.min(h) as f64 / 1000.0;
    let light: Vec<f32> = (0..w * h).map(|i| luma(&src, i)).collect();
    let flat = each(src, |v| {
        for r in k.flat {
            kuwahara(w, h, v, (r * ease * unit).round().max(2.0) as usize);
        }
        gaussian_blur(w, h, v, 1.1 * unit);
    });
    // Dim photos are lifted until their light parts look lit
    let top = {
        let mut a: Vec<f32> = (0..w * h).step_by(7).map(|i| luma(&flat, i)).collect();
        let at = a.len() * 9 / 10;
        *a.select_nth_unstable_by(at, f32::total_cmp).1
    };
    let gain = if drawn { 1.0 } else { (205.0 / top.max(1.0)).clamp(1.0, 1.5) };
    // Lines: darker than the surroundings at the scale of a pen stroke
    let blur = |s: f64| {
        let mut v = light.clone();
        gaussian_blur(w, h, &mut v, s * unit);
        v
    };
    let (thin, wide) = join(|| blur(1.4), || blur(3.6));
    let mix = 0.6 * ease as f32;
    let mut data = Vec::with_capacity(w * h * 4);
    for i in 0..w * h {
        let y = luma(&flat, i);
        // Brightness settles on steps, with a soft shoulder that the tracer turns into one edge
        let u = 255.0 * (y * gain / 255.0).clamp(0.0, 1.0).powf(k.gamma);
        let s = u / 255.0 * k.steps;
        let t = s.floor() + smooth((s.fract() - 0.5) * k.hard + 0.5);
        let lit = 255.0 * (t / k.steps);
        let line = smooth((wide[i] - thin[i] - 2.4) / 3.4) * k.line * ease as f32;
        for j in 0..3 {
            let c = lit * mix + u * (1.0 - mix) + (flat[j][i] - y) * k.colour * gain;
            let ink = k.ink[j] + 0.22 * c;
            data.push((c + (ink.min(c) - c) * line + 0.5).clamp(0.0, 255.0) as u8);
        }
        data.push(255);
    }
    Image { w, h, data: Cow::Owned(data) }
}

/// Animation still. Photos should go through `toon` first.
pub fn anime(img: &Image, drawn: bool) -> Image<'static> {
    paint(img, &ANIME, drawn)
}

/// Webtoon portrait: the picture's own features, softer steps, finer lines.
pub fn manhwa(img: &Image, drawn: bool) -> Image<'static> {
    paint(img, &MANHWA, drawn)
}
