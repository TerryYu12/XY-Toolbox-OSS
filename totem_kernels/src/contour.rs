//! Marching squares with vertex ids handed out row by row: no hash maps, no 2x-resolution grid.

const NONE: u32 = u32::MAX;

/// Edges: 0 top, 1 right, 2 bottom, 3 left. Same table and order as vectorize.js.
const TABLE: [&[(u8, u8)]; 16] = [
    &[], &[(3, 2)], &[(2, 1)], &[(3, 1)], &[(1, 0)], &[(3, 0), (1, 2)], &[(2, 0)], &[(3, 0)],
    &[(0, 3)], &[(0, 2)], &[(0, 1), (2, 3)], &[(0, 1)], &[(1, 3)], &[(1, 2)], &[(2, 3)], &[],
];

/// Closed loops at `iso`, flattened: points of all loops, and the end index of each loop.
pub fn marching_squares(gw: usize, gh: usize, m: &[f32], iso: f64, smooth: bool) -> (Vec<[f64; 2]>, Vec<u32>) {
    march(gw, gh, iso, |y, row| {
        if !smooth {
            return row.copy_from_slice(&m[y * gw..(y + 1) * gw]);
        }
        for x in 0..gw {
            let mut s = 0f64;
            for dy in 0..3 {
                if y + dy < 1 || y + dy > gh { continue; }
                let r = (y + dy - 1) * gw;
                for dx in 0..3 {
                    if x + dx < 1 || x + dx > gw { continue; }
                    let w = [1.0, 2.0, 4.0][(dy == 1) as usize + (dx == 1) as usize];
                    s += m[r + x + dx - 1] as f64 * w;
                }
            }
            row[x] = (s / 16.0) as f32;
        }
    })
}

/// The same for a field handed over row by row, top to bottom.
pub fn march(gw: usize, gh: usize, iso: f64, fill_row: impl Fn(usize, &mut [f32])) -> (Vec<[f64; 2]>, Vec<u32>) {
    let (pw, ph) = (gw + 2, gh + 2);
    let fill = |y: usize, row: &mut [f32]| {
        row.fill(0.0);
        if y > 0 && y <= gh {
            fill_row(y - 1, &mut row[1..=gw]);
        }
    };
    let interp = |a: f32, b: f32| {
        let (a, b) = (a as f64, b as f64);
        let d = b - a;
        if d.abs() < 1e-6 { 0.5 } else { ((iso - a) / d).min(0.95).max(0.05) }
    };

    let mut pos: Vec<[f64; 2]> = Vec::new();
    let mut to: Vec<[u32; 2]> = Vec::new(); // a stack of at most two exits per vertex
    let mut order: Vec<u32> = Vec::new();
    let (mut top, mut bot) = (vec![0f32; pw], vec![0f32; pw]);
    let (mut h_top, mut h_bot) = (vec![NONE; pw], vec![NONE; pw]);
    fill(0, &mut top);
    for y in 0..ph - 1 {
        fill(y + 1, &mut bot);
        h_bot.fill(NONE);
        let mut left = NONE;
        for x in 0..pw - 1 {
            let (v0, v1, v2, v3) = (top[x], top[x + 1], bot[x + 1], bot[x]);
            let on = |v: f32| (v as f64 >= iso) as usize;
            let mask = on(v0) << 3 | on(v1) << 2 | on(v2) << 1 | on(v3);
            let mut right = NONE;
            if mask != 0 && mask != 15 {
                let mut pairs = TABLE[mask];
                if (mask == 5 || mask == 10) && (v0 as f64 + v1 as f64 + v2 as f64 + v3 as f64) * 0.25 < iso {
                    pairs = if mask == 5 { &[(3, 2), (1, 0)] } else { &[(0, 3), (2, 1)] };
                }
                let (fx, fy) = (x as f64, y as f64);
                let mut vertex = |e: u8| {
                    let slot = match e { 0 => &mut h_top[x], 1 => &mut right, 2 => &mut h_bot[x], _ => &mut left };
                    if *slot == NONE {
                        *slot = pos.len() as u32;
                        pos.push(match e {
                            0 => [fx + interp(v0, v1) - 0.5, fy - 0.5],
                            1 => [fx + 1.0 - 0.5, fy + interp(v1, v2) - 0.5],
                            2 => [fx + interp(v3, v2) - 0.5, fy + 1.0 - 0.5],
                            _ => [fx - 0.5, fy + interp(v0, v3) - 0.5],
                        });
                    }
                    *slot
                };
                for &(a, b) in pairs {
                    let (a, b) = (vertex(a), vertex(b));
                    to.resize(to.len().max(a.max(b) as usize + 1), [NONE; 2]);
                    let t = &mut to[a as usize];
                    if t[0] == NONE {
                        t[0] = b;
                        order.push(a);
                    } else {
                        t[1] = b;
                    }
                }
            }
            left = right;
        }
        std::mem::swap(&mut top, &mut bot);
        std::mem::swap(&mut h_top, &mut h_bot);
    }

    let mut pts: Vec<[f64; 2]> = Vec::with_capacity(pos.len());
    let mut ends = Vec::new();
    for &start in &order {
        while to[start as usize][0] != NONE {
            let from = pts.len();
            let mut v = start;
            loop {
                pts.push(pos[v as usize]);
                let t = &mut to[v as usize];
                let k = (t[1] != NONE) as usize;
                v = std::mem::replace(&mut t[k], NONE);
                if v == NONE || v == start || to[v as usize][0] == NONE {
                    break;
                }
            }
            if pts.len() - from >= 4 {
                ends.push(pts.len() as u32);
            } else {
                pts.truncate(from);
            }
        }
    }
    (pts, ends)
}

