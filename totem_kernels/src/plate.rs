//! Unified image-to-SVG generation, cut-paper shards, and typographic ink (`src/core/{plate,index,defaults,rng}.js`).

use crate::{
    chamfer,
    contour::{field_to_path, FieldPathOpts},
    dilate, drop_small, erode,
    font::{has_non_ascii, layout_bodoni_default},
    footer::{build_poster_footer, build_signature},
    gaussian_blur,
    js::{fmt_f1, hypot, round},
    kuwahara, masked_blur,
    palette::{hex_to_hsl, hsl_to_hex, ink_from, palette},
    photo::{is_scene, photo_ink, photo_tones, prepare_photo, quantile, Prepared},
    sample::{sample_grid, Image, Source},
    smooth_along_flow, style, trace,
    typo::{build_text_path_spine, extract_zone_ribbons, warp_ribbon_to_path, Ribbon},
};

#[inline(always)]
fn rad(d: f64) -> f64 {
    d * std::f64::consts::PI / 180.0
}

/// Deterministic mulberry32 PRNG matching `src/core/rng.js`.
pub struct Rng(u32);

impl Rng {
    pub fn new(seed: u32) -> Self {
        Self(if seed == 0 { 1 } else { seed })
    }
    pub fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x6d2b79f5);
        let mut t = self.0;
        t = (t ^ (t >> 15)).wrapping_mul(t | 1);
        t ^= t.wrapping_add((t ^ (t >> 7)).wrapping_mul(t | 61));
        ((t ^ (t >> 14)) as f64) / 4294967296.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Original,
    Anime,
    Manhwa,
    Shards,
    Words,
}

impl Style {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "original" => Some(Self::Original),
            "anime" => Some(Self::Anime),
            "manhwa" => Some(Self::Manhwa),
            "shards" => Some(Self::Shards),
            "words" => Some(Self::Words),
            _ => None,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Anime => "anime",
            Self::Manhwa => "manhwa",
            Self::Shards => "shards",
            Self::Words => "words",
        }
    }
}

#[derive(Clone, Debug)]
pub struct PlateOptions {
    pub style: Style,
    pub source: Option<Source>,
    pub scene: bool,
    pub width: usize,
    pub height: usize,
    pub bg: String,
    pub primary: Option<String>,
    pub dark_color: Option<String>,
    pub title: String,
    pub subtitle: String,
    pub typo_text: String,
    pub plate_grid: usize,
    pub seed: u32,
    pub crop: f64,
    pub fit: f64,
    pub tilt: f64,
    pub axis: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub head_x: Option<f64>,
    pub head_y: Option<f64>,
    pub roi_r: f64,
    pub ink_amount: f64,
    pub word_count: usize,
    pub typo_density: f64,
    pub typo_min_ribbon: f64,
    pub slashes: f64,
    pub symbols: f64,
    pub dark: f64,
    pub light: f64,
    pub slash_angle: f64,
}

impl Default for PlateOptions {
    fn default() -> Self {
        Self {
            style: Style::Shards,
            source: None,
            scene: false,
            width: 1080,
            height: 1920,
            bg: "#fdfcf8".into(),
            primary: None,
            dark_color: None,
            title: String::new(),
            subtitle: String::new(),
            typo_text: String::new(),
            plate_grid: 1400,
            seed: 7,
            crop: 1.0,
            fit: 0.74,
            tilt: 0.0,
            axis: -58.0,
            offset_x: 0.0,
            offset_y: 0.0,
            head_x: None,
            head_y: None,
            roi_r: 0.16,
            ink_amount: 0.42,
            word_count: 24,
            typo_density: 0.62,
            typo_min_ribbon: 16.0,
            slashes: 3.0,
            symbols: 9.0,
            dark: 0.2,
            light: 0.2,
            slash_angle: -40.0,
        }
    }
}

pub struct PlateOutput {
    pub svg: String,
    pub palette: Vec<String>,
    pub primary: String,
    pub dark: String,
    pub grid: [usize; 2],
}

#[derive(Clone, Debug)]
pub struct GenerateOptions {
    pub style: Style,
    pub inks: Option<usize>,
    pub detail: Option<f64>,
    pub plate: PlateOptions,
}

impl Default for GenerateOptions {
    fn default() -> Self {
        Self {
            style: Style::Original,
            inks: None,
            detail: None,
            plate: PlateOptions::default(),
        }
    }
}

pub struct GenerateOutput {
    pub svg: String,
    pub palette: Vec<String>,
    pub primary: Option<String>,
    pub dark: Option<String>,
    pub grid: [usize; 2],
}

pub fn wants_toon(img: &Image, style: Style, source_override: Option<Source>) -> bool {
    matches!(style, Style::Anime | Style::Shards | Style::Words)
        && source_override.unwrap_or_else(|| img.classify()) == Source::Photo
}

pub fn generate(img: &Image, opts: &GenerateOptions, drawn: Option<&Image>) -> GenerateOutput {
    let is_photo = opts.plate.source.unwrap_or_else(|| img.classify()) == Source::Photo;
    let src = drawn.unwrap_or(img);
    if matches!(opts.style, Style::Shards | Style::Words) {
        let mut plate_opts = opts.plate.clone();
        plate_opts.style = opts.style;
        if drawn.is_some() {
            plate_opts.source = Some(Source::Anime);
            plate_opts.scene = true;
        } else {
            plate_opts.source = Some(if is_photo { Source::Photo } else { Source::Anime });
        }
        let res = generate_plate(src, &plate_opts);
        return GenerateOutput {
            svg: res.svg,
            palette: res.palette,
            primary: Some(res.primary),
            dark: Some(res.dark),
            grid: res.grid,
        };
    }

    let (def_inks, def_detail) = if opts.style == Style::Original { (32, 0.6) } else { (20, 0.2) };
    let drawn_flag = drawn.is_none() && !is_photo;
    let owned_pic;
    let pic = match opts.style {
        Style::Original => src,
        Style::Anime => {
            owned_pic = style::anime(src, drawn_flag);
            &owned_pic
        }
        Style::Manhwa => {
            owned_pic = style::manhwa(src, drawn_flag);
            &owned_pic
        }
        Style::Shards | Style::Words => unreachable!(),
    };
    let d = trace::trace(
        pic,
        &trace::Options {
            inks: opts.inks.unwrap_or(def_inks),
            detail: opts.detail.unwrap_or(def_detail),
        },
    );
    GenerateOutput {
        svg: d.svg,
        palette: d.inks,
        primary: None,
        dark: None,
        grid: [pic.w, pic.h],
    }
}

