//! On-demand DCT-Net portrait model manager for Totem Glyph (`/api/totem/models/*`).

use crate::{
    common,
    https::{self, Request},
};
use image::{metadata::Orientation, DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use resvg::{tiny_skia, usvg};
use serde_json::{json, Value};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
    time::Instant,
};
use totem_kernels::{
    plate::{generate, wants_toon, GenerateOptions, PlateOptions, Style},
    sample::{Image, Source},
    toon::{self, Models},
};

pub struct ModelSpec {
    pub name: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

pub const MANIFEST: [ModelSpec; 3] = [
    ModelSpec {
        name: "dctnet-anime-scene.bin",
        bytes: 2_934_150,
        sha256: "2b2c8585f969a1954539d956cac12d91b1cc7cbb1d56842b4e3cc5e6eda53d51",
    },
    ModelSpec {
        name: "dctnet-anime-face.bin",
        bytes: 2_934_150,
        sha256: "611cd667d89c7645e1866fafd240688f290a451804e72bba083f31d1bc8fc365",
    },
    ModelSpec {
        name: "face-points.bin",
        bytes: 1_770_022,
        sha256: "5da3094435b2a1c8468e3826c9bcae024610a69a6874f5264459cf38ce6b14b3",
    },
];

const DEFAULT_BASE_URL: &str = "https://raw.githubusercontent.com/TerryYu12/totem-glyph/v2.0.0/assets/models";

#[derive(Clone)]
struct TaskState {
    state: String,
    downloading: bool,
    current_file: String,
    active_bytes: u64,
    error: String,
}

impl Default for TaskState {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            downloading: false,
            current_file: String::new(),
            active_bytes: 0,
            error: String::new(),
        }
    }
}

pub struct TotemModels {
    dir: PathBuf,
    base_url: String,
    task: Mutex<TaskState>,
    cancel: AtomicBool,
    fontdb: Mutex<Option<Arc<fontdb::Database>>>,
}

fn sha256_hex(bytes: &[u8]) -> Result<String, String> {
    let digest = common::sha256(bytes)?;
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn part_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.part"))
}

fn is_file_ready(dir: &Path, spec: &ModelSpec) -> bool {
    fs::metadata(dir.join(spec.name)).is_ok_and(|m| m.is_file() && m.len() == spec.bytes)
}

