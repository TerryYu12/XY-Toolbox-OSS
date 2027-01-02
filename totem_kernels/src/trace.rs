//! Picture to stacked flat shapes, true to the source: clean the grain, choose inks, join specks,
//! then place every edge between two inks where the picture's own colour crosses from one to the other.
use crate::{contour, par, sample::Image};

type C = [f32; 4];
/// The same in bytes, for the big grid.
type B = [u8; 4];

pub struct Options {
    /// Most inks to use, 2..=64.
    pub inks: usize,
    /// 0 = bold shapes, 1 = keep everything.
    pub detail: f64,
}

pub struct Traced {
    pub svg: String,
    pub inks: Vec<String>,
}

const NONE: u8 = u8::MAX;
/// Transparency counts as a colour channel of its own.
const ALPHA: f32 = 255.0;

fn wide(b: &B) -> C {
    b.map(|v| v as f32)
}

fn d2(a: &C, b: &C) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2], a[3] - b[3]];
    // Eyes are keenest on green and weakest on blue
    0.8 * d[0] * d[0] + 1.4 * d[1] * d[1] + 0.8 * d[2] * d[2] + 3.0 * d[3] * d[3]
}

fn nearest(inks: &[C], q: &C) -> usize {
    let (mut k, mut best) = (0, f32::INFINITY);
    for (i, e) in inks.iter().enumerate() {
        let d = d2(e, q);
        if d < best {
            (best, k) = (d, i);
        }
    }
    k
}

/// Where `q` falls between `a` (0) and `b` (1), and how far off that line it is.
fn between(a: &C, b: &C, q: &C) -> (f32, f32) {
    let (mut dot, mut len) = (0.0, 0.0);
    for k in 0..4 {
        dot += (q[k] - a[k]) * (b[k] - a[k]);
        len += (b[k] - a[k]) * (b[k] - a[k]);
    }
    let t = if len > 0.0 { (dot / len).clamp(0.0, 1.0) } else { 0.0 };
    let m = [0, 1, 2, 3].map(|k| a[k] + (b[k] - a[k]) * t);
    (t, d2(&m, q))
}

/// Edge-keeping average over 5x5 cells `step` apart: removes grain and compression noise, leaves
/// hairlines. Growing steps reach far at the same cost (edge-avoiding à-trous wavelets).
fn clean(w: usize, h: usize, src: &[C], sigma: f32, step: usize) -> Vec<C> {
    let mut out = vec![[0.0; 4]; src.len()];
    let k = -1.0 / (2.0 * sigma * sigma);
    par::rows(&mut out, w, |y0, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (x, y) = (i % w, y0 + i / w);
            let c = &src[y * w + x];
            let (mut sum, mut n) = ([0.0f32; 4], 0.0f32);
            for v in (y % step..h).step_by(step).skip((y / step).saturating_sub(2)).take(3 + (y / step).min(2)) {
                for q in src[v * w..][..w][x % step..].iter().step_by(step).skip((x / step).saturating_sub(2)).take(3 + (x / step).min(2)) {
                    // Cheap bell curve: (1 - d/4s²)² until it reaches zero
                    let g = (1.0 + 0.5 * k * d2(c, q)).max(0.0);
                    let g = g * g;
                    n += g;
                    for j in 0..4 {
                        sum[j] += g * q[j];
                    }
                }
            }
            *o = sum.map(|v| v / n);
        }
    });
    out
}

/// Cells showing an ink of their own rather than the blend on an edge between two.
/// `k`: grid cells per picture cell.
fn cores(w: usize, h: usize, v: &[B], k: usize) -> Vec<bool> {
    let mut out = vec![true; v.len()];
    par::rows(&mut out, w, |y0, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (x, y) = (i % w, y0 + i / w);
            if x < k || y < k || x + k >= w || y + k >= h {
                continue;
            }
            let c = y * w + x;
            let q = wide(&v[c]);
            *o = [1, w, w + 1, w - 1].iter().all(|&s| {
                let (a, b) = (&wide(&v[c - s * k]), &wide(&v[c + s * k]));
                if d2(a, b) < 15.0 * 15.0 {
                    return true;
                }
                let (t, _) = between(a, b, &q);
                !(0.14..=0.86).contains(&t)
            });
        }
    });
    out
}