fn prepare(img: &Image, o: &PlateOptions) -> Prepared {
    let is_photo_src = o.source == Some(Source::Photo);
    if is_photo_src || o.scene || is_scene(img) {
        return prepare_photo(
            sample_grid(img, o.plate_grid as f64, false),
            o.crop,
            o.head_x,
            o.head_y,
            is_photo_src,
        );
    }
    let g = sample_grid(img, o.plate_grid as f64, true);
    let (gw, gh) = (g.gw, g.gh);
    let n = gw * gh;
    let mut inside: Vec<u8> = g.a.iter().map(|&a| (a as f64 > 0.5) as u8).collect();
    let min_in = round(n as f64 * 0.00015);
    drop_small(gw, &mut inside, min_in, 1, None, min_in);

    let bounds = |mask: &[u8]| -> [usize; 4] {
        let (mut x0, mut y0, mut x1, mut y1) = (gw, gh, 0usize, 0usize);
        for y in 0..gh {
            for x in 0..gw {
                if mask[y * gw + x] == 0 {
                    continue;
                }
                if x < x0 { x0 = x; }
                if x >= x1 { x1 = x + 1; }
                if y < y0 { y0 = y; }
                y1 = y + 1;
            }
        }
        if x1 > 0 { [x0, y0, x1, y1] } else { [0, 0, gw, gh] }
    };
    let full = bounds(&inside);
    let whole = inside.clone();
    let full_h = (full[3] - full[1]) as f64;
    let head = [
        full[0] as f64 + o.head_x.unwrap_or(0.5) * (full[2] - full[0]) as f64,
        full[1] as f64 + o.head_y.unwrap_or(0.1) * full_h,
    ];
    if o.crop < 1.0 {
        let lim = full[1] as f64 + o.crop.clamp(0.2, 1.0) * full_h;
        let tooth = full_h * 0.075;
        for x in 0..gw {
            let k = (x as f64 - full[0] as f64) / tooth;
            let cut = round(lim - tooth * (0.9 * (k % 1.0) + 0.5 * ((k * 0.37 + 0.4) % 1.0))) as isize;
            for y in cut.max(0) as usize..gh {
                inside[y * gw + x] = 0;
            }
        }
    }
    let box_rect = bounds(&inside);
    let size = (box_rect[2] - box_rect[0]).max(box_rect[3] - box_rect[1]) as f64;

    let mut l = vec![1.0f32; n];
    let mut hist = [0f64; 256];
    let mut count = 0usize;
    for i in 0..n {
        if inside[i] == 0 {
            continue;
        }
        let val = (0.299 * g.r[i] as f64 + 0.587 * g.g[i] as f64 + 0.114 * g.b[i] as f64) / 255.0;
        l[i] = val as f32;
        hist[(round(val * 255.0) as usize).min(255)] += 1.0;
        count += 1;
    }
    let mut rank = [0f64; 256];
    let mut acc = 0.0;
    for i in 0..256 {
        rank[i] = (acc + hist[i] / 2.0) / count.max(1) as f64;
        acc += hist[i];
    }
    let mut tone = vec![1.0f32; n];
    for i in 0..n {
        if inside[i] != 0 {
            let idx = (round(l[i] as f64 * 255.0) as usize).min(255);
            tone[i] = (0.4 * l[i] as f64 + 0.6 * rank[idx]) as f32;
        }
    }
    let head_r = o.roi_r * full_h * 0.62;
    let mut roi = vec![0f32; n];
    for i in 0..n {
        if hypot((i % gw) as f64 - head[0], (i / gw) as f64 - head[1]) < head_r {
            roi[i] = 1.0;
        }
    }

    Prepared {
        gw,
        gh,
        a: g.a,
        r: g.r,
        g: g.g,
        b: g.b,
        has_alpha: g.has_alpha,
        l,
        tone,
        inside,
        whole,
        roi,
        box_rect,
        size,
        head,
        head_r,
        bleed: false,
        fine: 1.0,
        skin: None,
        keep: None,
    }
}

fn wide_blur(gw: usize, gh: usize, v: &[f32], sigma: f64) -> Vec<f32> {
    let mut out = v.to_vec();
    if sigma < 3.0 {
        gaussian_blur(gw, gh, &mut out, sigma);
        return out;
    }
    let all = vec![1u8; v.len()];
    let rad3 = (round(((4.0 * sigma * sigma + 1.0).sqrt() - 1.0) / 2.0) as usize).max(1);
    for _ in 0..3 {
        masked_blur(gw, gh, &mut out, Some(&all), rad3);
    }
    out
}

struct Flow {
    tx: Vec<f32>,
    ty: Vec<f32>,
}

fn tangent_field(gw: usize, gh: usize, v: &[f32], sigma: f64, axis: f64) -> Flow {
    let n = gw * gh;
    let (mut xx, mut xy, mut yy) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
    for y in 1..gh.saturating_sub(1) {
        for x in 1..gw.saturating_sub(1) {
            let c = y * gw + x;
            let gx = v[c - gw + 1] as f64 + 2.0 * v[c + 1] as f64 + v[c + gw + 1] as f64
                - v[c - gw - 1] as f64 - 2.0 * v[c - 1] as f64 - v[c + gw - 1] as f64;
            let gy = v[c + gw - 1] as f64 + 2.0 * v[c + gw] as f64 + v[c + gw + 1] as f64
                - v[c - gw - 1] as f64 - 2.0 * v[c - gw] as f64 - v[c - gw + 1] as f64;
            xx[c] = (gx * gx) as f32;
            xy[c] = (gx * gy) as f32;
            yy[c] = (gy * gy) as f32;
        }
    }
    let a = wide_blur(gw, gh, &xx, sigma);
    let b = wide_blur(gw, gh, &xy, sigma);
    let d = wide_blur(gw, gh, &yy, sigma);
    let (mut tx, mut ty) = (vec![0f32; n], vec![0f32; n]);
    for i in 0..n {
        let flat = (a[i] as f64 + d[i] as f64) < 1e-5;
        let th = if flat {
            rad(axis)
        } else {
            0.5 * (2.0 * b[i] as f64).atan2(a[i] as f64 - d[i] as f64) + std::f64::consts::PI / 2.0
        };
        tx[i] = th.cos() as f32;
        ty[i] = th.sin() as f32;
    }
    Flow { tx, ty }
}

fn flow_smooth(gw: usize, gh: usize, v: &[f32], flow: &Flow, inside: &[u8], steps: usize) -> Vec<f32> {
    let mut out = vec![0f32; v.len()];
    smooth_along_flow(gw, gh, v, &flow.tx, &flow.ty, inside, steps, &mut out);
    out
}

fn ink_field(p: &Prepared, flow: &Flow, amount: f64) -> Vec<f32> {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let s = size * 0.00085;
    let mut g1 = p.tone.clone();
    gaussian_blur(gw, gh, &mut g1, s);
    let mut g2 = p.tone.clone();
    gaussian_blur(gw, gh, &mut g2, s * 1.6);
    let sharp: Vec<f32> = g1.iter().zip(&g2).map(|(&a, &b)| (a as f64 + 9.0 * (a as f64 - b as f64)) as f32).collect();
    let mut s_flow = flow_smooth(gw, gh, &sharp, flow, &p.inside, (round(size * 0.0045) as usize).max(3));

    let mut h1 = p.l.clone();
    gaussian_blur(gw, gh, &mut h1, s * 0.75);
    let mut h2 = p.l.clone();
    gaussian_blur(gw, gh, &mut h2, s * 2.6);
    for i in 0..s_flow.len() {
        if p.inside[i] == 0 {
            continue;
        }
        let k = ((1.05 - hypot((i % gw) as f64 - p.head[0], (i / gw) as f64 - p.head[1]) / p.head_r) / 0.3).clamp(0.0, 1.0);
        if k != 0.0 {
            let face_v = 0.45 * h1[i] as f64 + 0.55 * p.tone[i] as f64 + 5.0 * (h1[i] as f64 - h2[i] as f64);
            s_flow[i] = (s_flow[i] as f64 * (1.0 - k) + face_v * k) as f32;
        }
    }
    let eps = quantile(&s_flow, &p.inside, amount.clamp(0.05, 0.8));
    s_flow
        .iter()
        .enumerate()
        .map(|(i, &v)| if p.inside[i] != 0 { (0.5 + (eps - v as f64) * 5.0).clamp(0.0, 1.0) as f32 } else { 0.0 })
        .collect()
}

fn rim_field(p: &Prepared, swell: f64, base: f64) -> Vec<u8> {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let mut d = vec![0f32; gw * gh];
    chamfer(gw, gh, &p.whole, false, &mut d);
    let sh = (round(size * swell) as usize).max(1);
    let mut out = vec![0u8; p.inside.len()];
    for y in 0..gh {
        for x in 0..gw {
            let c = y * gw + x;
            if p.inside[c] == 0 {
                continue;
            }
            let lit = x + sh < gw && y + sh < gh && p.whole[c + sh * gw + sh] != 0;
            if (d[c] as f64) <= size * base + if lit { 0.0 } else { sh as f64 } {
                out[c] = 1;
            }
        }
    }
    out
}

