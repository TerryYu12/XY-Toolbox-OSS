//! Image to grid, and what kind of picture it is.

pub struct Image<'a> {
    pub w: usize,
    pub h: usize,
    /// RGBA, 8 bits each; owned pixels are freed as soon as the grid is sampled
    pub data: std::borrow::Cow<'a, [u8]>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Source {
    Photo,
    Anime,
    Painting,
    Flat,
}

impl Source {
    pub const ALL: [(Source, &'static str); 4] =
        [(Source::Photo, "photo"), (Source::Anime, "anime"), (Source::Painting, "painting"), (Source::Flat, "flat")];
    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|s| s.0 == self).unwrap().1
    }
    pub fn parse(s: &str) -> Option<Source> {
        Self::ALL.iter().find(|p| p.1 == s).map(|p| p.0)
    }
}

impl Image<'_> {
    pub fn grid(&self, grid_max: f64) -> (usize, usize, f64) {
        let step = self.w.max(self.h) as f64 / grid_max;
        ((self.w as f64 / step).ceil() as usize, (self.h as f64 / step).ceil() as usize, step)
    }

    /// Visit every grid cell row by row with its alpha 0..1 and colour 0..255.
    pub fn sample(&self, grid_max: f64, mut cell: impl FnMut(usize, [f32; 4])) {
        let (gw, gh, step) = self.grid(grid_max);
        if step < 1.0 {
            return self.enlarge(gw, gh, step, cell);
        }
        let sub = ((step / 3.0).floor() as usize).max(1);
        let edge = |k: usize, max: usize| ((k as f64 * step).floor() as usize).min(max);
        for gy in 0..gh {
            for gx in 0..gw {
                let (mut s, mut n) = ([0f64; 4], 0.0);
                for y in (edge(gy, self.h)..edge(gy + 1, self.h)).step_by(sub) {
                    for x in (edge(gx, self.w)..edge(gx + 1, self.w)).step_by(sub) {
                        let p = &self.data[(y * self.w + x) * 4..][..4];
                        let a = p[3] as f64 / 255.0;
                        s[0] += a;
                        for j in 0..3 {
                            s[j + 1] += p[j] as f64 * a;
                        }
                        n += 1.0;
                    }
                }
                let mut o = [0f32; 4];
                if s[0] > 0.0 {
                    o = [(s[0] / n) as f32, (s[1] / s[0]) as f32, (s[2] / s[0]) as f32, (s[3] / s[0]) as f32];
                }
                cell(gy * gw + gx, o);
            }
        }
    }

    /// Bilinear, for images smaller than the grid.
    fn enlarge(&self, gw: usize, gh: usize, step: f64, mut cell: impl FnMut(usize, [f32; 4])) {
        let at = |k: usize, max: usize| ((k as f64 + 0.5) * step - 0.5).min(max as f64 - 1.0).max(0.0);
        for gy in 0..gh {
            let y = at(gy, self.h);
            let y0 = y.floor();
            for gx in 0..gw {
                let x = at(gx, self.w);
                let x0 = x.floor();
                let mut o = [0f32; 4];
                for k in 0..4 {
                    let w = (if k & 1 == 1 { x - x0 } else { 1.0 - x + x0 }) * (if k > 1 { y - y0 } else { 1.0 - y + y0 });
                    if w == 0.0 {
                        continue;
                    }
                    let p = &self.data[((y0 as usize + (k >> 1)) * self.w + x0 as usize + (k & 1)) * 4..][..4];
                    let a = p[3] as f64 / 255.0 * w;
                    o[0] = (o[0] as f64 + a) as f32;
                    for j in 0..3 {
                        o[j + 1] = (o[j + 1] as f64 + p[j] as f64 * a) as f32;
                    }
                }
                if o[0] > 0.0 {
                    for j in 1..4 {
                        o[j] = (o[j] as f64 / o[0] as f64) as f32;
                    }
                }
                cell(gy * gw + gx, o);
            }
        }
    }

    pub fn classify(&self) -> Source {
        let max = (self.w.max(self.h) as f64).min(600.0);
        let (gw, gh, _) = self.grid(max);
        let mut c = vec![[0f32; 4]; gw * gh];
        let mut l = vec![0f32; gw * gh];
        self.sample(max, |i, p| {
            c[i] = p;
            l[i] = luma(p) as f32;
        });
        let mut bins = vec![0u32; 4096];
        let (mut n, mut still, mut edges, mut calm, mut noise) = (0.0, 0.0, 0.0, 0.0, 0f64);
        for y in 1..gh.saturating_sub(1) {
            for x in 1..gw - 1 {
                let i = y * gw + x;
                if [i, i - 1, i + 1, i - gw, i + gw].iter().any(|&j| (c[j][0] as f64) < 0.98) {
                    continue;
                }
                n += 1.0;
                let v = |j: usize| l[j] as f64;
                let e = (v(i + 1) - v(i - 1)).abs().max((v(i + gw) - v(i - gw)).abs());
                still += (e < 2.0) as u8 as f64;
                edges += (e > 40.0) as u8 as f64;
                if e < 12.0 {
                    calm += 1.0;
                    noise += (4.0 * v(i) - v(i - 1) - v(i + 1) - v(i - gw) - v(i + gw)).abs();
                }
                let q = |j: usize| c[i][j] as usize >> 4;
                bins[q(1) << 8 | q(2) << 4 | q(3)] += 1;
            }
        }
        if n == 0.0 {
            return Source::Flat;
        }
        bins.sort_unstable_by(|a, b| b.cmp(a));
        let top16 = bins[..16].iter().sum::<u32>() as f64 / n;
        let (hard, grain) = (edges / n, noise / f64::max(1.0, calm));
        if still / n > 0.5 && top16 > 0.9 && hard > 0.08 {
            Source::Flat
        } else if hard < 0.075 || grain > 12.0 {
            Source::Photo
        } else if hard >= 0.12 {
            Source::Anime
        } else {
            Source::Painting
        }
    }
}