fn palette(v: &[B], core: &[bool], most: usize, apart: f32) -> Vec<C> {
    let mut slot = vec![u32::MAX; 1 << 16];
    let mut cols: Vec<(C, f32)> = Vec::new();
    for (q, _) in v.iter().zip(core).filter(|p| *p.1) {
        let b = |k: usize| q[k] as usize >> 3;
        let s = &mut slot[((q[3] > 127) as usize) << 15 | b(0) << 10 | b(1) << 5 | b(2)];
        if *s == u32::MAX {
            *s = cols.len() as u32;
            cols.push(([0.0; 4], 0.0));
        }
        let c = &mut cols[*s as usize];
        (0..4).for_each(|k| c.0[k] += q[k] as f32);
        c.1 += 1.0;
    }
    cols.iter_mut().for_each(|c| c.0 = c.0.map(|s| s / c.1));
    if cols.is_empty() {
        return vec![wide(&v[0])];
    }
    // Farthest colours first, weighted by area
    let first = cols.iter().fold(cols[0], |a, b| if b.1 > a.1 { *b } else { a });
    let mut inks = vec![first.0];
    let mut dist: Vec<f32> = cols.iter().map(|q| d2(&q.0, &first.0)).collect();
    while inks.len() < most {
        let (mut top, mut max) = (None, 0.0);
        for (q, &d) in cols.iter().zip(&dist) {
            let s = d * q.1.sqrt();
            if d > apart * apart && s > max {
                (top, max) = (Some(q.0), s);
            }
        }
        let Some(t) = top else { break };
        cols.iter().zip(&mut dist).for_each(|(q, d)| *d = d.min(d2(&q.0, &t)));
        inks.push(t);
    }
    for _ in 0..10 {
        let mut sum = vec![([0f32; 4], 0f32); inks.len()];
        for (q, n) in &cols {
            let c = nearest(&inks, q);
            // Stray blends must not wash an ink out
            if d2(&inks[c], q) < 32.0 * 32.0 {
                (0..4).for_each(|k| sum[c].0[k] += q[k] * n);
                sum[c].1 += n;
            }
        }
        inks.iter_mut().zip(&sum).filter(|(_, s)| s.1 > 0.0).for_each(|(e, s)| *e = s.0.map(|v| v / s.1));
    }
    // A print in two colours, give or take a shade: what lies between them is the edge, not an ink.
    // A drawing in black, white and greys has real areas in between.
    let mut count = vec![0f32; inks.len()];
    cols.iter().for_each(|(q, n)| count[nearest(&inks, q)] += n);
    let mut order: Vec<usize> = (0..inks.len()).collect();
    order.sort_by(|&a, &b| count[b].total_cmp(&count[a]));
    let total: f32 = count.iter().sum();
    let (a, b) = (inks[order[0]], inks[order[order.len().min(2) - 1]]);
    let shade = |q: &C| {
        let (t, off) = between(&a, &b, q);
        off < 30.0 * 30.0 && !(0.1..=0.9).contains(&t)
    };
    if inks.len() > 2 && inks.iter().zip(&count).filter(|p| shade(p.0)).map(|p| p.1).sum::<f32>() > total * 0.97 {
        let mut i = 0;
        inks.retain(|q| {
            i += 1;
            order[..2].contains(&(i - 1)) || {
                let (_, off) = between(&a, &b, q);
                off > 45.0 * 45.0 && count[i - 1] > total * 2e-5
            }
        });
    }
    inks
}

/// Give small areas that hardly differ from a neighbour that neighbour's ink.
fn join_specks(w: usize, label: &mut [u8], inks: &[C], limit: f32) {
    let n = label.len();
    let mut seen = vec![0u8; n];
    let mut area: Vec<u32> = Vec::new();
    for pass in 1..=3u8 {
        let mut touch = vec![0u32; inks.len()];
        for s in 0..n {
            if seen[s] == pass || label[s] == NONE {
                continue;
            }
            let own = label[s];
            touch.fill(0);
            area.clear();
            area.push(s as u32);
            seen[s] = pass;
            let mut q = 0;
            while q < area.len() {
                let i = area[q] as usize;
                q += 1;
                let mut visit = |j: usize| {
                    if label[j] == own {
                        if seen[j] != pass {
                            seen[j] = pass;
                            area.push(j as u32);
                        }
                    } else if label[j] != NONE {
                        touch[label[j] as usize] += 1;
                    }
                };
                if i % w > 0 { visit(i - 1); }
                if i % w + 1 < w { visit(i + 1); }
                if i >= w { visit(i - w); }
                if i + w < n { visit(i + w); }
            }
            let cost = |c: usize| area.len() as f32 * d2(&inks[own as usize], &inks[c]);
            let to = (0..inks.len()).filter(|&c| touch[c] > 0).min_by(|&a, &b| (cost(a) / touch[a] as f32).total_cmp(&(cost(b) / touch[b] as f32)));
            if let Some(c) = to.filter(|&c| cost(c) < limit * (pass as f32 / 3.0)) {
                area.iter().for_each(|&i| label[i as usize] = c as u8);
            }
        }
    }
}