fn relax(rb: &Ribbon, s: usize, e: usize) -> Ribbon {
    let n = e - s + 1;
    let w = (round(n as f64 / 6.0) as usize).max(1);
    let smooth = |v: Vec<f64>| -> Vec<f64> {
        let mut cur = v;
        for _ in 0..2 {
            let src = cur;
            cur = (0..n)
                .map(|i| {
                    let h = w.min(i).min(n - 1 - i);
                    let q: f64 = src[i - h..=i + h].iter().sum();
                    q / (2 * h + 1) as f64
                })
                .collect();
        }
        cur
    };
    let fit = |raw: &[f64]| -> Vec<f64> {
        let sm = smooth(raw.to_vec());
        let mut k = 1.0f64;
        for (&v, &r) in sm.iter().zip(raw) {
            let denom = if v != 0.0 { v } else { 1.0 };
            k = k.min(r / denom);
        }
        let scale = k.max(0.7);
        sm.into_iter().map(|v| v * scale).collect()
    };
    let xs = smooth(rb.pts[s..=e].iter().map(|q| q[0]).collect());
    let ys = smooth(rb.pts[s..=e].iter().map(|q| q[1]).collect());
    let pts: Vec<[f64; 2]> = xs.iter().zip(&ys).map(|(&x, &y)| [x, y]).collect();
    let mut arc = Vec::with_capacity(n);
    arc.push(0.0);
    for i in 1..n {
        arc.push(arc[i - 1] + hypot(xs[i] - xs[i - 1], ys[i] - ys[i - 1]));
    }
    let norms: Vec<[f64; 2]> = (0..n)
        .map(|i| {
            let a = pts[i.saturating_sub(1)];
            let b = pts[(i + 1).min(n - 1)];
            let mut l = hypot(b[0] - a[0], b[1] - a[1]);
            if l == 0.0 { l = 1.0; }
            [-(b[1] - a[1]) / l, (b[0] - a[0]) / l]
        })
        .collect();
    let w_top = fit(&rb.w_top[s..=e]);
    let w_bot = fit(&rb.w_bot[s..=e]);
    let total_len = arc[n - 1];
    let avg_height = w_top.iter().zip(&w_bot).map(|(&t, &b)| t + b).sum::<f64>() / n as f64;
    Ribbon { pts, w_top, w_bot, arc, norms, total_len, avg_height, p25_h: avg_height }
}

fn is_legible(rb: &Ribbon, avg: f64) -> bool {
    let mut turn = 0.0;
    let mut jitter = 0.0;
    for i in 1..rb.pts.len() {
        let (a, b) = (rb.norms[i - 1], rb.norms[i]);
        turn += (a[0] * b[1] - a[1] * b[0]).atan2(a[0] * b[0] + a[1] * b[1]).abs();
        jitter += (rb.w_top[i] - rb.w_top[i - 1]).abs() + (rb.w_bot[i] - rb.w_bot[i - 1]).abs();
    }
    turn < 1.15 && jitter < avg * 1.5
}

struct WordPiece {
    ribbon: Ribbon,
    word: String,
    dark: bool,
}

fn word_aspect(word: &str) -> f64 {
    if has_non_ascii(word) {
        word.chars().count() as f64
    } else {
        layout_bodoni_default(word).width
    }
}

fn ribbons_to_words(ribbons: &[Ribbon], words: &[&str], min_h: f64, start_at: usize) -> Vec<WordPiece> {
    let mut out = Vec::new();
    for rb in ribbons {
        let h: Vec<f64> = rb.w_top.iter().zip(&rb.w_bot).map(|(&t, &b)| t + b).collect();
        let peak = h.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let (mut a, mut b) = (0usize, h.len() - 1);
        while a < b && h[a] < peak * 0.5 { a += 1; }
        while b > a && h[b] < peak * 0.5 { b -= 1; }
        let mut s = a;
        while b >= s + 4 {
            let word = words[(start_at + out.len()) % words.len()];
            let wide = word_aspect(word);
            let mut e = s;
            let mut area = 0.0;
            while e < b && (rb.arc[e] - rb.arc[s]) < (wide * 1.1 * if area != 0.0 { area } else { h[s] }) / (e - s).max(1) as f64 {
                e += 1;
                area += h[e];
            }
            let len_at = rb.arc[e] - rb.arc[s];
            if rb.arc[b] - rb.arc[e] < len_at * 0.55 {
                e = b;
            }
            if e - s < 4 {
                break;
            }
            let piece = relax(rb, s, e);
            let len = piece.arc[e - s];
            let avg = piece.avg_height;
            let ratio = len / (wide * avg);
            if avg < min_h || ratio < 0.6 || ratio > 1.75 || !is_legible(&piece, avg) {
                s += (round((e - s) as f64 / 3.0) as usize).max(2);
                continue;
            }
            out.push(WordPiece { ribbon: piece, word: word.into(), dark: false });
            let gap = rb.arc[e] + avg * 0.22;
            s = e + 1;
            while s < b && rb.arc[s] < gap { s += 1; }
        }
    }
    out
}

fn fit_words(mask: &[u8], flow: &Flow, gw: usize, gh: usize, size: f64, words: &[&str], min_h: f64, max_h: f64, limit: usize) -> Vec<WordPiece> {
    let mut out = Vec::new();
    let mut free = mask.to_vec();
    let step = (round(size / 130.0) as usize).max(4);
    let mut dist = vec![0f32; gw * gh];

    while out.len() < limit {
        let word = words[out.len() % words.len()];
        let aspect = word_aspect(word);
        chamfer(gw, gh, &free, false, &mut dist);

        struct Best { x: usize, y: usize, c: f64, s: f64, h: f64, score: f64 }
        let mut best: Option<Best> = None;

        let has = |free: &[u8], x: f64, y: f64| -> bool {
            let rx = round(x) as isize;
            let ry = round(y) as isize;
            rx >= 0 && ry >= 0 && rx < gw as isize && ry < gh as isize && free[ry as usize * gw + rx as usize] == 1
        };
        let coverage = |free: &[u8], cx: f64, cy: f64, c: f64, s: f64, w: f64, h: f64| -> f64 {
            let mut ok = 0usize;
            for i in 0..21 {
                for j in 0..7 {
                    let a = (i as f64 / 20.0 - 0.5) * w;
                    let b = (j as f64 / 6.0 - 0.5) * h;
                    if has(free, cx + a * c - b * s, cy + a * s + b * c) {
                        ok += 1;
                    }
                }
            }
            ok as f64 / 147.0
        };

        for y in (step..gh).step_by(step) {
            for x in (step..gw).step_by(step) {
                let i = y * gw + x;
                if (dist[i] as f64) < min_h * 0.4 {
                    continue;
                }
                for deg in (-75..=75).step_by(15) {
                    let r_ang = rad(deg as f64);
                    let (c, s) = (r_ang.cos(), r_ang.sin());
                    let along = (flow.tx[i] as f64 * c + flow.ty[i] as f64 * s).abs();
                    let gain = 0.55 + 0.45 * along;
                    let mut h = min_h.max(best.as_ref().map_or(0.0, |b| b.score / gain));
                    if h > max_h || coverage(&free, x as f64, y as f64, c, s, h * aspect * 0.92, h) < 0.93 {
                        continue;
                    }
                    while h * 1.08 <= max_h && coverage(&free, x as f64, y as f64, c, s, h * 1.08 * aspect * 0.92, h * 1.08) >= 0.93 {
                        h *= 1.08;
                    }
                    let sc = h * gain;
                    if best.as_ref().is_none_or(|b| sc > b.score) {
                        best = Some(Best { x, y, c, s, h, score: sc });
                    }
                }
            }
        }
        let Some(Best { x, y, c, s, h, .. }) = best else { break };
        let w = h * aspect * 0.92;
        let n = 33usize;
        let (mut pts, mut norms, mut arc, mut top, mut bot) = (Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n), Vec::with_capacity(n));
        for i in 0..n {
            let a = (i as f64 / (n - 1) as f64 - 0.5) * w;
            let px = x as f64 + a * c;
            let py = y as f64 + a * s;
            let reach = |sg: f64| -> f64 {
                let mut d = h * 0.38;
                while d < h * 0.82 && has(&free, px - s * d * sg, py + c * d * sg) {
                    d += 1.0;
                }
                d
            };
            pts.push([px, py]);
            norms.push([-s, c]);
            arc.push((i as f64 / (n - 1) as f64) * w);
            top.push(reach(-1.0));
            bot.push(reach(1.0));
        }
        let rb = relax(&Ribbon { pts, w_top: top, w_bot: bot, arc, norms, total_len: w, avg_height: h, p25_h: h }, 0, n - 1);
        stamp_ribbon_u8(&mut free, 0, &rb, gw, gh, size * 0.006);
        out.push(WordPiece { ribbon: rb, word: word.into(), dark: false });
    }
    out
}

