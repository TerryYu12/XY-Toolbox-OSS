//! Picture to SVG (trace.rs), photo to anime (toon.rs), and the per-pixel kernels of the
//! shard and lettering styles. Kernel results match src/core/*.js bit for bit:
//! arithmetic runs in f64 and is stored as f32, sums keep the JS order.
//! Blurs work in place and keep only the rows they still need.

#[cfg(target_arch = "wasm32")]
mod abi;
pub mod bodoni;
pub mod contour;
pub mod font;
pub mod footer;
pub mod js;
pub mod lane;
pub mod net;
pub mod palette;
pub mod par;
pub mod photo;
pub mod plate;
pub mod points;
pub mod sample;
pub mod style;
pub mod toon;
pub mod trace;
pub mod typo;

/// City-block distance to the nearest zero cell; `border` is the distance assumed outside the grid.
pub fn chamfer(gw: usize, gh: usize, src: &[u8], border: bool, d: &mut [f32]) {
    for (o, &s) in d.iter_mut().zip(src) {
        *o = if s != 0 { 1e6 } else { 0.0 };
    }
    let b = if border { 1e6 } else { 0.0 };
    for y in 0..gh {
        let (done, rest) = d.split_at_mut(y * gw);
        let up = if y > 0 { Some(&done[(y - 1) * gw..]) } else { None };
        let mut left = b;
        for (x, c) in rest[..gw].iter_mut().enumerate() {
            if *c != 0.0 {
                *c = c.min(up.map_or(b, |u| u[x]) + 1.0).min(left + 1.0);
            }
            left = *c;
        }
    }
    for y in (0..gh).rev() {
        let (head, below) = d.split_at_mut((y + 1) * gw);
        let row = &mut head[y * gw..];
        let down = if y + 1 < gh { Some(&below[..gw]) } else { None };
        let mut right = b;
        for x in (0..gw).rev() {
            if row[x] != 0.0 {
                row[x] = row[x].min(down.map_or(b, |u| u[x]) + 1.0).min(right + 1.0);
            }
            right = row[x];
        }
    }
}

/// Skin colour in YCbCr; `p` is alpha 0..1 and colour 0..255.
pub fn is_skin(p: [f32; 4]) -> bool {
    let y = sample::luma(p);
    let (cb, cr) = (128.0 + 0.564 * (p[3] as f64 - y), 128.0 + 0.713 * (p[1] as f64 - y));
    p[0] > 0.5 && y > 70.0 && cb > 77.0 && cb < 127.0 && cr > 134.0 && cr < 173.0
}

/// Opening: erode, then dilate by `r`.
pub fn open(gw: usize, gh: usize, m: &mut [u8], r: f64) {
    if r <= 0.0 {
        return;
    }
    let mut d = vec![0f32; m.len()];
    chamfer(gw, gh, m, false, &mut d);
    m.iter_mut().zip(&d).for_each(|(m, &d)| *m = (d as f64 <= r) as u8);
    chamfer(gw, gh, m, true, &mut d);
    m.iter_mut().zip(&d).for_each(|(m, &d)| *m = (d as f64 <= r) as u8);
}

/// Erode binary mask by `r` (`chamfer > r`).
pub fn erode(gw: usize, gh: usize, m: &[u8], r: f64) -> Vec<u8> {
    let mut d = vec![0f32; m.len()];
    chamfer(gw, gh, m, false, &mut d);
    d.into_iter().map(|v| ((v as f64) > r) as u8).collect()
}

/// Dilate binary mask by `r` (`chamfer(!m) <= r`).
pub fn dilate(gw: usize, gh: usize, m: &[u8], r: f64) -> Vec<u8> {
    let off: Vec<u8> = m.iter().map(|&v| if v != 0 { 0 } else { 1 }).collect();
    let mut d = vec![0f32; m.len()];
    chamfer(gw, gh, &off, true, &mut d);
    d.into_iter().map(|v| ((v as f64) <= r) as u8).collect()
}

