//! Flow ribbon extraction, Bodoni outline warping, and CJK textPath spine (`src/core/typo.js`).

use crate::{
    chamfer,
    font::WordLayout,
    footer::xml_escape,
    js::{fmt_f1, hypot, push_f1, round},
};

#[derive(Clone)]
pub struct Ribbon {
    pub pts: Vec<[f64; 2]>,
    pub w_top: Vec<f64>,
    pub w_bot: Vec<f64>,
    pub arc: Vec<f64>,
    pub norms: Vec<[f64; 2]>,
    pub total_len: f64,
    pub avg_height: f64,
    pub p25_h: f64,
}

fn sample_tangent(tx: &[f32], ty: &[f32], gw: usize, gh: usize, x: f64, y: f64, ref_x: f64, ref_y: f64) -> [f64; 2] {
    let ix = (round(x) as isize).clamp(0, gw as isize - 1) as usize;
    let iy = (round(y) as isize).clamp(0, gh as isize - 1) as usize;
    let c = iy * gw + ix;
    let mut vx = tx[c] as f64;
    let mut vy = ty[c] as f64;
    if vx == 0.0 && vy == 0.0 {
        return [ref_x, ref_y];
    }
    if vx * ref_x + vy * ref_y < 0.0 {
        vx = -vx;
        vy = -vy;
    }
    [vx, vy]
}

fn measure_clearance(mask: &[u8], occupied: &[u8], gw: usize, gh: usize, x: f64, y: f64, nx: f64, ny: f64, max_d: usize) -> f64 {
    let mut d = 0usize;
    for step in 1..=max_d {
        let px = round(x + nx * step as f64) as isize;
        let py = round(y + ny * step as f64) as isize;
        if px < 0 || py < 0 || px >= gw as isize || py >= gh as isize {
            break;
        }
        let c = py as usize * gw + px as usize;
        if mask[c] == 0 || occupied[c] != 0 {
            break;
        }
        d = step;
    }
    d as f64
}

fn stamp_polygon(occupied: &mut [u8], gw: usize, gh: usize, poly: &[[f64; 2]]) {
    let mut min_y = gh as isize - 1;
    let mut max_y = 0isize;
    for &[_, y] in poly {
        let iy = y.floor() as isize;
        if iy < min_y { min_y = iy; }
        if iy > max_y { max_y = iy; }
    }
    let min_y = min_y.max(0) as usize;
    let max_y = max_y.min(gh as isize - 1) as usize;
    let n = poly.len();
    let mut xs: Vec<f64> = Vec::new();
    for y in min_y..=max_y {
        let sy = y as f64 + 0.5;
        xs.clear();
        for i in 0..n {
            let a = poly[i];
            let b = poly[(i + 1) % n];
            if (a[1] <= sy && b[1] > sy) || (b[1] <= sy && a[1] > sy) {
                xs.push(a[0] + ((sy - a[1]) / (b[1] - a[1])) * (b[0] - a[0]));
            }
        }
        xs.sort_by(|a, b| a.total_cmp(b));
        let row = y * gw;
        let mut k = 0;
        while k + 1 < xs.len() {
            let x0 = (xs[k].floor() as isize).max(0) as usize;
            let x1 = (xs[k + 1].ceil() as isize).min(gw as isize - 1) as usize;
            for x in x0..=x1 {
                occupied[row + x] = 1;
            }
            k += 2;
        }
    }
}

fn smooth_arr_1d(arr: &[f64], iters: usize) -> Vec<f64> {
    let mut cur = arr.to_vec();
    let n = cur.len();
    if n < 3 {
        return cur;
    }
    let mut nx = vec![0.0; n];
    for _ in 0..iters {
        nx.copy_from_slice(&cur);
        for i in 1..n - 1 {
            nx[i] = cur[i - 1] * 0.25 + cur[i] * 0.5 + cur[i + 1] * 0.25;
        }
        cur.copy_from_slice(&nx);
    }
    cur
}