/// What a cell shows: `t`/254 of ink `hi` over ink `lo`, with lo <= hi.
#[derive(Clone, Copy, Default)]
struct Mix {
    lo: u8,
    hi: u8,
    t: u8,
}

fn mix(w: usize, h: usize, v: &[B], label: &[u8], inks: &[C], k: usize) -> Vec<Mix> {
    let mut out = vec![Mix::default(); v.len()];
    let pair = |a: u8, b: u8, t: f32| {
        let t = (t * 254.0).round() as u8;
        if a <= b { Mix { lo: a, hi: b, t } } else { Mix { lo: b, hi: a, t: 254 - t } }
    };
    par::rows(&mut out, w, |y0, part| {
        for (i, o) in part.iter_mut().enumerate() {
            let (x, y) = (i % w, y0 + i / w);
            let (q, own) = (&wide(&v[y * w + x]), label[y * w + x]);
            let mut seen = 0u64;
            let r = if own == NONE { 1 + k } else { 1 };
            for v in y.saturating_sub(r)..(y + r + 1).min(h) {
                for &l in &label[v * w + x.saturating_sub(r)..v * w + (x + r + 1).min(w)] {
                    if l != NONE {
                        seen |= 1 << l;
                    }
                }
            }
            let near = || (0..inks.len()).filter(move |&c| seen >> c & 1 != 0);
            if own != NONE {
                *o = pair(own, own, 0.0);
                let mut best = f32::INFINITY;
                for c in near().filter(|&c| c != own as usize) {
                    let (t, d) = between(&inks[own as usize], &inks[c], q);
                    if d < best {
                        best = d;
                        *o = pair(own, c as u8, t.min(0.49));
                    }
                }
                continue;
            }
            let solid = nearest(inks, q);
            let mut best = f32::INFINITY;
            for a in near() {
                for b in near().filter(|&b| b > a) {
                    let (t, d) = between(&inks[a], &inks[b], q);
                    if d < best {
                        best = d;
                        *o = pair(a as u8, b as u8, t);
                    }
                }
            }
            if best > 26.0 * 26.0 && d2(&inks[solid], q) < best {
                *o = pair(solid as u8, solid as u8, 0.0);
            }
        }
    });
    out
}

/// Twice the size, so lines one cell wide have a middle to find. Catmull-Rom, held between the two
/// nearest cells: overshoot along hard edges would pass for inks.
fn double(w: usize, h: usize, v: &[B]) -> Vec<B> {
    const K: [f32; 4] = [-0.0703125, 0.8671875, 0.2265625, -0.0234375];
    let mut out = vec![[0; 4]; w * h * 4];
    par::rows(&mut out, w * 2, |y0, part| {
        let mut row = vec![[0f32; 4]; w];
        for (k, line) in part.chunks_exact_mut(w * 2).enumerate() {
            // Each half cell leans towards the neighbour on its own side
            let at = |i: usize, j: usize| (i / 2) as isize + if i % 2 == 0 { 1 - j as isize } else { j as isize - 1 };
            let near = |i: usize, j: usize, n: usize| at(i, j).clamp(0, n as isize - 1) as usize;
            row.fill([0.0; 4]);
            for (j, f) in K.iter().enumerate() {
                let src = &v[near(y0 + k, j, h) * w..][..w];
                row.iter_mut().zip(src).for_each(|(o, q)| (0..4).for_each(|c| o[c] += f * q[c] as f32));
            }
            let two = [1, 2].map(|j| &v[near(y0 + k, j, h) * w..][..w]);
            for ((o, a), b) in row.iter_mut().zip(two[0]).zip(two[1]) {
                (0..4).for_each(|c| o[c] = o[c].clamp(a[c].min(b[c]) as f32, a[c].max(b[c]) as f32));
            }
            for (x, o) in line.iter_mut().enumerate() {
                let mut s = [0f32; 4];
                for (j, f) in K.iter().enumerate() {
                    let q = &row[near(x, j, w)];
                    (0..4).for_each(|c| s[c] += f * q[c]);
                }
                let (a, b) = (row[near(x, 1, w)], row[near(x, 2, w)]);
                *o = [0, 1, 2, 3].map(|c| (s[c].clamp(a[c].min(b[c]), a[c].max(b[c])) + 0.5) as u8);
            }
        }
    });
    out
}