/*
 * Field to closed Bezier path (contour.js). Same outline as VTracer (MIT): split the loop at
 * corners, then least-squares fit each run with cubics. The fit is P. J. Schneider's
 * "Automatically Fitting Digitized Curves" (Graphics Gems, 1990), condensed from
 * soswow/fit-curve, MIT License, Copyright (c) 2014 Volker Poplawski. The full licence text
 * is in src/core/contour.js.
 */
use crate::js::hypot;
type P = [f64; 2];

fn unit(a: P, b: P) -> P {
    let l = hypot(b[0] - a[0], b[1] - a[1]);
    let l = if l == 0.0 { 1.0 } else { l };
    [(b[0] - a[0]) / l, (b[1] - a[1]) / l]
}

fn at(c: &[P; 4], t: f64) -> P {
    let s = 1.0 - t;
    let w = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
    [0, 1].map(|k| w[0] * c[0][k] + w[1] * c[1][k] + w[2] * c[2][k] + w[3] * c[3][k])
}

fn solve(p: &[P], u: &[f64], t1: P, t2: P, len: f64) -> [P; 4] {
    let (a, d) = (p[0], p[p.len() - 1]);
    let (mut c00, mut c01, mut c11, mut x0, mut x1) = (0.0, 0.0, 0.0, 0.0, 0.0);
    let dot = t1[0] * t2[0] + t1[1] * t2[1];
    for (q, &t) in p.iter().zip(u) {
        let s = 1.0 - t;
        let (b1, b2) = (3.0 * t * s * s, 3.0 * t * t * s);
        let m = at(&[a, a, d, d], t);
        let (ex, ey) = (q[0] - m[0], q[1] - m[1]);
        c00 += b1 * b1;
        c01 += b1 * b2 * dot;
        c11 += b2 * b2;
        x0 += b1 * (t1[0] * ex + t1[1] * ey);
        x1 += b2 * (t2[0] * ex + t2[1] * ey);
    }
    let det = c00 * c11 - c01 * c01;
    let seg = hypot(d[0] - a[0], d[1] - a[1]);
    let (mut l, mut r) = if det != 0.0 { ((x0 * c11 - x1 * c01) / det, (c00 * x1 - c01 * x0) / det) } else { (0.0, 0.0) };
    // Near-singular systems yield handles longer than the run itself: hairline spikes
    if !l.is_finite() || !r.is_finite() || l < 1e-6 * seg || r < 1e-6 * seg || l > len || r > len {
        l = seg / 3.0;
        r = l;
    }
    [a, [a[0] + t1[0] * l, a[1] + t1[1] * l], [d[0] + t2[0] * r, d[1] + t2[1] * r], d]
}