fn pour_shadow(field: &mut [f32], w: &Ribbon, tone: &[f32], inside: &[u8], gw: usize, gh: usize, size: f64, rng: &mut Rng) {
    let n = w.pts.len();
    let side_tone = |sg: f64, env: &[f64]| -> f64 {
        let (mut q, mut k) = (0.0, 0usize);
        for i in 0..n {
            let d = env[i] + size * 0.008;
            let gx = round(w.pts[i][0] + w.norms[i][0] * d * sg) as isize;
            let gy = round(w.pts[i][1] + w.norms[i][1] * d * sg) as isize;
            if gx < 0 || gy < 0 || gx >= gw as isize || gy >= gh as isize || inside[gy as usize * gw + gx as usize] == 0 {
                continue;
            }
            q += tone[gy as usize * gw + gx as usize] as f64;
            k += 1;
        }
        if (k as f64) > (n as f64) * 0.3 { q / k as f64 } else { 2.0 }
    };
    let top = side_tone(-1.0, &w.w_top);
    let bot = side_tone(1.0, &w.w_bot);
    if top.min(bot) > 1.0 {
        return;
    }
    let sg = if bot <= top { 1.0 } else { -1.0 };
    let env = if sg > 0.0 { &w.w_bot } else { &w.w_top };
    let depth = w.avg_height * 0.17;
    let lean = 0.7 + 0.8 * rng.next_f64();
    for i in 0..n - 1 {
        for k in 0..14 {
            let t = k as f64 / 14.0;
            let u = (i as f64 + t) / (n - 1) as f64;
            let mix = |a: f64, b: f64| a + (b - a) * t;
            let x = mix(w.pts[i][0], w.pts[i + 1][0]);
            let y = mix(w.pts[i][1], w.pts[i + 1][1]);
            let nx = mix(w.norms[i][0], w.norms[i + 1][0]) * sg;
            let ny = mix(w.norms[i][1], w.norms[i + 1][1]) * sg;
            let from = mix(env[i], env[i + 1]);
            let reach = depth * (std::f64::consts::PI * u.clamp(0.0, 1.0).powf(lean)).sin();
            let mut d = -w.avg_height * 0.02;
            while d < reach {
                let gx = round(x + nx * (from + d)) as isize;
                let gy = round(y + ny * (from + d)) as isize;
                if gx < 0 || gy < 0 || gx + 1 >= gw as isize || gy >= gh as isize || inside[gy as usize * gw + gx as usize] == 0 {
                    break;
                }
                let idx = gy as usize * gw + gx as usize;
                field[idx] = 1.0;
                field[idx + 1] = 1.0;
                d += 0.5;
            }
        }
    }
}

fn stamp_ribbon_u8(field: &mut [u8], value: u8, rb: &Ribbon, gw: usize, gh: usize, pad: f64) {
    for i in 0..rb.pts.len() - 1 {
        let steps = (1.6 * hypot(rb.pts[i + 1][0] - rb.pts[i][0], rb.pts[i + 1][1] - rb.pts[i][1])).ceil() as usize + 1;
        for k in 0..steps {
            let t = k as f64 / steps as f64;
            let mix = |a: f64, b: f64| a + (b - a) * t;
            let x = mix(rb.pts[i][0], rb.pts[i + 1][0]);
            let y = mix(rb.pts[i][1], rb.pts[i + 1][1]);
            let nx = mix(rb.norms[i][0], rb.norms[i + 1][0]);
            let ny = mix(rb.norms[i][1], rb.norms[i + 1][1]);
            let lo = -mix(rb.w_top[i], rb.w_top[i + 1]) - pad;
            let hi = mix(rb.w_bot[i], rb.w_bot[i + 1]) + pad;
            let mut d = lo;
            while d <= hi {
                let xi = round(x + nx * d) as isize;
                let yi = round(y + ny * d) as isize;
                for (ax, ay) in [(0, 0), (1, 0), (0, 1)] {
                    let gx = xi + ax;
                    let gy = yi + ay;
                    if gx >= 0 && gy >= 0 && gx < gw as isize && gy < gh as isize {
                        field[gy as usize * gw + gx as usize] = value;
                    }
                }
                d += 0.5;
            }
        }
    }
}

fn stamp_ribbon_f32(field: &mut [f32], value: f32, rb: &Ribbon, gw: usize, gh: usize, pad: f64) {
    for i in 0..rb.pts.len() - 1 {
        let steps = (1.6 * hypot(rb.pts[i + 1][0] - rb.pts[i][0], rb.pts[i + 1][1] - rb.pts[i][1])).ceil() as usize + 1;
        for k in 0..steps {
            let t = k as f64 / steps as f64;
            let mix = |a: f64, b: f64| a + (b - a) * t;
            let x = mix(rb.pts[i][0], rb.pts[i + 1][0]);
            let y = mix(rb.pts[i][1], rb.pts[i + 1][1]);
            let nx = mix(rb.norms[i][0], rb.norms[i + 1][0]);
            let ny = mix(rb.norms[i][1], rb.norms[i + 1][1]);
            let lo = -mix(rb.w_top[i], rb.w_top[i + 1]) - pad;
            let hi = mix(rb.w_bot[i], rb.w_bot[i + 1]) + pad;
            let mut d = lo;
            while d <= hi {
                let xi = round(x + nx * d) as isize;
                let yi = round(y + ny * d) as isize;
                for (ax, ay) in [(0, 0), (1, 0), (0, 1)] {
                    let gx = xi + ax;
                    let gy = yi + ay;
                    if gx >= 0 && gy >= 0 && gx < gw as isize && gy < gh as isize {
                        field[gy as usize * gw + gx as usize] = value;
                    }
                }
                d += 0.5;
            }
        }
    }
}

fn wires(p: &Prepared) -> Vec<u8> {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let r = (round(size * 0.004) as f64).max(2.0);
    let body = dilate(gw, gh, &erode(gw, gh, &p.inside, r), r);
    let mut out: Vec<u8> = p.inside.iter().zip(&body).map(|(&i, &b)| (i != 0 && b == 0) as u8).collect();
    let thr = round(size * size * 0.00004) * 3.0;
    drop_small(gw, &mut out, thr, 1, None, thr);
    out
}