impl TotemModels {
    pub fn new(local_appdata: &Path) -> Self {
        Self {
            dir: local_appdata.join("XiaoyuToolbox").join("models").join("totem"),
            base_url: DEFAULT_BASE_URL.into(),
            task: Mutex::new(TaskState::default()),
            cancel: AtomicBool::new(false),
            fontdb: Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with_dir_and_base(dir: PathBuf, base_url: String) -> Self {
        Self {
            dir,
            base_url,
            task: Mutex::new(TaskState::default()),
            cancel: AtomicBool::new(false),
            fontdb: Mutex::new(None),
        }
    }

    fn fontdb(&self) -> Arc<fontdb::Database> {
        let mut slot = self.fontdb.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(db) = &*slot {
            return Arc::clone(db);
        }
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let arc = Arc::new(db);
        *slot = Some(Arc::clone(&arc));
        arc
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn status(&self) -> Value {
        let total_bytes: u64 = MANIFEST.iter().map(|m| m.bytes).sum();
        let mut ready_bytes = 0u64;
        let mut ready_count = 0usize;
        let mut files = Vec::with_capacity(MANIFEST.len());

        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).clone();

        for spec in &MANIFEST {
            let ready = is_file_ready(&self.dir, spec);
            let partial = if !ready {
                fs::metadata(part_path(&self.dir, spec.name))
                    .ok()
                    .filter(|m| m.is_file())
                    .map_or(0, |m| m.len().min(spec.bytes))
            } else {
                0
            };
            if ready {
                ready_bytes += spec.bytes;
                ready_count += 1;
            } else if task.downloading && task.current_file == spec.name {
                ready_bytes += task.active_bytes.min(spec.bytes);
            } else {
                ready_bytes += partial;
            }
            files.push(json!({
                "name": spec.name,
                "bytes": spec.bytes,
                "ready": ready,
                "partial_bytes": partial,
            }));
        }

        let all_ready = ready_count == MANIFEST.len();
        let state = if task.downloading {
            if task.state == "verifying" { "verifying" } else { "downloading" }
        } else if all_ready {
            "ready"
        } else if task.state == "error" && !task.error.is_empty() {
            "error"
        } else {
            "missing"
        };

        let progress = if all_ready {
            1.0
        } else if total_bytes > 0 {
            (ready_bytes as f64 / total_bytes as f64).clamp(0.0, 0.999)
        } else {
            0.0
        };

        json!({
            "ok": true,
            "state": state,
            "ready": all_ready,
            "dir": self.dir.to_string_lossy(),
            "total_bytes": total_bytes,
            "downloaded_bytes": if all_ready { total_bytes } else { ready_bytes },
            "downloading": task.downloading,
            "progress": progress,
            "current_file": task.current_file,
            "error": if all_ready { "" } else { task.error.as_str() },
            "files": files,
        })
    }

    pub fn start_download(self: &Arc<Self>) -> (u16, Value) {
        if MANIFEST.iter().all(|m| is_file_ready(&self.dir, m)) {
            return (200, self.status());
        }
        {
            let mut task = self.task.lock().unwrap_or_else(|e| e.into_inner());
            if task.downloading {
                return (200, self.status());
            }
            self.cancel.store(false, SeqCst);
            task.downloading = true;
            task.state = "downloading".into();
            task.current_file.clear();
            task.active_bytes = 0;
            task.error.clear();
        }

        let mgr = Arc::clone(self);
        thread::spawn(move || mgr.run_download());
        (200, self.status())
    }

    pub fn cancel(&self) -> (u16, Value) {
        self.cancel.store(true, SeqCst);
        let mut task = self.task.lock().unwrap_or_else(|e| e.into_inner());
        if !task.downloading {
            task.state = "idle".into();
            task.error.clear();
        }
        (200, json!({"ok": true}))
    }

    pub fn delete_models(&self) -> (u16, Value) {
        self.cancel.store(true, SeqCst);
        for spec in &MANIFEST {
            let _ = fs::remove_file(self.dir.join(spec.name));
            let _ = fs::remove_file(part_path(&self.dir, spec.name));
        }
        let mut task = self.task.lock().unwrap_or_else(|e| e.into_inner());
        if !task.downloading {
            *task = TaskState::default();
        }
        (200, json!({"ok": true}))
    }

    pub fn convert(&self, body: &Value) -> (u16, Value) {
        let input_raw = body["input_path"].as_str().map(str::trim).unwrap_or("");
        if input_raw.is_empty() {
            return (400, json!({"ok": false, "error": "input_path 必填"}));
        }
        let input_path = Path::new(input_raw);
        if !input_path.is_file() {
            return (400, json!({"ok": false, "error": format!("找不到输入图片：{}", input_path.display())}));
        }
        let style_raw = body["style"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("original");
        let Some(style) = Style::parse(style_raw) else {
            return (400, json!({"ok": false, "error": "style 仅支持 original / anime / manhwa / shards / words"}));
        };
        let format_raw = body["format"].as_str().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("svg").to_ascii_lowercase();
        if format_raw != "svg" && format_raw != "png" {
            return (400, json!({"ok": false, "error": "format 仅支持 svg 或 png"}));
        }

        let (src_w, src_h, rgba) = match decode_image(input_path) {
            Ok(v) => v,
            Err(e) => return (400, json!({"ok": false, "error": e})),
        };
        let output_path = body["output_path"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_output_path(input_path, style, &format_raw));
        if let Some(parent) = output_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Err(e) = fs::create_dir_all(parent) {
                return (500, json!({"ok": false, "error": format!("创建输出目录失败：{e}")}));
            }
        }

        let source_opt = body["source"].as_str().and_then(|s| if s.trim().is_empty() || s.trim() == "auto" { None } else { Source::parse(s.trim()) });
        let mut plate = PlateOptions::default();
        plate.style = style;
        plate.source = source_opt;
        if let Some(v) = body["width"].as_u64() { plate.width = (v as usize).clamp(120, 4096); }
        if let Some(v) = body["height"].as_u64() { plate.height = (v as usize).clamp(120, 4096); }
        if let Some(v) = body["bg"].as_str().and_then(sanitize_hex) { plate.bg = v; }
        if let Some(v) = body["primary"].as_str().and_then(sanitize_hex) { plate.primary = Some(v); }
        if let Some(v) = body["title"].as_str() { plate.title = v.to_owned(); }
        if let Some(v) = body["subtitle"].as_str() { plate.subtitle = v.to_owned(); }
        if let Some(v) = body["typo_text"].as_str() { plate.typo_text = v.to_owned(); }
        if let Some(v) = body["seed"].as_u64() { plate.seed = (v as u32).max(1); }
        if let Some(v) = body["crop"].as_f64() { plate.crop = v.clamp(0.2, 1.0); }
        if let Some(v) = body["fit"].as_f64() { plate.fit = v.clamp(0.3, 1.0); }
        if let Some(v) = body["tilt"].as_f64() { plate.tilt = v.clamp(-30.0, 30.0); }
        if let Some(v) = body["head_x"].as_f64() { plate.head_x = Some(v.clamp(0.0, 1.0)); }
        if let Some(v) = body["head_y"].as_f64() { plate.head_y = Some(v.clamp(0.0, 1.0)); }
        if let Some(v) = body["ink_amount"].as_f64() { plate.ink_amount = v.clamp(0.15, 0.7); }
        if let Some(v) = body["word_count"].as_u64() { plate.word_count = (v as usize).clamp(0, 40); }
        if let Some(v) = body["slashes"].as_f64() { plate.slashes = v.clamp(0.0, 8.0); }
        if let Some(v) = body["symbols"].as_f64() { plate.symbols = v.clamp(0.0, 20.0); }
        if let Some(v) = body["dark"].as_f64() { plate.dark = v.clamp(0.05, 0.5); }
        if let Some(v) = body["light"].as_f64() { plate.light = v.clamp(0.05, 0.4); }

        let gen_opts = GenerateOptions {
            style,
            inks: body["inks"].as_u64().map(|n| (n as usize).clamp(2, 64)),
            detail: body["detail"].as_f64().map(|d| d.clamp(0.0, 1.0)),
            plate,
        };

        let t0 = Instant::now();
        let src_img = Image { w: src_w, h: src_h, data: (&rgba).into() };
        let mut warning = String::new();
        let mut drawn: Option<(usize, usize, Vec<u8>)> = None;
        if wants_toon(&src_img, style, source_opt) {
            if MANIFEST.iter().all(|m| is_file_ready(&self.dir, m)) {
                match (
                    fs::read(self.dir.join(MANIFEST[0].name)),
                    fs::read(self.dir.join(MANIFEST[1].name)),
                    fs::read(self.dir.join(MANIFEST[2].name)),
                ) {
                    (Ok(scene), Ok(face), Ok(points)) => {
                        let res = toon::toon(&src_img, &Models { scene: &scene, face: &face, points: &points });
                        drawn = Some((res.image.w, res.image.h, res.image.data.into_owned()));
                    }
                    _ => warning = "人像模型读取失败，已按原照片处理".into(),
                }
            } else {
                warning = "人像漫画化模型未下载，已按原照片处理（可先调用 POST /api/totem/models/download）".into();
            }
        }

        let drawn_img = drawn.as_ref().map(|(w, h, data)| Image { w: *w, h: *h, data: data.into() });
        let out = generate(&src_img, &gen_opts, drawn_img.as_ref());

        let (out_w, out_h, written_bytes) = if format_raw == "svg" {
            let bytes = out.svg.as_bytes();
            if let Err(e) = write_atomic(&output_path, bytes) {
                return (500, json!({"ok": false, "error": format!("写入 SVG 失败：{e}")}));
            }
            (src_w as u32, src_h as u32, bytes.len())
        } else {
            let (pw, ph, png_rgba) = match rasterize_svg_png(&out.svg, self.fontdb()) {
                Ok(v) => v,
                Err(e) => return (500, json!({"ok": false, "error": format!("栅格化 PNG 失败：{e}")})),
            };
            let tmp = output_path.with_extension("xy-tmp.png");
            if let Err(e) = image::save_buffer_with_format(&tmp, &png_rgba, pw, ph, image::ColorType::Rgba8, ImageFormat::Png) {
                return (500, json!({"ok": false, "error": format!("写入 PNG 失败：{e}")}));
            }
            if let Err(e) = replace_file(&tmp, &output_path) {
                let _ = fs::remove_file(&tmp);
                return (500, json!({"ok": false, "error": format!("保存 PNG 失败：{e}")}));
            }
            let len = fs::metadata(&output_path).map(|m| m.len() as usize).unwrap_or(0);
            (pw, ph, len)
        };

        (200, json!({
            "ok": true,
            "output_path": output_path.to_string_lossy(),
            "format": format_raw,
            "style": style.as_str(),
            "width": out_w,
            "height": out_h,
            "palette": out.palette,
            "bytes": written_bytes,
            "elapsed_ms": t0.elapsed().as_millis() as u64,
            "warning": warning,
        }))
    }

    fn run_download(self: &Arc<Self>) {
        if let Err(e) = fs::create_dir_all(&self.dir) {
            self.finish_err(format!("创建模型目录失败: {e}"));
            return;
        }
        for spec in &MANIFEST {
            if self.cancel.load(SeqCst) {
                self.finish_cancelled();
                return;
            }
            if is_file_ready(&self.dir, spec) {
                continue;
            }
            {
                let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
                t.state = "downloading".into();
                t.current_file = spec.name.into();
                t.active_bytes = 0;
            }
            if let Err(err) = self.download_one(spec) {
                if self.cancel.load(SeqCst) {
                    self.finish_cancelled();
                } else {
                    self.finish_err(err);
                }
                return;
            }
        }
        let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
        t.downloading = false;
        t.state = "ready".into();
        t.current_file.clear();
        t.active_bytes = 0;
        t.error.clear();
    }

    fn finish_err(&self, msg: String) {
        let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
        t.downloading = false;
        t.state = "error".into();
        t.current_file.clear();
        t.active_bytes = 0;
        t.error = msg;
    }

    fn finish_cancelled(&self) {
        let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
        t.downloading = false;
        t.state = "idle".into();
        t.current_file.clear();
        t.active_bytes = 0;
        t.error.clear();
    }

    fn download_one(&self, spec: &ModelSpec) -> Result<(), String> {
        let url = format!("{}/{}", self.base_url.trim_end_matches('/'), spec.name);
        let final_path = self.dir.join(spec.name);
        let part = part_path(&self.dir, spec.name);
        let routes: &[bool] = if url.starts_with("http://127.0.0.1") || url.starts_with("http://localhost") {
            &[false]
        } else {
            &[true, false]
        };

        let mut last_err = String::new();
        let mut downloaded = false;

        'routes: for &proxy in routes {
            for whole in [false, true] {
                if self.cancel.load(SeqCst) {
                    return Err("已取消".into());
                }
                let have = if whole {
                    0
                } else {
                    fs::metadata(&part).ok().filter(|m| m.is_file()).map_or(0, |m| m.len())
                };
                if have == spec.bytes {
                    downloaded = true;
                    break 'routes;
                }
                let range = format!("bytes={have}-");
                let headers = [("User-Agent", "XiaoyuToolbox/3.0"), ("Range", range.as_str())];
                let req = Request {
                    url: &url,
                    headers: &headers[..if have > 0 { 2 } else { 1 }],
                    body: None,
                    timeout_ms: 25_000,
                    proxy,
                };
                let mut stream = match https::open(&req) {
                    Ok(s) => s,
                    Err(e) => {
                        last_err = format!("{}: {}", spec.name, e);
                        break;
                    }
                };
                match stream.status {
                    200 | 206 => {}
                    416 => {
                        if have >= spec.bytes {
                            downloaded = true;
                            break 'routes;
                        }
                        let _ = fs::remove_file(&part);
                        continue;
                    }
                    code => {
                        last_err = format!("{} 下载失败: HTTP {code}", spec.name);
                        break;
                    }
                }
                let resumed = stream.status == 206 && have > 0;
                let mut got = if resumed { have } else { 0 };
                let mut out = fs::OpenOptions::new()
                    .create(true)
                    .write(true)
                    .append(resumed)
                    .truncate(!resumed)
                    .open(&part)
                    .map_err(|e| format!("写入 {} 失败: {e}", part.display()))?;

                let mut buf = vec![0u8; 64 * 1024];
                loop {
                    if self.cancel.load(SeqCst) {
                        return Err("已取消".into());
                    }
                    match stream.read(&mut buf) {
                        Ok(0) => {
                            out.flush().map_err(|e| format!("刷新 {} 失败: {e}", spec.name))?;
                            drop(out);
                            if got == spec.bytes {
                                downloaded = true;
                                break 'routes;
                            }
                            last_err = format!("{} 长度不符（预期 {}，实得 {got}）", spec.name, spec.bytes);
                            let _ = fs::remove_file(&part);
                            break;
                        }
                        Ok(n) => {
                            out.write_all(&buf[..n]).map_err(|e| format!("写入 {} 失败: {e}", spec.name))?;
                            got += n as u64;
                            if got > spec.bytes {
                                let _ = fs::remove_file(&part);
                                last_err = format!("{} 超出预期大小", spec.name);
                                break;
                            }
                            let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
                            t.active_bytes = got;
                        }
                        Err(e) => {
                            last_err = format!("读取 {} 中断: {e}", spec.name);
                            break;
                        }
                    }
                }
            }
        }

        if !downloaded {
            return Err(if last_err.is_empty() {
                format!("{} 下载失败", spec.name)
            } else {
                last_err
            });
        }

        {
            let mut t = self.task.lock().unwrap_or_else(|e| e.into_inner());
            t.state = "verifying".into();
        }
        let bytes = fs::read(&part).map_err(|e| format!("校验读取 {} 失败: {e}", spec.name))?;
        if bytes.len() as u64 != spec.bytes {
            let _ = fs::remove_file(&part);
            return Err(format!("{} 校验大小不符", spec.name));
        }
        let actual_hash = sha256_hex(&bytes)?;
        if actual_hash != spec.sha256 {
            let _ = fs::remove_file(&part);
            return Err(format!("{} SHA-256 校验失败", spec.name));
        }
        if let Err(e) = fs::rename(&part, &final_path) {
            // If target already existed from a partial state, try replacing
            let _ = fs::remove_file(&final_path);
            fs::rename(&part, &final_path).map_err(|_| io::Error::new(e.kind(), format!("保存 {} 失败: {e}", spec.name)).to_string())?;
        }
        Ok(())
    }
}

const MAX_PIXELS: f64 = 8_000_000.0;

fn sanitize_hex(raw: &str) -> Option<String> {
    let s = raw.trim().strip_prefix('#').unwrap_or(raw.trim());
    if s.len() == 6 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(format!("#{}", s.to_ascii_lowercase()))
    } else {
        None
    }
}

