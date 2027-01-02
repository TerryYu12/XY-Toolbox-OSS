//! Local translation models: finding, downloading, starting and stopping them (`local_model_manager.py`, `/api/translate/local/*`).
use crate::{gguf::{self, Header}, https::{self, Request}, py, translate::{self, set, unquote, Translator}};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, io::{self, Read, Write}, os::windows::process::CommandExt, path::{Path, PathBuf}, process::{Child, Command, Stdio}, sync::{atomic::{AtomicBool, AtomicU64, Ordering::SeqCst}, Arc, LazyLock, Mutex, MutexGuard}, thread, time::{Duration, Instant}};
use windows_sys::Win32::System::{SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX}, Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW}};

/// Prompt profiles, recommended models and the llama.cpp release used when GitHub cannot be asked.
static TABLES: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("local_models.json")).expect("built-in table"));
const RUNTIME: &str = "llama-server.exe";
const BUSY: [&str; 4] = ["queued", "downloading", "verifying", "extracting"];
type Reply = (u16, Value);

fn refuse(status: u16, error: impl ToString) -> Reply { (status, json!({"ok": false, "error": error.to_string()})) }
fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
fn field(body: &Value, key: &str) -> String { py::text(&body[key]).trim().into() }
fn gb(bytes: u64) -> f64 { bytes as f64 / (1u64 << 30) as f64 }
/// With the separators of Windows, as `str(Path(...))`.
fn shown(p: &Path) -> String { p.components().collect::<PathBuf>().to_string_lossy().into_owned() }
fn file_name(p: &Path) -> String { p.file_name().unwrap_or_default().to_string_lossy().into_owned() }
fn has_extension(p: &Path, wanted: &str) -> bool { p.extension().is_some_and(|e| e.eq_ignore_ascii_case(wanted)) }
/// The real location, also of a file that does not exist in a folder that does.
fn resolve(p: &Path) -> PathBuf {
    let whole = std::path::absolute(p).unwrap_or_else(|_| p.into());
    let real = fs::canonicalize(&whole).or_else(|_| Ok::<_, io::Error>(fs::canonicalize(whole.parent().ok_or(io::ErrorKind::NotFound)?)?.join(whole.file_name().ok_or(io::ErrorKind::NotFound)?))).unwrap_or(whole);
    let text = real.to_string_lossy();
    match (text.strip_prefix(r"\\?\UNC\"), text.strip_prefix(r"\\?\")) { (Some(share), _) => format!(r"\\{share}").into(), (_, Some(plain)) => plain.into(), _ => real }
}
fn same(p: &Path) -> String { resolve(p).to_string_lossy().to_lowercase() }

/// Runs a console program without a window; `None` when it fails or takes too long.
fn output(program: &str, args: &[&str], env: &[(&str, &str)], limit: Duration) -> Option<String> {
    let mut child = Command::new(program).args(args).envs(env.iter().copied()).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let mut pipe = child.stdout.take()?;
    let reader = thread::spawn(move || { let mut out = Vec::new(); let _ = pipe.read_to_end(&mut out); out });
    let end = Instant::now() + limit;
    let ok = loop {
        match child.try_wait() { Ok(Some(status)) => break status.success(), Ok(None) if Instant::now() < end => thread::sleep(Duration::from_millis(20)), _ => { let _ = child.kill(); let _ = child.wait(); break false; } }
    };
    if !ok { return None; }
    Some(String::from_utf8_lossy(&reader.join().ok()?).into_owned())
}

fn hardware() -> Value {
    static FOUND: LazyLock<Value> = LazyLock::new(detect);
    FOUND.clone()
}
fn detect() -> Value {
    // SAFETY: `dwLength` tells the size of the structure, which holds only numbers.
    let ram = unsafe { let mut m: MEMORYSTATUSEX = std::mem::zeroed(); m.dwLength = size_of::<MEMORYSTATUSEX>() as u32; if GlobalMemoryStatusEx(&mut m) != 0 { m.ullTotalPhys } else { 0 } };
    let (mut name, mut vram, mut vendor) = (String::new(), 0.0, "none");
    if let Some(line) = output("nvidia-smi", &["--query-gpu=name,memory.total", "--format=csv,noheader,nounits"], &[], Duration::from_secs(3)).and_then(|t| t.trim().lines().next().map(str::to_owned)) {
        let mut parts = line.split(',').map(str::trim);
        name = parts.next().unwrap_or("").into();
        vendor = "nvidia";
        vram = parts.next().and_then(|m| m.parse::<f64>().ok()).map_or(0.0, |m| py::round(m / 1024.0, 1));
    }
    if name.is_empty() {
        let ask = "[Console]::OutputEncoding=[Text.Encoding]::UTF8; Get-CimInstance Win32_VideoController | Where-Object { $_.Name -and $_.Name -notlike '*Basic Display*' } | Select-Object Name, AdapterRAM | ConvertTo-Json -Compress";
        let rows = output("powershell", &["-NoProfile", "-Command", ask], &[], Duration::from_secs(4)).and_then(|t| serde_json::from_str::<Value>(t.trim()).ok());
        let rows = match rows { Some(Value::Array(a)) => a, Some(v) => vec![v], None => vec![] };
        let mut best: Option<&Value> = None;
        for row in rows.iter().filter(|r| !field(r, "Name").is_empty()) { if best.is_none_or(|b| py::int(&row["AdapterRAM"]) > py::int(&b["AdapterRAM"])) { best = Some(row); } }
        if let Some(best) = best {
            name = field(best, "Name");
            let low = name.to_lowercase();
            let any = |names: &[&str]| names.iter().any(|n| low.contains(n));
            vendor = if any(&["nvidia", "geforce", "rtx"]) { "nvidia" } else if any(&["amd", "radeon"]) { "amd" } else if any(&["intel"]) { "intel" } else { "other" };
            vram = py::round(gb(py::int(&best["AdapterRAM"]).max(0) as u64), 1);
        }
    }
    json!({"ram_gb": py::round(gb(ram), 1), "cpu_cores": thread::available_parallelism().map_or(4, |n| n.get()), "gpu_name": name, "short_gpu": short_gpu(&name), "vram_gb": vram, "vendor": vendor,
        "recommended_backend": if vendor == "none" { "cpu" } else { "vulkan" }})
}
fn short_gpu(name: &str) -> String {
    static BRAND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\b(NVIDIA|GeForce|AMD|Radeon|Intel\(R\)|Corporation|GPU)\b").unwrap());
    let short = BRAND.replace_all(name, "").split_whitespace().collect::<Vec<_>>().join(" ");
    if short.is_empty() { name.into() } else { short }
}
fn fit(model: &Value, hw: &Value) -> &'static str {
    let number = |v: &Value, default: f64| v.as_f64().filter(|n| *n != 0.0).unwrap_or(default);
    let (vram, ram, need, size) = (number(&hw["vram_gb"], 0.0), number(&hw["ram_gb"], 0.0), number(&model["vram_gb"], 4.0), number(&model["size_gb"], 2.5));
    if hw["vendor"] != "none" && vram > 0.0 {
        return if vram >= need + 1.0 || (vram >= need && size <= vram * 0.75) { "recommended" } else if vram >= need || ram >= need * 2.0 { "ok" } else { "tight" };
    }
    if ram >= need * 3.0 { "ok" } else { "tight" }
}

/// Every `llama-server.exe` below a folder, except test copies in a folder called `probe`.
fn runtimes(root: &Path, out: &mut Vec<(f64, PathBuf)>) {
    for entry in fs::read_dir(root).into_iter().flatten().flatten() {
        let (path, kind) = (entry.path(), entry.file_type());
        if kind.as_ref().is_ok_and(|k| k.is_dir()) { runtimes(&path, out); }
        else if entry.file_name().eq_ignore_ascii_case(RUNTIME) && path.is_file() && !path.components().any(|c| c.as_os_str().eq_ignore_ascii_case("probe")) {
            out.push((entry.metadata().map_or(0.0, |m| py::mtime(&m)), path));
        }
    }
}
fn runtime(custom: &str, local: &Path) -> Option<PathBuf> {
    let custom = unquote(custom);
    if !custom.is_empty() {
        let p = PathBuf::from(custom);
        if p.is_file() && file_name(&p).eq_ignore_ascii_case(RUNTIME) { return Some(p); }
        if p.join(RUNTIME).is_file() { return Some(p.join(RUNTIME)); }
    }
    for root in [local.join(r"XiaoyuToolbox\runtime\llamacpp"), local.join(r"hermes\runtimes\llamacpp")] {
        let mut found = Vec::new();
        runtimes(&root, &mut found);
        if let Some(newest) = found.into_iter().reduce(|a, b| if b.0 > a.0 { b } else { a }) { return Some(newest.1); }
    }
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(RUNTIME)).find(|p| p.is_file())
}
fn runtime_view(custom: &str, local: &Path) -> Value {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^b\d+$|vulkan|cuda").unwrap());
    let Some(p) = runtime(custom, local) else { return json!({"found": false, "path": "", "source": "missing", "version_hint": ""}) };
    let (path, chosen) = (shown(&p), unquote(custom));
    let low = path.to_lowercase();
    let is_custom = !chosen.is_empty() && [PathBuf::from(chosen), Path::new(chosen).join(RUNTIME)].iter().any(|c| same(c) == same(&p));
    let source = if is_custom { "custom" } else if low.contains(&shown(&local.join(r"XiaoyuToolbox\runtime\llamacpp")).to_lowercase()) { "managed" } else if low.contains("hermes") { "hermes" } else { "path" };
    let folders = p.parent().into_iter().flat_map(Path::ancestors).map(file_name).collect::<Vec<_>>();
    let version = folders.iter().find(|f| VERSION.is_match(f)).or(folders.first()).cloned().unwrap_or_default();
    json!({"found": true, "path": path, "source": source, "version_hint": version})
}