/// Cells in the largest 4-connected area of `m`.
pub fn largest(gw: usize, m: &[u8]) -> usize {
    let mut left = m.to_vec();
    let (mut stack, mut best) = (Vec::new(), 0);
    for s in 0..m.len() {
        if left[s] == 0 {
            continue;
        }
        left[s] = 0;
        stack.push(s);
        let mut n = 0;
        while let Some(c) = stack.pop() {
            n += 1;
            let mut visit = |k: usize| {
                if left[k] != 0 {
                    left[k] = 0;
                    stack.push(k);
                }
            };
            if c % gw > 0 { visit(c - 1); }
            if c % gw + 1 < gw { visit(c + 1); }
            if c >= gw { visit(c - gw); }
            if c + gw < m.len() { visit(c + gw); }
        }
        best = best.max(n);
    }
    best
}

/// Flip 4-connected components of `val` smaller than a threshold that `roi` blends towards `min_roi`.
pub fn drop_small(gw: usize, m: &mut [u8], min_area: f64, val: u8, roi: Option<&[f32]>, min_roi: f64) {
    let n = m.len();
    let mut seen = vec![0u64; n / 64 + 1];
    let mut comp: Vec<u32> = Vec::new();
    // Flipped cells stay marked as seen, so editing in place cannot join or split later components
    for s in 0..n {
        if m[s] != val || seen[s >> 6] >> (s & 63) & 1 != 0 {
            continue;
        }
        comp.clear();
        comp.push(s as u32);
        seen[s >> 6] |= 1 << (s & 63);
        let (mut q, mut sum) = (0, 0.0f64);
        while q < comp.len() {
            let c = comp[q] as usize;
            q += 1;
            if let Some(r) = roi {
                sum += r[c] as f64;
            }
            let x = c % gw;
            let mut visit = |k: usize| {
                if m[k] == val && seen[k >> 6] >> (k & 63) & 1 == 0 {
                    seen[k >> 6] |= 1 << (k & 63);
                    comp.push(k as u32);
                }
            };
            if x > 0 { visit(c - 1); }
            if x + 1 < gw { visit(c + 1); }
            if c >= gw { visit(c - gw); }
            if c + gw < n { visit(c + gw); }
        }
        let thr = if roi.is_some() {
            let w = sum / comp.len() as f64;
            min_area * (1.0 - w) + min_roi * w
        } else {
            min_area
        };
        if (comp.len() as f64) < thr {
            for &c in &comp {
                m[c as usize] = (val == 0) as u8;
            }
        }
    }
}

/// Box mean over the cells of `inside`; cells outside become 0.
pub fn masked_blur(gw: usize, gh: usize, v: &mut [f32], inside: Option<&[u8]>, r: usize) {
    if r == 0 {
        return;
    }
    let w1 = gw + 1;
    let ring = (2 * r + 2).min(gh + 1);
    let mut sv = vec![0f64; w1 * ring];
    let mut sc = vec![0i32; w1 * ring];
    let mut next = 1; // summed rows ready so far (row 0 is all zero)
    for y in 0..gh {
        let (y0, y1) = (y.saturating_sub(r), (y + r).min(gh - 1) + 1);
        while next <= y1 {
            let (cur, prev) = (next % ring * w1, (next - 1) % ring * w1);
            let src = &v[(next - 1) * gw..next * gw];
            let (mut a, mut n) = (0f64, 0i32);
            sv[cur] = 0.0;
            sc[cur] = 0;
            for x in 0..gw {
                if inside.map_or(true, |m| m[(next - 1) * gw + x] != 0) {
                    a += src[x] as f64;
                    n += 1;
                }
                sv[cur + x + 1] = sv[prev + x + 1] + a;
                sc[cur + x + 1] = sc[prev + x + 1] + n;
            }
            next += 1;
        }
        let (t, b) = (y0 % ring * w1, y1 % ring * w1);
        let (tv, bv) = (&sv[t..t + w1], &sv[b..b + w1]);
        let (tc, bc) = (&sc[t..t + w1], &sc[b..b + w1]);
        let row = &mut v[y * gw..(y + 1) * gw];
        for x in 0..gw {
            if inside.map_or(false, |m| m[y * gw + x] == 0) {
                row[x] = 0.0;
                continue;
            }
            let (x0, x1) = (x.saturating_sub(r), (x + r).min(gw - 1) + 1);
            let n = bc[x1] - tc[x1] - bc[x0] + tc[x0];
            row[x] = ((bv[x1] - tv[x1] - bv[x0] + tv[x0]) / n as f64) as f32;
        }
    }
}

