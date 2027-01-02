//! Photo preparation, skin-aware ink & tones, and scene detection (`src/core/photo.js`).

use crate::{
    chamfer, dilate, drop_small, erode, gaussian_blur,
    js::round,
    masked_blur,
    sample::{find_vivid_backdrops, Grid, Image},
};

pub struct Prepared {
    pub gw: usize,
    pub gh: usize,
    pub a: Vec<f32>,
    pub r: Vec<f32>,
    pub g: Vec<f32>,
    pub b: Vec<f32>,
    pub has_alpha: bool,
    pub l: Vec<f32>,
    pub tone: Vec<f32>,
    pub inside: Vec<u8>,
    pub whole: Vec<u8>,
    pub roi: Vec<f32>,
    pub box_rect: [usize; 4],
    pub size: f64,
    pub head: [f64; 2],
    pub head_r: f64,
    pub bleed: bool,
    pub fine: f64,
    pub skin: Option<Vec<u8>>,
    pub keep: Option<Vec<u8>>,
}

fn layers_open(gw: usize, gh: usize, m: &[u8], r: f64) -> Vec<u8> {
    if r > 0.0 {
        dilate(gw, gh, &erode(gw, gh, m, r), r)
    } else {
        m.to_vec()
    }
}

fn blur(gw: usize, gh: usize, v: &[f32], r: usize, mask: Option<&[u8]>) -> Vec<f32> {
    let owned;
    let m = match mask {
        Some(m) => m,
        None => {
            owned = vec![1u8; v.len()];
            &owned
        }
    };
    let mut buf = v.to_vec();
    masked_blur(gw, gh, &mut buf, Some(m), r);
    masked_blur(gw, gh, &mut buf, Some(m), r);
    buf
}

/// Opaque picture whose border is not one flat colour: the whole frame is the artwork.
pub fn is_scene(img: &Image) -> bool {
    let (w, h, data) = (img.w, img.h, &*img.data);
    if w == 0 || h == 0 {
        return false;
    }
    let at = |x: usize, y: usize| (y * w + x) * 4;
    let mut idx = 3;
    while idx < data.len() {
        if data[idx] < 250 {
            return false;
        }
        idx += 4 * 13;
    }
    if !find_vivid_backdrops(w, h, |x, y| {
        let i = at(x, y);
        [data[i] as f64, data[i + 1] as f64, data[i + 2] as f64]
    })
    .is_empty()
    {
        return false;
    }
    let corners = [at(0, 0), at(w - 1, 0), at(0, h - 1), at(w - 1, h - 1)];
    let mean = [0, 1, 2].map(|j| corners.iter().map(|&c| data[c + j] as f64).sum::<f64>() / 4.0);
    let mut flat = 0usize;
    let mut n = 0usize;
    let mut test = |i: usize| {
        n += 1;
        if (data[i] as f64 - mean[0]).abs() + (data[i + 1] as f64 - mean[1]).abs() + (data[i + 2] as f64 - mean[2]).abs() < 42.0 {
            flat += 1;
        }
    };
    let mut x = 0;
    while x < w {
        test(at(x, 0));
        x += 2;
    }
    let mut y = 0;
    while (y as f64) < (h as f64) * 0.6 {
        test(at(0, y));
        test(at(w - 1, y));
        y += 2;
    }
    (flat as f64) < (n as f64) * 0.6
}