fn commit_words(
    found: Vec<WordPiece>,
    dark: Option<bool>,
    p: &Prepared,
    wide_mean: &[f32],
    field: &mut [f32],
    free: &mut [u8],
    placed: &mut Vec<WordPiece>,
    rng: &mut Rng,
) {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    for mut piece in found {
        let under = piece
            .ribbon
            .pts
            .iter()
            .map(|&[x, y]| {
                let rx = round(x) as isize;
                let ry = round(y) as isize;
                if rx >= 0 && ry >= 0 && rx < gw as isize && ry < gh as isize {
                    wide_mean[ry as usize * gw + rx as usize] as f64
                } else {
                    0.0
                }
            })
            .sum::<f64>()
            / piece.ribbon.pts.len() as f64;
        piece.dark = dark.unwrap_or(under > 0.42);
        stamp_ribbon_f32(field, if piece.dark { 1.0 } else { 0.0 }, &piece.ribbon, gw, gh, 0.0);
        stamp_ribbon_u8(free, 0, &piece.ribbon, gw, gh, size * 0.004);
        if !piece.dark {
            pour_shadow(field, &piece.ribbon, &p.tone, &p.inside, gw, gh, size, rng);
        }
        placed.push(piece);
    }
}

fn build_words(
    p: &Prepared,
    o: &PlateOptions,
    rng: &mut Rng,
    to_out: &impl Fn(f64, f64) -> [f64; 2],
    scale: f64,
    primary: &str,
    bg: &str,
) -> (Vec<String>, String) {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let mut g_tone = p.tone.clone();
    gaussian_blur(gw, gh, &mut g_tone, 1.0);
    let line_flow = tangent_field(gw, gh, &g_tone, size * 0.003, o.axis);

    let mut field = if p.skin.is_some() {
        photo_ink(p, |v, n| flow_smooth(gw, gh, v, &line_flow, &p.inside, n), o.ink_amount)
    } else {
        ink_field(p, &line_flow, o.ink_amount)
    };

    let speck = round(size * size * 0.00004);
    let mut ink: Vec<u8> = field.iter().map(|&v| (v as f64 > 0.5) as u8).collect();
    drop_small(gw, &mut ink, speck, 1, None, speck);
    drop_small(gw, &mut ink, speck * 3.0, 0, None, speck * 3.0);

    let n = ink.len();
    let mut free = vec![0u8; n];
    let edge = o.width as f64 * 0.012;
    for i in 0..n {
        let x = i % gw;
        let y = i / gw;
        let blocked = match &p.keep {
            Some(keep) => keep[i] != 0,
            None => hypot(x as f64 - p.head[0], y as f64 - p.head[1]) < p.head_r,
        };
        if p.inside[i] == 0 || blocked {
            continue;
        }
        let [ox, oy] = to_out(x as f64, y as f64);
        if ox > edge && ox < o.width as f64 - edge && oy > edge && oy < o.height as f64 - edge {
            free[i] = 1;
        }
    }

    let flow_src = wide_blur(gw, gh, &p.tone, size * 0.004);
    let flow = tangent_field(gw, gh, &flow_src, size * 0.016, o.axis);
    let text_src = if !o.typo_text.trim().is_empty() {
        o.typo_text.trim()
    } else if !o.title.trim().is_empty() {
        o.title.trim()
    } else {
        "TOTEM"
    };
    let words: Vec<&str> = text_src.split_whitespace().collect();
    let mut placed: Vec<WordPiece> = Vec::new();
    let mut wide_mean: Vec<f32> = ink.iter().map(|&v| v as f32).collect();
    masked_blur(gw, gh, &mut wide_mean, Some(&p.inside), round(size * 0.022) as usize);

    let (blur_k, most, gap, least) = if p.skin.is_some() {
        (0.006, 0.94, 0.003, 0.024)
    } else {
        (0.003, 0.8, 0.0022, 0.042)
    };
    let mut grad = vec![0f32; n];
    for ch in [&p.r, &p.g, &p.b] {
        let masked_ch: Vec<f32> = ch.iter().enumerate().map(|(i, &v)| if p.inside[i] != 0 { v } else { 255.0 }).collect();
        let soft = wide_blur(gw, gh, &masked_ch, size * blur_k);
        for y in 1..gh.saturating_sub(1) {
            for x in 1..gw.saturating_sub(1) {
                let c = y * gw + x;
                let g = hypot((soft[c + 1] - soft[c - 1]) as f64, (soft[c + gw] - soft[c - gw]) as f64) as f32;
                if g > grad[c] {
                    grad[c] = g;
                }
            }
        }
    }
    let border = 9.0f64.min(quantile(&grad, &p.inside, most));
    let grad_mask: Vec<u8> = grad.iter().map(|&g| ((g as f64) < border) as u8).collect();
    let mut wall = vec![0f32; n];
    chamfer(gw, gh, &grad_mask, true, &mut wall);
    let planes_free: Vec<u8> = (0..n).map(|i| (((wall[i] as f64) > size * gap) && free[i] != 0) as u8).collect();
    let fitted = fit_words(&planes_free, &flow, gw, gh, size, &words, size * least, size * 0.12, o.word_count.min(12));
    commit_words(fitted, None, p, &wide_mean, &mut field, &mut free, &mut placed, rng);

    let mut mean: Vec<f32> = ink.iter().map(|&v| v as f32).collect();
    masked_blur(gw, gh, &mut mean, Some(&p.inside), round(size * 0.011) as usize);

    for (zone, dark, min_h, max_half_w) in [
        (ink.iter().zip(&mean).map(|(&k, &m)| (k != 0 && (m as f64) > 0.6) as u8).collect::<Vec<u8>>(), true, size * 0.017, size * 0.05),
        (ink.iter().zip(&mean).map(|(&k, &m)| (k == 0 && (m as f64) < 0.4) as u8).collect::<Vec<u8>>(), false, size * 0.017, size * 0.05),
    ] {
        if placed.len() >= o.word_count {
            break;
        }
        let room = o.word_count - placed.len();
        let mask: Vec<u8> = zone.iter().zip(&free).map(|(&z, &f)| (z != 0 && f != 0) as u8).collect();
        let ribbons = extract_zone_ribbons(
            &mask, &flow.tx, &flow.ty, gw, gh, size, o.typo_density, o.typo_min_ribbon,
            &mut || rng.next_f64(), Some(max_half_w), Some(min_h),
        );
        let mut candidates = ribbons_to_words(&ribbons, &words, min_h, placed.len());
        candidates.sort_by(|a, b| (b.ribbon.total_len * b.ribbon.avg_height).total_cmp(&(a.ribbon.total_len * a.ribbon.avg_height)));
        candidates.truncate(room);
        commit_words(candidates, Some(dark), p, &wide_mean, &mut field, &mut free, &mut placed, rng);
    }

    let rim = if p.bleed { vec![0u8; n] } else { rim_field(p, 0.0016, 0.0016) };
    let wire = wires(p);
    for i in 0..n {
        if rim[i] != 0 || wire[i] != 0 {
            field[i] = 1.0;
        }
    }

    let art = field_to_path(
        gw,
        gh,
        &field,
        to_out,
        &FieldPathOpts { eps: size * 0.0005, min_area: size * size * 0.000012, ..Default::default() },
    );
    let mut parts = vec![format!("<path id=\"ink\" fill=\"{primary}\" fill-rule=\"evenodd\" d=\"{art}\"/>")];
    let mut defs = Vec::new();
    for (i, w) in placed.iter().enumerate() {
        let color = if w.dark { bg } else { primary };
        if has_non_ascii(&w.word) {
            let (def, text_el) = build_text_path_spine(&w.ribbon, &w.word, i, color, to_out);
            defs.push(def);
            parts.push(text_el);
        } else {
            let sw = fmt_f1((w.ribbon.avg_height * scale * 0.022).max(0.8));
            let d = warp_ribbon_to_path(&w.ribbon, to_out, &layout_bodoni_default(&w.word));
            parts.push(format!("<path class=\"word\" fill=\"{color}\" stroke=\"{color}\" stroke-width=\"{sw}\" stroke-linejoin=\"round\" d=\"{d}\"/>"));
        }
    }
    (defs, parts.join(""))
}

