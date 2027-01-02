//! Photo to anime: one network redraws the whole picture, another the aligned face.
use crate::{drop_small, is_skin, net, open, points, sample::Image};
use std::borrow::Cow;

/// Scale and turn, then move: output cell to picture point.
pub struct Map {
    pub a: f64,
    pub b: f64,
    pub t: [f64; 2],
}

impl Map {
    fn at(&self, x: f64, y: f64) -> [f64; 2] {
        [self.a * x - self.b * y + self.t[0], self.b * x + self.a * y + self.t[1]]
    }

    fn back(&self, x: f64, y: f64) -> [f64; 2] {
        let (x, y, d) = (x - self.t[0], y - self.t[1], self.a * self.a + self.b * self.b);
        [(self.a * x + self.b * y) / d, (self.a * y - self.b * x) / d]
    }

    /// Least squares: points of `from` onto `to`.
    fn fit(from: &points::Face, to: &points::Face) -> Map {
        let mid = |p: &points::Face| [0, 1].map(|j| p.iter().map(|q| q[j]).sum::<f64>() / 5.0);
        let (f, g) = (mid(from), mid(to));
        let (mut a, mut b, mut d) = (0.0, 0.0, 0.0);
        for (p, q) in from.iter().zip(to) {
            let (x, y, u, v) = (p[0] - f[0], p[1] - f[1], q[0] - g[0], q[1] - g[1]);
            a += x * u + y * v;
            b += x * v - y * u;
            d += x * x + y * y;
        }
        let (a, b) = (a / d, b / d);
        Map { a, b, t: [g[0] - a * f[0] + b * f[1], g[1] - b * f[0] - a * f[1]] }
    }
}

impl Image<'_> {
    /// Resample over white. Outside the picture lies `around`, or its edge cells repeated.
    pub fn warp(&self, m: &Map, w: usize, h: usize, around: Option<[f32; 3]>) -> Vec<f32> {
        // Several looks per cell when shrinking, so fine texture does not turn to noise
        let n = (m.a.hypot(m.b).ceil() as usize).clamp(1, 6);
        let (iw, ih) = (self.w as isize, self.h as isize);
        let px = |x: isize, y: isize, j: usize| {
            if let Some(c) = around.filter(|_| x < 0 || y < 0 || x >= iw || y >= ih) {
                return c[j] as f64;
            }
            let p = &self.data[(y.clamp(0, ih - 1) * iw + x.clamp(0, iw - 1)) as usize * 4..][..4];
            let a = p[3] as f64 / 255.0;
            p[j] as f64 * a + 255.0 * (1.0 - a)
        };
        let mut out = vec![0f32; w * h * 3];
        crate::par::rows(&mut out, w * 3, |first, part| {
            for (i, o) in part.chunks_exact_mut(3).enumerate() {
                let mut s = [0f64; 3];
                for k in 0..n * n {
                    let sub = |k: usize| (k as f64 + 0.5) / n as f64;
                    let [x, y] = m.at((i % w) as f64 + sub(k % n), (first + i / w) as f64 + sub(k / n));
                    let (x, y) = (x - 0.5, y - 0.5);
                    let (x0, y0) = (x.floor(), y.floor());
                    let (fx, fy, x0, y0) = (x - x0, y - y0, x0 as isize, y0 as isize);
                    for (j, s) in s.iter_mut().enumerate() {
                        let top = px(x0, y0, j) * (1.0 - fx) + px(x0 + 1, y0, j) * fx;
                        let low = px(x0, y0 + 1, j) * (1.0 - fx) + px(x0 + 1, y0 + 1, j) * fx;
                        *s += top * (1.0 - fy) + low * fy;
                    }
                }
                o.iter_mut().zip(s).for_each(|(o, s)| *o = (s / (n * n) as f64) as f32);
            }
        });
        out
    }
}

/// The three packed networks of assets/models.
pub struct Models<'a> {
    pub scene: &'a [u8],
    pub face: &'a [u8],
    pub points: &'a [u8],
}

/// Short side of the redrawn picture, unless the photo itself is smaller.
const SHORT: f64 = 512.0;
/// The face network's own size, and where it expects eyes, nose and mouth.
const FACE: usize = 288;
const PLACES: points::Face = [[38.2946, 51.6963], [73.5318, 51.5014], [56.0252, 71.7366], [41.5493, 92.3655], [70.7299, 92.2041]];