pub fn luma(p: [f32; 4]) -> f64 {
    0.299 * p[1] as f64 + 0.587 * p[2] as f64 + 0.114 * p[3] as f64
}

pub struct Grid {
    pub gw: usize,
    pub gh: usize,
    pub a: Vec<f32>,
    pub r: Vec<f32>,
    pub g: Vec<f32>,
    pub b: Vec<f32>,
    pub has_alpha: bool,
}

/// Area-averaging downsampler and optional flat-background flood-fill removal (`sampleGrid`).
pub fn sample_grid(img: &Image, grid_max: f64, matte: bool) -> Grid {
    let mut has_alpha = false;
    let mut i = 3;
    while i < img.data.len() {
        if img.data[i] < 250 {
            has_alpha = true;
            break;
        }
        i += 4 * 13;
    }
    let (gw, gh, _) = img.grid(grid_max);
    let n = gw * gh;
    let mut a = vec![0f32; n];
    let mut r = vec![0f32; n];
    let mut g = vec![0f32; n];
    let mut b = vec![0f32; n];
    img.sample(grid_max, |idx, p| {
        a[idx] = p[0];
        r[idx] = p[1];
        g[idx] = p[2];
        b[idx] = p[3];
    });
    if matte && !has_alpha {
        remove_flat_background(gw, gh, &mut a, &mut r, &mut g, &mut b);
    }
    Grid { gw, gh, a, r, g, b, has_alpha }
}

/// Detect 1-2 dominant vivid flat backdrop colours along the 4 borders.
pub fn find_vivid_backdrops(w: usize, h: usize, get_rgb: impl Fn(usize, usize) -> [f64; 3]) -> Vec<[f64; 3]> {
    if w == 0 || h == 0 {
        return Vec::new();
    }
    let step = (crate::js::round(w.max(h) as f64 / 400.0) as usize).max(1);
    let mut samples = Vec::new();
    let mut x = 0;
    while x < w {
        samples.push(get_rgb(x, 0));
        samples.push(get_rgb(x, h - 1));
        x += step;
    }
    let mut y = 0;
    while y < h {
        samples.push(get_rgb(0, y));
        samples.push(get_rgb(w - 1, y));
        y += step;
    }
    if samples.is_empty() {
        return Vec::new();
    }

    let mut key_to_idx: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut buckets: Vec<[f64; 4]> = Vec::new();
    for &[r, g, b] in &samples {
        let spread = r.max(g).max(b) - r.min(g).min(b);
        let luma = 0.299 * r + 0.587 * g + 0.114 * b;
        if spread < 65.0 || luma <= 80.0 {
            continue;
        }
        let key = ((r / 24.0) as i64) * 10000 + ((g / 24.0) as i64) * 100 + ((b / 24.0) as i64);
        if let Some(&idx) = key_to_idx.get(&key) {
            buckets[idx][0] += r;
            buckets[idx][1] += g;
            buckets[idx][2] += b;
            buckets[idx][3] += 1.0;
        } else {
            key_to_idx.insert(key, buckets.len());
            buckets.push([r, g, b, 1.0]);
        }
    }

    buckets.sort_by(|a, b| b[3].total_cmp(&a[3]));
    let mut centers: Vec<[f64; 3]> = Vec::new();
    for &[sr, sg, sb, n] in &buckets {
        let c = [sr / n, sg / n, sb / n];
        let matched = centers
            .iter()
            .any(|q| (c[0] - q[0]).abs() + (c[1] - q[1]).abs() + (c[2] - q[2]).abs() < 72.0);
        if !matched && centers.len() < 2 {
            centers.push(c);
        }
    }
    if centers.is_empty() {
        return Vec::new();
    }

    let mut hit = 0usize;
    for &[r, g, b] in &samples {
        if centers
            .iter()
            .any(|q| (r - q[0]).abs() + (g - q[1]).abs() + (b - q[2]).abs() < 60.0)
        {
            hit += 1;
        }
    }
    if hit as f64 / samples.len() as f64 >= 0.36 {
        centers
    } else {
        Vec::new()
    }
}

