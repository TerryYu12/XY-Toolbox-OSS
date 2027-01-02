//! Native UI controller and background worker for Totem Glyph (page 22).

use super::{settings, MainWindow};
use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use resvg::{tiny_skia, usvg};
use serde_json::Value;
use slint::{ComponentHandle, Global, Rgba8Pixel, SharedPixelBuffer, Weak};
use std::{
    fs,
    io::Cursor,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc, Condvar, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use totem_kernels::{
    plate::{generate, GenerateOptions, PlateOptions, Style},
    sample::{Image, Source},
    toon::{self, Models},
};

const MAX_PIXELS: f64 = 8_000_000.0;
const PREVIEW_MAX_EDGE: f32 = 1200.0;

#[derive(Clone)]
struct SourcePic {
    name: String,
    w: usize,
    h: usize,
    rgba: Vec<u8>,
    orig_preview: (u32, u32, Vec<u8>),
}

#[derive(Clone, Debug)]
pub struct RenderParams {
    pub style_idx: i32,
    pub inks: i32,
    pub detail_pct: i32,
    pub source_idx: i32,
    pub size_idx: i32,
    pub title: String,
    pub subtitle: String,
    pub typo_text: String,
    pub primary_hex: String,
    pub primary_auto: bool,
    pub bg_hex: String,
    pub crop_pct: i32,
    pub fit_pct: i32,
    pub tilt_deg: i32,
    pub head_x_pct: i32,
    pub head_y_pct: i32,
    pub ink_amount_pct: i32,
    pub word_count: i32,
    pub slashes: i32,
    pub symbols: i32,
    pub dark_pct: i32,
    pub light_pct: i32,
    pub seed: i32,
}

#[derive(Default)]
struct Pending {
    clear: bool,
    new_source: Option<SourcePic>,
    render: Option<(u64, RenderParams)>,
}

struct WorkerMemo {
    source: Option<SourcePic>,
    drawn: Option<(usize, usize, Vec<u8>)>,
    last_svg: Option<String>,
    last_style: Style,
    last_svg_preview: Option<(u32, u32, Vec<u8>)>,
    fontdb: Option<Arc<fontdb::Database>>,
}

impl Default for WorkerMemo {
    fn default() -> Self {
        Self {
            source: None,
            drawn: None,
            last_svg: None,
            last_style: Style::Original,
            last_svg_preview: None,
            fontdb: None,
        }
    }
}

pub struct TotemController {
    ui: Weak<MainWindow>,
    port: u16,
    demo: bool,
    pending: Arc<(Mutex<Pending>, Condvar)>,
    memo: Arc<Mutex<WorkerMemo>>,
    job_seq: Arc<std::sync::atomic::AtomicU64>,
    polling_models: Arc<AtomicBool>,
}

impl TotemController {
    pub fn on_enter(&self, ui: &MainWindow) {
        self.refresh_models(ui);
    }

    pub fn clear(&self, ui: &MainWindow) {
        let (lock, cv) = &*self.pending;
        {
            let mut p = lock.lock().unwrap_or_else(|e| e.into_inner());
            p.clear = true;
            p.new_source = None;
            p.render = None;
            cv.notify_one();
        }
        let s = crate::TotemState::get(ui);
        s.set_has_image(false);
        s.set_image_name(Default::default());
        s.set_image_info(Default::default());
        s.set_preview_image(slint::Image::default());
        s.set_show_original(false);
        s.set_busy(false);
        s.set_can_export(false);
        s.set_status_warn(false);
        s.set_status_text("选择或粘贴一张图片开始转换".into());
    }

    pub fn refresh_models(&self, ui: &MainWindow) {
        if self.demo {
            let s = crate::TotemState::get(ui);
            s.set_models_ready(false);
            s.set_models_downloading(false);
            s.set_models_status("演示模式（人像模型未加载）".into());
            return;
        }
        let port = self.port;
        let weak = ui.as_weak();
        let polling = Arc::clone(&self.polling_models);
        thread::spawn(move || {
            let http = settings::client(10);
            if let Ok((200, v)) = settings::get_json(&http, port, "/api/totem/models/status") {
                apply_model_json_async(&weak, &v);
                if v["downloading"].as_bool() == Some(true) {
                    ensure_model_poll(weak, port, polling);
                }
            }
        });
    }
}

pub fn install(ui: &MainWindow, port: u16, demo: bool) -> Arc<TotemController> {
    let pending = Arc::new((Mutex::new(Pending::default()), Condvar::new()));
    let memo = Arc::new(Mutex::new(WorkerMemo::default()));
    let job_seq = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let polling_models = Arc::new(AtomicBool::new(false));

    let ctrl = Arc::new(TotemController {
        ui: ui.as_weak(),
        port,
        demo,
        pending: Arc::clone(&pending),
        memo: Arc::clone(&memo),
        job_seq: Arc::clone(&job_seq),
        polling_models: Arc::clone(&polling_models),
    });

    // Spawn dedicated coalescing render thread with an 8 MiB stack for contour fitting
    {
        let weak = ui.as_weak();
        let pending_w = Arc::clone(&pending);
        let memo_w = Arc::clone(&memo);
        let seq_w = Arc::clone(&job_seq);
        let _ = thread::Builder::new()
            .name("totem-worker".into())
            .stack_size(8 * 1024 * 1024)
            .spawn(move || worker_loop(weak, pending_w, memo_w, seq_w));
    }

    let s = crate::TotemState::get(ui);
    sync_color_swatches(&s);

    {
        let c = Arc::clone(&ctrl);
        s.on_pick_image(move || {
            let c = Arc::clone(&c);
            thread::spawn(move || {
                match crate::dash_cards::pick_image_file_blocking() {
                    Ok(Some(path)) => match load_image_from_path(&path) {
                        Ok(pic) => apply_new_picture(c, pic),
                        Err(e) => report_load_error(&c.ui, &e),
                    },
                    Ok(None) => {}
                    Err(e) => report_load_error(&c.ui, &e),
                }
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_paste_image(move || {
            let c = Arc::clone(&c);
            thread::spawn(move || match read_clipboard_image_blocking() {
                Ok(Some(pic)) => apply_new_picture(c, pic),
                Ok(None) => report_load_error(&c.ui, "剪贴板里没有图片或图片文件。"),
                Err(e) => report_load_error(&c.ui, &e),
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_clear_image(move || {
            if let Some(u) = c.ui.upgrade() {
                c.clear(&u);
            }
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_select_style(move |idx| {
            let Some(u) = c.ui.upgrade() else { return };
            let st = crate::TotemState::get(&u);
            st.set_style_idx(idx);
            st.set_style_hint(style_hint(idx).into());
            let (def_inks, def_detail) = if idx == 0 { (32, 60) } else { (20, 20) };
            st.set_inks(def_inks);
            st.set_detail_pct(def_detail);
            st.set_show_original(false);
            schedule_render(&c, &u);
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_params_changed(move || {
            let Some(u) = c.ui.upgrade() else { return };
            let st = crate::TotemState::get(&u);
            sync_color_swatches(&st);
            st.set_show_original(false);
            schedule_render(&c, &u);
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_reset_primary(move || {
            let Some(u) = c.ui.upgrade() else { return };
            let st = crate::TotemState::get(&u);
            st.set_primary_auto(true);
            st.set_show_original(false);
            schedule_render(&c, &u);
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_next_seed(move || {
            let Some(u) = c.ui.upgrade() else { return };
            let st = crate::TotemState::get(&u);
            st.set_seed(st.get_seed() + 1);
            st.set_show_original(false);
            schedule_render(&c, &u);
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_toggle_compare(move || {
            let Some(u) = c.ui.upgrade() else { return };
            let st = crate::TotemState::get(&u);
            if !st.get_has_image() {
                return;
            }
            let show_orig = !st.get_show_original();
            st.set_show_original(show_orig);
            let m = c.memo.lock().unwrap_or_else(|e| e.into_inner());
            let target = if show_orig {
                m.source.as_ref().map(|p| &p.orig_preview)
            } else {
                m.last_svg_preview.as_ref()
            };
            if let Some((w, h, px)) = target {
                st.set_preview_image(rgba_slice_to_slint(*w, *h, px));
            }
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_export_svg(move || {
            let c = Arc::clone(&c);
            let (svg, default_name) = {
                let m = c.memo.lock().unwrap_or_else(|e| e.into_inner());
                let Some(svg) = m.last_svg.clone() else { return };
                let stem = m.source.as_ref().map_or("totem", |s| s.name.as_str());
                let name = format!("{stem}-{}.svg", m.last_style.as_str());
                (svg, name)
            };
            thread::spawn(move || {
                match save_file_dialog_blocking(
                    &default_name,
                    "SVG 矢量图 (*.svg)\0*.svg\0所有文件 (*.*)\0*.*\0\0",
                    "导出 SVG",
                    "svg",
                ) {
                    Ok(Some(path)) => match write_atomic(&path, svg.as_bytes()) {
                        Ok(()) => report_info(&c.ui, &format!("已导出 SVG：{}", path.display())),
                        Err(e) => report_load_error(&c.ui, &format!("导出 SVG 失败：{e}")),
                    },
                    Ok(None) => {}
                    Err(e) => report_load_error(&c.ui, &e),
                }
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_export_png(move || {
            let c = Arc::clone(&c);
            let (svg, default_name, fontdb_opt) = {
                let mut m = c.memo.lock().unwrap_or_else(|e| e.into_inner());
                let Some(svg) = m.last_svg.clone() else { return };
                let stem = m.source.as_ref().map_or("totem", |s| s.name.as_str());
                let name = format!("{stem}-{}.png", m.last_style.as_str());
                let fontdb = ensure_fontdb(&mut m.fontdb);
                (svg, name, fontdb)
            };
            thread::spawn(move || {
                let path = match save_file_dialog_blocking(
                    &default_name,
                    "PNG 图片 (*.png)\0*.png\0所有文件 (*.*)\0*.*\0\0",
                    "导出 PNG",
                    "png",
                ) {
                    Ok(Some(p)) => p,
                    Ok(None) => return,
                    Err(e) => return report_load_error(&c.ui, &e),
                };
                report_info(&c.ui, "正在导出全分辨率 PNG…");
                match rasterize_svg_png(&svg, fontdb_opt) {
                    Ok((w, h, rgba)) => {
                        match image::save_buffer_with_format(&path, &rgba, w, h, image::ColorType::Rgba8, ImageFormat::Png) {
                            Ok(()) => report_info(&c.ui, &format!("已导出 PNG ({w}×{h})：{}", path.display())),
                            Err(e) => report_load_error(&c.ui, &format!("写入 PNG 失败：{e}")),
                        }
                    }
                    Err(e) => report_load_error(&c.ui, &format!("栅格化 PNG 失败：{e}")),
                }
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_download_models(move || {
            if c.demo {
                report_load_error(&c.ui, "演示模式不可下载模型。");
                return;
            }
            let port = c.port;
            let weak = c.ui.clone();
            let polling = Arc::clone(&c.polling_models);
            thread::spawn(move || {
                let http = settings::client(15);
                if let Ok((200, v)) = settings::post_json(&http, port, "/api/totem/models/download", &serde_json::json!({})) {
                    apply_model_json_async(&weak, &v);
                    ensure_model_poll(weak, port, polling);
                }
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_cancel_models(move || {
            if c.demo {
                return;
            }
            let port = c.port;
            let weak = c.ui.clone();
            thread::spawn(move || {
                let http = settings::client(10);
                let _ = settings::post_json(&http, port, "/api/totem/models/cancel", &serde_json::json!({}));
                if let Ok((200, v)) = settings::get_json(&http, port, "/api/totem/models/status") {
                    apply_model_json_async(&weak, &v);
                }
            });
        });
    }

    {
        let c = Arc::clone(&ctrl);
        s.on_refresh_models(move || {
            if let Some(u) = c.ui.upgrade() {
                c.refresh_models(&u);
            }
        });
    }

    ctrl
}

fn style_hint(idx: i32) -> &'static str {
    match idx {
        0 => "画面不变，转成干净的矢量色块。",
        1 => "平涂加细线。真人照片会先把脸重画成日漫样子，要多等几秒。",
        2 => "保留本人长相，平涂加细线。",
        3 => "两三种颜色的色块、斜切留白和符号。真人照片会先转日漫。",
        4 => "单色版画，字长在阴影里。真人照片会先转日漫。",
        _ => "",
    }
}

fn style_from_idx(idx: i32) -> Style {
    match idx {
        1 => Style::Anime,
        2 => Style::Manhwa,
        3 => Style::Shards,
        4 => Style::Words,
        _ => Style::Original,
    }
}

fn style_label(style: Style) -> &'static str {
    match style {
        Style::Original => "原样转矢量",
        Style::Anime => "日漫",
        Style::Manhwa => "韩漫",
        Style::Shards => "日漫碎片",
        Style::Words => "日漫文字",
    }
}

fn apply_new_picture(c: Arc<TotemController>, pic: SourcePic) {
    let info = format!("{}×{}", pic.w, pic.h);
    let name = pic.name.clone();
    let preview = pic.orig_preview.clone();
    let c_render = Arc::clone(&c);
    let _ = slint::invoke_from_event_loop(move || {
        let Some(u) = c_render.ui.upgrade() else { return };
        let st = crate::TotemState::get(&u);
        st.set_has_image(true);
        st.set_image_name(name.into());
        st.set_image_info(info.into());
        st.set_show_original(false);
        st.set_can_export(false);
        st.set_crop_pct(100);
        st.set_primary_auto(true);
        st.set_head_x_pct(50);
        st.set_head_y_pct(10);
        st.set_preview_image(rgba_slice_to_slint(preview.0, preview.1, &preview.2));

        let params = read_params(&st);
        let seq = c_render.job_seq.fetch_add(1, Relaxed) + 1;
        st.set_busy(true);
        st.set_status_warn(false);
        st.set_status_text("正在转换…".into());
        let (lock, cv) = &*c_render.pending;
        let mut p = lock.lock().unwrap_or_else(|e| e.into_inner());
        p.clear = false;
        p.new_source = Some(pic);
        p.render = Some((seq, params));
        cv.notify_one();
    });
}

fn schedule_render(c: &Arc<TotemController>, ui: &MainWindow) {
    let st = crate::TotemState::get(ui);
    if !st.get_has_image() {
        return;
    }
    let params = read_params(&st);
    let seq = c.job_seq.fetch_add(1, Relaxed) + 1;
    st.set_busy(true);
    st.set_status_warn(false);
    st.set_status_text("正在转换…".into());
    let (lock, cv) = &*c.pending;
    let mut p = lock.lock().unwrap_or_else(|e| e.into_inner());
    p.render = Some((seq, params));
    cv.notify_one();
}

fn read_params(st: &crate::TotemState<'_>) -> RenderParams {
    RenderParams {
        style_idx: st.get_style_idx(),
        inks: st.get_inks(),
        detail_pct: st.get_detail_pct(),
        source_idx: st.get_source_idx(),
        size_idx: st.get_size_idx(),
        title: st.get_title().to_string(),
        subtitle: st.get_subtitle().to_string(),
        typo_text: st.get_typo_text().to_string(),
        primary_hex: st.get_primary_hex().to_string(),
        primary_auto: st.get_primary_auto(),
        bg_hex: st.get_bg_hex().to_string(),
        crop_pct: st.get_crop_pct(),
        fit_pct: st.get_fit_pct(),
        tilt_deg: st.get_tilt_deg(),
        head_x_pct: st.get_head_x_pct(),
        head_y_pct: st.get_head_y_pct(),
        ink_amount_pct: st.get_ink_amount_pct(),
        word_count: st.get_word_count(),
        slashes: st.get_slashes(),
        symbols: st.get_symbols(),
        dark_pct: st.get_dark_pct(),
        light_pct: st.get_light_pct(),
        seed: st.get_seed(),
    }
}

fn build_generate_options(p: &RenderParams) -> GenerateOptions {
    let style = style_from_idx(p.style_idx);
    let source = match p.source_idx {
        1 => Some(Source::Photo),
        2 => Some(Source::Anime),
        _ => None,
    };
    let (width, height) = match p.size_idx {
        1 => (1200, 1600),
        2 => (1200, 1200),
        3 => (1600, 1000),
        _ => (1080, 1920),
    };
    let bg = sanitize_hex(&p.bg_hex).unwrap_or_else(|| "#fdfcf8".into());
    let primary = if p.primary_auto {
        None
    } else {
        sanitize_hex(&p.primary_hex)
    };
    GenerateOptions {
        style,
        inks: Some(p.inks.clamp(2, 64) as usize),
        detail: Some((p.detail_pct as f64 / 100.0).clamp(0.0, 1.0)),
        plate: PlateOptions {
            style,
            source,
            width,
            height,
            bg,
            primary,
            title: p.title.clone(),
            subtitle: p.subtitle.clone(),
            typo_text: p.typo_text.clone(),
            seed: p.seed.max(1) as u32,
            crop: (p.crop_pct as f64 / 100.0).clamp(0.2, 1.0),
            fit: (p.fit_pct as f64 / 100.0).clamp(0.3, 1.0),
            tilt: p.tilt_deg.clamp(-30, 30) as f64,
            head_x: Some((p.head_x_pct as f64 / 100.0).clamp(0.0, 1.0)),
            head_y: Some((p.head_y_pct as f64 / 100.0).clamp(0.0, 1.0)),
            ink_amount: (p.ink_amount_pct as f64 / 100.0).clamp(0.15, 0.7),
            word_count: p.word_count.clamp(0, 40) as usize,
            slashes: p.slashes.clamp(0, 8) as f64,
            symbols: p.symbols.clamp(0, 20) as f64,
            dark: (p.dark_pct as f64 / 100.0).clamp(0.05, 0.5),
            light: (p.light_pct as f64 / 100.0).clamp(0.05, 0.4),
            ..Default::default()
        },
    }
}

fn take_pending_job(p: &mut Pending) -> (bool, Option<SourcePic>, Option<(u64, RenderParams)>) {
    (std::mem::take(&mut p.clear), p.new_source.take(), p.render.take())
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知内部异常".into()
    }
}

fn worker_loop(
    ui: Weak<MainWindow>,
    pending: Arc<(Mutex<Pending>, Condvar)>,
    memo: Arc<Mutex<WorkerMemo>>,
    job_seq: Arc<std::sync::atomic::AtomicU64>,
) {
    loop {
        let (clear, new_source, render) = {
            let (lock, cv) = &*pending;
            let mut p = lock.lock().unwrap_or_else(|e| e.into_inner());
            while !p.clear && p.new_source.is_none() && p.render.is_none() {
                p = cv.wait(p).unwrap_or_else(|e| e.into_inner());
            }
            take_pending_job(&mut p)
        };

        if clear {
            let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
            *m = WorkerMemo::default();
            continue;
        }

        if let Some(src) = new_source {
            let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
            m.source = Some(src);
            m.drawn = None;
            m.last_svg = None;
            m.last_svg_preview = None;
        }

        let Some((seq, params)) = render else { continue };
        let memo_job = Arc::clone(&memo);
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let (src_opt, mut drawn_opt, fontdb) = {
                let mut m = memo_job.lock().unwrap_or_else(|e| e.into_inner());
                let fdb = ensure_fontdb(&mut m.fontdb);
                (m.source.clone(), m.drawn.clone(), fdb)
            };
            let Some(src) = src_opt else { return Ok(None) };

            let t0 = Instant::now();
            let gen_opts = build_generate_options(&params);
            let src_img = Image {
                w: src.w,
                h: src.h,
                data: (&src.rgba).into(),
            };
            let mut warning = String::new();
            let need_toon = totem_kernels::plate::wants_toon(&src_img, gen_opts.style, gen_opts.plate.source);
            if need_toon && drawn_opt.is_none() {
                match load_local_models() {
                    Ok(Some((scene, face, points))) => {
                        let models = Models {
                            scene: &scene,
                            face: &face,
                            points: &points,
                        };
                        let res = toon::toon(&src_img, &models);
                        let d = (res.image.w, res.image.h, res.image.data.into_owned());
                        let mut m = memo_job.lock().unwrap_or_else(|e| e.into_inner());
                        if m.source.as_ref().is_some_and(|s| s.w == src.w && s.h == src.h) {
                            m.drawn = Some(d.clone());
                        }
                        drawn_opt = Some(d);
                    }
                    Ok(None) => {
                        warning = "未下载人像漫画化模型，已按原照片处理（点击左侧下载可启用真人转日漫）".into();
                    }
                    Err(e) => {
                        warning = format!("人像模型读取失败，已按原照片处理：{e}");
                    }
                }
            }

            let drawn_img = if need_toon {
                drawn_opt.as_ref().map(|(w, h, data)| Image {
                    w: *w,
                    h: *h,
                    data: data.into(),
                })
            } else {
                None
            };

            let out = generate(&src_img, &gen_opts, drawn_img.as_ref());
            let elapsed_ms = t0.elapsed().as_millis();
            let prev = rasterize_svg_preview(&out.svg, fontdb)?;
            Ok::<_, String>(Some((out, gen_opts.style, params.primary_auto, elapsed_ms, warning, prev)))
        }));

        match run {
            Ok(Ok(None)) => {}
            Ok(Ok(Some((out, style, auto_primary, elapsed_ms, warning, (pw, ph, rgba))))) => {
                {
                    let mut m = memo.lock().unwrap_or_else(|e| e.into_inner());
                    m.last_svg = Some(out.svg.clone());
                    m.last_style = style;
                    m.last_svg_preview = Some((pw, ph, rgba.clone()));
                }
                let palette_len = out.palette.len();
                let svg_kb = out.svg.len() / 1024;
                let primary = out.primary;
                let ui_w = ui.clone();
                let seq_ref = Arc::clone(&job_seq);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(u) = ui_w.upgrade() else { return };
                    let st = crate::TotemState::get(&u);
                    if !st.get_has_image() {
                        st.set_busy(false);
                        return;
                    }
                    if seq_ref.load(Relaxed) == seq {
                        st.set_busy(false);
                    }
                    st.set_can_export(true);
                    if auto_primary {
                        if let Some(hex) = primary {
                            st.set_primary_hex(hex.into());
                            sync_color_swatches(&st);
                        }
                    }
                    if !st.get_show_original() {
                        st.set_preview_image(rgba_slice_to_slint(pw, ph, &rgba));
                    }
                    if !warning.is_empty() {
                        st.set_status_warn(true);
                        st.set_status_text(warning.into());
                    } else {
                        st.set_status_warn(false);
                        st.set_status_text(
                            format!(
                                "{} · {} 色 · {} KB · {:.1} 秒",
                                style_label(style),
                                palette_len,
                                svg_kb,
                                elapsed_ms as f64 / 1000.0
                            )
                            .into(),
                        );
                    }
                });
            }
            Ok(Err(err)) => {
                let ui_w = ui.clone();
                let seq_ref = Arc::clone(&job_seq);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(u) = ui_w.upgrade() else { return };
                    let st = crate::TotemState::get(&u);
                    if seq_ref.load(Relaxed) == seq || !st.get_has_image() {
                        st.set_busy(false);
                    }
                    st.set_status_warn(true);
                    st.set_status_text(format!("预览渲染失败：{err}").into());
                });
            }
            Err(payload) => {
                let msg = panic_text(payload);
                let ui_w = ui.clone();
                let seq_ref = Arc::clone(&job_seq);
                let _ = slint::invoke_from_event_loop(move || {
                    let Some(u) = ui_w.upgrade() else { return };
                    let st = crate::TotemState::get(&u);
                    if seq_ref.load(Relaxed) == seq || !st.get_has_image() {
                        st.set_busy(false);
                    }
                    st.set_status_warn(true);
                    st.set_status_text(format!("转换异常：{msg}").into());
                });
            }
        }
    }
}

fn ensure_fontdb(slot: &mut Option<Arc<fontdb::Database>>) -> Arc<fontdb::Database> {
    if let Some(db) = slot {
        return Arc::clone(db);
    }
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    let arc = Arc::new(db);
    *slot = Some(Arc::clone(&arc));
    arc
}

fn rasterize_svg_preview(svg: &str, fontdb: Arc<fontdb::Database>) -> Result<(u32, u32, Vec<u8>), String> {
    let opt = usvg::Options {
        fontdb,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| e.to_string())?;
    let size = tree.size();
    let max_dim = size.width().max(size.height()).max(1.0);
    let scale = if max_dim > PREVIEW_MAX_EDGE {
        PREVIEW_MAX_EDGE / max_dim
    } else {
        1.0
    };
    let w = ((size.width() * scale).round() as u32).max(1);
    let h = ((size.height() * scale).round() as u32).max(1);
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("无法创建预览画布")?;
    pixmap.fill(tiny_skia::Color::WHITE);
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    Ok((w, h, pixmap.take()))
}

fn rasterize_svg_png(svg: &str, fontdb: Arc<fontdb::Database>) -> Result<(u32, u32, Vec<u8>), String> {
    let opt = usvg::Options {
        fontdb,
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &opt).map_err(|e| e.to_string())?;
    let size = tree.size();
    let w = (size.width().round() as u32).max(1);
    let h = (size.height().round() as u32).max(1);
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or("无法创建导出画布")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut pixmap.as_mut());
    let mut data = pixmap.take();
    for px in data.chunks_exact_mut(4) {
        let a = px[3];
        if a > 0 && a < 255 {
            let af = a as f32 / 255.0;
            px[0] = ((px[0] as f32 / af).round() as u32).min(255) as u8;
            px[1] = ((px[1] as f32 / af).round() as u32).min(255) as u8;
            px[2] = ((px[2] as f32 / af).round() as u32).min(255) as u8;
        }
    }
    Ok((w, h, data))
}

fn load_local_models() -> Result<Option<(Vec<u8>, Vec<u8>, Vec<u8>)>, String> {
    let Some(local) = std::env::var_os("LOCALAPPDATA") else {
        return Ok(None);
    };
    let dir = PathBuf::from(local).join("XiaoyuToolbox").join("models").join("totem");
    let names = [
        ("dctnet-anime-scene.bin", 2_934_150u64),
        ("dctnet-anime-face.bin", 2_934_150u64),
        ("face-points.bin", 1_770_022u64),
    ];
    for (name, expected_len) in names {
        let p = dir.join(name);
        let Ok(meta) = fs::metadata(&p) else {
            return Ok(None);
        };
        if !meta.is_file() || meta.len() != expected_len {
            return Ok(None);
        }
    }
    let scene = fs::read(dir.join(names[0].0)).map_err(|e| e.to_string())?;
    let face = fs::read(dir.join(names[1].0)).map_err(|e| e.to_string())?;
    let points = fs::read(dir.join(names[2].0)).map_err(|e| e.to_string())?;
    Ok(Some((scene, face, points)))
}

fn load_image_from_path(path: &Path) -> Result<SourcePic, String> {
    let bytes = fs::read(path).map_err(|e| format!("无法读取图片：{e}"))?;
    let name = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("totem")
        .to_owned();
    decode_image_bytes(name, &bytes)
}

fn decode_image_bytes(name: String, bytes: &[u8]) -> Result<SourcePic, String> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| format!("识别图片格式失败：{e}"))?;
    let mut decoder = reader.into_decoder().map_err(|_| "这个文件不是能打开的图片。".to_owned())?;
    let orient = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut dyn_img = DynamicImage::from_decoder(decoder).map_err(|_| "图片解码失败。".to_owned())?;
    dyn_img.apply_orientation(orient);

    let (w, h) = (dyn_img.width() as f64, dyn_img.height() as f64);
    if w < 8.0 || h < 8.0 {
        return Err("图片尺寸太小（需至少 8×8）。".into());
    }
    let pixels = w * h;
    if pixels > MAX_PIXELS {
        let k = (MAX_PIXELS / pixels).sqrt();
        let nw = (w * k).round().max(1.0) as u32;
        let nh = (h * k).round().max(1.0) as u32;
        dyn_img = dyn_img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3);
    }

    let rgba_img = dyn_img.to_rgba8();
    let (rw, rh) = (rgba_img.width(), rgba_img.height());
    let prev_img = if rw.max(rh) > PREVIEW_MAX_EDGE as u32 {
        let k = PREVIEW_MAX_EDGE as f64 / rw.max(rh) as f64;
        let pw = (rw as f64 * k).round().max(1.0) as u32;
        let ph = (rh as f64 * k).round().max(1.0) as u32;
        DynamicImage::ImageRgba8(rgba_img.clone())
            .resize_exact(pw, ph, image::imageops::FilterType::Triangle)
            .to_rgba8()
    } else {
        rgba_img.clone()
    };
    let (pw, ph) = (prev_img.width(), prev_img.height());

    Ok(SourcePic {
        name,
        w: rw as usize,
        h: rh as usize,
        rgba: rgba_img.into_raw(),
        orig_preview: (pw, ph, prev_img.into_raw()),
    })
}

fn rgba_slice_to_slint(w: u32, h: u32, pixels: &[u8]) -> slint::Image {
    let expected = (w as usize).saturating_mul(h as usize).saturating_mul(4);
    if w == 0 || h == 0 || pixels.len() != expected {
        return slint::Image::default();
    }
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(pixels, w, h);
    slint::Image::from_rgba8(buf)
}

fn report_load_error(ui: &Weak<MainWindow>, msg: &str) {
    let ui = ui.clone();
    let msg = msg.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui.upgrade() {
            let st = crate::TotemState::get(&u);
            st.set_busy(false);
            st.set_status_warn(true);
            st.set_status_text(msg.into());
        }
    });
}

fn report_info(ui: &Weak<MainWindow>, msg: &str) {
    let ui = ui.clone();
    let msg = msg.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui.upgrade() {
            let st = crate::TotemState::get(&u);
            st.set_status_warn(false);
            st.set_status_text(msg.into());
        }
    });
}

fn apply_model_json_async(ui: &Weak<MainWindow>, v: &Value) {
    let ready = v["ready"].as_bool() == Some(true);
    let downloading = v["downloading"].as_bool() == Some(true);
    let progress = v["progress"].as_f64().unwrap_or(0.0) as f32;
    let state = v["state"].as_str().unwrap_or("missing");
    let err = v["error"].as_str().unwrap_or("");
    let cur = v["current_file"].as_str().unwrap_or("");
    let status = if ready {
        "人像漫画化模型已就绪（7.3 MB）".to_owned()
    } else if state == "verifying" {
        format!("正在校验 {cur}…")
    } else if downloading {
        format!("正在下载人像模型 {:.0}%…", progress * 100.0)
    } else if state == "error" && !err.is_empty() {
        format!("模型下载失败：{err}")
    } else {
        "未下载人像模型（真人转日漫需约 7.3 MB；插画/原样免下载）".to_owned()
    };
    let ui = ui.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(u) = ui.upgrade() {
            let st = crate::TotemState::get(&u);
            st.set_models_ready(ready);
            st.set_models_downloading(downloading);
            st.set_models_progress(progress);
            st.set_models_status(status.into());
        }
    });
}

fn ensure_model_poll(ui: Weak<MainWindow>, port: u16, polling: Arc<AtomicBool>) {
    if polling.swap(true, Relaxed) {
        return;
    }
    thread::spawn(move || {
        let http = settings::client(10);
        loop {
            thread::sleep(Duration::from_millis(500));
            let Ok((200, v)) = settings::get_json(&http, port, "/api/totem/models/status") else {
                break;
            };
            apply_model_json_async(&ui, &v);
            if v["downloading"].as_bool() != Some(true) {
                break;
            }
        }
        polling.store(false, Relaxed);
    });
}

pub fn sanitize_hex(raw: &str) -> Option<String> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("#{}", s.to_ascii_lowercase()))
    } else {
        None
    }
}

fn parse_slint_color(hex: &str) -> Option<slint::Color> {
    let clean = sanitize_hex(hex)?;
    let n = u32::from_str_radix(&clean[1..], 16).ok()?;
    Some(slint::Color::from_rgb_u8(((n >> 16) & 255) as u8, ((n >> 8) & 255) as u8, (n & 255) as u8))
}

fn sync_color_swatches(st: &crate::TotemState<'_>) {
    if let Some(c) = parse_slint_color(st.get_primary_hex().as_str()) {
        st.set_primary_preview(c);
    }
    if let Some(c) = parse_slint_color(st.get_bg_hex().as_str()) {
        st.set_bg_preview(c);
    }
}

pub fn wrap_dib_to_bmp(dib: &[u8]) -> Option<Vec<u8>> {
    if dib.len() < 40 {
        return None;
    }
    let bi_size = u32::from_le_bytes(dib[0..4].try_into().ok()?);
    if bi_size < 12 {
        return None;
    }
    let bpp = if bi_size >= 16 {
        u16::from_le_bytes(dib[14..16].try_into().ok()?)
    } else {
        u16::from_le_bytes(dib[10..12].try_into().ok()?)
    };
    let compression = if bi_size >= 20 {
        u32::from_le_bytes(dib[16..20].try_into().ok()?)
    } else {
        0
    };
    let clr_used = if bi_size >= 36 {
        u32::from_le_bytes(dib[32..36].try_into().ok()?)
    } else {
        0
    };
    let palette_entries = if clr_used > 0 {
        clr_used
    } else if bpp <= 8 {
        1u32 << bpp
    } else {
        0
    };
    let extra_masks = if bi_size == 40 && compression == 3 { 12 } else { 0 };
    let offset = 14u32.checked_add(bi_size)?.checked_add(palette_entries * 4)?.checked_add(extra_masks)?;
    let total = 14u32.checked_add(u32::try_from(dib.len()).ok()?)?;

    let mut out = Vec::with_capacity(total as usize);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&offset.to_le_bytes());
    out.extend_from_slice(dib);
    Some(out)
}

fn read_clipboard_image_blocking() -> Result<Option<SourcePic>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::System::{
            DataExchange::{CloseClipboard, GetClipboardData, OpenClipboard},
            Memory::{GlobalLock, GlobalSize, GlobalUnlock},
        };
        use windows_sys::Win32::UI::Shell::DragQueryFileW;

        struct ClipGuard;
        impl Drop for ClipGuard {
            fn drop(&mut self) {
                unsafe { CloseClipboard(); }
            }
        }

        let opened = (0..10).any(|i| {
            if i > 0 {
                thread::sleep(Duration::from_millis(10));
            }
            unsafe { OpenClipboard(std::ptr::null_mut()) != 0 }
        });
        if !opened {
            return Err("无法打开系统剪贴板，请重试。".into());
        }
        let _guard = ClipGuard;

        // 1) Try CF_HDROP (copied image file from Explorer)
        const CF_HDROP: u32 = 15;
        let hdrop = unsafe { GetClipboardData(CF_HDROP) };
        if !hdrop.is_null() {
            let count = unsafe { DragQueryFileW(hdrop as _, u32::MAX, std::ptr::null_mut(), 0) };
            if count > 0 {
                let len = unsafe { DragQueryFileW(hdrop as _, 0, std::ptr::null_mut(), 0) };
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    unsafe { DragQueryFileW(hdrop as _, 0, buf.as_mut_ptr(), buf.len() as u32) };
                    let path = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len as usize]));
                    if path.is_file() {
                        return load_image_from_path(&path).map(Some);
                    }
                }
            }
        }

        // 2) Try CF_DIB (bitmap image)
        const CF_DIB: u32 = 8;
        let handle = unsafe { GetClipboardData(CF_DIB) };
        if handle.is_null() {
            return Ok(None);
        }
        let size = unsafe { GlobalSize(handle) };
        let ptr = unsafe { GlobalLock(handle) };
        if ptr.is_null() || size < 40 {
            if !ptr.is_null() {
                unsafe { GlobalUnlock(handle); }
            }
            return Ok(None);
        }
        let dib = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), size).to_vec() };
        unsafe { GlobalUnlock(handle); }

        let Some(bmp) = wrap_dib_to_bmp(&dib) else {
            return Ok(None);
        };
        let dyn_img = image::load_from_memory_with_format(&bmp, ImageFormat::Bmp)
            .map_err(|e| format!("剪贴板图片解码失败：{e}"))?;
        let rgba_img = dyn_img.to_rgba8();
        let (w, h) = (rgba_img.width(), rgba_img.height());
        let prev = if w.max(h) > PREVIEW_MAX_EDGE as u32 {
            let k = PREVIEW_MAX_EDGE as f64 / w.max(h) as f64;
            let pw = (w as f64 * k).round().max(1.0) as u32;
            let ph = (h as f64 * k).round().max(1.0) as u32;
            DynamicImage::ImageRgba8(rgba_img.clone())
                .resize_exact(pw, ph, image::imageops::FilterType::Triangle)
                .to_rgba8()
        } else {
            rgba_img.clone()
        };
        let (pw, ph) = (prev.width(), prev.height());
        Ok(Some(SourcePic {
            name: "clipboard".into(),
            w: w as usize,
            h: h as usize,
            rgba: rgba_img.into_raw(),
            orig_preview: (pw, ph, prev.into_raw()),
        }))
    }
    #[cfg(not(windows))]
    {
        Ok(None)
    }
}

