//! C ABI for WebAssembly. The caller owns every buffer it got from `alloc`.
use crate::{net, plate, sample, style, toon, trace};
use std::slice::{from_raw_parts as r, from_raw_parts_mut as w};

/// 8-byte aligned block.
#[no_mangle]
pub extern "C" fn alloc(bytes: usize) -> *mut u64 {
    Box::into_raw(vec![0u64; bytes.div_ceil(8)].into_boxed_slice()) as *mut u64
}

/// # Safety
/// `p` and `bytes` must come from one `alloc` call.
#[no_mangle]
pub unsafe extern "C" fn free(p: *mut u64, bytes: usize) {
    drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(p, bytes.div_ceil(8))));
}

/// Classify a picture: 0 photo, 1 anime, 2 painting, 3 flat. Takes over `rgba` and frees it.
#[no_mangle]
unsafe extern "C" fn k_classify(rgba: *mut u64, iw: usize, ih: usize) -> i32 {
    let size = iw * ih * 4;
    let src = sample::Image { w: iw, h: ih, data: r(rgba as *const u8, size).into() }.classify();
    free(rgba, size);
    match src {
        sample::Source::Photo => 0,
        sample::Source::Anime => 1,
        sample::Source::Painting => 2,
        sample::Source::Flat => 3,
    }
}

/// Trace a picture. Takes over `rgba` (from `alloc`) and frees it.
/// Returns `u32 bytes, u32 length`, then UTF-8: the inks, a newline, the SVG.
#[no_mangle]
unsafe extern "C" fn k_trace(rgba: *mut u64, iw: usize, ih: usize, inks: usize, detail: f64) -> *mut u64 {
    let size = iw * ih * 4;
    let t = trace::trace(&sample::Image { w: iw, h: ih, data: r(rgba as *const u8, size).into() }, &trace::Options { inks, detail });
    free(rgba, size);
    pack_utf8(&(t.inks.join(",") + "\n"), &t.svg)
}

/// Cut-paper shards and typographic ink plate. Takes over `rgba` and `opts_ptr` (key\0val\0... UTF-8) and frees both.
/// Returns `u32 bytes, u32 length`, then UTF-8: `<primary>\t<dark>\t<gw>\t<gh>\t<palette>\n<svg>`.
#[no_mangle]
unsafe extern "C" fn k_plate(rgba: *mut u64, iw: usize, ih: usize, opts_ptr: *mut u64, opts_len: usize) -> *mut u64 {
    let size = iw * ih * 4;
    let mut o = plate::PlateOptions::default();
    if !opts_ptr.is_null() && opts_len > 0 {
        let raw = std::str::from_utf8(r(opts_ptr as *const u8, opts_len)).unwrap_or("");
        let mut it = raw.split('\0');
        while let (Some(k), Some(v)) = (it.next(), it.next()) {
            match k {
                "style" => if let Some(s) = plate::Style::parse(v) { o.style = s; },
                "source" => o.source = sample::Source::parse(v),
                "scene" => o.scene = v == "1" || v == "true",
                "width" => if let Ok(n) = v.parse() { o.width = n; },
                "height" => if let Ok(n) = v.parse() { o.height = n; },
                "bg" if !v.is_empty() => o.bg = v.to_owned(),
                "primary" => o.primary = (!v.is_empty()).then(|| v.to_owned()),
                "darkColor" => o.dark_color = (!v.is_empty()).then(|| v.to_owned()),
                "title" => o.title = v.to_owned(),
                "subtitle" => o.subtitle = v.to_owned(),
                "typoText" => o.typo_text = v.to_owned(),
                "plateGrid" => if let Ok(n) = v.parse() { o.plate_grid = n; },
                "seed" => if let Ok(n) = v.parse() { o.seed = n; },
                "crop" => if let Ok(n) = v.parse() { o.crop = n; },
                "fit" => if let Ok(n) = v.parse() { o.fit = n; },
                "tilt" => if let Ok(n) = v.parse() { o.tilt = n; },
                "axis" => if let Ok(n) = v.parse() { o.axis = n; },
                "offsetX" => if let Ok(n) = v.parse() { o.offset_x = n; },
                "offsetY" => if let Ok(n) = v.parse() { o.offset_y = n; },
                "headX" => o.head_x = if v.is_empty() { None } else { v.parse().ok() },
                "headY" => o.head_y = if v.is_empty() { None } else { v.parse().ok() },
                "roiR" => if let Ok(n) = v.parse() { o.roi_r = n; },
                "inkAmount" => if let Ok(n) = v.parse() { o.ink_amount = n; },
                "wordCount" => if let Ok(n) = v.parse() { o.word_count = n; },
                "typoDensity" => if let Ok(n) = v.parse() { o.typo_density = n; },
                "typoMinRibbon" => if let Ok(n) = v.parse() { o.typo_min_ribbon = n; },
                "slashes" => if let Ok(n) = v.parse() { o.slashes = n; },
                "symbols" => if let Ok(n) = v.parse() { o.symbols = n; },
                "dark" => if let Ok(n) = v.parse() { o.dark = n; },
                "light" => if let Ok(n) = v.parse() { o.light = n; },
                "slashAngle" => if let Ok(n) = v.parse() { o.slash_angle = n; },
                _ => {}
            }
        }
        free(opts_ptr, opts_len);
    }
    let out = plate::generate_plate(&sample::Image { w: iw, h: ih, data: r(rgba as *const u8, size).into() }, &o);
    free(rgba, size);
    let head = format!("{}\t{}\t{}\t{}\t{}\n", out.primary, out.dark, out.grid[0], out.grid[1], out.palette.join(","));
    pack_utf8(&head, &out.svg)
}