fn star(x: f64, y: f64, s: f64, fill: &str) -> String {
    let k = s * 0.13;
    format!(
        "<path fill=\"{fill}\" d=\"M{} {}Q{} {} {} {}Q{} {} {} {}Q{} {} {} {}Q{} {} {} {}Z\"/>",
        fmt_f1(x), fmt_f1(y - s),
        fmt_f1(x + k), fmt_f1(y - k), fmt_f1(x + s), fmt_f1(y),
        fmt_f1(x + k), fmt_f1(y + k), fmt_f1(x), fmt_f1(y + s),
        fmt_f1(x - k), fmt_f1(y + k), fmt_f1(x - s), fmt_f1(y),
        fmt_f1(x - k), fmt_f1(y - k), fmt_f1(x), fmt_f1(y - s)
    )
}

fn plus(x: f64, y: f64, s: f64, fill: &str) -> String {
    format!(
        "<path fill=\"{fill}\" d=\"M{} {}h{}v{}h{}v{}h{}v{}h{}v{}h{}v{}h{}Z\"/>",
        fmt_f1(x - s * 0.13), fmt_f1(y - s),
        fmt_f1(s * 0.26), fmt_f1(s * 0.87), fmt_f1(s * 0.87), fmt_f1(s * 0.26),
        fmt_f1(-s * 0.87), fmt_f1(s * 0.87), fmt_f1(-s * 0.26), fmt_f1(-s * 0.87),
        fmt_f1(-s * 0.87), fmt_f1(-s * 0.26), fmt_f1(s * 0.87)
    )
}

