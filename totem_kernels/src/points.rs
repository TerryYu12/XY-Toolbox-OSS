//! 68 face landmarks (ShuffleNetV2 on a 160-cell crop), and the search for the face around them.
use crate::{net::{half, Conv}, sample::Image, toon::Map};

const SIDE: usize = 160;
/// Channels and units of the three stages.
const STAGES: [[usize; 2]; 3] = [[58, 4], [116, 8], [232, 4]];

/// Cells (rows, columns, channels) with equal height and width.
struct Grid {
    n: usize,
    c: usize,
    v: Vec<f32>,
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> &'a [u8] {
        let (a, b) = self.0.split_at(n * 2);
        self.0 = b;
        a
    }

    fn conv(&mut self, x: &Grid, k: usize, stride: usize, co: usize, slope: f32) -> Grid {
        let raw = self.take(k * k * x.c * co + co);
        let v = Conv::new([k, stride, x.c, co], slope, x.n, raw).push(x.v.clone(), true);
        Grid { n: x.n / stride, c: co, v }
    }

    /// 3x3 per channel, linear.
    fn depthwise(&mut self, x: &Grid, stride: usize, biased: bool) -> Grid {
        let c = x.c;
        let floats = |b: &[u8]| -> Vec<f32> { b.chunks_exact(2).map(half).collect() };
        let w = floats(self.take(9 * c));
        let bias = if biased { floats(self.take(c)) } else { vec![0.0; c] };
        let (n, before) = (x.n / stride, 2 - stride);
        let mut v = Vec::with_capacity(n * n * c);
        for i in 0..n * n {
            let at = v.len();
            v.extend_from_slice(&bias);
            for k in 0..9 {
                let (y, q) = ((i / n * stride + k / 3).wrapping_sub(before), (i % n * stride + k % 3).wrapping_sub(before));
                if y < x.n && q < x.n {
                    let src = &x.v[(y * x.n + q) * c..][..c];
                    for ((o, &s), &w) in v[at..].iter_mut().zip(src).zip(&w[k * c..]) {
                        *o += s * w;
                    }
                }
            }
        }
        Grid { n, c, v }
    }
}

/// Channel mean over all cells.
fn pool(x: &Grid, out: &mut Vec<f32>) {
    let mut sum = vec![0f32; x.c];
    for cell in x.v.chunks_exact(x.c) {
        sum.iter_mut().zip(cell).for_each(|(s, v)| *s += v);
    }
    out.extend(sum.iter().map(|s| s / (x.n * x.n) as f32));
}

/// Channels of `a` and `b` side by side in each cell; `mix` interleaves them.
fn merge(a: &Grid, b: &Grid, mix: bool) -> Grid {
    let mut v = Vec::with_capacity(a.v.len() * 2);
    for (p, q) in a.v.chunks_exact(a.c).zip(b.v.chunks_exact(b.c)) {
        if mix {
            p.iter().zip(q).for_each(|(&p, &q)| v.extend([p, q]));
        } else {
            v.extend_from_slice(p);
            v.extend_from_slice(q);
        }
    }
    Grid { n: a.n, c: a.c * 2, v }
}

fn split(x: Grid) -> (Grid, Grid) {
    let c = x.c / 2;
    let half = |from: usize| Grid { n: x.n, c, v: x.v.chunks_exact(x.c).flat_map(|p| &p[from..from + c]).copied().collect() };
    (half(0), half(c))
}