fn scan(translator: &Translator, cfg: &Value) -> Vec<Value> {
    let (mut folders, mut files, mut out) = (Vec::new(), Vec::new(), Vec::new());
    let mut add = |p: &Path, source: &str| {
        if !p.is_file() || !has_extension(p, "gguf") { return; }
        let key = same(p);
        if files.contains(&key) { return; }
        files.push(key);
        let header = gguf::header(p);
        let name = file_name(p);
        out.push(json!({"id": shown(p), "name": p.file_stem().unwrap_or_default().to_string_lossy(), "filename": name, "path": shown(p), "source": source, "size_bytes": header.size, "size_gb": py::round(gb(header.size), 2),
            "gguf": header.view(), "inferred_profile": translate::profile("auto", &name, &header)}));
    };
    let hermes = translator.folders(cfg).len() - 2;
    for (i, folder) in translator.folders(cfg).into_iter().enumerate() {
        let key = same(&folder);
        if folders.contains(&key) { continue; }
        folders.push(key);
        for entry in fs::read_dir(&folder).into_iter().flatten().flatten() { add(&entry.path(), if i < hermes { "managed" } else { "hermes" }); }
    }
    for custom in cfg["local_custom_models"].as_array().into_iter().flatten().map(py::text) { let path = unquote(&custom); if !path.is_empty() { add(Path::new(path), "custom"); } }
    out.sort_by_key(|m| (["managed", "hermes", "custom"].iter().position(|s| m["source"] == *s), py::text(&m["filename"]).to_lowercase()));
    out
}
fn models_folder(translator: &Translator, cfg: &Value) -> PathBuf {
    let own = field(cfg, "local_models_dir");
    if own.is_empty() { translator.local.join(r"XiaoyuToolbox\models") } else { own.into() }
}
/// The recommended models with what is installed, half downloaded or being downloaded.
fn recommended(scanned: &[Value], folder: &Path, hw: &Value, tasks: &Value) -> Value {
    TABLES["recommended"].as_array().into_iter().flatten().map(|entry| {
        let mut model = entry.clone();
        let prefixes = entry["match_prefixes"].as_array().into_iter().flatten().map(|p| py::text(p).to_lowercase()).collect::<Vec<_>>();
        let found = scanned.iter().find(|m| { let (file, name) = (py::text(&m["filename"]).to_lowercase(), py::text(&m["gguf"]["name"]).to_lowercase()); prefixes.iter().any(|p| file.contains(p) || name.contains(p)) });
        model["installed"] = found.is_some().into();
        for (key, from) in [("installed_path", "path"), ("installed_filename", "filename"), ("installed_source", "source")] { model[key] = found.map_or_else(|| json!(""), |m| m[from].clone()); }
        model["fit"] = fit(entry, hw).into();
        let part = folder.join(format!("{}.part", py::text(&entry["recommended_filename"])));
        let bytes = if found.is_none() && part.is_file() { fs::metadata(part).map_or(0, |m| m.len()) } else { 0 };
        let total = py::int(&entry["size_bytes"]);
        model["partial_bytes"] = bytes.into();
        model["partial_percent"] = if total > 0 { py::round((bytes as f64 / total as f64 * 100.0).min(99.9), 1) } else { 0.0 }.into();
        model["download_task"] = tasks[format!("model:{}", py::text(&entry["id"]))].clone();
        model
    }).collect()
}

/// Models offered by a running Ollama and LM Studio.
fn services(ollama: &str, lmstudio: &str) -> Value {
    let ask = |url: String| -> Result<Value, String> { serde_json::from_slice(&https::fetch(&Request { url: &url, headers: &[], body: None, timeout_ms: 1000, proxy: false }).map_err(|e| e.to_string())?).map_err(|e| e.to_string()) };
    let entry = |base: &str, answer: Result<Value, String>, list: &str, names: &[&str], sized: bool| {
        let (available, error) = match &answer { Ok(_) => (true, String::new()), Err(e) => (false, py::head(e, 100).to_owned()) };
        let models = answer.unwrap_or_default()[list].as_array().into_iter().flatten().filter_map(|m| {
            let name = py::either(&names.iter().map(|n| &m[*n]).collect::<Vec<_>>()).trim().to_owned();
            if name.is_empty() { return None; }
            let mut out = json!({"name": name});
            if sized { let size = py::int(&m["size"]).max(0) as u64; out["size_bytes"] = size.into(); out["size_gb"] = py::round(gb(size), 2).into(); }
            out["inferred_profile"] = translate::profile("auto", &name, &Header::default()).into();
            Some(out)
        }).collect::<Vec<_>>();
        json!({"available": available, "url": base, "models": models, "error": error})
    };
    thread::scope(|s| {
        let first = s.spawn(|| entry(ollama, ask(format!("{ollama}/api/tags")), "models", &["name", "model"], true));
        let second = entry(lmstudio, ask(if lmstudio.ends_with("/v1") { format!("{lmstudio}/models") } else { format!("{lmstudio}/v1/models") }), "data", &["id"], false);
        json!({"ollama": first.join().unwrap_or_default(), "lmstudio": second})
    })
}