pub fn gaussian_blur(gw: usize, gh: usize, v: &mut [f32], sigma: f64) {
    if sigma <= 0.1 {
        return;
    }
    let r = ((sigma * 2.5).ceil() as usize).max(1);
    let raw: Vec<f64> = (0..=2 * r)
        .map(|i| {
            let d = i as f64 - r as f64;
            (-(d * d) / (2.0 * sigma * sigma)).exp()
        })
        .collect();
    let sum: f64 = raw.iter().sum();
    let k: Vec<f64> = raw.iter().map(|&w| (w as f32 as f64 / sum) as f32 as f64).collect();

    let ring = 2 * r + 1;
    let mut tmp = vec![0f32; gw * ring];
    let mut pad = vec![0f32; gw + 2 * r];
    let mut acc = vec![0f64; gw];
    let mut next = 0;
    for y in 0..gh {
        while next <= (y + r).min(gh - 1) {
            let src = &v[next * gw..(next + 1) * gw];
            pad[..r].fill(src[0]);
            pad[r..r + gw].copy_from_slice(src);
            pad[r + gw..].fill(src[gw - 1]);
            acc.fill(0.0);
            for (d, &w) in k.iter().enumerate() {
                for (a, &p) in acc.iter_mut().zip(&pad[d..d + gw]) {
                    *a += p as f64 * w;
                }
            }
            for (t, &a) in tmp[next % ring * gw..][..gw].iter_mut().zip(&acc) {
                *t = a as f32;
            }
            next += 1;
        }
        acc.fill(0.0);
        for (d, &w) in k.iter().enumerate() {
            let yy = (y + d).saturating_sub(r).min(gh - 1);
            for (a, &p) in acc.iter_mut().zip(&tmp[yy % ring * gw..][..gw]) {
                *a += p as f64 * w;
            }
        }
        for (o, &a) in v[y * gw..(y + 1) * gw].iter_mut().zip(&acc) {
            *o = a as f32;
        }
    }
}

/// Math.round for the coordinates used here.
#[inline(always)]
fn cell(x: f64) -> i32 {
    let t = x + 0.5;
    let i = t as i32;
    i - ((i as f64) > t) as i32
}

/// One end of a brush line walking away from its start cell.
struct Walk {
    x: f64,
    y: f64,
    px: f64,
    py: f64,
}

impl Walk {
    /// Step once; the value there, or None when the line leaves the figure.
    #[inline(always)]
    fn step(&mut self, win: &[[f32; 4]], gw: usize, gh: usize, top: usize) -> Option<f64> {
        self.x += self.px;
        self.y += self.py;
        let (xi, yi) = (cell(self.x), cell(self.y));
        if xi as u32 >= gw as u32 || yi as u32 >= gh as u32 {
            return None;
        }
        let c = win[(yi as usize - top) * gw + xi as usize];
        if c[3] == 0.0 {
            return None;
        }
        let (a, b) = (c[0] as f64, c[1] as f64);
        let sg = if a * self.px + b * self.py < 0.0 { -1.0 } else { 1.0 };
        self.px = a * sg;
        self.py = b * sg;
        Some(c[2] as f64)
    }
}

/// Average a field along the flow so broken strokes join into one brush line.
pub fn smooth_along_flow(gw: usize, gh: usize, v: &[f32], tx: &[f32], ty: &[f32], inside: &[u8], steps: usize, out: &mut [f32]) {
    smooth_rows(gw, gh, v, tx, ty, inside, None, steps, 0, out);
}