fn dress(
    p: &Prepared,
    o: &PlateOptions,
    rng: &mut Rng,
    to_out: &impl Fn(f64, f64) -> [f64; 2],
    to_grid: &impl Fn(f64, f64) -> [f64; 2],
    scale: f64,
    primary: &str,
    dark_color: &str,
    bg: &str,
    fig: String,
    plate: &[u8],
    dark: &[u8],
) -> (Vec<String>, String) {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let ang = rad(o.slash_angle);
    let u = [ang.cos(), ang.sin()];
    let n = [-u[1], u[0]];
    let c = to_out((p.box_rect[0] + p.box_rect[2]) as f64 / 2.0, (p.box_rect[1] + p.box_rect[3]) as f64 / 2.0);
    let head_out = to_out(p.head[0], p.head[1]);
    let head_off = (head_out[0] - c[0]) * n[0] + (head_out[1] - c[1]) * n[1];
    let head_safe = p.head_r * scale * 1.15;
    let big_s = size * scale;
    let count = round(o.slashes).max(0.0) as usize;
    let min_at = 0.02f64.max((head_off + head_safe) / big_s);
    let solid = round(size * 0.006) as f32;
    let mut mass = vec![0f32; gw * gh];
    chamfer(gw, gh, plate, false, &mut mass);

    let mut spans: Vec<(f64, f64, f64, bool)> = Vec::new();
    let mut at = 0.02f64;
    while at <= 0.45 {
        let mut run: Option<[f64; 2]> = None;
        let mut best = [0.0f64, 0.0f64];
        let mut k = -0.7f64;
        while k <= 0.7 {
            let [gx, gy] = to_grid(c[0] + (n[0] * at + u[0] * k) * big_s, c[1] + (n[1] * at + u[1] * k) * big_s);
            let (x, y) = (gx.floor() as isize, gy.floor() as isize);
            if x >= 0 && y >= 0 && x < gw as isize && y < gh as isize && mass[y as usize * gw + x as usize] > solid {
                match &mut run {
                    Some(r) if k - r[1] <= 0.045 => r[1] = k,
                    _ => run = Some([k, k]),
                }
                if let Some(r) = run {
                    if r[1] - r[0] > best[1] - best[0] {
                        best = r;
                    }
                }
                if let Some(keep) = &p.keep {
                    if keep[y as usize * gw + x as usize] != 0 {
                        best = [0.0, 0.0];
                        break;
                    }
                }
            }
            k += 0.01;
        }
        if best[1] - best[0] > 0.06 {
            let clear_head = at >= min_at
                && ![0.0, 0.25, 0.5, 0.75, 1.0].iter().any(|&t| {
                    let kv = best[0] + (best[1] - best[0]) * t;
                    let px = c[0] + (n[0] * at + u[0] * kv) * big_s;
                    let py = c[1] + (n[1] * at + u[1] * kv) * big_s;
                    hypot(px - head_out[0], py - head_out[1]) < head_safe
                });
            spans.push((at, best[0], best[1], clear_head));
        }
        at += 0.01;
    }

    spans.sort_by(|a, b| {
        b.3.cmp(&a.3).then_with(|| (b.2 - b.1).total_cmp(&(a.2 - a.1)))
    });
    let mut bands: Vec<[f64; 4]> = Vec::new();
    for (at, k0, k1, _) in spans {
        if bands.len() >= count {
            break;
        }
        if bands.iter().any(|q| (q[0] - at * big_s).abs() < big_s * 0.085) {
            continue;
        }
        bands.push([at * big_s, big_s * (0.022 + 0.016 * rng.next_f64()), (k0 - 0.055) * big_s, (k1 + 0.055) * big_s]);
    }
    bands.sort_by(|a, b| a[0].total_cmp(&b[0]));

    let mut defs = Vec::new();
    let mut body_content = fig.clone();
    if !bands.is_empty() {
        defs.push(fig);
        let m_ext = (o.width + o.height) as f64 * 2.0;
        let strip_poly = |a0: f64, a1: f64| -> String {
            [[-m_ext, a0], [m_ext, a0], [m_ext, a1], [-m_ext, a1]]
                .iter()
                .map(|&[k, d]| format!("{},{}", fmt_f1(c[0] + n[0] * d + u[0] * k), fmt_f1(c[1] + n[1] * d + u[1] * k)))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let mut slices = Vec::new();
        for idx in 0..=bands.len() {
            let a0 = if idx == 0 { -m_ext } else { bands[idx - 1][0] + bands[idx - 1][1] / 2.0 };
            let a1 = if idx < bands.len() {
                bands[idx][0] - bands[idx][1] / 2.0
            } else {
                bands[idx - 1][0] + bands[idx - 1][1] / 2.0 + big_s * 0.14
            };
            let cid = format!("shard-strip-{idx}");
            defs.push(format!("<clipPath id=\"{cid}\"><polygon points=\"{}\"/></clipPath>", strip_poly(a0, a1)));
            let use_el = format!("<use href=\"#fig\" xlink:href=\"#fig\" clip-path=\"url(#{cid})\"/>");
            if idx == 0 {
                slices.push(use_el);
            } else {
                let shift = if idx % 2 != 0 { 1.0 } else { -1.0 } * big_s * 0.02;
                slices.push(format!("<g transform=\"translate({} {})\">{use_el}</g>", fmt_f1(u[0] * shift), fmt_f1(u[1] * shift)));
            }
        }
        body_content = format!("<g id=\"fig-sliced\">{}</g>", slices.join(""));
    }

    let blades: Vec<String> = bands
        .iter()
        .map(|&[at, w, k0, k1]| {
            let tip = w * 1.4;
            let q = [[k0, w / 2.0], [k0 + tip, -w / 2.0], [k1, -w / 2.0], [k1 - tip, w / 2.0]];
            let pts_s = q
                .iter()
                .map(|&[k, d]| format!("{},{}", fmt_f1(c[0] + n[0] * (at + d) + u[0] * k), fmt_f1(c[1] + n[1] * (at + d) + u[1] * k)))
                .collect::<Vec<_>>()
                .join(" ");
            format!("<polygon class=\"slash\" fill=\"{bg}\" points=\"{pts_s}\"/>")
        })
        .collect();

    let mut marks = Vec::new();
    let mut used: Vec<[usize; 2]> = Vec::new();
    let mut roomiest = |mask: &[u8], min_r: f64| -> Option<[f64; 3]> {
        let mut d = vec![0f32; gw * gh];
        chamfer(gw, gh, mask, false, &mut d);
        let mut best: isize = -1;
        let mut bd = min_r;
        for y in (0..gh).step_by(3) {
            for x in (0..gw).step_by(3) {
                let i = y * gw + x;
                let blocked = match &p.keep {
                    Some(keep) => keep[i] != 0,
                    None => hypot(x as f64 - p.head[0], y as f64 - p.head[1]) < p.head_r * 1.35,
                };
                if (d[i] as f64) <= bd || blocked {
                    continue;
                }
                if used.iter().any(|&q| hypot(q[0] as f64 - x as f64, q[1] as f64 - y as f64) < size * 0.14) {
                    continue;
                }
                let q = to_out(x as f64, y as f64);
                let off = (q[0] - c[0]) * n[0] + (q[1] - c[1]) * n[1];
                let along = (q[0] - c[0]) * u[0] + (q[1] - c[1]) * u[1];
                if let Some(last) = bands.last() {
                    if off > last[0] + last[1] / 2.0 + big_s * 0.12 {
                        continue;
                    }
                }
                if bands.iter().any(|&[a, w, k0, k1]| along > k0 && along < k1 && (off - a).abs() < w / 2.0 + size * scale * 0.025) {
                    continue;
                }
                best = i as isize;
                bd = d[i] as f64;
            }
        }
        if best < 0 {
            return None;
        }
        let b = best as usize;
        used.push([b % gw, b / gw]);
        let [ox, oy] = to_out((b % gw) as f64, (b / gw) as f64);
        Some([ox, oy, bd * scale])
    };

    let prim_only: Vec<u8> = plate.iter().zip(dark).map(|(&v, &d)| (v != 0 && d == 0) as u8).collect();
    let plate_inv: Vec<u8> = plate.iter().map(|&v| if v != 0 { 0 } else { 1 }).collect();
    let mut dist_out = vec![0f32; gw * gh];
    chamfer(gw, gh, &plate_inv, true, &mut dist_out);
    let paper: Vec<u8> = (0..gw * gh)
        .map(|i| {
            ((p.inside[i] != 0 || (dist_out[i] as f64) < size * 0.045)
                && (dist_out[i] as f64) > size * 0.008
                && plate[i] == 0
                && dark[i] == 0) as u8
        })
        .collect();
    let symbols = round(o.symbols).clamp(0.0, 14.0) as usize;
    for i in 0..symbols {
        let (mask, is_plus): (&[u8], bool) = match i % 3 {
            0 => (dark, false),
            1 => (&paper, true),
            _ => (&prim_only, false),
        };
        if let Some(at) = roomiest(mask, size * 0.015) {
            let r_sym = (at[2] * 0.72).min(big_s * 0.025);
            if is_plus {
                marks.push(plus(at[0], at[1], r_sym, dark_color));
            } else {
                marks.push(star(at[0], at[1], r_sym, bg));
            }
        }
    }
    for (b, &[a, w, k0, k1]) in bands.iter().enumerate() {
        let start = k0 + (k1 - k0) * if b % 2 != 0 { 0.62 } else { 0.24 };
        for i in 0..4 {
            let k = start + i as f64 * big_s * 0.014;
            let dot = (w * 0.24).min(big_s * (0.0025 + 0.0006 * i as f64));
            let fill = if b % 2 != 0 { primary } else { dark_color };
            marks.push(format!(
                "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"{}\"/>",
                fmt_f1(c[0] + n[0] * a + u[0] * k),
                fmt_f1(c[1] + n[1] * a + u[1] * k),
                fmt_f1(dot),
                fill
            ));
        }
    }
    (defs, format!("{body_content}<g id=\"slashes\">{}</g><g id=\"symbols\">{}</g>", blades.join(""), marks.join("")))
}

fn build_photo_shards(
    p: &Prepared,
    o: &PlateOptions,
    rng: &mut Rng,
    to_out: &impl Fn(f64, f64) -> [f64; 2],
    to_grid: &impl Fn(f64, f64) -> [f64; 2],
    scale: f64,
    primary: &str,
    dark_color: &str,
    bg: &str,
) -> (Vec<String>, String) {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let (plate, dark) = photo_tones(
        p,
        |v, n| {
            let mut out = v.to_vec();
            kuwahara(gw, gh, &mut out, n);
            out
        },
        o.dark,
        o.light,
    );
    let to_path = |m: &[u8]| -> String {
        let mut f: Vec<f32> = m.iter().map(|&v| v as f32).collect();
        gaussian_blur(gw, gh, &mut f, size * 0.0014);
        field_to_path(
            gw,
            gh,
            &f,
            to_out,
            &FieldPathOpts { eps: size * 0.001, min_area: size * size * 0.000012, corner_deg: 32.0, smoothing: true },
        )
    };
    let fig = format!(
        "<g id=\"fig\"><path fill=\"{primary}\" fill-rule=\"evenodd\" d=\"{}\"/><path fill=\"{dark_color}\" fill-rule=\"evenodd\" d=\"{}\"/></g>",
        to_path(&plate),
        to_path(&dark)
    );
    dress(p, o, rng, to_out, to_grid, scale, primary, dark_color, bg, fig, &plate, &dark)
}

fn build_shards(
    p: &Prepared,
    o: &PlateOptions,
    rng: &mut Rng,
    to_out: &impl Fn(f64, f64) -> [f64; 2],
    to_grid: &impl Fn(f64, f64) -> [f64; 2],
    scale: f64,
    primary: &str,
    dark_color: &str,
    bg: &str,
) -> (Vec<String>, String) {
    if p.skin.is_some() {
        return build_photo_shards(p, o, rng, to_out, to_grid, scale, primary, dark_color, bg);
    }
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let n = p.tone.len();
    let mut lum = vec![1.0f32; n];
    for i in 0..n {
        if p.inside[i] != 0 {
            lum[i] = (0.72 * p.l[i] as f64 + 0.28 * p.tone[i] as f64) as f32;
        }
    }
    let mut flat = lum.clone();
    kuwahara(gw, gh, &mut flat, round(size * 0.005) as usize);
    kuwahara(gw, gh, &mut flat, round(size * 0.0095) as usize);
    let wide = wide_blur(gw, gh, &flat, size * 0.0025);
    let mut fine = lum;
    gaussian_blur(gw, gh, &mut fine, size * 0.0009);
    let mut t = vec![1.0f32; n];
    for i in 0..n {
        if p.inside[i] != 0 {
            let k = ((hypot((i % gw) as f64 - p.head[0], (i / gw) as f64 - p.head[1]) / p.head_r - 0.85) / 0.35).clamp(0.0, 1.0);
            t[i] = (wide[i] as f64 * k + fine[i] as f64 * (1.0 - k)) as f32;
        }
    }
    let q_dark = 0.42f64.min(quantile(&t, &p.inside, (o.dark * 1.25).clamp(0.06, 0.60)));
    let q_light = 0.35f64.max(0.84f64.min(quantile(&t, &p.inside, 1.0 - (o.light * 1.45).clamp(0.08, 0.65))));
    let min_a = round(size * size * 0.00016);
    let layer = |q: f64, grow: f64| -> Vec<u8> {
        let mut m: Vec<u8> = (0..n).map(|i| (p.inside[i] != 0 && (t[i] as f64) <= q) as u8).collect();
        drop_small(gw, &mut m, min_a * grow, 1, Some(&p.roi), min_a * 0.35);
        drop_small(gw, &mut m, min_a * 2.5, 0, Some(&p.roi), min_a * 0.25);
        m
    };
    let mut prim = layer(q_light, 1.0);
    let mut dark = layer(q_dark, 5.0);

    let local_src: Vec<f32> = p.l.iter().enumerate().map(|(i, &v)| if p.inside[i] != 0 { v } else { 1.0 }).collect();
    let local_l = wide_blur(gw, gh, &local_src, size * 0.032);
    for i in 0..n {
        if p.inside[i] != 0 && (p.l[i] as f64) > 0.68 && (p.l[i] as f64) < (local_l[i] as f64) - 0.045 {
            prim[i] = 1;
        }
        if dark[i] != 0 {
            prim[i] = 1;
        }
    }

    let mut l_blur = p.l.clone();
    gaussian_blur(gw, gh, &mut l_blur, 1.0);
    let tflow = tangent_field(gw, gh, &l_blur, size * 0.0025, o.axis);
    let lines = ink_field(p, &tflow, 0.20);
    let mut thin: Vec<u8> = lines.iter().map(|&v| (v as f64 > 0.5) as u8).collect();
    drop_small(gw, &mut thin, round(min_a * 0.35), 1, Some(&p.roi), min_a * 0.03);
    for i in 0..n {
        let d_head = hypot((i % gw) as f64 - p.head[0], (i / gw) as f64 - p.head[1]);
        if d_head < p.head_r * 1.05 && thin[i] != 0 && (p.l[i] as f64) < 0.78 {
            dark[i] = 1;
            prim[i] = 1;
        }
        if d_head < p.head_r * 1.2 && (p.l[i] as f64) < 0.30 {
            dark[i] = 1;
            prim[i] = 1;
        }
    }

    let mut plate = prim;
    drop_small(gw, &mut plate, min_a * 0.9, 1, Some(&p.roi), min_a * 0.04);
    drop_small(gw, &mut plate, min_a * 0.9, 0, Some(&p.roi), min_a * 0.04);
    let mut dark_clean = dark;
    drop_small(gw, &mut dark_clean, min_a * 0.9, 1, Some(&p.roi), min_a * 0.04);
    drop_small(gw, &mut dark_clean, min_a * 0.9, 0, Some(&p.roi), min_a * 0.04);
    for i in 0..n {
        if dark_clean[i] != 0 {
            plate[i] = 1;
        }
    }

    let to_path = |m: &[u8]| -> String {
        let mut f: Vec<f32> = m.iter().map(|&v| v as f32).collect();
        gaussian_blur(gw, gh, &mut f, size * 0.0008);
        field_to_path(
            gw,
            gh,
            &f,
            to_out,
            &FieldPathOpts { eps: size * 0.001, min_area: min_a * 0.08, corner_deg: 32.0, smoothing: true },
        )
    };
    let fig = format!(
        "<g id=\"fig\"><path fill=\"{primary}\" fill-rule=\"evenodd\" d=\"{}\"/><path fill=\"{dark_color}\" fill-rule=\"evenodd\" d=\"{}\"/></g>",
        to_path(&plate),
        to_path(&dark_clean)
    );
    dress(p, o, rng, to_out, to_grid, scale, primary, dark_color, bg, fig, &plate, &dark_clean)
}

pub fn generate_plate(img: &Image, o: &PlateOptions) -> PlateOutput {
    let (w, h) = (o.width as f64, o.height as f64);
    let mut rng = Rng::new(o.seed);
    let p = prepare(img, o);
    let is_ink = o.style == Style::Words;
    let cands = palette(&p.r, &p.g, &p.b, &p.inside, is_ink);
    let primary = match &o.primary {
        Some(hex) if !hex.is_empty() => {
            if is_ink && hex_to_hsl(hex)[2] > 0.55 { ink_from(hex) } else { hex.clone() }
        }
        _ => cands[0].clone(),
    };
    let dark_color = if is_ink {
        primary.clone()
    } else {
        o.dark_color.clone().filter(|s| !s.is_empty()).unwrap_or_else(|| hsl_to_hex(hex_to_hsl(&primary)[0], 0.16, 0.22))
    };
    let bg = o.bg.as_str();

    let title = o.title.trim();
    let subtitle = o.subtitle.trim();
    let footer_h = if !title.is_empty() || !subtitle.is_empty() { h * 0.115 } else { 0.0 };
    let [x0, y0, x1, y1] = p.box_rect;
    let (bx0, by0, bx1, by1) = (x0 as f64, y0 as f64, x1 as f64, y1 as f64);
    let top = h * 0.04;
    let avail_h = h - top - footer_h.max(h * 0.04);
    let mut s = (o.fit * 1.3).clamp(0.3, 1.3) * ((w * if o.crop < 1.0 { 1.12 } else { 0.94 }) / (bx1 - bx0)).min(avail_h / (by1 - by0));
    let mut cx = w * (0.5 + o.offset_x);
    let mut cy = top + avail_h / 2.0 + h * o.offset_y;
    if p.bleed {
        let cover = (w / (bx1 - bx0)).max((h * 0.8) / (by1 - by0));
        s = cover * (o.fit / 0.74).clamp(1.0, 1.4);
        let slack = (((bx1 - bx0) * s - w) / 2.0).max(0.0);
        cx = w / 2.0 + (((bx0 + bx1) / 2.0 - p.head[0]) * s).clamp(-slack, slack) + w * o.offset_x;
        cy = ((by1 - by0) * s) / 2.0 + h * o.offset_y.min(0.0);
    }
    let ct = rad(o.tilt).cos();
    let st = rad(o.tilt).sin();
    let to_out = |gx: f64, gy: f64| -> [f64; 2] {
        let x = (gx - (bx0 + bx1) / 2.0) * s;
        let y = (gy - (by0 + by1) / 2.0) * s;
        [cx + x * ct - y * st, cy + x * st + y * ct]
    };
    let to_grid = |x_out: f64, y_out: f64| -> [f64; 2] {
        let x = x_out - cx;
        let y = y_out - cy;
        [(bx0 + bx1) / 2.0 + (x * ct + y * st) / s, (by0 + by1) / 2.0 + (y * ct - x * st) / s]
    };

    let (defs, content) = if is_ink {
        build_words(&p, o, &mut rng, &to_out, s, &primary, bg)
    } else {
        build_shards(&p, o, &mut rng, &to_out, &to_grid, s, &primary, &dark_color, bg)
    };
    let footer = if footer_h == 0.0 {
        String::new()
    } else if !is_ink {
        build_signature(w, h, if !title.is_empty() { title } else { subtitle }, &dark_color)
    } else {
        build_poster_footer(w, h, footer_h, title, subtitle, &primary)
    };

    let open = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" viewBox=\"0 0 {} {}\" width=\"{}\" height=\"{}\">\n<title>Totem Glyph ({} · seed={})</title>\n<rect width=\"{}\" height=\"{}\" fill=\"{}\"/>",
        o.width, o.height, o.width, o.height, o.style.as_str(), o.seed, o.width, o.height, bg
    );
    let svg = format!(
        "{open}\n<defs>{}</defs>\n<g id=\"figure\">{content}</g>\n{footer}\n</svg>",
        defs.join("")
    );
    let out_palette = if is_ink { vec![primary.clone()] } else { vec![primary.clone(), dark_color.clone()] };
    PlateOutput { svg, palette: out_palette, primary, dark: dark_color, grid: [p.gw, p.gh] }
}