fn newton(c: &[P; 4], p: P, t: f64) -> f64 {
    let (q, s) = (at(c, t), 1.0 - t);
    let (mut num, mut den) = (0.0, 0.0);
    for k in 0..2 {
        let d1 = 3.0 * (s * s * (c[1][k] - c[0][k]) + 2.0 * s * t * (c[2][k] - c[1][k]) + t * t * (c[3][k] - c[2][k]));
        let d2 = 6.0 * (s * (c[2][k] - 2.0 * c[1][k] + c[0][k]) + t * (c[3][k] - 2.0 * c[2][k] + c[1][k]));
        num += (q[k] - p[k]) * d1;
        den += d1 * d1 + (q[k] - p[k]) * d2;
    }
    if den != 0.0 { (t - num / den).min(1.0).max(0.0) } else { t }
}

fn fit(p: &[P], t1: P, t2: P, err2: f64, out: &mut Vec<[P; 4]>) {
    let n = p.len();
    if n < 2 {
        return;
    }
    if n == 2 {
        return out.push([p[0], p[0], p[1], p[1]]);
    }
    let mut u = vec![0.0; n];
    for i in 1..n {
        u[i] = u[i - 1] + hypot(p[i][0] - p[i - 1][0], p[i][1] - p[i - 1][1]);
    }
    let len = if u[n - 1] == 0.0 { 1.0 } else { u[n - 1] };
    u.iter_mut().for_each(|v| *v /= len);
    let mut split = n >> 1;
    for _ in 0..5 {
        let c = solve(p, &u, t1, t2, len);
        let mut worst = 0.0;
        for i in 1..n - 1 {
            let q = at(&c, u[i]);
            let (dx, dy) = (q[0] - p[i][0], q[1] - p[i][1]);
            let e = dx * dx + dy * dy;
            if e > worst {
                worst = e;
                split = i;
            }
        }
        if worst <= err2 {
            return out.push(c);
        }
        if worst > err2 * 16.0 {
            break;
        }
        for i in 1..n - 1 {
            u[i] = newton(&c, p[i], u[i]);
        }
    }
    let back = unit(p[(split + 2).min(n - 1)], p[split.saturating_sub(2)]);
    fit(&p[..=split], t1, back, err2, out);
    fit(&p[split..], [-back[0], -back[1]], t2, err2, out);
}

/// Douglas-Peucker between two indices of a closed loop; marks the points to keep.
fn dp(p: &[P], a: usize, b: usize, eps: f64, keep: &mut [bool]) {
    let n = p.len();
    let mut stack = vec![(a, b)];
    while let Some((a, b)) = stack.pop() {
        let ([ax, ay], [bx, by]) = (p[a], p[b % n]);
        let (dx, dy) = (bx - ax, by - ay);
        let len = hypot(dx, dy);
        let len = if len == 0.0 { 1.0 } else { len };
        let (mut md, mut mi) = (0.0, 0);
        for i in a + 1..b {
            let d = ((p[i][0] - ax) * dy - (p[i][1] - ay) * dx).abs() / len;
            if d > md {
                md = d;
                mi = i;
            }
        }
        if md > eps {
            keep[mi] = true;
            stack.push((a, mi));
            stack.push((mi, b));
        }
    }
}

/// Path data with relative commands and one decimal, in cells; the picture's border stays exact.
struct Pen {
    d: String,
    at: [i64; 2],
    last: u8,
}

impl Pen {
    fn put(&mut self, cmd: u8, pts: &[P]) {
        if cmd != self.last {
            self.d.push(cmd as char);
        }
        // An implicit command after `m` would be a line
        self.last = if cmd == b'm' { 0 } else { cmd };
        let from = self.at;
        for p in pts {
            let q = [(p[0] * 10.0).round() as i64, (p[1] * 10.0).round() as i64];
            for j in 0..2 {
                self.num(q[j] - from[j]);
            }
            self.at = q;
        }
    }