pub fn extract_zone_ribbons(
    mask: &[u8],
    tx: &[f32],
    ty: &[f32],
    gw: usize,
    gh: usize,
    fig_grid_size: f64,
    typo_density: f64,
    typo_min_ribbon: f64,
    next_rng: &mut impl FnMut() -> f64,
    max_half_w_override: Option<f64>,
    min_height_override: Option<f64>,
) -> Vec<Ribbon> {
    let n_cells = gw * gh;
    let mut dist = vec![0f32; n_cells];
    chamfer(gw, gh, mask, false, &mut dist);
    let mut occupied = vec![0u8; n_cells];
    let density = typo_density.clamp(0.2, 1.0);

    let gap_px = (fig_grid_size * (0.011 - 0.0075 * density)).max(1.5);
    let max_half_w = max_half_w_override.unwrap_or_else(|| fig_grid_size * (0.028 + 0.022 * (1.0 - density)));
    let min_len = ((typo_min_ribbon / 480.0) * fig_grid_size * 1.25).max(16.0);
    let min_height = min_height_override.unwrap_or_else(|| (fig_grid_size * (0.022 - 0.008 * density)).max(8.0));
    let ds = (fig_grid_size / 290.0).max(1.8);

    let stride = (round(fig_grid_size / 85.0) as usize).max(3);
    let mut tier1: Vec<(f64, usize, usize)> = Vec::new();
    for y in (1..gh.saturating_sub(1)).step_by(stride) {
        for x in (1..gw.saturating_sub(1)).step_by(stride) {
            let c = y * gw + x;
            if mask[c] != 0 && dist[c] >= 2.5 {
                tier1.push((dist[c] as f64 * (0.9 + 0.2 * next_rng()), x, y));
            }
        }
    }
    tier1.sort_by(|a, b| b.0.total_cmp(&a.0));

    let ridge_stride = ((stride as f64 * 0.7).floor() as usize).max(2);
    let mut tier2: Vec<(f64, usize, usize)> = Vec::new();
    for y in (1..gh.saturating_sub(1)).step_by(ridge_stride) {
        for x in (1..gw.saturating_sub(1)).step_by(ridge_stride) {
            let c = y * gw + x;
            let d = dist[c];
            if mask[c] == 0 || d < 2.2 {
                continue;
            }
            let mut ge_count = 0;
            if d >= dist[c - 1] { ge_count += 1; }
            if d >= dist[c + 1] { ge_count += 1; }
            if d >= dist[c - gw] { ge_count += 1; }
            if d >= dist[c + gw] { ge_count += 1; }
            if d >= dist[c - gw - 1] { ge_count += 1; }
            if d >= dist[c - gw + 1] { ge_count += 1; }
            if d >= dist[c + gw - 1] { ge_count += 1; }
            if d >= dist[c + gw + 1] { ge_count += 1; }
            if ge_count >= 6 {
                tier2.push((d as f64 * (0.9 + 0.2 * next_rng()), x, y));
            }
        }
    }
    tier2.sort_by(|a, b| b.0.total_cmp(&a.0));

    let mut ribbons = Vec::new();
    for (_, sx, sy) in tier1.into_iter().chain(tier2) {
        let sc = sy * gw + sx;
        if mask[sc] == 0 || occupied[sc] != 0 {
            continue;
        }
        let t0x = tx[sc] as f64;
        let t0y = ty[sc] as f64;
        if t0x == 0.0 && t0y == 0.0 {
            continue;
        }
        let max_half_arc = (fig_grid_size * 0.34).min((min_len * 0.85).max(dist[sc] as f64 * 6.5));

        let trace_dir = |init_x: f64, init_y: f64| -> Vec<[f64; 2]> {
            let mut pts = Vec::new();
            let (mut cx, mut cy) = (sx as f64, sy as f64);
            let (mut px, mut py) = (init_x, init_y);
            let max_steps = (max_half_arc / ds).ceil() as usize;
            for _ in 0..max_steps {
                let [k1x, k1y] = sample_tangent(tx, ty, gw, gh, cx, cy, px, py);
                let mx = cx + k1x * ds * 0.5;
                let my = cy + k1y * ds * 0.5;
                let [k2x, k2y] = sample_tangent(tx, ty, gw, gh, mx, my, k1x, k1y);
                if k2x * px + k2y * py < 0.72 {
                    break;
                }
                let nx = cx + k2x * ds;
                let ny = cy + k2y * ds;
                let ix = round(nx) as isize;
                let iy = round(ny) as isize;
                if ix < 0 || iy < 0 || ix >= gw as isize || iy >= gh as isize {
                    break;
                }
                let nc = iy as usize * gw + ix as usize;
                if mask[nc] == 0 || occupied[nc] != 0 {
                    break;
                }
                pts.push([nx, ny]);
                cx = nx;
                cy = ny;
                px = k2x;
                py = k2y;
            }
            pts
        };

        let fwd = trace_dir(t0x, t0y);
        let mut bwd = trace_dir(-t0x, -t0y);
        bwd.reverse();
        bwd.push([sx as f64, sy as f64]);
        bwd.extend(fwd);
        let raw_pts = bwd;
        if raw_pts.len() < 4 {
            continue;
        }

        let max_probe = (max_half_w * 1.35).ceil() as usize;
        let mut raw_top = vec![0.0; raw_pts.len()];
        let mut raw_bot = vec![0.0; raw_pts.len()];
        let mut valid = vec![0u8; raw_pts.len()];
        for i in 0..raw_pts.len() {
            let p0 = raw_pts[i.saturating_sub(1)];
            let p1 = raw_pts[(i + 1).min(raw_pts.len() - 1)];
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let mut l = hypot(dx, dy);
            if l == 0.0 { l = 1.0; }
            let (nx, ny) = (-dy / l, dx / l);
            let dt = measure_clearance(mask, &occupied, gw, gh, raw_pts[i][0], raw_pts[i][1], -nx, -ny, max_probe);
            let db = measure_clearance(mask, &occupied, gw, gh, raw_pts[i][0], raw_pts[i][1], nx, ny, max_probe);
            raw_top[i] = dt;
            raw_bot[i] = db;
            valid[i] = (dt + db >= min_height * 0.55) as u8;
        }

        let (mut best_s, mut best_e, mut cur_s): (isize, isize, isize) = (-1, -1, -1);
        for i in 0..=valid.len() {
            if i < valid.len() && valid[i] != 0 {
                if cur_s == -1 { cur_s = i as isize; }
            } else if cur_s != -1 {
                if i as isize - 1 - cur_s > best_e - best_s {
                    best_s = cur_s;
                    best_e = i as isize - 1;
                }
                cur_s = -1;
            }
        }
        if best_s == -1 || best_e - best_s + 1 < 4 {
            continue;
        }

        let (bs, be) = (best_s as usize, best_e as usize);
        let mut pts = raw_pts[bs..=be].to_vec();
        let mut w_top = raw_top[bs..=be].to_vec();
        let mut w_bot = raw_bot[bs..=be].to_vec();
        let n = pts.len();

        for i in 0..n {
            let p0 = pts[i.saturating_sub(1)];
            let p1 = pts[(i + 1).min(n - 1)];
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let mut l = hypot(dx, dy);
            if l == 0.0 { l = 1.0; }
            let (nx, ny) = (-dy / l, dx / l);
            let shift = (w_bot[i] - w_top[i]) * 0.42;
            pts[i] = [pts[i][0] + nx * shift, pts[i][1] + ny * shift];
        }

        let xs = smooth_arr_1d(&pts.iter().map(|p| p[0]).collect::<Vec<_>>(), 3);
        let ys = smooth_arr_1d(&pts.iter().map(|p| p[1]).collect::<Vec<_>>(), 3);
        for i in 0..n {
            pts[i] = [xs[i], ys[i]];
        }

        let mut arc_pre = vec![0f32; n];
        let mut norms_pre = vec![[0.0, 0.0]; n];
        for i in 0..n {
            if i > 0 {
                arc_pre[i] = (arc_pre[i - 1] as f64 + hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1])) as f32;
            }
            let p0 = pts[i.saturating_sub(1)];
            let p1 = pts[(i + 1).min(n - 1)];
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let mut l = hypot(dx, dy);
            if l == 0.0 { l = 1.0; }
            norms_pre[i] = [-dy / l, dx / l];
        }
        let total_len = arc_pre[n - 1] as f64;
        if total_len < min_len {
            continue;
        }

        let max_allowed_half = max_half_w.min(total_len * 0.21);
        for i in 0..n {
            let cx = round(pts[i][0]) as isize;
            let cy = round(pts[i][1]) as isize;
            if cx < 0 || cy < 0 || cx >= gw as isize || cy >= gh as isize || mask[cy as usize * gw + cx as usize] == 0 || occupied[cy as usize * gw + cx as usize] != 0 {
                w_top[i] = 0.0;
                w_bot[i] = 0.0;
                continue;
            }
            let [nx, ny] = norms_pre[i];
            w_top[i] = max_allowed_half.min(measure_clearance(mask, &occupied, gw, gh, pts[i][0], pts[i][1], -nx, -ny, max_probe));
            w_bot[i] = max_allowed_half.min(measure_clearance(mask, &occupied, gw, gh, pts[i][0], pts[i][1], nx, ny, max_probe));
        }

        for i in 1..n {
            let seg_len = (arc_pre[i] - arc_pre[i - 1]) as f64;
            w_top[i] = w_top[i].min(w_top[i - 1] + 0.32 * seg_len);
            w_bot[i] = w_bot[i].min(w_bot[i - 1] + 0.32 * seg_len);
        }
        for i in (0..n - 1).rev() {
            let seg_len = (arc_pre[i + 1] - arc_pre[i]) as f64;
            w_top[i] = w_top[i].min(w_top[i + 1] + 0.32 * seg_len);
            w_bot[i] = w_bot[i].min(w_bot[i + 1] + 0.32 * seg_len);
        }

        for i in 1..n - 1 {
            let v1x = pts[i][0] - pts[i - 1][0];
            let v1y = pts[i][1] - pts[i - 1][1];
            let v2x = pts[i + 1][0] - pts[i][0];
            let v2y = pts[i + 1][1] - pts[i][1];
            let mut l1 = hypot(v1x, v1y);
            if l1 == 0.0 { l1 = 1.0; }
            let mut l2 = hypot(v2x, v2y);
            if l2 == 0.0 { l2 = 1.0; }
            let sin_a = (v1x * v2y - v1y * v2x).abs() / (l1 * l2);
            let kappa = sin_a / (0.5 * (l1 + l2));
            let max_r = 0.68 / (kappa + 1e-4);
            w_top[i] = w_top[i].min(max_r);
            w_bot[i] = w_bot[i].min(max_r);
        }

        for i in 0..n {
            w_top[i] *= 0.85;
            w_bot[i] *= 0.85;
        }

        let mut free_samples = 0usize;
        let mut total_samples = 0usize;
        for i in 0..n {
            let [nx, ny] = norms_pre[i];
            let checks = [
                [pts[i][0], pts[i][1]],
                [pts[i][0] - nx * w_top[i] * 0.65, pts[i][1] - ny * w_top[i] * 0.65],
                [pts[i][0] + nx * w_bot[i] * 0.65, pts[i][1] + ny * w_bot[i] * 0.65],
            ];
            for [qx, qy] in checks {
                total_samples += 1;
                let ix = round(qx) as isize;
                let iy = round(qy) as isize;
                if ix >= 0 && iy >= 0 && ix < gw as isize && iy < gh as isize {
                    let qc = iy as usize * gw + ix as usize;
                    if mask[qc] != 0 && occupied[qc] == 0 {
                        free_samples += 1;
                    }
                }
            }
        }
        if (free_samples as f64 / total_samples.max(1) as f64) < 0.95 {
            continue;
        }

        let mut heights: Vec<f64> = w_top.iter().zip(&w_bot).map(|(&t, &b)| t + b).collect();
        heights.sort_by(|a, b| a.total_cmp(b));
        let p25_h = heights[(heights.len() as f64 * 0.25).floor() as usize];
        let med_h = heights[(heights.len() as f64 * 0.5).floor() as usize];
        let max_h = heights[heights.len() - 1];
        if med_h < min_height || total_len / max_h.max(1.0) < 1.45 {
            continue;
        }

        let ddx = pts[n - 1][0] - pts[0][0];
        let ddy = pts[n - 1][1] - pts[0][1];
        if ddx < -0.18 * ddy.abs() || (ddx.abs() <= 0.18 * ddy.abs() && ddy < 0.0) {
            pts.reverse();
            let mut old_top = w_top;
            old_top.reverse();
            let mut old_bot = w_bot;
            old_bot.reverse();
            w_top = old_bot;
            w_bot = old_top;
        }

        let mut arc32 = vec![0f32; n];
        let mut norms = vec![[0.0, 0.0]; n];
        let mut top_poly = vec![[0.0, 0.0]; n];
        let mut bot_poly = vec![[0.0, 0.0]; n];
        for i in 0..n {
            if i > 0 {
                arc32[i] = (arc32[i - 1] as f64 + hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1])) as f32;
            }
            let p0 = pts[i.saturating_sub(1)];
            let p1 = pts[(i + 1).min(n - 1)];
            let dx = p1[0] - p0[0];
            let dy = p1[1] - p0[1];
            let mut l = hypot(dx, dy);
            if l == 0.0 { l = 1.0; }
            let (nx, ny) = (-dy / l, dx / l);
            norms[i] = [nx, ny];
            top_poly[i] = [pts[i][0] - nx * (w_top[i] + gap_px), pts[i][1] - ny * (w_top[i] + gap_px)];
            bot_poly[i] = [pts[i][0] + nx * (w_bot[i] + gap_px), pts[i][1] + ny * (w_bot[i] + gap_px)];
        }
        bot_poly.reverse();
        top_poly.extend(bot_poly);
        stamp_polygon(&mut occupied, gw, gh, &top_poly);

        let arc: Vec<f64> = arc32.into_iter().map(|v| v as f64).collect();
        let total_len = arc[n - 1];
        ribbons.push(Ribbon {
            pts,
            w_top,
            w_bot,
            arc,
            norms,
            total_len,
            avg_height: med_h,
            p25_h,
        });
    }
    ribbons
}