/// Guesses for the face as (centre, width): skin-coloured areas, largest first, then the upper middle.
fn guesses(img: &Image) -> Vec<([f64; 2], f64)> {
    let max = (img.w.max(img.h) as f64).min(320.0);
    let (gw, gh, step) = img.grid(max);
    let mut skin = vec![0u8; gw * gh];
    img.sample(max, |i, p| skin[i] = is_skin(p) as u8);
    open(gw, gh, &mut skin, 2.0);
    drop_small(gw, &mut skin, (gw * gh) as f64 * 0.002, 1, None, 0.0);
    let mut areas = Vec::new();
    let mut stack = Vec::new();
    for s in 0..skin.len() {
        if skin[s] == 0 {
            continue;
        }
        skin[s] = 0;
        stack.push(s);
        let (mut n, mut sx, mut sy) = (0.0, 0.0, 0.0);
        while let Some(c) = stack.pop() {
            let (x, y) = (c % gw, c / gw);
            n += 1.0;
            sx += x as f64;
            sy += y as f64;
            for (ok, k) in [(x > 0, c.wrapping_sub(1)), (x + 1 < gw, c + 1), (y > 0, c.wrapping_sub(gw)), (y + 1 < gh, c + gw)] {
                if ok && skin[k] != 0 {
                    skin[k] = 0;
                    stack.push(k);
                }
            }
        }
        areas.push((n, [sx / n * step, sy / n * step], f64::sqrt(n) * step));
    }
    areas.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut out: Vec<_> = areas.iter().take(4).map(|a| (a.1, a.2)).collect();
    let (w, h) = (img.w as f64, img.h as f64);
    out.extend([0.6, 0.35].map(|k| ([w * 0.5, h * 0.4], w.min(h) * k)));
    out
}

pub struct Toon {
    pub image: Image<'static>,
    /// Eyes, nose tip and mouth corners in the photo
    pub face: Option<points::Face>,
    /// How far two looks at the face disagree, in face widths; NaN without a candidate
    pub score: f64,
}

pub fn toon(img: &Image, m: &Models) -> Toon {
    let k = (SHORT / img.w.min(img.h) as f64).min(1.0);
    let (w, h) = ((img.w as f64 * k).round() as usize, (img.h as f64 * k).round() as usize);
    let (pw, ph) = (w.next_multiple_of(16), h.next_multiple_of(16));
    let bytes = |v: Vec<f32>| -> Vec<u8> { v.into_iter().map(|v| (v + 0.5) as u8).collect() };
    let scale = Map { a: img.w as f64 / w as f64, b: 0.0, t: [0.0; 2] };
    let redrawn = net::run(m.scene, pw, ph, &bytes(img.warp(&scale, pw, ph, None)));
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let p = &redrawn[(y * pw + x) * 3..][..3];
            let q = [x * img.w / w, y * img.h / h];
            rgba.extend([p[0], p[1], p[2], img.data[(q[1] * img.w + q[0]) * 4 + 3]]);
        }
    }
    drop(redrawn);

    let found = points::find(img, m.points, &guesses(img));
    let score = found.map_or(f64::NAN, |f| f.0);
    let face = found.filter(|f| f.0 < 0.03).map(|f| f.1);
    if let Some(at) = &face {
        let place = PLACES.map(|p| p.map(|v| ((v - 56.0) * 0.75 + 56.0) * FACE as f64 / 112.0));
        let map = Map::fit(&place, at);
        let drawn = net::run(m.face, FACE, FACE, &bytes(img.warp(&map, FACE, FACE, None)));
        let n = FACE as f64;
        for (i, o) in rgba.chunks_exact_mut(4).enumerate() {
            let [x, y] = map.back(((i % w) as f64 + 0.5) * scale.a, ((i / w) as f64 + 0.5) * scale.a);
            // Fade out towards the edge of the square
            let edge = 1.0 - f64::max((2.0 * x / n - 1.0).abs(), (2.0 * y / n - 1.0).abs());
            if edge <= 0.0 {
                continue;
            }
            let t = (edge / 0.22).min(1.0);
            let t = t * t * (3.0 - 2.0 * t);
            let (x, y) = ((x - 0.5).clamp(0.0, n - 1.0), (y - 0.5).clamp(0.0, n - 1.0));
            let (x0, y0) = (x as usize, y as usize);
            let (x1, y1, fx, fy) = ((x0 + 1).min(FACE - 1), (y0 + 1).min(FACE - 1), x.fract(), y.fract());
            for (j, o) in o[..3].iter_mut().enumerate() {
                let p = |x: usize, y: usize| drawn[(y * FACE + x) * 3 + j] as f64;
                let v = (p(x0, y0) * (1.0 - fx) + p(x1, y0) * fx) * (1.0 - fy) + (p(x0, y1) * (1.0 - fx) + p(x1, y1) * fx) * fy;
                *o = (*o as f64 * (1.0 - t) + v * t + 0.5) as u8;
            }
        }
    }
    Toon { image: Image { w, h, data: Cow::Owned(rgba) }, face, score }
}