enum Stop { Cancelled, Failed(String) }
impl<E: ToString> From<E> for Stop { fn from(e: E) -> Self { Self::Failed(e.to_string()) } }
type Mirror = (String, String);
/// Tried in this order: straight or through the system proxy.
fn routes(name: &str, url: &str) -> &'static [bool] {
    let (name, url) = (name.to_lowercase(), url.to_lowercase());
    if url.contains("127.0.0.1") || url.contains("localhost") { return &[false]; }
    if ["modelscope", "hf-mirror", "gh-proxy", "加速"].iter().any(|k| name.contains(k) || url.contains(k)) { &[false, true] } else { &[true, false] }
}
fn part_of(file: &Path) -> PathBuf { file.with_file_name(format!("{}.part", file_name(file))) }
/// Downloads to `<file>.part`, going on where an earlier attempt or mirror stopped.
/// `progress` gets bytes so far, total, bytes per second and the mirror.
fn download(mirrors: &[Mirror], file: &Path, expected: u64, cancel: &AtomicBool, progress: &dyn Fn(u64, u64, u64, &str)) -> Result<PathBuf, Stop> {
    let part = part_of(file);
    fs::create_dir_all(file.parent().unwrap_or(Path::new(".")))?;
    let mut errors = Vec::new();
    for (name, url) in mirrors {
        for &proxy in routes(name, url) {
            for whole in [false, true] {
                if cancel.load(SeqCst) { return Err(Stop::Cancelled); }
                let have = if whole { 0 } else { fs::metadata(&part).map_or(0, |m| m.len()) };
                let range = format!("bytes={have}-");
                let headers = [("User-Agent", "XiaoyuToolbox/2.6"), ("Range", range.as_str())];
                let request = Request { url, headers: &headers[..if have > 0 { 2 } else { 1 }], body: None, timeout_ms: 20_000, proxy };
                let route = if proxy { "代理" } else { "直连" };
                let mut answer = match https::open(&request) { Ok(a) => a, Err(e) => { errors.push(format!("{name}({route}): {}", py::head(&e.to_string(), 60))); break; } };
                match answer.status {
                    200 | 206 => {}
                    416 => {
                        if expected > 0 && have >= expected { progress(have, expected, 0, name); return Ok(part); }
                        let _ = fs::remove_file(&part);
                        if !whole { continue; }
                        errors.push(format!("{name}({route}): HTTP 416"));
                        break;
                    }
                    status => { errors.push(format!("{name}({route}): HTTP {status}")); break; }
                }
                let resumed = answer.status == 206 && have > 0;
                let (mut got, length) = (if resumed { have } else { 0 }, answer.length());
                let total = [if resumed { answer.whole() } else { 0 }, if length > 0 { got + length } else { 0 }, expected].into_iter().find(|n| *n > 0).unwrap_or(0);
                let copied = (|| -> Result<u64, Stop> {
                    let mut out = fs::OpenOptions::new().create(true).write(true).append(resumed).truncate(!resumed).open(&part)?;
                    let mut buffer = vec![0; 1 << 18];
                    let (mut since, mut bytes, mut speed, mut told) = (Instant::now(), 0, 0, None::<Instant>);
                    progress(got, total, 0, name);
                    loop {
                        if cancel.load(SeqCst) { return Err(Stop::Cancelled); }
                        let n = answer.read(&mut buffer)?;
                        if n == 0 { break; }
                        out.write_all(&buffer[..n])?;
                        (got, bytes) = (got + n as u64, bytes + n as u64);
                        let passed = since.elapsed().as_secs_f64();
                        if speed == 0 && passed > 0.05 || passed >= 0.8 { speed = (bytes as f64 / passed) as u64; }
                        if passed >= 0.8 { (since, bytes) = (Instant::now(), 0); }
                        if told.is_none_or(|t| t.elapsed() >= Duration::from_millis(250)) { progress(got, total, speed, name); told = Some(Instant::now()); }
                    }
                    Ok(speed)
                })();
                match copied {
                    Err(Stop::Cancelled) => return Err(Stop::Cancelled),
                    Err(Stop::Failed(e)) => errors.push(format!("{name}: {}", py::head(&e, 60))),
                    Ok(_) if total > 0 && got < total => errors.push(format!("{name}: 连接提前中断 ({got}/{total})")),
                    Ok(speed) => { progress(got, total.max(got), speed, name); return Ok(part); }
                }
                break;
            }
        }
    }
    Err(Stop::Failed(format!("所有镜像下载失败: {}", errors[errors.len().saturating_sub(3)..].join("; "))))
}
/// Name, address and size of the files to install.
type Asset = (String, String, u64);
fn assets_in(releases: &Value, backend: &str) -> Option<(String, Vec<Asset>)> {
    let asset = |a: &Value| (py::text(&a["name"]), py::text(&a["browser_download_url"]), py::int(&a["size"]).max(0) as u64);
    releases.as_array()?.iter().find_map(|release| {
        let files = release["assets"].as_array()?.iter().map(asset).collect::<Vec<_>>();
        let tag = field(release, "tag_name");
        // The tag becomes a folder name.
        if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)) || tag.starts_with('.') { return None; }
        if backend != "cuda" { return files.into_iter().find(|f| f.0.ends_with(&format!("-bin-win-{backend}-x64.zip"))).map(|f| (tag, vec![f])); }
        let main = files.iter().filter(|f| f.0.contains("-bin-win-cuda-") && f.0.ends_with("-x64.zip") && !f.0.starts_with("cudart-")).min_by_key(|f| (!f.0.contains("12.4"), f.0.clone()))?.clone();
        let version = main.0.rsplit_once("cuda-").and_then(|(_, v)| v.strip_suffix("-x64.zip")).unwrap_or("");
        let library = files.iter().find(|f| f.0 == format!("cudart-llama-bin-win-cuda-{version}-x64.zip")).cloned();
        Some((tag, [main].into_iter().chain(library).collect()))
    })
}
/// The newest llama.cpp release for Windows, or a known one when GitHub does not answer.
fn release(backend: &str) -> (String, Vec<Asset>) {
    for proxy in [false, true] {
        let request = Request { url: "https://api.github.com/repos/ggml-org/llama.cpp/releases?per_page=15", headers: &[("User-Agent", "XiaoyuToolbox")], body: None, timeout_ms: 8000, proxy };
        if let Some(found) = https::fetch(&request).ok().and_then(|b| serde_json::from_slice(&b).ok()).and_then(|v| assets_in(&v, backend)) { return found; }
    }
    let known = &TABLES["fallback"];
    (py::text(&known["tag"]), known[backend].as_array().into_iter().flatten().map(|a| (py::text(&a[0]), py::text(&a[1]), py::int(&a[2]) as u64)).collect())
}
fn server_in(folder: &Path) -> Option<PathBuf> { let mut found = Vec::new(); runtimes(folder, &mut found); found.into_iter().next().map(|f| f.1) }
/// Unpacks into a folder of its own first, so that a broken archive never replaces a working runtime.
fn install(zips: &[PathBuf], root: &Path, name: &str) -> Result<PathBuf, Stop> {
    let staging = root.join(format!(".staging-{name}"));
    let _ = fs::remove_dir_all(&staging);
    fs::create_dir_all(&staging)?;
    let done = (|| {
        for zip in zips {
            // `tar` of Windows also reads ZIP files and refuses paths that lead out of the folder.
            let tar = std::env::var_os("SystemRoot").map_or_else(|| PathBuf::from("tar"), |r| Path::new(&r).join("System32/tar.exe"));
            if output(&tar.to_string_lossy(), &["-xf", &zip.to_string_lossy(), "-C", &staging.to_string_lossy()], &[], Duration::from_secs(300)).is_none() { return Err(Stop::Failed(format!("解压失败: {}", file_name(zip)))); }
        }
        let server = server_in(&staging).ok_or("解压包内未找到 llama-server.exe")?;
        let target = root.join(name);
        if target.exists() { fs::remove_dir_all(&target).map_err(|e| format!("旧运行时正在使用，无法替换: {e}"))?; }
        // A virus scanner may still hold the new files for a moment.
        let mut tries = 0;
        while let Err(e) = fs::rename(server.parent().unwrap_or(&staging), &target) { tries += 1; if tries == 20 { return Err(e.into()); } thread::sleep(Duration::from_millis(250)); }
        Ok(target.join(RUNTIME))
    })();
    let _ = fs::remove_dir_all(&staging);
    done
}