/// Whole frame (or cut-out) as figure; find face by skin colour; tear the lower edge.
pub fn prepare_photo(g: Grid, crop: f64, head_x: Option<f64>, head_y: Option<f64>, is_photo_source: bool) -> Prepared {
    let (gw, gh) = (g.gw, g.gh);
    let n = gw * gh;
    let size = gw.max(gh) as f64;
    let solid_alpha: Vec<u8> = g.a.iter().map(|&a| (a as f64 > 0.5) as u8).collect();
    let mut l = vec![0f32; n];
    let mut skin = vec![0u8; n];
    for i in 0..n {
        let y = 0.299 * g.r[i] as f64 + 0.587 * g.g[i] as f64 + 0.114 * g.b[i] as f64;
        l[i] = (y / 255.0) as f32;
        let cb = 128.0 + 0.564 * (g.b[i] as f64 - y);
        let cr = 128.0 + 0.713 * (g.r[i] as f64 - y);
        if solid_alpha[i] != 0 && y > 70.0 && cb > 77.0 && cb < 127.0 && cr > 134.0 && cr < 173.0 {
            skin[i] = 1;
        }
    }
    skin = layers_open(gw, gh, &skin, round(size * 0.006));
    let cut = n as f64 * 0.01;
    let mut face = skin.clone();
    drop_small(gw, &mut face, cut, 1, None, cut);
    if face.iter().any(|&v| v != 0) {
        let mut next = cut * 1.5;
        while next < n as f64 {
            let mut m = skin.clone();
            drop_small(gw, &mut m, next, 1, None, next);
            if !m.iter().any(|&v| v != 0) {
                break;
            }
            face = m;
            next *= 1.5;
        }
    }
    let mut solid = face;
    drop_small(gw, &mut solid, n as f64 * 0.02, 0, None, n as f64 * 0.02);
    let keep = dilate(gw, gh, &solid, round(size * 0.012));

    let (mut sx, mut sy, mut cnt) = (0.0, 0.0, 0usize);
    for (i, &v) in solid.iter().enumerate() {
        if v != 0 {
            sx += (i % gw) as f64;
            sy += (i / gw) as f64;
            cnt += 1;
        }
    }
    let head = [
        head_x.map_or_else(|| if cnt > 0 { sx / cnt as f64 } else { gw as f64 / 2.0 }, |hx| hx * gw as f64),
        head_y.map_or_else(|| if cnt > 0 { sy / cnt as f64 } else { gh as f64 * 0.4 }, |hy| hy * gh as f64),
    ];

    let lim = gh as f64 * crop.clamp(0.3, 1.0);
    let tooth = gh as f64 * 0.1;
    let mut inside = vec![0u8; n];
    let spike = |k: f64| (k.rem_euclid(1.0) * 2.0 - 1.0).abs();
    for y in 0..gh {
        for x in 0..gw {
            let k = ((x as f64 + 0.75 * y as f64) / gw as f64) * 6.3;
            let y1 = lim - tooth * (0.95 * spike(k) * (0.6 + 0.4 * spike(k * 0.37 + 0.2)) + 0.35 * spike(k * 2.3 + 0.4));
            if (y as f64) < y1 && solid_alpha[y * gw + x] != 0 {
                inside[y * gw + x] = 1;
            }
        }
    }

    let mut hist = [0f64; 256];
    let mut count = 0usize;
    for i in 0..n {
        if solid_alpha[i] != 0 {
            hist[(round(l[i] as f64 * 255.0) as usize).min(255)] += 1.0;
            count += 1;
        }
    }
    let mut rank = [0f64; 256];
    let mut acc = 0.0;
    for i in 0..256 {
        rank[i] = (acc + hist[i] / 2.0) / count.max(1) as f64;
        acc += hist[i];
    }
    let eq: Vec<f32> = l
        .iter()
        .map(|&v| (0.5 * v as f64 + 0.5 * rank[(round(v as f64 * 255.0) as usize).min(255)]) as f32)
        .collect();
    let wide = blur(gw, gh, &eq, round(size * 0.03) as usize, None);
    let tone: Vec<f32> = eq
        .iter()
        .zip(&wide)
        .map(|(&v, &w)| (v as f64 + 0.7 * (v as f64 - w as f64)).clamp(0.0, 1.0) as f32)
        .collect();

    let (mut x0, mut y0, mut x1, mut y1) = (gw, gh, 0usize, 0usize);
    for (i, &v) in inside.iter().enumerate() {
        if v != 0 {
            let x = i % gw;
            let y = i / gw;
            if x < x0 { x0 = x; }
            if x >= x1 { x1 = x + 1; }
            if y < y0 { y0 = y; }
            y1 = y + 1;
        }
    }
    let bleed = (count as f64) > (n as f64) * 0.97;
    let box_rect = if bleed || x1 == 0 { [0, 0, gw, gh] } else { [x0, y0, x1, y1] };
    let roi: Vec<f32> = solid.iter().map(|&v| v as f32).collect();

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
        whole: solid_alpha,
        roi,
        box_rect,
        size,
        head,
        head_r: (cnt as f64 / std::f64::consts::PI).sqrt(),
        bleed,
        fine: if is_photo_source { 1.0 } else { 0.6 },
        skin: Some(solid),
        keep: Some(keep),
    }
}

pub fn quantile(v: &[f32], mask: &[u8], q: f64) -> f64 {
    let mut all = Vec::with_capacity(v.len() / 3 + 1);
    let mut i = 0;
    while i < v.len() {
        if mask[i] != 0 {
            all.push(v[i]);
        }
        i += 3;
    }
    if all.is_empty() {
        return 0.0;
    }
    all.sort_by(|a, b| a.total_cmp(b));
    let idx = ((q * all.len() as f64).floor() as isize).clamp(0, all.len() as isize - 1) as usize;
    all[idx] as f64
}

fn face_weight(gw: usize, gh: usize, skin: &[u8], size: f64) -> Vec<f64> {
    let mut d = vec![0f32; gw * gh];
    chamfer(gw, gh, skin, true, &mut d);
    d.into_iter().map(|v| (v as f64 / (size * 0.012)).clamp(0.0, 1.0)).collect()
}