/// Above this many cells the picture is traced as it is.
const ROOM: usize = 8_000_000;

pub fn trace(img: &Image, o: &Options) -> Traced {
    let (iw, ih) = (img.w, img.h);
    let detail = o.detail.clamp(0.0, 1.0) as f32;
    let flat = |p: &[u8]| {
        let a = p[3] as f32 / 255.0;
        let c = |k: usize| (p[k] as f32 * a + 255.0 * (1.0 - a) + 0.5) as u8;
        [c(0), c(1), c(2), p[3]]
    };
    let mut v: Vec<B> = img.data.chunks_exact(4).map(flat).collect();
    // Cleaning pulls the blends on an edge to one side or the other, and with them the edge
    let core = cores(iw, ih, &v, 1);
    let mut soft: Vec<C> = v.iter().map(wide).collect();
    let sigma = 13.0 - 9.0 * detail;
    for step in [1, 1, 2, 4, 8, 1] {
        soft = clean(iw, ih, &soft, sigma, step);
    }
    for ((v, q), _) in v.iter_mut().zip(soft).zip(core).filter(|p| p.1) {
        *v = q.map(|v| (v + 0.5) as u8);
    }
    let k = if iw * ih * 4 <= ROOM { 2 } else { 1 };
    let (w, h) = (iw * k, ih * k);
    if k == 2 {
        v = double(iw, ih, &v);
    }
    let core = cores(w, h, &v, k);
    let most = o.inks.clamp(2, 64);
    let mut inks = palette(&v, &core, most, if most > 12 { 14.0 - 6.0 * detail } else { 28.0 });
    // Clear first, then light to dark: dark lines end up on top
    let rank = |q: &C| if q[3] < ALPHA / 2.0 { -1e4 } else { -(0.299 * q[0] + 0.587 * q[1] + 0.114 * q[2]) };
    inks.sort_by(|a, b| rank(a).total_cmp(&rank(b)));
    let mut label: Vec<u8> = vec![NONE; v.len()];
    par::rows(&mut label, w, |y0, part| {
        for (i, l) in part.iter_mut().enumerate() {
            if core[y0 * w + i] {
                *l = nearest(&inks, &wide(&v[y0 * w + i])) as u8;
            }
        }
    });
    drop(core);
    let per = (k * k) as f32;
    join_specks(w, &mut label, &inks, per * (26000.0 * (1.0 - detail) * (1.0 - detail) + 1500.0));
    let cells = mix(w, h, &v, &label, &inks, k);
    drop((v, label));

    // Each shape reaches a little way under the darker ones on top of it, so no seams show
    // and no edge is drawn more than twice
    let eps = (0.62 - 0.32 * detail as f64) * k as f64 * 0.8;
    let paths = par::map(inks.len(), |c| {
        if inks[c][3] < ALPHA / 2.0 {
            return String::new();
        }
        let id = c as u8;
        let mut reach = vec![0u8; w * h];
        for (i, _) in cells.iter().enumerate().filter(|(_, m)| m.lo == id || m.hi == id && m.t > 0) {
            let (x, y) = (i % w, i / w);
            for v in y.saturating_sub(2)..(y + 3).min(h) {
                reach[v * w + x.saturating_sub(2)..v * w + (x + 3).min(w)].fill(1);
            }
        }
        let row = |y: usize, out: &mut [f32]| {
            let at = y * w..(y + 1) * w;
            for ((o, m), &r) in out.iter_mut().zip(&cells[at.clone()]).zip(&reach[at]) {
                *o = if r == 0 || m.hi < id { 0.0 } else if m.lo >= id { 1.0 } else { m.t as f32 / 254.0 };
            }
        };
        contour::outline(w, h, row, eps, 2.5 * (k * k) as f64)
    });
    let hex = |q: &C| format!("#{:02x}{:02x}{:02x}", q[0].round() as u8, q[1].round() as u8, q[2].round() as u8);
    let mut svg = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {w} {h}" width="{iw}" height="{ih}">"#);
    let mut used = Vec::new();
    for (c, d) in paths.iter().enumerate().filter(|p| !p.1.is_empty()) {
        let fill = hex(&inks[c]);
        svg += &format!("\n<path fill=\"{fill}\" fill-rule=\"evenodd\" d=\"{d}\"/>");
        used.push(fill);
    }
    svg += "\n</svg>\n";
    Traced { svg, inks: used }
}