pub fn warp_ribbon_to_path(ribbon: &Ribbon, to_out: impl Fn(f64, f64) -> [f64; 2], layout: &WordLayout) -> String {
    let (pts, w_top, w_bot, arc, norms, total_len) = (&ribbon.pts, &ribbon.w_top, &ribbon.w_bot, &ribbon.arc, &ribbon.norms, ribbon.total_len);
    let n = pts.len();
    let mut parts = String::new();

    let eval_at = |s: f64| -> [f64; 6] {
        let mut lo = 0usize;
        let mut hi = n - 2;
        while lo < hi {
            let mid = (lo + hi + 1) >> 1;
            if arc[mid] <= s { lo = mid; } else { hi = mid - 1; }
        }
        let seg_len = if arc[lo + 1] - arc[lo] != 0.0 { arc[lo + 1] - arc[lo] } else { 1.0 };
        let f = ((s - arc[lo]) / seg_len).clamp(0.0, 1.0);
        let cx = pts[lo][0] + (pts[lo + 1][0] - pts[lo][0]) * f;
        let cy = pts[lo][1] + (pts[lo + 1][1] - pts[lo][1]) * f;
        let nx = norms[lo][0] + (norms[lo + 1][0] - norms[lo][0]) * f;
        let ny = norms[lo][1] + (norms[lo + 1][1] - norms[lo][1]) * f;
        let mut nl = hypot(nx, ny);
        if nl == 0.0 { nl = 1.0; }
        let t = w_top[lo] + (w_top[lo + 1] - w_top[lo]) * f;
        let b = w_bot[lo] + (w_bot[lo + 1] - w_bot[lo]) * f;
        [cx, cy, nx / nl, ny / nl, t, b]
    };

    for poly in &layout.polys {
        parts.push('M');
        for (idx, &[gx, gy]) in poly.iter().enumerate() {
            if idx > 0 {
                parts.push('L');
            }
            let u = (gx / layout.width).clamp(0.0, 1.0);
            let [cx, cy, nx, ny, t, b] = eval_at(u * total_len);
            let off = -t * (1.0 - gy) + b * gy;
            let [ox, oy] = to_out(cx + nx * off, cy + ny * off);
            push_f1(&mut parts, ox);
            parts.push(' ');
            push_f1(&mut parts, oy);
        }
        parts.push('Z');
    }
    parts
}