/// The rows of `out` starting at `first`; cells outside `only` are copied.
pub fn smooth_rows(gw: usize, gh: usize, v: &[f32], tx: &[f32], ty: &[f32], inside: &[u8], only: Option<&[u8]>, steps: usize, first: usize, out: &mut [f32]) {
    let last = first + out.len() / gw;
    const BLOCK: usize = 32;
    let fall: Vec<f64> = (1..=steps).map(|s| 1.0 - s as f64 / (steps + 1) as f64).collect();
    let mut back = vec![0f64; steps];
    // Everything a step reads, side by side, for the rows this block can reach
    let mut win: Vec<[f32; 4]> = Vec::with_capacity(gw * (BLOCK + 2 * steps + 2));
    for y0 in (first..last).step_by(BLOCK) {
        let top = y0.saturating_sub(steps + 1);
        let span = top * gw..(y0 + BLOCK + steps + 1).min(gh) * gw;
        win.clear();
        win.extend(span.map(|c| [tx[c], ty[c], v[c], (inside[c] != 0) as u8 as f32]));
        for y in y0..(y0 + BLOCK).min(last) {
            for x in 0..gw {
                let i = y * gw + x;
                let o = &mut out[i - first * gw];
                if inside[i] == 0 || only.map_or(false, |m| m[i] == 0) {
                    *o = v[i];
                    continue;
                }
                let (fx, fy, px, py) = (x as f64, y as f64, tx[i] as f64, ty[i] as f64);
                let mut a = Walk { x: fx, y: fy, px, py };
                let mut b = Walk { x: fx, y: fy, px: -px, py: -py };
                let (mut sum, mut w) = (v[i] as f64, 1.0f64);
                let (mut na, mut nb) = (0, 0);
                // Both ends advance together; their terms are still added one end after the other
                while na < steps {
                    let (p, q) = (a.step(&win, gw, gh, top), if nb == na { b.step(&win, gw, gh, top) } else { None });
                    if let Some(q) = q {
                        back[nb] = q * fall[nb];
                        nb += 1;
                    }
                    let Some(p) = p else { break };
                    sum += p * fall[na];
                    w += fall[na];
                    na += 1;
                }
                // The first end stopped early: let the other one finish
                while nb > na && nb < steps {
                    let Some(q) = b.step(&win, gw, gh, top) else { break };
                    back[nb] = q * fall[nb];
                    nb += 1;
                }
                for k in 0..nb {
                    sum += back[k];
                    w += fall[k];
                }
                *o = (sum / w) as f32;
            }
        }
    }
}

/// Kuwahara filter: flattens tone while keeping edges hard.
pub fn kuwahara(gw: usize, gh: usize, v: &mut [f32], r: usize) {
    let w1 = gw + 1;
    let ring = (2 * r + 2).min(gh + 1);
    let mut sat = vec![[0f64; 2]; w1 * ring];
    let mut next = 1;
    for y in 0..gh {
        while next <= (y + r + 1).min(gh) {
            let (cur, prev) = (next % ring * w1, (next - 1) % ring * w1);
            let (mut a, mut b) = (0f64, 0f64);
            sat[cur] = [0.0; 2];
            for x in 0..gw {
                let q = v[(next - 1) * gw + x] as f64;
                a += q;
                b += q * q;
                let p = sat[prev + x + 1];
                sat[cur + x + 1] = [p[0] + a, p[1] + b];
            }
            next += 1;
        }
        let span = [(y.saturating_sub(r), y + 1), (y, (y + r + 1).min(gh))];
        let rows = span.map(|(a, b)| (&sat[a % ring * w1..][..w1], &sat[b % ring * w1..][..w1], b - a));
        for x in 0..gw {
            let cols = [(x.saturating_sub(r), x + 1), (x, (x + r + 1).min(gw))];
            let (mut best, mut mean) = (f64::INFINITY, 0.0);
            for (top, bot, h) in rows {
                for (x0, x1) in cols {
                    let n = ((x1 - x0) * h) as f64;
                    let (a, b, c, d) = (bot[x1], top[x1], bot[x0], top[x0]);
                    let m = (a[0] - b[0] - c[0] + d[0]) / n;
                    let va = (a[1] - b[1] - c[1] + d[1]) / n - m * m;
                    if va < best {
                        best = va;
                        mean = m;
                    }
                }
            }
            v[y * gw + x] = mean as f32;
        }
    }
}