    fn num(&mut self, n: i64) {
        let digit = self.d.as_bytes().last().is_some_and(|c| c.is_ascii_digit());
        if n < 0 {
            self.d.push('-');
        } else if digit {
            self.d.push(' ');
        }
        let n = n.unsigned_abs();
        if n >= 10 || n == 0 {
            self.d += &(n / 10).to_string();
        }
        if n % 10 > 0 {
            self.d.push('.');
            self.d.push((b'0' + (n % 10) as u8) as char);
        }
    }
}

pub fn outline(gw: usize, gh: usize, fill_row: impl Fn(usize, &mut [f32]), eps: f64, min_area: f64) -> String {
    let cos_corner = (48.0 * std::f64::consts::PI / 180.0).cos();
    let mut pen = Pen { d: String::new(), at: [0; 2], last: 0 };
    let (mut pts, ends) = march(gw, gh, 0.5, fill_row);
    // The outline cuts the corners of the picture's border by half a cell
    for p in &mut pts {
        for (v, n) in p.iter_mut().zip([gw as f64, gh as f64]) {
            *v = if *v < 0.75 { 0.0 } else if *v > n - 0.75 { n } else { *v };
        }
    }
    let (mut run, mut curves): (Vec<P>, Vec<[P; 4]>) = (Vec::new(), Vec::new());
    let mut from = 0;
    for &end in &ends {
        let p = &pts[from..end as usize];
        from = end as usize;
        let m = p.len();
        let mut area = 0.0;
        for i in 0..m {
            let q = p[(i + 1) % m];
            area += p[i][0] * q[1] - q[0] * p[i][1];
        }
        if (area / 2.0).abs() < min_area {
            continue;
        }
        let (mut far, mut fd) = (0, 0.0);
        for i in 1..m {
            let l = hypot(p[i][0] - p[0][0], p[i][1] - p[0][1]);
            if l > fd {
                fd = l;
                far = i;
            }
        }
        let mut keep = vec![false; m];
        keep[0] = true;
        keep[far] = true;
        dp(p, 0, far, eps, &mut keep);
        dp(p, far, m, eps, &mut keep);
        let poly: Vec<usize> = (0..m).filter(|&i| keep[i]).collect();
        let n = poly.len();
        if n < 3 {
            continue;
        }
        let mut cuts: Vec<usize> = (0..n).filter(|&i| {
            let b = p[poly[i]];
            let (u, v) = (unit(p[poly[(i + n - 1) % n]], b), unit(b, p[poly[(i + 1) % n]]));
            u[0] * v[0] + u[1] * v[1] < cos_corner
        }).map(|i| poly[i]).collect();
        let smooth = cuts.is_empty();
        if smooth {
            cuts.push(0);
        }
        pen.put(b'm', &[p[cuts[0]]]);
        for k in 0..cuts.len() {
            let e = if k + 1 < cuts.len() { cuts[k + 1] } else { cuts[0] + m };
            run.clear();
            run.extend((cuts[k]..=e).map(|i| p[i % m]));
            let last = run.len() - 1;
            // One cut means the run is the whole loop: start equals end, so it has no chord
            if cuts.len() > 1 {
                let (a, t) = (run[0], unit(run[0], run[last]));
                if run.iter().all(|q| ((q[0] - a[0]) * t[1] - (q[1] - a[1]) * t[0]).abs() <= eps * 0.75) {
                    pen.put(b'l', &[run[last]]);
                    continue;
                }
            }
            let w = last.min(3);
            let (mut t1, mut t2) = (unit(run[0], run[w]), unit(run[last], run[last - w]));
            if smooth {
                t1 = unit(run[last - w], run[w]);
                t2 = [-t1[0], -t1[1]];
            }
            curves.clear();
            fit(&run, t1, t2, eps * eps, &mut curves);
            for c in &curves {
                pen.put(b'c', &c[1..]);
            }
        }
        pen.d.push('z');
        (pen.last, pen.at) = (0, [(p[cuts[0]][0] * 10.0).round() as i64, (p[cuts[0]][1] * 10.0).round() as i64]);
    }
    pen.d
}