pub fn build_text_path_spine(ribbon: &Ribbon, raw_text: &str, idx: usize, fill_color: &str, to_out: impl Fn(f64, f64) -> [f64; 2]) -> (String, String) {
    let out_pts: Vec<[f64; 2]> = ribbon.pts.iter().map(|&[x, y]| to_out(x, y)).collect();
    let mut out_len = 0.0;
    for i in 1..out_pts.len() {
        out_len += hypot(out_pts[i][0] - out_pts[i - 1][0], out_pts[i][1] - out_pts[i - 1][1]);
    }
    let o0 = to_out(0.0, 0.0);
    let o1 = to_out(1.0, 0.0);
    let mut scale_out = hypot(o1[0] - o0[0], o1[1] - o0[1]);
    if scale_out == 0.0 { scale_out = 1.0; }
    let base_h = if ribbon.p25_h != 0.0 { ribbon.p25_h } else { ribbon.avg_height };
    let font_size = (base_h * scale_out * 0.82).max(9.0);
    let raw_chars_len = raw_text.chars().filter(|c| !c.is_whitespace()).count();
    let reps = ((out_len * 0.88) / (font_size * (raw_chars_len.max(1) as f64) * 1.15)).floor().max(1.0) as usize;
    let phrase = std::iter::repeat(raw_text).take(reps).collect::<Vec<_>>().join(" ");

    let mut d = format!("M{} {}", fmt_f1(out_pts[0][0]), fmt_f1(out_pts[0][1]));
    for i in 1..out_pts.len() - 1 {
        let mx = (out_pts[i][0] + out_pts[i + 1][0]) * 0.5;
        let my = (out_pts[i][1] + out_pts[i + 1][1]) * 0.5;
        d.push('Q');
        push_f1(&mut d, out_pts[i][0]);
        d.push(' ');
        push_f1(&mut d, out_pts[i][1]);
        d.push(' ');
        push_f1(&mut d, mx);
        d.push(' ');
        push_f1(&mut d, my);
    }
    let last = out_pts[out_pts.len() - 1];
    d.push('L');
    push_f1(&mut d, last[0]);
    d.push(' ');
    push_f1(&mut d, last[1]);

    let id = format!("tr{idx}");
    let def = format!("<path id=\"{id}\" d=\"{d}\"/>");
    let font = "'Noto Serif SC','Songti SC','SimSun','Georgia',serif";
    let text_el = format!(
        "<text fill=\"{}\" font-family=\"{}\" font-weight=\"700\" font-size=\"{}\" dominant-baseline=\"central\"><textPath href=\"#{}\" xlink:href=\"#{}\" startOffset=\"50%\" text-anchor=\"middle\">{}</textPath></text>",
        fill_color, font, fmt_f1(font_size), id, id, xml_escape(&phrase)
    );
    (def, text_el)
}
