//! DCT-Net portrait stylisation (Men et al., SIGGRAPH 2022): a small U-Net and a guided filter.
//! Rows stream through the layers in batches; each layer keeps only the rows its kernel still
//! needs, so memory grows with the width of the picture and not with its area.
use crate::{lane::*, par};
use std::collections::VecDeque;

const LANES: usize = 8;
/// Input rows per batch.
const BATCH: usize = 32;

/// Kernel size, stride, channels in and out; the order of the weight file.
const LAYERS: [[usize; 4]; 18] = [
    [7, 1, 3, 32], [3, 2, 32, 32], [3, 1, 32, 64], [3, 2, 64, 64], [3, 1, 64, 128],
    [3, 1, 128, 128], [3, 1, 128, 128], [3, 1, 128, 128], [3, 1, 128, 128],
    [3, 1, 128, 128], [3, 1, 128, 128], [3, 1, 128, 128], [3, 1, 128, 128],
    [3, 1, 128, 64], [3, 1, 64, 64], [3, 1, 64, 32], [3, 1, 32, 32], [7, 1, 32, 3],
];

pub const WEIGHT_BYTES: usize = {
    let (mut n, mut i) = (0, 0);
    while i < LAYERS.len() {
        let [k, _, a, b] = LAYERS[i];
        n += k * k * a * b + b;
        i += 1;
    }
    n * 2
};

pub(crate) fn half(b: &[u8]) -> f32 {
    let h = u16::from_le_bytes([b[0], b[1]]) as u32;
    let (sign, exp, frac) = ((h & 0x8000) << 16, h >> 10 & 31, h & 1023);
    if exp == 0 {
        let v = frac as f32 / 16777216.0;
        return if sign != 0 { -v } else { v };
    }
    f32::from_bits(sign | (exp + 112) << 23 | frac << 13)
}

pub(crate) struct Conv {
    k: usize,
    stride: usize,
    ci: usize,
    co: usize,
    /// Factor for negative results: 1 = linear, 0 = ReLU
    slope: f32,
    /// Blocks of LANES output channels, each [ky][kx][in][lane]
    weights: Vec<[f32; LANES]>,
    bias: Vec<[f32; LANES]>,
    /// Input width, and rows from `first` on with `before` empty cells at the left and k at the right
    w: usize,
    before: usize,
    rows: Vec<f32>,
    first: usize,
    seen: usize,
    done: usize,
}

impl Conv {
    pub(crate) fn new([k, stride, ci, co]: [usize; 4], slope: f32, w: usize, raw: &[u8]) -> Self {
        let (kernel, bias) = raw.split_at(k * k * ci * co * 2);
        let blocks = co.div_ceil(LANES);
        let mut weights = vec![[0f32; LANES]; blocks * k * k * ci];
        for (i, b) in kernel.chunks_exact(2).enumerate() {
            let (o, at) = (i % co, i / co);
            weights[o / LANES * k * k * ci + at][o % LANES] = half(b);
        }
        let mut bs = vec![[0f32; LANES]; blocks];
        bias.chunks_exact(2).enumerate().for_each(|(o, b)| bs[o / LANES][o % LANES] = half(b));
        // TensorFlow "SAME": on even sizes a stride of 2 pads only at the end
        let before = (k - stride) / 2;
        Conv { k, stride, ci, co, slope, weights, bias: bs, w, before, rows: Vec::new(), first: 0, seen: 0, done: 0 }
    }

    fn line(&self) -> usize {
        (self.w + self.before + self.k) * self.ci
    }

    /// Take more input rows (`end` = these are the last) and return the output rows they complete.
    pub(crate) fn push(&mut self, input: Vec<f32>, end: bool) -> Vec<f32> {
        let line = self.line();
        for r in input.chunks_exact(self.w * self.ci) {
            let at = self.rows.len() + self.before * self.ci;
            self.rows.resize(self.rows.len() + line, 0.0);
            self.rows[at..at + r.len()].copy_from_slice(r);
            self.seen += 1;
        }
        drop(input);
        let ready = if end { self.seen / self.stride } else { (self.seen + self.before + self.stride).saturating_sub(self.k) / self.stride };
        let (from, ow) = (self.done, self.w / self.stride);
        if ready <= from {
            return Vec::new();
        }
        let mut out = vec![0f32; (ready - from) * ow * self.co];
        let blank = vec![0f32; line];
        par::rows(&mut out, ow * self.co, |y0, part| {
            for (y, row) in part.chunks_exact_mut(ow * self.co).enumerate() {
                let top = (from + y0 + y) * self.stride;
                let src: [&[f32]; 7] = std::array::from_fn(|j| match (top + j).checked_sub(self.before) {
                    Some(r) if j < self.k && r < self.seen => &self.rows[(r - self.first) * line..][..line],
                    _ => &blank[..],
                });
                self.row(&src, row);
            }
        });
        self.done = ready;
        let keep = (ready * self.stride).saturating_sub(self.before).min(self.seen);
        self.rows.drain(..(keep - self.first) * line);
        self.first = keep;
        out
    }