fn save_file_dialog_blocking(default_name: &str, filter: &str, title: &str, def_ext: &str) -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetSaveFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST,
        };
        let filter_w: Vec<u16> = filter.encode_utf16().collect();
        let title_w: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let ext_w: Vec<u16> = def_ext.encode_utf16().chain([0]).collect();
        let mut file_buf = vec![0u16; 32_768];
        for (i, ch) in default_name.encode_utf16().take(file_buf.len() - 1).enumerate() {
            file_buf[i] = ch;
        }
        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter_w.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file_buf.as_mut_ptr();
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = title_w.as_ptr();
        ofn.lpstrDefExt = ext_w.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        if unsafe { GetSaveFileNameW(&mut ofn) } == 0 {
            return Ok(None);
        }
        let end = file_buf.iter().position(|&c| c == 0).unwrap_or(file_buf.len());
        if end == 0 {
            return Ok(None);
        }
        Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(&file_buf[..end]))))
    }
    #[cfg(not(windows))]
    {
        let _ = (default_name, filter, title, def_ext);
        Err("当前平台不支持原生保存文件对话框".into())
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("xy-tmp");
    fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    if fs::rename(&tmp, path).is_err() {
        let _ = fs::remove_file(path);
        fs::rename(&tmp, path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_hex_accepts_six_digits_and_rejects_bad() {
        assert_eq!(sanitize_hex("#70CACD"), Some("#70cacd".into()));
        assert_eq!(sanitize_hex("fdfcf8"), Some("#fdfcf8".into()));
        assert_eq!(sanitize_hex("#fff"), None);
        assert_eq!(sanitize_hex("red"), None);
    }

    #[test]
    fn wrap_dib_to_bmp_computes_offset_for_bitfields_and_palette() {
        let mut dib = vec![0u8; 40 + 12 + 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        dib[16..20].copy_from_slice(&3u32.to_le_bytes()); // BI_BITFIELDS
        let bmp = wrap_dib_to_bmp(&dib).unwrap();
        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(u32::from_le_bytes(bmp[2..6].try_into().unwrap()), (14 + dib.len()) as u32);
        assert_eq!(u32::from_le_bytes(bmp[10..14].try_into().unwrap()), 14 + 40 + 12);
    }

    #[test]
    fn build_generate_options_maps_styles_and_clamps_ranges() {
        let p = RenderParams {
            style_idx: 4,
            inks: 99,
            detail_pct: 50,
            source_idx: 2,
            size_idx: 1,
            title: "JIYU".into(),
            subtitle: "SUB".into(),
            typo_text: "".into(),
            primary_hex: "#70CACD".into(),
            primary_auto: false,
            bg_hex: "bad".into(),
            crop_pct: 60,
            fit_pct: 80,
            tilt_deg: -10,
            head_x_pct: 50,
            head_y_pct: 21,
            ink_amount_pct: 42,
            word_count: 24,
            slashes: 3,
            symbols: 9,
            dark_pct: 20,
            light_pct: 20,
            seed: 7,
        };
        let opts = build_generate_options(&p);
        assert_eq!(opts.style, Style::Words);
        assert_eq!(opts.inks, Some(64));
        assert_eq!(opts.plate.source, Some(Source::Anime));
        assert_eq!((opts.plate.width, opts.plate.height), (1200, 1600));
        assert_eq!(opts.plate.bg, "#fdfcf8");
        assert_eq!(opts.plate.primary.as_deref(), Some("#70cacd"));
    }

    #[test]
    fn pending_clear_flag_resets_after_take() {
        let mut p = Pending { clear: true, ..Default::default() };
        let (clear, _, _) = take_pending_job(&mut p);
        assert!(clear);
        assert!(!p.clear);
    }
}