/// Flood-fill from all 4 borders removing pixels close in colour to the 4 corners (or vivid split backdrops).
pub fn remove_flat_background(gw: usize, gh: usize, a: &mut [f32], r: &[f32], g: &[f32], b: &[f32]) {
    if gw == 0 || gh == 0 {
        return;
    }
    let vivid = find_vivid_backdrops(gw, gh, |x, y| {
        let i = y * gw + x;
        [r[i] as f64, g[i] as f64, b[i] as f64]
    });
    let (br, bgc, bb) = if vivid.is_empty() {
        let corners = [0, gw - 1, (gh - 1) * gw, gh * gw - 1];
        let sr: f64 = corners.iter().map(|&c| r[c] as f64).sum::<f64>() / 4.0;
        let sg: f64 = corners.iter().map(|&c| g[c] as f64).sum::<f64>() / 4.0;
        let sb: f64 = corners.iter().map(|&c| b[c] as f64).sum::<f64>() / 4.0;
        (sr, sg, sb)
    } else {
        (0.0, 0.0, 0.0)
    };
    let near = |c: usize| -> bool {
        let (cr, cg, cb) = (r[c] as f64, g[c] as f64, b[c] as f64);
        if !vivid.is_empty() {
            vivid
                .iter()
                .any(|&[vr, vg, vb]| (cr - vr).abs() + (cg - vg).abs() + (cb - vb).abs() < 64.0)
        } else {
            (cr - br).abs() + (cg - bgc).abs() + (cb - bb).abs() < 42.0
        }
    };

    let n = gw * gh;
    let mut seen = vec![0u8; n];
    let mut stack = Vec::with_capacity(gw * 2 + gh * 2);
    for x in 0..gw {
        stack.push(x);
        stack.push((gh - 1) * gw + x);
    }
    for y in 0..gh {
        stack.push(y * gw);
        stack.push(y * gw + gw - 1);
    }
    while let Some(c) = stack.pop() {
        if seen[c] != 0 || !near(c) {
            continue;
        }
        seen[c] = 1;
        a[c] = 0.0;
        let x = c % gw;
        let y = c / gw;
        if x > 0 {
            stack.push(c - 1);
        }
        if x + 1 < gw {
            stack.push(c + 1);
        }
        if y > 0 {
            stack.push(c - gw);
        }
        if y + 1 < gh {
            stack.push(c + gw);
        }
    }

    if !vivid.is_empty() {
        let min_sky = n as f64 * 0.012;
        let mut comp = Vec::new();
        for s in 0..n {
            if seen[s] != 0 || a[s] == 0.0 || !near(s) {
                continue;
            }
            comp.clear();
            comp.push(s);
            seen[s] = 1;
            let mut p = 0;
            while p < comp.len() {
                let c = comp[p];
                p += 1;
                let x = c % gw;
                let y = c / gw;
                let mut push = |k: usize| {
                    if seen[k] == 0 && a[k] > 0.0 && near(k) {
                        seen[k] = 1;
                        comp.push(k);
                    }
                };
                if x > 0 {
                    push(c - 1);
                }
                if x + 1 < gw {
                    push(c + 1);
                }
                if y > 0 {
                    push(c - gw);
                }
                if y + 1 < gh {
                    push(c + gw);
                }
            }
            if (comp.len() as f64) >= min_sky {
                for &idx in &comp {
                    a[idx] = 0.0;
                }
            }
        }
    }
}