    fn row(&self, src: &[&[f32]; 7], out: &mut [f32]) {
        #[cfg(target_arch = "x86_64")]
        {
            #[target_feature(enable = "avx")]
            unsafe fn wide(c: &Conv, src: &[&[f32]; 7], out: &mut [f32]) {
                c.lanes::<avx::Avx, 3>(src, out)
            }
            if is_x86_feature_detected!("avx") {
                // SAFETY: just checked
                return unsafe { wide(self, src, out) };
            }
        }
        #[cfg(target_arch = "wasm32")]
        return self.lanes::<simd::Simd, 2>(src, out);
        #[cfg(not(target_arch = "wasm32"))]
        self.lanes::<Plain, 1>(src, out)
    }

    /// One output row: two channel blocks and T cells at once.
    #[inline(always)]
    fn lanes<L: Lane, const T: usize>(&self, src: &[&[f32]; 7], out: &mut [f32]) {
        let (ow, blocks) = (out.len() / self.co, self.bias.len());
        let mut b = 0;
        while b < blocks {
            let pair = b + 1 < blocks;
            let mut x = 0;
            while x < ow {
                match (pair, ow - x >= T) {
                    (true, true) => self.cells::<L, 2, T>(src, b, x, out),
                    (true, false) => self.cells::<L, 2, 1>(src, b, x, out),
                    (false, true) => self.cells::<L, 1, T>(src, b, x, out),
                    (false, false) => self.cells::<L, 1, 1>(src, b, x, out),
                }
                x += if ow - x >= T { T } else { 1 };
            }
            b += if pair { 2 } else { 1 };
        }
    }

    #[inline(always)]
    fn cells<L: Lane, const B: usize, const T: usize>(&self, src: &[&[f32]; 7], block: usize, x: usize, out: &mut [f32]) {
        let (k, ci, hop) = (self.k, self.ci, self.stride * self.ci);
        let size = k * k * ci;
        let w: [&[[f32; LANES]]; B] = std::array::from_fn(|b| &self.weights[(block + b) * size..][..size]);
        let mut acc = [[L::splat(0.0); B]; T];
        for t in 0..T {
            for b in 0..B {
                acc[t][b] = L::load(&self.bias[block + b]);
            }
        }
        for (j, row) in src[..k].iter().enumerate() {
            // Plain loops on purpose: closures here would not inherit the caller's CPU features
            let cells = &row[x * hop..][..(T - 1) * hop + k * ci];
            for i in 0..k * ci {
                let at = j * k * ci + i;
                for b in 0..B {
                    let kernel = L::load(&w[b][at]);
                    for t in 0..T {
                        // SAFETY: t * hop + i < (T - 1) * hop + k * ci
                        let v = L::splat(unsafe { *cells.get_unchecked(t * hop + i) });
                        acc[t][b] = acc[t][b].add(v.mul(kernel));
                    }
                }
            }
        }
        for t in 0..T {
            for b in 0..B {
                let mut v = [0f32; LANES];
                acc[t][b].store(&mut v);
                let from = (block + b) * LANES;
                let n = LANES.min(self.co - from);
                for (o, &v) in out[(x + t) * self.co + from..][..n].iter_mut().zip(&v) {
                    *o = if v < 0.0 { v * self.slope } else { v };
                }
            }
        }
    }
}

enum Step {
    Conv(Conv),
    /// Remember the rows passing by, for the `Add` with the same number
    Save(usize),
    Add(usize),
    /// Twice the size, bilinear: width, channels, the last row seen
    Double(usize, usize, Vec<f32>),
}

struct Net {
    steps: Vec<Step>,
    saved: Vec<VecDeque<f32>>,
}

impl Net {
    fn new(weights: &[u8], w: usize) -> Self {
        let mut rest = weights;
        let mut next = 0;
        let mut conv = |w: usize| {
            let shape = LAYERS[next];
            next += 1;
            let [k, _, a, b] = shape;
            let (raw, tail) = rest.split_at((k * k * a * b + b) * 2);
            rest = tail;
            // The second convolution of a residual block and the last layer are linear
            Step::Conv(Conv::new(shape, if matches!(next, 7 | 9 | 11 | 13 | 18) { 1.0 } else { 0.2 }, w, raw))
        };
        let mut steps = vec![conv(w), Step::Save(0), conv(w), conv(w / 2), Step::Save(1), conv(w / 2), conv(w / 4)];
        for b in 2..6 {
            steps.extend([Step::Save(b), conv(w / 4), conv(w / 4), Step::Add(b)]);
        }
        steps.extend([conv(w / 4), Step::Double(w / 4, 64, Vec::new()), Step::Add(1), conv(w / 2)]);
        steps.extend([conv(w / 2), Step::Double(w / 2, 32, Vec::new()), Step::Add(0), conv(w), conv(w)]);
        Net { steps, saved: vec![VecDeque::new(); 6] }
    }