fn default_output_path(input: &Path, style: Style, ext: &str) -> PathBuf {
    let stem = input.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("totem");
    let parent = input.parent().unwrap_or_else(|| Path::new(""));
    parent.join(format!("{stem}-{}.{ext}", style.as_str()))
}

fn decode_image(path: &Path) -> Result<(usize, usize, Vec<u8>), String> {
    let bytes = fs::read(path).map_err(|e| format!("无法读取图片：{e}"))?;
    let reader = ImageReader::new(io::Cursor::new(&bytes))
        .with_guessed_format()
        .map_err(|e| format!("识别图片格式失败：{e}"))?;
    let mut decoder = reader.into_decoder().map_err(|_| "这个文件不是能打开的图片".to_owned())?;
    let orient = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut dyn_img = DynamicImage::from_decoder(decoder).map_err(|_| "图片解码失败".to_owned())?;
    dyn_img.apply_orientation(orient);

    let (w, h) = (dyn_img.width() as f64, dyn_img.height() as f64);
    if w < 8.0 || h < 8.0 {
        return Err("图片尺寸太小（需至少 8×8）".into());
    }
    let pixels = w * h;
    if pixels > MAX_PIXELS {
        let k = (MAX_PIXELS / pixels).sqrt();
        let nw = (w * k).round().max(1.0) as u32;
        let nh = (h * k).round().max(1.0) as u32;
        dyn_img = dyn_img.resize_exact(nw, nh, image::imageops::FilterType::Lanczos3);
    }
    let rgba = dyn_img.to_rgba8();
    Ok((rgba.width() as usize, rgba.height() as usize, rgba.into_raw()))
}