#[derive(Default)]
struct Job { view: Value, cancel: Arc<AtomicBool>, worker: Option<thread::JoinHandle<()>>, parts: Vec<PathBuf> }
type Jobs = Arc<Mutex<HashMap<String, Job>>>;
fn update(jobs: &Jobs, id: &str, fields: Value) {
    let mut jobs = guard(jobs);
    let Some(job) = jobs.get_mut(id) else { return };
    for (k, v) in fields.as_object().into_iter().flatten() { job.view[k] = v.clone(); }
}
fn percent(done: u64, total: u64, most: f64) -> f64 { if total > 0 { py::round((done as f64 / total as f64 * 100.0).min(most), 1) } else { 0.0 } }
fn progress(jobs: &Jobs, id: &str, done: u64, total: u64, speed: u64, mirror: &str, most: f64) {
    let left = if speed > 0 { total.saturating_sub(done) / speed } else { 0 };
    update(jobs, id, json!({"state": "downloading", "downloaded_bytes": done, "total_bytes": total, "percent": percent(done, total, most), "speed_bps": speed, "eta_sec": left, "mirror": mirror}));
}
/// Registers and starts a download; one that is already running is only shown.
fn start(jobs: &Jobs, id: String, view: Value, parts: Vec<PathBuf>, work: impl FnOnce(&Jobs, &str, &AtomicBool) -> Result<Value, Stop> + Send + 'static) -> Result<Value, String> {
    let mut all = guard(jobs);
    if let Some(job) = all.get(&id) {
        if BUSY.iter().any(|s| job.view["state"] == *s) { return Ok(job.view.clone()); }
        // Two workers must not write the same file.
        if job.worker.as_ref().is_some_and(|w| !w.is_finished()) { return Err("上一次下载还没有完全停下，请稍后再试".into()); }
    }
    let mut full = json!({"task_id": id, "kind": "", "target_id": "", "name": "", "state": "queued", "downloaded_bytes": 0, "total_bytes": 0, "percent": 0.0, "speed_bps": 0, "eta_sec": 0, "mirror": "", "error": "", "dest_path": ""});
    for (k, v) in view.as_object().into_iter().flatten() { full[k] = v.clone(); }
    let cancel = Arc::new(AtomicBool::new(false));
    let (shared, key, flag) = (jobs.clone(), id.clone(), cancel.clone());
    let worker = thread::spawn(move || {
        update(&shared, &key, json!({"state": "downloading"}));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&shared, &key, &flag))).unwrap_or_else(|_| Err(Stop::Failed("下载异常中止".into())));
        let mut end = match result { Ok(v) => v, Err(Stop::Cancelled) => json!({"state": "cancelled"}), Err(Stop::Failed(e)) => json!({"state": "error", "error": py::head(&e, 180)}) };
        end["speed_bps"] = 0.into();
        end["eta_sec"] = 0.into();
        update(&shared, &key, end);
    });
    all.insert(id, Job { view: full.clone(), cancel, worker: Some(worker), parts });
    Ok(full)
}

pub struct Local { translator: Arc<Translator>, state: Mutex<&'static str>, starts: AtomicU64, server: Mutex<Option<Child>>, jobs: Jobs, services: Mutex<Option<(Instant, String, Value)>> }

impl Local {
    pub fn new(translator: Arc<Translator>) -> Self { Self { translator, state: Mutex::new("stopped"), starts: AtomicU64::new(0), server: Mutex::default(), jobs: Jobs::default(), services: Mutex::default() } }
    fn runtime_folder(&self) -> PathBuf { self.translator.local.join(r"XiaoyuToolbox\runtime\llamacpp") }
    fn tasks(&self) -> Value { Value::Object(guard(&self.jobs).iter().map(|(k, j)| (k.clone(), j.view.clone())).collect()) }
    fn server(&self, cfg: &Value) -> Result<PathBuf, String> { runtime(&py::text(&cfg["local_runtime_path"]), &self.translator.local).ok_or_else(|| "未找到 llama-server.exe，请在「翻译引擎 → 本地模型」指定运行时路径或切换 Ollama / LM Studio".into()) }
    fn model(&self, cfg: &Value) -> Result<PathBuf, String> {
        let active = self.translator.active(cfg);
        self.translator.model_file(&active, cfg).ok_or_else(|| {
            let mut seen = Vec::new();
            let folders = self.translator.folders(cfg).into_iter().filter(|f| { let key = same(f); !seen.contains(&key) && { seen.push(key); true } }).map(|f| shown(&f)).collect::<Vec<_>>();
            format!("模型不存在: {}（已搜索目录: {}）", unquote(&active), folders.join(", "))
        })
    }

    /// Ends the server this program started, not one that was there before.
    pub fn shutdown(&self) { self.starts.fetch_add(1, SeqCst); if let Some(mut c) = guard(&self.server).take() { let _ = c.kill(); let _ = c.wait(); } }
    /// Stops any managed model server listening on the local port when the translate module is uninstalled.
    pub fn stop_managed(&self) -> bool {
        self.starts.fetch_add(1, SeqCst);
        end_server(&mut guard(&self.server));
        *guard(&self.state) = "stopped";
        !translate::managed_listens()
    }
    pub fn status(&self, force: bool) -> Value {
        let t = &*self.translator;
        let cfg = t.config();
        let provider = set(&cfg, "local_provider", "managed").to_lowercase();
        let (hw, scanned, tasks, folder) = (hardware(), scan(t, &cfg), self.tasks(), models_folder(t, &cfg));
        let external = self.external(&cfg, force);
        let ready = translate::ready(&cfg);
        let known = *guard(&self.state);
        let state = if ready.is_ok() { "running" } else if provider != "managed" { known } else if known == "starting" || translate::managed_listens() { "starting" } else if known == "running" { "stopped" } else { known };
        let active = t.active(&cfg);
        let short = |p: &str| p.rsplit(['/', '\\']).next().unwrap_or("").to_owned();
        let same_text = |s: &str| s.replace('/', "\\").to_lowercase();
        let (used, display, header) = match provider.as_str() {
            "ollama" | "lmstudio" => {
                let name = if provider == "ollama" { "Ollama" } else { "LM Studio" };
                let model = field(&cfg, &format!("local_{provider}_model"));
                let label = if provider == "lmstudio" { model.rsplit('/').next().unwrap_or("") } else { &model };
                let display = if label.is_empty() { format!("{name} (未选模型)") } else { format!("{name} · {label}") };
                (if model.is_empty() { active.clone() } else { short(&model) }, display, Header::default())
            }
            _ => {
                let found = scanned.iter().find(|m| same_text(&py::text(&m["path"])) == same_text(&active) || py::text(&m["filename"]).to_lowercase() == short(&active).to_lowercase());
                (short(&active), Path::new(&active).file_stem().unwrap_or_default().to_string_lossy().into_owned(), found.map(|m| gguf::header(Path::new(&py::text(&m["path"])))).unwrap_or_default())
            }
        };
        let default = shown(&t.local.join(r"XiaoyuToolbox\models"));
        let own = field(&cfg, "local_models_dir");
        let config = ["trans_engine", "local_provider", "local_model", "local_model_profile", "local_models_dir", "local_runtime_path", "local_custom_models", "local_ollama_url", "local_ollama_model", "local_lmstudio_url", "local_lmstudio_model", "ngl", "threads", "ctx"]
            .iter().map(|k| (k.to_string(), cfg[*k].clone())).collect::<serde_json::Map<_, _>>();
        json!({"ok": true, "provider": provider, "running": ready.is_ok(), "ready_error": ready.err().unwrap_or_default(), "port": translate::managed_port(), "backend_state": state, "active_model": active, "active_display": display,
            "effective_profile": translate::profile(&py::text(&cfg["local_model_profile"]), &used, &header), "runtime": runtime_view(&py::text(&cfg["local_runtime_path"]), &t.local), "hardware": hw,
            "recommended": recommended(&scanned, &folder, &hw, &tasks), "downloads": tasks, "models_dir": if own.is_empty() { default.clone() } else { own }, "default_models_dir": default, "local_models": scanned, "external": external,
            "profiles": TABLES["profiles"], "config": config})
    }
    /// Asked at most every five seconds, as the page asks for the status all the time.
    fn external(&self, cfg: &Value, force: bool) -> Value {
        let url = |key, default| set(cfg, key, default).trim_end_matches('/').to_owned();
        let (ollama, lmstudio) = (url("local_ollama_url", "http://127.0.0.1:11434"), url("local_lmstudio_url", "http://127.0.0.1:1234"));
        let key = format!("{ollama}\n{lmstudio}");
        if let Some((at, k, v)) = &*guard(&self.services) { if !force && *k == key && at.elapsed() < Duration::from_secs(5) { return v.clone(); } }
        let found = services(&ollama, &lmstudio);
        *guard(&self.services) = Some((Instant::now(), key, found.clone()));
        found
    }