fn skin_ratio(gw: usize, gh: usize, l: &[f32], skin: &[u8], size: f64, fine: &[f32]) -> Vec<f64> {
    let around = blur(gw, gh, l, round(size * 0.045) as usize, Some(skin));
    fine.iter()
        .enumerate()
        .map(|(i, &v)| if skin[i] != 0 { v as f64 / (around[i] as f64).max(0.05) } else { 1.0 })
        .collect()
}

/// Ink for photos: solid masses outside the face, features only inside it.
pub fn photo_ink(p: &Prepared, along_flow: impl Fn(&[f32], usize) -> Vec<f32>, amount: f64) -> Vec<f32> {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let skin = p.skin.as_deref().expect("photo_ink requires skin");
    let s = size * 0.0014 * p.fine;

    let mut g1 = p.tone.clone();
    gaussian_blur(gw, gh, &mut g1, s);
    let mut g2 = p.tone.clone();
    gaussian_blur(gw, gh, &mut g2, s * 1.6);
    let sharp: Vec<f32> = g1.iter().zip(&g2).map(|(&a, &b)| (a as f64 + 7.0 * (a as f64 - b as f64)) as f32).collect();
    let s_flow = along_flow(&sharp, round(size * 0.008) as usize);
    let eps = quantile(&s_flow, &p.inside, amount.clamp(0.05, 0.8));

    let mut h1 = p.l.clone();
    gaussian_blur(gw, gh, &mut h1, s);
    let mut h2 = p.l.clone();
    gaussian_blur(gw, gh, &mut h2, s * 2.4);
    let mut c1 = p.l.clone();
    gaussian_blur(gw, gh, &mut c1, s * 1.8);
    let mut c2 = p.l.clone();
    gaussian_blur(gw, gh, &mut c2, s * 4.5);

    let fine_in: Vec<f32> = (0..h1.len())
        .map(|i| (h1[i] as f64 + 2.5 * (h1[i] as f64 - h2[i] as f64) + 5.0 * (c1[i] as f64 - c2[i] as f64).min(0.0)) as f32)
        .collect();
    let ratio = along_flow(&skin_ratio(gw, gh, &p.l, skin, size, &fine_in).into_iter().map(|v| v as f32).collect::<Vec<_>>(), round(size * 0.006) as usize);
    let k = face_weight(gw, gh, skin, size);

    let mut f = vec![0f32; s_flow.len()];
    for i in 0..f.len() {
        if p.inside[i] == 0 {
            continue;
        }
        let out = (0.5 + (eps - s_flow[i] as f64) * 5.0).clamp(0.0, 1.0);
        let face = (0.5 + (0.74 - ratio[i] as f64) * 6.0).clamp(0.0, 1.0);
        f[i] = (out * (1.0 - k[i]) + face * k[i]) as f32;
    }

    let on: Vec<u8> = f.iter().map(|&v| (v as f64 > 0.5) as u8).collect();
    let area = size * size;
    let mut tidy = on.clone();
    drop_small(gw, &mut tidy, area * 0.00008, 1, Some(&p.roi), area * 0.00005 * p.fine);
    drop_small(gw, &mut tidy, area * 0.00012, 0, Some(&p.roi), area * 0.00001);
    for i in 0..f.len() {
        if tidy[i] != on[i] {
            f[i] = tidy[i] as f32;
        }
    }
    f
}

fn drop_border_artifacts(gw: usize, gh: usize, mask: &mut [u8], head: [f64; 2], head_r: f64) {
    let n = gw * gh;
    let mut seen = vec![0u8; n];
    let mut q = Vec::new();
    for s in 0..n {
        if mask[s] == 0 || seen[s] != 0 {
            continue;
        }
        q.clear();
        q.push(s);
        seen[s] = 1;
        let mut p = 0;
        let (mut border, mut near_head, mut bottom_core) = (false, false, false);
        while p < q.len() {
            let c = q[p];
            p += 1;
            let x = c % gw;
            let y = c / gw;
            if x == 0 || x == gw - 1 || y == 0 {
                border = true;
            }
            if crate::js::hypot(x as f64 - head[0], y as f64 - head[1]) < head_r * 1.35 {
                near_head = true;
            }
            if y as f64 > gh as f64 * 0.72 && x as f64 > gw as f64 * 0.2 && (x as f64) < gw as f64 * 0.8 {
                bottom_core = true;
            }
            if x > 0 && mask[c - 1] != 0 && seen[c - 1] == 0 { seen[c - 1] = 1; q.push(c - 1); }
            if x + 1 < gw && mask[c + 1] != 0 && seen[c + 1] == 0 { seen[c + 1] = 1; q.push(c + 1); }
            if y > 0 && mask[c - gw] != 0 && seen[c - gw] == 0 { seen[c - gw] = 1; q.push(c - gw); }
            if y + 1 < gh && mask[c + gw] != 0 && seen[c + gw] == 0 { seen[c + gw] = 1; q.push(c + gw); }
        }
        if border && !near_head && !bottom_core && (q.len() as f64) < (n as f64) * 0.08 {
            for &idx in &q {
                mask[idx] = 0;
            }
        }
    }
}