fn rasterize_svg_png(svg: &str, fontdb: Arc<fontdb::Database>) -> Result<(u32, u32, Vec<u8>), String> {
    let opt = usvg::Options { fontdb, ..Default::default() };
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

fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("xy-tmp");
    fs::write(&tmp, bytes)?;
    if let Err(e) = replace_file(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn replace_file(tmp: &Path, dst: &Path) -> io::Result<()> {
    match fs::rename(tmp, dst) {
        Ok(()) => Ok(()),
        Err(e) => {
            if dst.exists() {
                let _ = fs::remove_file(dst);
                fs::rename(tmp, dst)
            } else {
                Err(e)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader},
        net::TcpListener,
        time::{Duration, Instant},
    };

    #[test]
    fn status_detects_missing_ready_and_deletes_only_manifest() {
        let dir = std::env::temp_dir().join(format!("xy-totem-mod-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mgr = TotemModels::new(&dir);
        let st = mgr.status();
        assert_eq!(st["ready"], false);
        assert_eq!(st["state"], "missing");

        fs::create_dir_all(mgr.dir()).unwrap();
        for spec in &MANIFEST {
            fs::write(mgr.dir().join(spec.name), vec![0u8; spec.bytes as usize]).unwrap();
        }
        fs::write(mgr.dir().join("keep.txt"), b"keep").unwrap();
        let st = mgr.status();
        assert_eq!(st["ready"], true);
        assert_eq!(st["state"], "ready");

        mgr.delete_models();
        assert_eq!(mgr.status()["ready"], false);
        assert!(mgr.dir().join("keep.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sha256_hex_matches_known_digest() {
        assert_eq!(
            sha256_hex(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn mock_http_download_verifies_and_resumes_part() {
        let dir = std::env::temp_dir().join(format!("xy-totem-dl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let payload = b"hello-totem-model-payload";
        let hash = sha256_hex(payload).unwrap();
        assert_eq!(hash.len(), 64);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let payloads: Vec<(&'static str, Vec<u8>)> = MANIFEST
            .iter()
            .map(|m| (m.name, vec![42u8; m.bytes as usize]))
            .collect();
        // Pre-seed all 3 files with exact real hashes? Use real bytes only in a sub-test, OR verify Range + 200 on local server
        // by seeding 2 files as ready and testing error on wrong sha256 vs resume on part.
        let p_clone = payloads.clone();
        thread::spawn(move || {
            for stream in listener.incoming().take(4).flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut req_line = String::new();
                let _ = reader.read_line(&mut req_line);
                let mut range_from = 0usize;
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                    if let Some(v) = h.to_ascii_lowercase().strip_prefix("range: bytes=") {
                        if let Some(n) = v.trim().strip_suffix('-') {
                            range_from = n.parse().unwrap_or(0);
                        }
                    }
                }
                let path = req_line.split_whitespace().nth(1).unwrap_or("/");
                let name = path.trim_start_matches('/');
                if let Some((_, bytes)) = p_clone.iter().find(|(n, _)| *n == name) {
                    let mut s = stream;
                    if range_from > 0 && range_from < bytes.len() {
                        let slice = &bytes[range_from..];
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                            slice.len(),
                            range_from,
                            bytes.len() - 1,
                            bytes.len()
                        );
                        let _ = s.write_all(hdr.as_bytes());
                        let _ = s.write_all(slice);
                    } else {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        );
                        let _ = s.write_all(hdr.as_bytes());
                        let _ = s.write_all(bytes);
                    }
                }
            }
        });

        let mgr = Arc::new(TotemModels::with_dir_and_base(dir.clone(), format!("http://127.0.0.1:{port}")));
        // Mark first 2 files ready and pre-write partial for 3rd so Range resume is exercised;
        // dummy bytes will intentionally trigger SHA-256 mismatch error after download!
        for spec in &MANIFEST[..2] {
            fs::write(mgr.dir().join(spec.name), vec![42u8; spec.bytes as usize]).unwrap();
        }
        fs::write(part_path(mgr.dir(), MANIFEST[2].name), vec![42u8; 1024]).unwrap();

        let (code, _) = mgr.start_download();
        assert_eq!(code, 200);
        let deadline = Instant::now() + Duration::from_secs(5);
        let final_st = loop {
            let st = mgr.status();
            if st["downloading"] == false {
                break st;
            }
            assert!(Instant::now() < deadline, "download did not finish");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(final_st["state"], "error");
        assert!(final_st["error"].as_str().unwrap_or("").contains("SHA-256"));
        assert!(!part_path(mgr.dir(), MANIFEST[2].name).exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn convert_writes_svg_and_png() {
        let dir = std::env::temp_dir().join(format!("xy-totem-conv-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let src_png = dir.join("sample.png");
        let mut buf = vec![0u8; 32 * 32 * 4];
        for (i, px) in buf.chunks_exact_mut(4).enumerate() {
            let x = i % 32;
            px.copy_from_slice(if x < 16 { &[32, 40, 64, 255] } else { &[240, 240, 224, 255] });
        }
        image::save_buffer_with_format(&src_png, &buf, 32, 32, image::ColorType::Rgba8, ImageFormat::Png).unwrap();

        let mgr = TotemModels::new(&dir);
        let out_svg = dir.join("out.svg");
        let (c1, r1) = mgr.convert(&json!({
            "input_path": src_png.to_string_lossy(),
            "output_path": out_svg.to_string_lossy(),
            "style": "original",
            "format": "svg",
            "inks": 4
        }));
        assert_eq!(c1, 200, "svg convert: {r1}");
        assert!(fs::read_to_string(&out_svg).unwrap().contains("<svg"));

        let out_png = dir.join("out.png");
        let (c2, r2) = mgr.convert(&json!({
            "input_path": src_png.to_string_lossy(),
            "output_path": out_png.to_string_lossy(),
            "style": "shards",
            "format": "png",
            "title": "TEST",
            "width": 240,
            "height": 320
        }));
        assert_eq!(c2, 200, "png convert: {r2}");
        let png_bytes = fs::read(&out_png).unwrap();
        assert!(png_bytes.starts_with(b"\x89PNG"));

        let _ = fs::remove_dir_all(&dir);
    }
}