    pub fn act(self: &Arc<Self>, action: &str, body: &Value) -> Reply {
        match action {
            "select" => self.select(body),
            "toggle" => self.toggle(body),
            "pick" => self.pick(body),
            "runtime/install" => self.install_runtime(&set(body, "backend", "vulkan").to_lowercase()),
            "model/download" => self.download_model(&field(body, "model_id")),
            "download/cancel" => self.cancel(&field(body, "task_id"), py::truthy(&body["discard"])),
            "model/delete" => self.delete(&field(body, "path")),
            _ => refuse(404, "not found"),
        }
    }
    fn select(self: &Arc<Self>, body: &Value) -> Reply {
        let before = self.translator.config();
        let has = |key: &str| body.get(key).is_some_and(|v| !v.is_null());
        let mut updates = json!({});
        if body.get("local_provider").is_some() {
            let p = field(body, "local_provider").to_lowercase();
            if !["managed", "ollama", "lmstudio"].contains(&p.as_str()) { return refuse(400, format!("未知本地提供方: {p}")); }
            updates["local_provider"] = p.into();
        }
        if body.get("local_model_profile").is_some() {
            let p = set(body, "local_model_profile", "auto").to_lowercase();
            if !TABLES["profiles"].as_array().into_iter().flatten().any(|k| k["id"] == p.as_str()) { return refuse(400, format!("未知模板配置: {p}")); }
            updates["local_model_profile"] = p.into();
        }
        for key in ["local_model", "local_models_dir", "local_runtime_path", "local_ollama_url", "local_ollama_model", "local_lmstudio_url", "local_lmstudio_model"] { if has(key) { updates[key] = field(body, key).into(); } }
        if ["local", "cloud", "api"].iter().any(|e| body["trans_engine"] == *e) { updates["trans_engine"] = body["trans_engine"].clone(); }
        for (key, low, high) in [("ngl", 0, 999), ("threads", 1, 64), ("ctx", 512, 131072)] {
            if !has(key) || body[key].as_str().is_some_and(|s| s.trim().is_empty()) { continue; }
            let number = match &body[key] { Value::String(s) => s.trim().parse::<i64>().ok(), v @ (Value::Number(_) | Value::Bool(_)) => Some(py::int(v)), _ => None };
            let Some(n) = number else { return refuse(400, format!("{key} 必须为整数")) };
            updates[key] = n.clamp(low, high).into();
        }
        let texts = |v: &Value| v.as_array().into_iter().flatten().map(|x| py::text(x).trim().to_owned()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
        let mut custom = texts(&before["local_custom_models"]);
        if let Some(list) = body.get("local_custom_models") {
            if !list.is_array() { return refuse(400, "local_custom_models 必须为数组"); }
            custom = texts(list);
            updates["local_custom_models"] = json!(custom);
        }
        let place = |p: &str| std::path::absolute(p).unwrap_or_else(|_| p.into()).to_string_lossy().to_lowercase();
        if py::truthy(&body["add_custom_model"]) {
            let text = field(body, "add_custom_model");
            let path = text.trim_matches('"');
            if !Path::new(path).is_file() || !path.to_lowercase().ends_with(".gguf") { return refuse(400, format!("文件不存在或不是 .gguf: {path}")); }
            let header = gguf::header(Path::new(path));
            if header.version == 0 { return refuse(400, if header.problem.is_empty() { "无效 GGUF 文件" } else { &header.problem }); }
            if !custom.iter().any(|c| place(c) == place(path)) { custom.push(path.into()); }
            updates["local_custom_models"] = json!(custom);
            if body.get("activate").is_none_or(py::truthy) && updates.get("local_model").is_none() {
                updates["local_model"] = path.into();
                if updates.get("local_provider").is_none() { updates["local_provider"] = "managed".into(); }
            }
        }
        if py::truthy(&body["remove_custom_model"]) {
            let gone = place(&field(body, "remove_custom_model"));
            custom.retain(|c| place(c) != gone);
            updates["local_custom_models"] = json!(custom);
        }
        if self.translator.save(&updates)["ok"] != true { return refuse(500, "保存配置失败"); }
        let cfg = self.translator.config();
        let managed = |c: &Value| set(c, "local_provider", "managed").eq_ignore_ascii_case("managed");
        let changed = ["local_model", "local_model_profile", "local_runtime_path", "local_models_dir", "ngl", "threads", "ctx"].iter().any(|k| updates.get(*k).is_some_and(|v| *v != before[*k]));
        let restart = managed(&cfg) && (py::truthy(&body["restart"]) || ((changed || !managed(&before)) && translate::managed_listens()));
        if restart {
            if let Err(e) = self.server(&cfg).and_then(|_| self.model(&cfg)) { return (200, json!({"ok": true, "restarting": false, "warning": e, "status": self.status(false)})); }
            self.launch(true);
        }
        (200, json!({"ok": true, "restarting": restart, "status": self.status(false)}))
    }
    fn toggle(self: &Arc<Self>, body: &Value) -> Reply {
        let action = set(body, "action", "toggle").to_lowercase();
        if !["start", "stop", "restart", "toggle"].contains(&action.as_str()) { return refuse(400, format!("不支持的动作: {action}")); }
        let busy = translate::managed_listens();
        if action == "stop" || (action == "toggle" && busy) {
            self.starts.fetch_add(1, SeqCst);
            end_server(&mut guard(&self.server));
            *guard(&self.state) = "stopped";
            return (200, json!({"ok": true, "action": "stop", "running": translate::managed_listens(), "state": "stopped"}));
        }
        if action == "start" && busy {
            let healthy = translate::managed_answers(600);
            return (200, json!({"ok": true, "action": "start", "running": healthy, "state": if healthy { "running" } else { "starting" }}));
        }
        let cfg = self.translator.config();
        if let Err(e) = self.server(&cfg).and_then(|_| self.model(&cfg)) { return refuse(400, e); }
        self.launch(action == "restart");
        (200, json!({"ok": true, "action": action, "running": translate::managed_listens(), "state": "starting"}))
    }
    /// Starts the model server in the background and follows it until it answers, for up to three minutes.
    fn launch(self: &Arc<Self>, restart: bool) {
        let me = self.clone();
        // A newer start or a stop makes the outcome of this one irrelevant.
        let number = self.starts.fetch_add(1, SeqCst) + 1;
        *guard(&self.state) = "starting";
        thread::spawn(move || {
            let tell = |state| if me.starts.load(SeqCst) == number { *guard(&me.state) = state; };
            {
                // Held until the new server runs, so that a stop comes either before (and is seen here) or after it.
                let mut server = guard(&me.server);
                if me.starts.load(SeqCst) != number { return; }
                if restart {
                    end_server(&mut server);
                    let end = Instant::now() + Duration::from_secs(3);
                    while Instant::now() < end && translate::managed_listens() { thread::sleep(Duration::from_millis(150)); }
                }
                if me.starts.load(SeqCst) != number { return; }
                // One that was started a moment ago does not listen yet.
                if !server.as_mut().is_some_and(runs) && !translate::managed_listens() {
                    match me.spawn() { Ok(c) => *server = Some(c), Err(e) => { eprintln!("[local] the model server did not start: {e}"); return tell("error"); } }
                }
            }
            let end = Instant::now() + Duration::from_secs(180);
            while Instant::now() < end && me.starts.load(SeqCst) == number {
                if translate::managed_answers(2000) { return tell("running"); }
                if guard(&me.server).as_mut().is_some_and(|c| !runs(c)) && !translate::managed_listens() { return tell("error"); }
                thread::sleep(Duration::from_millis(700));
            }
            tell("error");
        });
    }
    fn spawn(&self) -> Result<Child, String> {
        let cfg = self.translator.config();
        let (server, model) = (self.server(&cfg)?, self.model(&cfg)?);
        let profile = translate::profile(&py::text(&cfg["local_model_profile"]), &file_name(&model), &gguf::header(&model));
        let (ngl, threads, ctx, port) = (py::int(&cfg["ngl"]).to_string(), py::int(&cfg["threads"]).to_string(), py::int(&cfg["ctx"]).to_string(), translate::managed_port().to_string());
        let mut command = Command::new(server);
        command.arg("-m").arg(&model).arg("--alias").arg(model.file_stem().unwrap_or_default()).arg("--jinja");
        if profile == "qwen_think" { command.args(["-rea", "off", "--reasoning-format", "auto"]); }
        command.args(["-ngl", &ngl, "-t", &threads, "-fa", "1", "-c", &ctx, "--port", &port, "--host", "127.0.0.1", "--no-webui"]);
        command.creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| e.to_string())
    }
    /// A file or folder dialog of Windows; answers when the user has chosen.
    fn pick(&self, body: &Value) -> Reply {
        let kind = set(body, "kind", "gguf").to_lowercase();
        let (title, filter) = match kind.as_str() {
            "dir" => ("选择本地 GGUF 模型目录", ""),
            "gguf" => ("选择本地 GGUF 模型", "GGUF 模型文件 (*.gguf)|*.gguf|所有文件 (*.*)|*.*"),
            "runtime_exe" => ("选择 llama-server.exe", "llama-server.exe|llama-server.exe|可执行文件 (*.exe)|*.exe|所有文件 (*.*)|*.*"),
            _ => return refuse(400, format!("不支持的选择类型: {kind}")),
        };
        let mut folder = field(body, "initial_dir");
        if folder.is_empty() && kind == "dir" { folder = field(&self.translator.config(), "local_models_dir"); }
        let dialog = if kind == "dir" { "$d=New-Object Windows.Forms.FolderBrowserDialog;$d.Description=$env:XY_TITLE;if($env:XY_DIR -and (Test-Path -LiteralPath $env:XY_DIR)){$d.SelectedPath=$env:XY_DIR};if($d.ShowDialog() -eq 'OK'){$d.SelectedPath}" }
            else { "$d=New-Object Windows.Forms.OpenFileDialog;$d.Title=$env:XY_TITLE;$d.Filter=$env:XY_FILTER;if($env:XY_DIR -and (Test-Path -LiteralPath $env:XY_DIR)){$d.InitialDirectory=$env:XY_DIR};if($d.ShowDialog() -eq 'OK'){$d.FileName}" };
        let script = format!("[Console]::OutputEncoding=[Text.Encoding]::UTF8;Add-Type -AssemblyName System.Windows.Forms;{dialog}");
        let answer = output("powershell", &["-NoProfile", "-STA", "-Command", &script], &[("XY_TITLE", title), ("XY_FILTER", filter), ("XY_DIR", &folder)], Duration::from_secs(120)).unwrap_or_default();
        let picked = answer.trim().lines().next_back().unwrap_or("").trim();
        if picked.is_empty() { return (200, json!({"ok": false, "cancelled": true, "path": ""})); }
        let mut out = json!({"ok": true, "cancelled": false, "path": picked});
        if kind == "gguf" {
            let header = gguf::header(Path::new(picked));
            out["inferred_profile"] = translate::profile("auto", &file_name(Path::new(picked)), &header).into();
            out["gguf"] = header.view();
        }
        (200, out)
    }