pub struct FieldPathOpts {
    pub eps: f64,
    pub min_area: f64,
    pub corner_deg: f64,
    pub smoothing: bool,
}

impl Default for FieldPathOpts {
    fn default() -> Self {
        Self { eps: 0.8, min_area: 12.0, corner_deg: 48.0, smoothing: true }
    }
}

/// Float field -> absolute `M`/`L`/`C`/`Z` SVG path (`contour.js:fieldToPath`).
pub fn field_to_path(
    gw: usize,
    gh: usize,
    field: &[f32],
    to_out: impl Fn(f64, f64) -> [f64; 2],
    opts: &FieldPathOpts,
) -> String {
    let cos_corner = (opts.corner_deg * std::f64::consts::PI / 180.0).cos();
    let push_xy = |d: &mut String, q: P| {
        let [x, y] = to_out(q[0], q[1]);
        crate::js::push_f2(d, x);
        d.push(' ');
        crate::js::push_f2(d, y);
    };

    let (pts, ends) = marching_squares(gw, gh, field, 0.5, opts.smoothing);
    let mut d = String::new();
    let mut run: Vec<P> = Vec::new();
    let mut curves: Vec<[P; 4]> = Vec::new();
    let mut from = 0;

    for &end in &ends {
        let p = &pts[from..end as usize];
        from = end as usize;
        let m = p.len();
        let mut area = 0.0;
        for i in 0..m {
            let q = p[(i + 1) % m];
            area += p[i][0] * q[1] - q[0] * p[i][1];
        }
        if (area / 2.0).abs() < opts.min_area {
            continue;
        }
        let (mut far, mut fd) = (0, 0.0);
        for i in 1..m {
            let l = hypot(p[i][0] - p[0][0], p[i][1] - p[0][1]);
            if l > fd {
                fd = l;
                far = i;
            }
        }
        let mut keep = vec![false; m];
        keep[0] = true;
        keep[far] = true;
        dp(p, 0, far, opts.eps, &mut keep);
        dp(p, far, m, opts.eps, &mut keep);
        let poly: Vec<usize> = (0..m).filter(|&i| keep[i]).collect();
        let n = poly.len();
        if n < 3 {
            continue;
        }
        let mut is_corner = vec![false; m];
        for i in 0..n {
            let b = p[poly[i]];
            let (u, v) = (unit(p[poly[(i + n - 1) % n]], b), unit(b, p[poly[(i + 1) % n]]));
            if u[0] * v[0] + u[1] * v[1] < cos_corner {
                is_corner[poly[i]] = true;
            }
        }
        let mut cuts: Vec<usize> = (0..m).filter(|&i| is_corner[i]).collect();
        let smooth = cuts.is_empty();
        if smooth {
            cuts.push(0);
        }
        d.push('M');
        push_xy(&mut d, p[cuts[0]]);
        for k in 0..cuts.len() {
            let s = cuts[k];
            let e = if k + 1 < cuts.len() { cuts[k + 1] } else { cuts[0] + m };
            run.clear();
            run.extend((s..=e).map(|i| p[i % m]));
            let last = run.len() - 1;
            if cuts.len() > 1 {
                let (a, t) = (run[0], unit(run[0], run[last]));
                if run.iter().all(|q| ((q[0] - a[0]) * t[1] - (q[1] - a[1]) * t[0]).abs() <= opts.eps * 0.75) {
                    d.push('L');
                    push_xy(&mut d, run[last]);
                    continue;
                }
            }
            let w = last.min(3);
            let (mut t1, mut t2) = (unit(run[0], run[w]), unit(run[last], run[last - w]));
            if smooth {
                t1 = unit(run[last - w], run[w]);
                t2 = [-t1[0], -t1[1]];
            }
            curves.clear();
            fit(&run, t1, t2, opts.eps * opts.eps, &mut curves);
            for c in &curves {
                d.push('C');
                push_xy(&mut d, c[1]);
                d.push(' ');
                push_xy(&mut d, c[2]);
                d.push(' ');
                push_xy(&mut d, c[3]);
            }
        }
        d.push('Z');
    }
    d
}