/// Landmarks as fractions of the crop; `rgb` is 160x160x3, 0..255.
fn landmarks(weights: &[u8], rgb: &[f32]) -> Vec<[f64; 2]> {
    let mut r = Reader(weights);
    let v = rgb.chunks_exact(3).flat_map(|p| [(p[0] - 123.0) * 0.017_241_38, (p[1] - 116.0) * 0.017_543_86, (p[2] - 103.0) * 0.017_543_86]).collect();
    let mut x = r.conv(&Grid { n: SIDE, c: 3, v }, 3, 2, 24, 0.0);
    x = r.depthwise(&x, 2, false);
    x = r.conv(&x, 1, 1, 32, 0.0);
    let mut means = Vec::new();
    for [c, units] in STAGES {
        let c0 = x.c;
        let mut a = r.conv(&x, 1, 1, c0, 0.0);
        a = r.depthwise(&a, 2, true);
        a = r.conv(&a, 1, 1, c, 0.0);
        let mut b = r.depthwise(&x, 2, true);
        b = r.conv(&b, 1, 1, c, 0.0);
        std::mem::swap(&mut a, &mut b);
        for _ in 1..units {
            (a, b) = split(merge(&a, &b, true));
            a = r.conv(&a, 1, 1, c, 0.0);
            a = r.depthwise(&a, 1, true);
            a = r.conv(&a, 1, 1, c, 0.0);
        }
        x = merge(&a, &b, false);
        pool(&x, &mut means);
    }
    let c = means.len();
    let out = r.conv(&Grid { n: 1, c, v: means }, 1, 1, 143, 1.0).v;
    out[..136].chunks_exact(2).map(|p| [p[0] as f64, p[1] as f64]).collect()
}

/// Eyes, nose tip and mouth corners in picture coordinates.
pub type Face = [[f64; 2]; 5];

/// Look at a square of `side` around `mid`.
fn look(img: &Image, weights: &[u8], mid: [f64; 2], side: f64) -> Vec<[f64; 2]> {
    let s = side / SIDE as f64;
    let from = mid.map(|m| m - side / 2.0);
    let rgb = img.warp(&Map { a: s, b: 0.0, t: from }, SIDE, SIDE, Some([123.0, 116.0, 103.0]));
    landmarks(weights, &rgb).iter().map(|p| [from[0] + p[0] * side, from[1] + p[1] * side]).collect()
}

/// The square that fits a set of landmarks.
fn frame(p: &[[f64; 2]]) -> ([f64; 2], f64) {
    let range = |j: usize| p.iter().fold((f64::MAX, f64::MIN), |(a, b), q| (a.min(q[j]), b.max(q[j])));
    let ((x0, x1), (y0, y1)) = (range(0), range(1));
    // Landmarks start at the brows: make room for the forehead
    ([(x0 + x1) / 2.0, (y0 + y1) / 2.0 - 0.1 * (y1 - y0)], 1.4 * (x1 - x0).max((y1 - y0) * 0.9))
}

/// Follow a first guess to a face. The score is how far two looks disagree, in face widths.
fn follow(img: &Image, weights: &[u8], mut mid: [f64; 2], mut side: f64) -> Option<(f64, Vec<[f64; 2]>)> {
    let limit = img.w.max(img.h) as f64 * 2.0;
    for _ in 0..3 {
        (mid, side) = frame(&look(img, weights, mid, side));
        if !(24.0..limit).contains(&side) || mid[0] < 0.0 || mid[1] < 0.0 || mid[0] > img.w as f64 || mid[1] > img.h as f64 {
            return None;
        }
    }
    let p = look(img, weights, mid, side);
    let q = look(img, weights, [mid[0] + side * 0.05, mid[1] - side * 0.04], side * 1.2);
    let gap = p.iter().zip(&q).map(|(a, b)| (a[0] - b[0]).hypot(a[1] - b[1])).sum::<f64>() / 68.0;
    Some((gap / side * 1.4, p))
}

/// The face the guesses (centre, face width) agree on best, with its score.
pub fn find(img: &Image, weights: &[u8], guesses: &[([f64; 2], f64)]) -> Option<(f64, Face)> {
    let mut best: Option<(f64, Vec<[f64; 2]>)> = None;
    for &(mid, width) in guesses {
        let Some(f) = follow(img, weights, mid, width * 1.4) else { continue };
        if best.as_ref().map_or(true, |b| f.0 < b.0) {
            best = Some(f);
        }
        // Sure enough: skip the other guesses
        if best.as_ref().unwrap().0 < 0.02 {
            break;
        }
    }
    let best = best?;
    let p = best.1;
    let mean = |r: std::ops::Range<usize>| {
        let n = r.len() as f64;
        let s = p[r].iter().fold([0.0; 2], |s, q| [s[0] + q[0], s[1] + q[1]]);
        [s[0] / n, s[1] / n]
    };
    Some((best.0, [mean(36..42), mean(42..48), p[30], p[48], p[54]]))
}