    fn download_model(&self, id: &str) -> Reply {
        if id.is_empty() { return refuse(400, "缺少 model_id"); }
        let Some(model) = TABLES["recommended"].as_array().into_iter().flatten().find(|m| m["id"] == id) else { return refuse(400, format!("未知推荐模型 ID: {id}")) };
        let file = models_folder(&self.translator, &self.translator.config()).join(py::text(&model["recommended_filename"]));
        let mirrors = model["download_mirrors"].as_array().into_iter().flatten().map(|m| (py::text(&m[0]), py::text(&m[1]))).collect::<Vec<_>>();
        let size = py::int(&model["size_bytes"]).max(0) as u64;
        let view = json!({"kind": "model", "target_id": id, "name": model["name"], "total_bytes": size, "dest_path": shown(&file)});
        match start(&self.jobs, format!("model:{id}"), view, vec![part_of(&file)], move |jobs, id, cancel| fetch_model(jobs, id, cancel, &mirrors, &file, size)) {
            Ok(task) => (200, json!({"ok": true, "task": task})),
            Err(e) => refuse(400, e),
        }
    }
    fn install_runtime(&self, backend: &str) -> Reply {
        if !["vulkan", "cuda", "cpu"].contains(&backend) { return refuse(400, format!("不支持的运行时后端: {backend}")); }
        let id = format!("runtime:{backend}");
        if let Some(other) = guard(&self.jobs).iter().find(|(k, j)| k.starts_with("runtime:") && **k != id && BUSY.iter().any(|s| j.view["state"] == *s)) { return refuse(400, format!("已有运行时安装任务正在运行: {}", py::text(&other.1.view["name"]))); }
        let (root, name) = (self.runtime_folder(), backend.to_owned());
        let view = json!({"kind": "runtime", "target_id": backend, "name": format!("llama.cpp ({backend})")});
        match start(&self.jobs, id, view, vec![], move |jobs, id, cancel| { let (tag, assets) = release(&name); fetch_runtime(jobs, id, cancel, &root, &format!("{tag}-{name}"), &assets) }) {
            Ok(task) => (200, json!({"ok": true, "task": task})),
            Err(e) => refuse(400, e),
        }
    }
    fn cancel(&self, id: &str, discard: bool) -> Reply {
        if id.is_empty() { return refuse(400, "缺少 task_id"); }
        if let Some(job) = guard(&self.jobs).get(id) { job.cancel.store(true, SeqCst); }
        let end = Instant::now() + Duration::from_secs(3);
        while Instant::now() < end && guard(&self.jobs).get(id).is_some_and(|j| j.worker.as_ref().is_some_and(|w| !w.is_finished())) { thread::sleep(Duration::from_millis(20)); }
        if discard {
            let mut parts = guard(&self.jobs).get(id).map(|j| j.parts.clone()).unwrap_or_default();
            // The rest of a download from before the last start has no task any more.
            let model = id.strip_prefix("model:").and_then(|id| TABLES["recommended"].as_array()?.iter().find(|m| m["id"] == id));
            parts.extend(model.map(|m| part_of(&models_folder(&self.translator, &self.translator.config()).join(py::text(&m["recommended_filename"])))));
            for part in parts { let _ = fs::remove_file(part); }
        }
        let task = match guard(&self.jobs).get_mut(id) {
            Some(job) => { if BUSY.iter().any(|s| job.view["state"] == *s) { for (k, v) in [("state", json!("cancelled")), ("speed_bps", json!(0)), ("eta_sec", json!(0))] { job.view[k] = v; } } job.view.clone() }
            None => json!({"task_id": id, "state": "cancelled"}),
        };
        (200, json!({"ok": true, "task": task, "status": self.status(false)}))
    }
    /// Only model files directly in the toolbox's own model folder can be deleted.
    fn delete(&self, path: &str) -> Reply {
        if path.is_empty() { return refuse(400, "缺少待删除文件路径"); }
        let cfg = self.translator.config();
        let target = resolve(Path::new(unquote(path)));
        if set(&cfg, "local_provider", "managed").eq_ignore_ascii_case("managed") && translate::managed_listens() && self.model(&cfg).is_ok_and(|m| same(&m) == same(&target)) { return refuse(400, "该模型正在 8899 运行中，请先停止服务或切换到其他模型"); }
        let (name, folder) = (file_name(&target).to_lowercase(), models_folder(&self.translator, &cfg));
        if target.parent().is_none_or(|p| same(p) != same(&folder)) || !(name.ends_with(".gguf") || name.ends_with(".gguf.part")) { return refuse(400, "仅允许删除当前托管目录内的 .gguf 或 .part 文件"); }
        if !target.exists() { return refuse(404, format!("文件不存在: {}", target.display())); }
        if let Err(e) = fs::remove_file(&target) { return refuse(400, e); }
        let active = field(&cfg, "local_model");
        if !active.is_empty() && file_name(Path::new(&active)).to_lowercase() == name { self.translator.save(&json!({"local_model": ""})); }
        (200, json!({"ok": true, "deleted": target.to_string_lossy(), "status": self.status(false)}))
    }
}
/// Ends whatever listens on the port of the managed model, found by port and never by name.
fn runs(server: &mut Child) -> bool { matches!(server.try_wait(), Ok(None)) }
/// Ends the server started here, which may not listen yet, and whatever else listens on the port.
fn end_server(server: &mut Option<Child>) {
    if let Some(mut c) = server.take() { let _ = c.kill(); let _ = c.wait(); }
    if translate::managed_listens() { stop_server(); }
}
fn stop_server() {
    let end = format!(":{}", translate::managed_port());
    for line in output("netstat", &["-ano", "-p", "TCP"], &[], Duration::from_secs(8)).unwrap_or_default().lines() {
        let parts = line.split_whitespace().collect::<Vec<_>>();
        if parts.len() < 5 || parts[3] != "LISTENING" || !parts[1].ends_with(&end) || parts[4].parse::<u32>().map_or(true, |pid| pid == 0) { continue; }
        output("taskkill", &["/F", "/PID", parts[4]], &[], Duration::from_secs(8));
    }
}
fn fetch_model(jobs: &Jobs, id: &str, cancel: &AtomicBool, mirrors: &[Mirror], file: &Path, size: u64) -> Result<Value, Stop> {
    let part = download(mirrors, file, size, cancel, &|done, total, speed, mirror| progress(jobs, id, done, total, speed, mirror, 100.0))?;
    update(jobs, id, json!({"state": "verifying", "speed_bps": 0, "eta_sec": 0}));
    let header = gguf::header(&part);
    if header.version == 0 { let _ = fs::remove_file(&part); return Err(Stop::Failed(header.problem)); }
    fs::rename(&part, file)?;
    let size = fs::metadata(file).map_or(size, |m| m.len());
    Ok(json!({"state": "completed", "downloaded_bytes": size, "total_bytes": size, "percent": 100.0}))
}
fn fetch_runtime(jobs: &Jobs, id: &str, cancel: &AtomicBool, root: &Path, name: &str, assets: &[Asset]) -> Result<Value, Stop> {
    let all = assets.iter().map(|a| a.2).sum::<u64>();
    let (mut before, mut zips) = (0, Vec::new());
    update(jobs, id, json!({"total_bytes": all}));
    for (i, (file, url, size)) in assets.iter().enumerate() {
        // Names come from the release list.
        let zip = root.join("_dl").join(file_name(Path::new(file)));
        if let Some(job) = guard(jobs).get_mut(id) { job.parts.push(part_of(&zip)); }
        let mirrors = if url.contains("127.0.0.1") { vec![("Local".into(), url.clone())] } else { vec![("GitHub 加速".into(), format!("https://gh-proxy.com/{url}")), ("GitHub".into(), url.clone())] };
        let part = download(&mirrors, &zip, *size, cancel, &|done, total, speed, mirror| {
            let label = if assets.len() > 1 { format!("{mirror} ({}/{})", i + 1, assets.len()) } else { mirror.into() };
            progress(jobs, id, before + done, if all > 0 { all } else { before + total }, speed, &label, 99.5);
        })?;
        fs::rename(&part, &zip)?;
        before += fs::metadata(&zip)?.len();
        zips.push(zip);
    }
    update(jobs, id, json!({"state": "extracting", "speed_bps": 0, "eta_sec": 0}));
    let server = install(&zips, root, name)?;
    for zip in zips { let _ = fs::remove_file(zip); }
    Ok(json!({"state": "completed", "percent": 100.0, "dest_path": shown(&server)}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{BufRead, BufReader}, net::TcpListener};

    fn folder(name: &str) -> PathBuf { let d = std::env::temp_dir().join(format!("xy-local-{name}-{}", std::process::id())); let _ = fs::remove_dir_all(&d); fs::create_dir_all(&d).unwrap(); d }
    /// Serves `data` at every path: `/cut` breaks off half way, `/plain` ignores ranges, `/slow` takes its time, `/404` is missing.
    fn serve(data: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        thread::spawn(move || for stream in listener.incoming().flatten() {
            let data = data.clone();
            thread::spawn(move || {
                let (mut stream, mut path, mut from) = (stream, String::new(), None);
                for line in BufReader::new(stream.try_clone().unwrap()).lines().map_while(Result::ok) {
                    if line.starts_with("GET ") { path = line.split(' ').nth(1).unwrap().into(); }
                    if let Some(r) = line.to_lowercase().strip_prefix("range: bytes=") { from = r.trim_end_matches('-').parse::<usize>().ok(); }
                    if line.is_empty() { break; }
                }
                let from = from.filter(|_| path != "/plain");
                let start = from.unwrap_or(0);
                if path == "/404" { let _ = stream.write_all(b"HTTP/1.1 404 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); return; }
                if start >= data.len() { let _ = stream.write_all(b"HTTP/1.1 416 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"); return; }
                let rest = &data[start..];
                let head = if from.is_some() { format!("206 Partial\r\nContent-Range: bytes {start}-{}/{}", data.len() - 1, data.len()) } else { "200 OK".into() };
                let _ = write!(stream, "HTTP/1.1 {head}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", rest.len());
                if path == "/slow" { for piece in rest.chunks(1000) { if stream.write_all(piece).is_err() { return; } thread::sleep(Duration::from_millis(20)); } return; }
                let _ = stream.write_all(if path == "/cut" { &rest[..rest.len() / 2] } else { rest });
            });
        });
        address
    }
    fn mirrors(base: &str, paths: &[&str]) -> Vec<Mirror> { paths.iter().map(|p| (p.to_string(), format!("{base}{p}"))).collect() }
    fn wait(jobs: &Jobs, id: &str) -> Value {
        for _ in 0..500 { let view = guard(jobs)[id].view.clone(); if !BUSY.iter().any(|s| view["state"] == *s) { return view; } thread::sleep(Duration::from_millis(10)); }
        panic!("the download did not end")
    }

    #[test]
    fn downloads_go_on_where_they_stopped() {
        let dir = folder("download");
        let data = (0..700_000u32).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        let (base, file, go) = (serve(data.clone()), dir.join("a/m.bin"), AtomicBool::new(false));
        let size = data.len() as u64;
        let seen = Mutex::new(Vec::new());
        let get = |paths: &[&str], size| download(&mirrors(&base, paths), &file, size, &go, &|done, total, _, name| guard(&seen).push((done, total, name.to_owned())));
        // Half from the first, the rest from the second.
        let Ok(part) = get(&["/404", "/cut", "/good"], size) else { panic!() };
        assert!(fs::read(&part).unwrap() == data);
        assert!(guard(&seen).iter().any(|s| s.2 == "/good" && s.0 >= size / 2) && guard(&seen).iter().all(|s| s.1 == size && s.2 != "/404"));
        // Complete already: the server refuses the range.
        assert!(get(&["/good"], size).is_ok_and(|p| fs::read(p).unwrap() == data));
        // Longer than the file on the server: starts again.
        fs::write(&part, vec![1; data.len() + 5]).unwrap();
        assert!(get(&["/good"], size + 100).is_ok_and(|p| fs::read(p).unwrap() == data));
        // A server without ranges sends everything.
        fs::write(&part, vec![1; 1000]).unwrap();
        assert!(get(&["/plain"], size).is_ok_and(|p| fs::read(p).unwrap() == data));
        fs::remove_file(&part).unwrap();
        assert!(matches!(get(&["/404", "/404"], size), Err(Stop::Failed(e)) if e.contains("HTTP 404")));
        go.store(true, SeqCst);
        assert!(matches!(get(&["/good"], size), Err(Stop::Cancelled)));
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn models_are_checked_before_they_are_used() {
        let dir = folder("model");
        let model = [b"GGUF".to_vec(), 3u32.to_le_bytes().to_vec(), vec![0; 16], vec![7; 200_000]].concat();
        for (name, data, state) in [("good.gguf", model.clone(), "completed"), ("bad.gguf", b"<html>".repeat(50), "error")] {
            let (jobs, file, base) = (Jobs::default(), dir.join(name), serve(data.clone()));
            let (target, list) = (file.clone(), mirrors(&base, &["/x"]));
            assert!(start(&jobs, "m".into(), json!({"kind": "model"}), vec![], move |j, id, c| fetch_model(j, id, c, &list, &target, 0)).is_ok());
            let end = wait(&jobs, "m");
            assert_eq!(end["state"], state, "{end}");
            assert!(file.exists() == (state == "completed") && !part_of(&file).exists());
        }
        // Stopped in the middle: the part stays for later and a second start is not mixed up with the first.
        let (jobs, file, base) = (Jobs::default(), dir.join("slow.gguf"), serve(model));
        let begin = || { let (target, list) = (file.clone(), mirrors(&base, &["/slow"])); start(&jobs, "m".into(), json!({}), vec![], move |j, id, c| fetch_model(j, id, c, &list, &target, 0)) };
        assert!(begin().is_ok());
        for _ in 0..200 { if fs::metadata(part_of(&file)).is_ok_and(|m| m.len() > 5000) { break; } thread::sleep(Duration::from_millis(10)); }
        assert_eq!(begin().unwrap()["state"], "downloading");
        guard(&jobs)["m"].cancel.store(true, SeqCst);
        assert_eq!(wait(&jobs, "m")["state"], "cancelled");
        assert!(part_of(&file).exists() && !file.exists());
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn runtime_is_unpacked_and_replaced() {
        let dir = folder("runtime");
        let source = dir.join("src");
        fs::create_dir_all(source.join("build/bin")).unwrap();
        fs::write(source.join("build/bin").join(RUNTIME), "exe").unwrap();
        fs::write(source.join("build/bin/ggml.dll"), "dll").unwrap();
        let pack = |name: &str, from: &Path| { let zip = dir.join(name); assert!(output("C:/Windows/System32/tar.exe", &["-a", "-cf", &zip.to_string_lossy(), "-C", &from.to_string_lossy(), "."], &[], Duration::from_secs(30)).is_some()); fs::read(zip).unwrap() };
        let good = pack("a.zip", &source);
        assert_eq!(&good[..2], b"PK");
        fs::remove_file(source.join("build/bin").join(RUNTIME)).unwrap();
        let empty = pack("b.zip", &source);
        let root = dir.join("root");
        for (data, state) in [(good.clone(), "completed"), (good, "completed"), (empty, "error"), (b"no zip".to_vec(), "error")] {
            let (jobs, folder, asset) = (Jobs::default(), root.clone(), vec![("a.zip".to_owned(), serve(data) + "/a.zip", 0)]);
            start(&jobs, "r".into(), json!({}), vec![], move |j, id, c| fetch_runtime(j, id, c, &folder, "b1-cpu", &asset)).unwrap();
            let end = wait(&jobs, "r");
            assert_eq!(end["state"], state, "{end}");
            // A failed attempt leaves the working one alone.
            assert!(root.join("b1-cpu").join(RUNTIME).is_file() && root.join("b1-cpu/ggml.dll").is_file() && !root.join(".staging-b1-cpu").exists());
        }
        assert!(server_in(&root).is_some_and(|p| p == root.join("b1-cpu").join(RUNTIME)));
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn choices() {
        let file = |n: &str| json!({"name": n, "browser_download_url": format!("https://x/{n}"), "size": 5});
        let list = json!([{"tag_name": "b1", "assets": []}, {"tag_name": "b2", "assets": [file("llama-b2-bin-win-cuda-13.1-x64.zip"), file("llama-b2-bin-win-cuda-12.4-x64.zip"), file("cudart-llama-bin-win-cuda-12.4-x64.zip"), file("llama-b2-bin-win-cpu-x64.zip")]}]);
        let names = |b: &str| assets_in(&list, b).map(|(t, a)| (t, a.into_iter().map(|f| f.0).collect::<Vec<_>>()));
        assert_eq!(names("cpu"), Some(("b2".into(), vec!["llama-b2-bin-win-cpu-x64.zip".into()])));
        assert_eq!(names("cuda").unwrap().1, ["llama-b2-bin-win-cuda-12.4-x64.zip", "cudart-llama-bin-win-cuda-12.4-x64.zip"]);
        assert_eq!(names("vulkan"), None);
        assert!(assets_in(&json!([{"tag_name": "../b", "assets": [file("a-bin-win-cpu-x64.zip")]}]), "cpu").is_none());
        assert_eq!(short_gpu("NVIDIA GeForce RTX 4070"), "RTX 4070");
        let hw = |vendor: &str, vram: f64, ram: f64| json!({"vendor": vendor, "vram_gb": vram, "ram_gb": ram});
        let model = json!({"vram_gb": 4, "size_gb": 2.5});
        for (hw, wanted) in [(hw("nvidia", 8.0, 16.0), "recommended"), (hw("nvidia", 4.0, 8.0), "recommended"), (hw("amd", 2.0, 8.0), "ok"), (hw("amd", 2.0, 4.0), "tight"), (hw("none", 0.0, 12.0), "ok"), (hw("none", 0.0, 8.0), "tight")] { assert_eq!(fit(&model, &hw), wanted); }
        assert_eq!(routes("ModelScope", "https://m"), [false, true]);
        assert_eq!(routes("HuggingFace", "https://h"), [true, false]);
    }
}