/// Three flat tones: paper / main colour / dark.
pub fn photo_tones(p: &Prepared, flatten: impl Fn(&[f32], usize) -> Vec<f32>, o_dark: f64, o_light: f64) -> (Vec<u8>, Vec<u8>) {
    let (gw, gh, size) = (p.gw, p.gh, p.size);
    let skin = p.skin.as_deref().expect("photo_tones requires skin");
    let n = p.l.len();

    let base: Vec<f32> = p.l.iter().zip(&p.tone).map(|(&l, &t)| (0.75 * l as f64 + 0.25 * t as f64) as f32).collect();
    let f1 = flatten(&base, round(size * 0.0055) as usize);
    let flat = flatten(&f1, round(size * 0.010) as usize);

    let rest: Vec<u8> = (0..n).map(|i| (p.inside[i] != 0 && skin[i] == 0) as u8).collect();
    let mut fg_n = 0usize;
    let mut rest_n = 0usize;
    let fg: Vec<u8> = (0..n)
        .map(|i| {
            if rest[i] != 0 {
                rest_n += 1;
            }
            let ok = rest[i] != 0 && (flat[i] as f64) < 0.85;
            if ok {
                fg_n += 1;
            }
            ok as u8
        })
        .collect();
    let pool = if (fg_n as f64) >= (rest_n as f64) * 0.08 { &fg } else { &rest };
    let q_dark = 0.42f64.min(quantile(&flat, pool, (0.18 + o_dark * 1.1).clamp(0.06, 0.65)));
    let q_light = 0.83f64.min(quantile(&flat, pool, 1.0 - (o_light * 1.2).clamp(0.05, 0.65)));

    let s = size * 0.0014 * p.fine;
    let mut h1 = p.l.clone();
    gaussian_blur(gw, gh, &mut h1, s);
    let mut h2 = p.l.clone();
    gaussian_blur(gw, gh, &mut h2, s * 2.4);
    let mut c1 = p.l.clone();
    gaussian_blur(gw, gh, &mut c1, s * 1.8);
    let mut c2 = p.l.clone();
    gaussian_blur(gw, gh, &mut c2, s * 4.5);
    let fine_in: Vec<f32> = (0..n)
        .map(|i| (h1[i] as f64 + 2.5 * (h1[i] as f64 - h2[i] as f64) + 5.0 * (c1[i] as f64 - c2[i] as f64).min(0.0)) as f32)
        .collect();
    let face_ratio = skin_ratio(gw, gh, &p.l, skin, size, &fine_in);
    let soft = flatten(&p.l, round(size * 0.004) as usize);
    let shade = blur(gw, gh, &soft, round(size * 0.006) as usize, None);
    let q_shade = quantile(&shade, skin, 0.24);

    let mut plate = vec![0u8; n];
    let mut dark = vec![0u8; n];
    for i in 0..n {
        if p.inside[i] == 0 {
            continue;
        }
        if skin[i] != 0 {
            dark[i] = (face_ratio[i] < 0.70) as u8;
            plate[i] = (dark[i] != 0 || face_ratio[i] < 0.84 || ((shade[i] as f64) < q_shade && (p.l[i] as f64) < 0.80)) as u8;
        } else {
            dark[i] = ((flat[i] as f64) <= q_dark) as u8;
            plate[i] = (dark[i] != 0 || (flat[i] as f64) <= q_light) as u8;
        }
    }

    let a = size * size;
    let clean = |mut m: Vec<u8>, big: f64, small: f64| -> Vec<u8> {
        drop_small(gw, &mut m, a * big, 1, Some(&p.roi), a * small);
        drop_small(gw, &mut m, a * big, 0, Some(&p.roi), a * small);
        m
    };
    let mut out_plate = clean(plate, 0.00035, 0.000018);
    let mut out_dark = clean(dark, 0.0004, 0.000015);
    drop_border_artifacts(gw, gh, &mut out_plate, p.head, p.head_r);
    for i in 0..n {
        if out_plate[i] == 0 {
            out_dark[i] = 0;
        }
    }
    (out_plate, out_dark)
}