unsafe fn pack_utf8(head: &str, body: &str) -> *mut u64 {
    let len = head.len() + body.len();
    let p = alloc(8 + len);
    w(p as *mut u32, 2).copy_from_slice(&[(8 + len) as u32, len as u32]);
    let out = w((p as *mut u8).add(8), len);
    out[..head.len()].copy_from_slice(head.as_bytes());
    out[head.len()..].copy_from_slice(body.as_bytes());
    p
}

/// Photo to anime. Takes over `rgba` and `models` (scene, face, points, one after the other; from `alloc`).
/// The flag of the returned picture tells whether a face was found.
#[no_mangle]
unsafe extern "C" fn k_toon(rgba: *mut u64, iw: usize, ih: usize, models: *mut u64, bytes: usize) -> *mut u64 {
    let all = r(models as *const u8, bytes);
    let (scene, rest) = all.split_at(net::WEIGHT_BYTES);
    let (face, points) = rest.split_at(net::WEIGHT_BYTES);
    let size = iw * ih * 4;
    let t = toon::toon(&sample::Image { w: iw, h: ih, data: r(rgba as *const u8, size).into() }, &toon::Models { scene, face, points });
    free(rgba, size);
    free(models, bytes);
    hand_over(&t.image, t.face.is_some())
}

/// Returns `u32 bytes, u32 width, u32 height, u32 flag`, then RGBA.
unsafe fn hand_over(img: &sample::Image, flag: bool) -> *mut u64 {
    let p = alloc(16 + img.data.len());
    w(p as *mut u32, 4).copy_from_slice(&[16 + img.data.len() as u32, img.w as u32, img.h as u32, flag as u32]);
    w((p as *mut u8).add(16), img.data.len()).copy_from_slice(&img.data);
    p
}

/// Redraw in the anime (0) or manhwa (1) look. Takes over `rgba`; returns a picture as `k_toon` does.
#[no_mangle]
unsafe extern "C" fn k_redraw(rgba: *mut u64, iw: usize, ih: usize, look: i32, drawn: i32) -> *mut u64 {
    let size = iw * ih * 4;
    let img = sample::Image { w: iw, h: ih, data: r(rgba as *const u8, size).into() };
    let out = if look == 1 { style::manhwa(&img, drawn != 0) } else { style::anime(&img, drawn != 0) };
    free(rgba, size);
    hand_over(&out, false)
}