    fn push(&mut self, mut v: Vec<f32>, end: bool) -> Vec<f32> {
        for s in &mut self.steps {
            v = match s {
                Step::Conv(c) => c.push(v, end),
                Step::Save(n) => {
                    self.saved[*n].extend(&v);
                    v
                }
                Step::Add(n) => {
                    let n = self.saved[*n].drain(..v.len());
                    v.iter_mut().zip(n).for_each(|(a, b)| *a += b);
                    v
                }
                Step::Double(w, c, last) => double(*w, *c, last, v, end),
            };
        }
        v
    }
}

/// Output row 2y is row y, row 2y + 1 the mean of rows y and y + 1; the same across.
fn double(w: usize, c: usize, last: &mut Vec<f32>, v: Vec<f32>, end: bool) -> Vec<f32> {
    let line = w * c;
    last.extend(&v);
    let rows = last.len() / line;
    let ready = if end { rows } else { rows.saturating_sub(1) };
    let mut out = vec![0f32; ready * line * 4];
    for (y, pair) in out.chunks_exact_mut(line * 4).enumerate() {
        let a = &last[y * line..][..line];
        let b = if y + 1 < rows { &last[(y + 1) * line..][..line] } else { a };
        let (even, odd) = pair.split_at_mut(line * 2);
        for x in 0..w {
            let r = if x + 1 < w { c } else { 0 };
            for j in x * c..(x + 1) * c {
                let (e, o) = (j + x * c, j + x * c + c);
                even[e] = a[j];
                even[o] = a[j] + (a[j + r] - a[j]) * 0.5;
                let right = b[j] + (b[j + r] - b[j]) * 0.5;
                odd[e] = a[j] + (b[j] - a[j]) * 0.5;
                odd[o] = even[o] + (right - even[o]) * 0.5;
            }
        }
    }
    last.drain(..ready * line);
    out
}

/// Redraw a picture; `rgb` is `w * h * 3` bytes and both sides must be multiples of 16.
pub fn run(weights: &[u8], w: usize, h: usize, rgb: &[u8]) -> Vec<u8> {
    assert!(weights.len() == WEIGHT_BYTES && w % 16 == 0 && h % 16 == 0 && rgb.len() == w * h * 3);
    // The network works on blue, green, red
    let bgr = |rows: &[u8]| -> Vec<f32> {
        rows.chunks_exact(3).flat_map(|p| [p[2], p[1], p[0]]).map(|v| v as f32 * 0.007_843_138 - 1.0).collect()
    };
    let mut net = Net::new(weights, w);
    let mut y = Vec::with_capacity(rgb.len());
    let line = w * 3;
    for part in rgb.chunks(BATCH * line) {
        y.extend(net.push(bgr(part), false));
    }
    y.extend(net.push(Vec::new(), true));
    drop(net);
    let mut out = vec![0u8; rgb.len()];
    par::rows(&mut out, line, |first, part| guided(w, h, &bgr, rgb, &y, first, part));
    out
}

/// Guided filter of radius 1: the network's colours on the edges of the picture.
fn guided(w: usize, h: usize, bgr: &impl Fn(&[u8]) -> Vec<f32>, rgb: &[u8], y: &[f32], first: usize, out: &mut [u8]) {
    let line = w * 3;
    let last = first + out.len() / line;
    // Rows of slope and offset around the rows asked for
    let (a0, a1) = (first.saturating_sub(1), (last + 1).min(h));
    let (x0, x1) = (a0.saturating_sub(1), (a1 + 1).min(h));
    let x = bgr(&rgb[x0 * line..x1 * line]);
    let y = &y[x0 * line..x1 * line];
    // Mean over the 3x3 cells around one that exist
    let mean = |f: &dyn Fn(usize) -> f32, top: usize, rows: usize, r: usize, i: usize| {
        let (mut s, mut n) = (0f32, 0f32);
        for q in r.saturating_sub(1).max(top)..(r + 2).min(top + rows) {
            for d in [-3isize, 0, 3] {
                let at = i as isize + d;
                if at >= 0 && at < line as isize {
                    s += f((q - top) * line + at as usize);
                    n += 1.0;
                }
            }
        }
        s / n
    };
    let rows = x1 - x0;
    let mut fit = vec![[0f32; 2]; (a1 - a0) * line];
    for r in a0..a1 {
        for i in 0..line {
            let (mx, my) = (mean(&|k| x[k], x0, rows, r, i), mean(&|k| y[k], x0, rows, r, i));
            let (xx, xy) = (mean(&|k| x[k] * x[k], x0, rows, r, i), mean(&|k| x[k] * y[k], x0, rows, r, i));
            let a = (xy - mx * my) / (xx + (0.005 - mx * mx));
            fit[(r - a0) * line + i] = [a, my - a * mx];
        }
    }
    for r in first..last {
        for i in 0..line {
            let a = mean(&|k| fit[k][0], a0, a1 - a0, r, i);
            let b = mean(&|k| fit[k][1], a0, a1 - a0, r, i);
            let v = (a * x[(r - x0) * line + i] + b).clamp(-0.999_999, 0.999_999);
            out[(r - first) * line + i / 3 * 3 + 2 - i % 3] = ((v + 1.0) * 127.5) as u8;
        }
    }
}
