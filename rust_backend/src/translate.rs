//! Text translation and its settings (`translate_backend.py`): free online services, an OpenAI-compatible API, or a local model.
//! Local models are started, stopped and downloaded by `local.rs`.
use crate::{gguf, https::{self, quote, Request}, py};
use serde_json::{json, Value};
use std::{fs, net::{Ipv4Addr, SocketAddr, TcpStream}, path::{Path, PathBuf}, sync::atomic::{AtomicU16, Ordering}, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};

const ZH: &str = "You are a professional literary translator. Translate the user text into natural, fluent Chinese. Output ONLY the translation. No explanations, no notes, no source echo.";
const EN: &str = "You are a professional translator. Translate the user text into natural English. Output ONLY the translation. No explanations, no notes, no source echo.";
const BROWSER: (&str, &str) = ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/122.0.0.0 Safari/537.36");
const FORM: (&str, &str) = ("Content-Type", "application/x-www-form-urlencoded");
const JSON: (&str, &str) = ("Content-Type", "application/json");
/// Where the managed model listens; tests use another port (`--model-port`).
pub static MANAGED_PORT: AtomicU16 = AtomicU16::new(8899);
pub fn managed_port() -> u16 { MANAGED_PORT.load(Ordering::Relaxed) }
pub fn managed_listens() -> bool { TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, managed_port())), Duration::from_millis(500)).is_ok() }
pub fn managed_answers(timeout_ms: i32) -> bool { alive(&format!("http://127.0.0.1:{}/health", managed_port()), timeout_ms) }

pub struct Translator { config: PathBuf, pub local: PathBuf }
type Answer = Result<String, String>;

fn chinese(to: &str) -> bool { to == "zh" }
fn has_cjk(s: &str) -> bool { s.chars().any(|c| matches!(c, '\u{4e00}'..='\u{9fff}' | '\u{3040}'..='\u{30ff}' | '\u{ac00}'..='\u{d7af}')) }
/// Removes every complete `<think>…</think>` block.
fn strip_think(s: &str) -> String {
    let (mut out, mut rest) = (String::new(), s);
    while let Some((before, after)) = rest.split_once("<think>") {
        let Some((_, tail)) = after.split_once("</think>") else { break };
        out.push_str(before);
        rest = tail;
    }
    (out + rest).trim().into()
}
/// Removes `<think>…</think>` from text that arrives in pieces, which may end inside a tag.
#[derive(Default)]
struct ThinkFilter { rest: String, thinking: bool }
impl ThinkFilter {
    fn feed(&mut self, piece: &str) -> String {
        self.rest.push_str(piece);
        let mut out = String::new();
        loop {
            let tag = if self.thinking { "</think>" } else { "<think>" };
            let found = self.rest.find(tag);
            // Without the tag everything is settled except an end that may be the start of one.
            let settled = found.unwrap_or_else(|| self.rest.len() - (1..tag.len()).rev().find(|n| self.rest.ends_with(&tag[..*n])).unwrap_or(0));
            if !self.thinking { out.push_str(&self.rest[..settled]); }
            self.rest.drain(..settled + if found.is_some() { tag.len() } else { 0 });
            if found.is_none() { return out; }
            self.thinking = !self.thinking;
        }
    }
    fn end(self) -> String { if self.thinking { String::new() } else { self.rest } }
}
/// Sends a request with `"stream": true` and passes on the text as it comes; `Err` with the status when it is not 200.
fn pieces(url: &str, headers: &[(&str, &str)], data: &str, timeout_ms: i32, out: &mut dyn FnMut(&str)) -> Result<u32, String> {
    let mut answer = https::open(&Request { url, headers, body: Some(data.as_bytes()), timeout_ms, proxy: false }).map_err(|e| e.to_string())?;
    if answer.status != 200 { return Ok(answer.status); }
    let (mut filter, mut line, mut buffer) = (ThinkFilter::default(), Vec::new(), [0; 4096]);
    'all: loop {
        let n = answer.read(&mut buffer).map_err(|e| e.to_string())?;
        for b in if n == 0 { b"\n" } else { &buffer[..n] } {
            if *b != b'\n' { line.push(*b); continue; }
            let text = String::from_utf8_lossy(&std::mem::take(&mut line)).trim().to_owned();
            let Some(event) = text.strip_prefix("data:").map(str::trim) else { continue };
            if event == "[DONE]" { break 'all; }
            let Ok(event) = serde_json::from_str::<Value>(event) else { continue };
            let clean = filter.feed(event["choices"][0]["delta"]["content"].as_str().unwrap_or(""));
            if !clean.is_empty() { out(&clean); }
        }
        if n == 0 { break; }
    }
    let end = filter.end();
    if !end.is_empty() { out(&end); }
    Ok(200)
}
/// A setting as trimmed text, or the default when it is empty.
pub fn set(cfg: &Value, key: &str, default: &str) -> String { let v = py::text(&cfg[key]); let v = v.trim(); if v.is_empty() { default.into() } else { v.into() } }
pub fn unquote(s: &str) -> &str { s.trim().trim_matches('"') }

fn body(profile: &str, text: &str, to: &str, model: &str, structured: bool) -> Value {
    let zh = chinese(to);
    let messages = match profile {
        "hy_mt" => json!([{"role": "user", "content": if zh { format!("将以下文本翻译为中文，注意只需要输出翻译后的结果，不要额外解释：\n{text}") }
            else if has_cjk(text) { format!("将以下文本翻译为英语，注意只需要输出翻译后的结果，不要额外解释：\n{text}") }
            else { format!("Translate the following segment into English, without additional explanation.\n{text}") }}]),
        "translategemma" => {
            let (from, to) = (if has_cjk(text) { "zh" } else { "en" }, if zh { "zh" } else { "en" });
            let name = |c: &str| if c == "zh" { "Chinese" } else { "English" };
            let (src, dst) = (name(from), name(to));
            if structured { json!([{"role": "user", "content": [{"type": "text", "source_lang_code": from, "target_lang_code": to, "text": text}]}]) } else {
                json!([{"role": "user", "content": format!("You are a professional {src} ({from}) to {dst} ({to}) translator. Your goal is to accurately convey the meaning and nuances of the original {src} text while adhering to {dst} grammar, vocabulary, and cultural sensitivities. Produce only the {dst} translation, without any additional explanations or commentary.\n\nPlease translate the following {src} text into {dst}:\n\n{text}")}])
            }
        }
        _ => json!([{"role": "system", "content": if zh { ZH } else { EN }}, {"role": "user", "content": text}]),
    };
    let mut out = json!({"messages": messages, "max_tokens": 400, "temperature": 0.3, "top_p": 0.9, "stream": false});
    if profile == "qwen_think" { out["chat_template_kwargs"] = json!({"enable_thinking": false}); }
    if !model.is_empty() { out["model"] = model.into(); }
    out
}
pub fn profile(configured: &str, model: &str, header: &gguf::Header) -> String {
    let c = configured.trim().to_lowercase();
    if matches!(c.as_str(), "qwen_think" | "hy_mt" | "translategemma" | "generic_chat") { return c; }
    let all = format!("{model} {} {}", header.name, header.architecture).to_lowercase();
    let any = |names: &[&str]| names.iter().any(|n| all.contains(n));
    if any(&["hy-mt", "hymt", "hunyuan-mt"]) { "hy_mt" } else if any(&["translategemma"]) { "translategemma" }
        else if header.thinks || any(&["qwen3", "deepseek-r1", "qwq", "think"]) { "qwen_think" } else { "generic_chat" }.into()
}
fn content(raw: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    v["choices"][0]["message"]["content"].as_str().map(strip_think).ok_or_else(|| "回复里没有译文".into())
}

fn google(raw: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    Ok(v[0].as_array().into_iter().flatten().filter_map(|p| p[0].as_str()).collect::<String>().trim().into())
}
fn mymemory(raw: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    let out = py::text(&v["responseData"]["translatedText"]).trim().to_owned();
    Ok(if out.contains("MYMEMORY WARNING") || out.to_uppercase().contains("QUERY LENGTH") { String::new() } else { out })
}
fn baidu(raw: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    if py::truthy(&v["trans_result"]) { return Ok(v["trans_result"].as_array().into_iter().flatten().map(|t| py::text(&t["dst"])).collect::<Vec<_>>().join("\n").trim().into()); }
    if py::truthy(&v["error_code"]) { return Err(format!("百度{}: {}", py::text(&v["error_code"]), py::head(&py::text(&v["error_msg"]), 60))); }
    Ok(String::new())
}
fn baidu_words(raw: &[u8]) -> Answer {
    let v: Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
    Ok(if v["errno"] == 0 { py::text(&v["data"][0]["v"]).trim().into() } else { String::new() })
}
fn md5(data: &[u8]) -> String {
    use windows_sys::Win32::Security::Cryptography::{BCryptHash, BCRYPT_MD5_ALG_HANDLE};
    let mut out = [0u8; 16];
    // SAFETY: both buffers are valid for the lengths passed; the algorithm handle is a system constant.
    let status = unsafe { BCryptHash(BCRYPT_MD5_ALG_HANDLE, std::ptr::null(), 0, data.as_ptr(), data.len() as u32, out.as_mut_ptr(), 16) };
    assert_eq!(status, 0, "MD5 is part of Windows");
    out.iter().map(|b| format!("{b:02x}")).collect()
}

/// Tries the services in turn; the first answer wins.
fn online(text: &str, to: &str, cfg: &Value) -> Answer {
    let (t, zh) = (text.trim(), chinese(to));
    let ask = |url: String, body: Option<String>, proxy: bool| {
        let headers = [BROWSER, FORM];
        https::fetch(&Request { url: &url, headers: &headers[..1 + body.is_some() as usize], body: body.as_deref().map(str::as_bytes), timeout_ms: 8000, proxy }).map_err(|e| e.to_string())
    };
    let gtx = |host: &str, proxy| google(&ask(format!("https://{host}/translate_a/single?client=gtx&sl=auto&tl={}&dt=t&q={}", if zh { "zh-CN" } else { "en" }, quote(t)), None, proxy)?);
    let field = |s: &str| quote(s).replace('/', "%2F");
    let official = || {
        let (app, key) = (set(cfg, "baidu_appid", ""), set(cfg, "baidu_key", ""));
        if app.is_empty() || key.is_empty() { return Ok(String::new()); }
        let q = py::head(t, 2000);
        let salt = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let sign = md5(format!("{app}{q}{salt}{key}").as_bytes());
        baidu(&ask("https://fanyi-api.baidu.com/api/trans/vip/translate".into(), Some(format!("q={}&from=auto&to={}&appid={}&salt={salt}&sign={sign}", field(q), if zh { "zh" } else { "en" }, field(&app))), false)?)
    };
    let words = || if !zh || t.chars().count() > 40 || has_cjk(t) { Ok(String::new()) } else { baidu_words(&ask("https://fanyi.baidu.com/sug".into(), Some(format!("kw={}", field(t))), false)?) };
    let memory = || if t.chars().count() > 480 { Ok(String::new()) } else {
        mymemory(&ask(format!("https://api.mymemory.translated.net/get?q={}&langpair={}%7C{}", quote(t), if has_cjk(t) { "zh-CN" } else { "en" }, if zh { "zh-CN" } else { "en" }), None, false)?)
    };
    let services: [(&str, &dyn Fn() -> Answer); 6] = [("google", &|| gtx("translate.googleapis.com", true)), ("google-direct", &|| gtx("translate.googleapis.com", false)),
        ("google-alt", &|| gtx("translate.google.com", false)), ("baidu", &official), ("baidu-sug", &words), ("mymemory", &memory)];
    let mut errors = Vec::new();
    for (name, service) in services {
        match service() { Ok(out) if !out.is_empty() => return Ok(out), Ok(_) => errors.push(format!("{name}: 空结果")), Err(e) => errors.push(format!("{name}: {}", py::head(&e, 80))) }
    }
    Err(format!("云端各源均失败 -> {}", errors.join("; ")))
}

fn chat_address(base: &str) -> String {
    let base = base.trim_end_matches('/');
    if base.ends_with("/chat/completions") { base.into() } else if base.ends_with("/v1") { format!("{base}/chat/completions") } else { format!("{base}/v1/chat/completions") }
}
fn alive(url: &str, timeout_ms: i32) -> bool { https::fetch(&Request { url, headers: &[], body: None, timeout_ms, proxy: false }).is_ok() }

impl Translator {
    /// `local` is `%LOCALAPPDATA%`, where models are kept.
    pub fn new(data: &Path, local: &Path) -> Self { Self { config: data.join("config.json"), local: local.into() } }
    fn stored(&self) -> Value { fs::read(&self.config).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({})) }
    pub fn config(&self) -> Value {
        let mut out = json!({"trans_engine": "cloud", "cloud_provider": "google", "api_endpoint": "https://api.openai.com/v1", "api_key": "", "api_model": "gpt-4o-mini", "baidu_appid": "", "baidu_key": "",
            "local_provider": "managed", "local_model": "", "local_model_profile": "auto", "local_models_dir": "", "local_runtime_path": "", "local_custom_models": [], "local_ollama_url": "http://127.0.0.1:11434",
            "local_ollama_model": "", "local_lmstudio_url": "http://127.0.0.1:1234", "local_lmstudio_model": "", "ngl": 99, "threads": 6, "ctx": 4096});
        let stored = self.stored();
        for (key, value) in out.as_object_mut().expect("literal object") {
            let Some(new) = stored.get(key) else { continue };
            *value = match key.as_str() {
                "local_custom_models" => new.as_array().into_iter().flatten().map(py::text).collect(),
                "ngl" | "threads" | "ctx" => match new { Value::String(s) => s.trim().parse::<i64>().ok(), Value::Number(_) | Value::Bool(_) => Some(py::int(new)), _ => None }.map_or_else(|| value.clone(), Into::into),
                _ => new.clone(),
            };
        }
        out
    }
    /// Other keys of the file (hotkeys, popup) belong to other parts of the toolbox and are kept.
    pub fn save(&self, updates: &Value) -> Value {
        let _one = crate::hotkeys::config_lock();
        let mut file = self.stored();
        for (k, v) in updates.as_object().into_iter().flatten() { file[k] = v.clone(); }
        let model = py::text(&updates["local_model"]).trim().to_owned();
        if !model.is_empty() { file["model"] = model.into(); }
        let saved = serde_json::to_vec_pretty(&file).map_err(std::io::Error::other).and_then(|b| py::replace_file(&self.config, &b));
        if let Err(e) = &saved { eprintln!("[translate] settings not saved: {e}"); }
        json!({"ok": saved.is_ok(), "config": self.config()})
    }
    pub fn translate(&self, body: &Value) -> (u16, Value) {
        let all = py::text(&body["text"]);
        let text = py::head(all.trim(), 5000);
        if text.is_empty() { return (400, json!({"error": "文本为空"})); }
        let to = if body["to"] == "en" { "en" } else { "zh" };
        let cfg = self.config();
        let engine = if py::truthy(&body["engine"]) { py::text(&body["engine"]) } else { py::text(&cfg["trans_engine"]) };
        if engine == "local" { if let Err(e) = ready(&cfg) { return (503, json!({"error": e})); } }
        let start = Instant::now();
        match match engine.as_str() { "cloud" => online(text, to, &cfg), "api" => api(text, to, &cfg), _ => self.local(text, to, &cfg) } {
            Ok(out) => (200, json!({"translation": out, "to": to, "ms": start.elapsed().as_millis() as u64, "engine": engine})),
            Err(e) => (500, json!({"error": format!("翻译执行失败: {}", py::head(&e, 150))})),
        }
    }
    /// The engine chosen in the settings.
    pub fn engine(&self) -> String { py::text(&self.config()["trans_engine"]) }
    /// Name of the engine for the translation window.
    pub fn label(&self) -> String {
        let cfg = self.config();
        let last = |s: String| s.rsplit('/').next().unwrap_or("").trim().to_owned();
        match self.engine().as_str() {
            "cloud" => "云端极速".into(),
            "api" => match last(py::text(&cfg["api_model"])) { m if m.is_empty() => "AI API".into(), m => format!("AI·{}", py::head(&m, 24)) },
            _ => {
                let provider = set(&cfg, "local_provider", "managed").to_lowercase();
                let named = |name: &str, model: String| if model.is_empty() { format!("{name} (未选模型)") } else { format!("{name} · {model}") };
                let name = match provider.as_str() {
                    "ollama" => named("Ollama", set(&cfg, "local_ollama_model", "")),
                    "lmstudio" => named("LM Studio", last(set(&cfg, "local_lmstudio_model", ""))),
                    _ => Path::new(&self.active(&cfg)).file_stem().unwrap_or_default().to_string_lossy().into_owned(),
                };
                format!("本地·{}", py::head(&name, 22))
            }
        }
    }
    /// `translate_unified`: one engine, no length limit and no fallback to another engine.
    pub fn with_engine(&self, text: &str, to: &str, engine: &str) -> Answer {
        let cfg = self.config();
        match engine { "cloud" => online(text, to, &cfg), "api" => api(text, to, &cfg), _ => { ready(&cfg)?; self.local(text, to, &cfg) } }
    }
    /// The chosen managed model: a file name or a path.
    pub fn active(&self, cfg: &Value) -> String { Some(set(cfg, "local_model", "")).filter(|m| !m.is_empty()).unwrap_or_else(|| set(&self.stored(), "model", "Qwen3.5-4B-Q4_K_M.gguf")) }
    /// For the translation window (`translate_stream_unified`): text as it comes from the chosen engine; online services answer at once.
    pub fn stream(&self, text: &str, to: &str, out: &mut dyn FnMut(&str)) -> Result<(), String> {
        let (cfg, engine) = (self.config(), self.engine());
        let mut any = false;
        let mut pass = |s: &str| { any = true; out(s); };
        let status = match engine.as_str() {
            "cloud" => { pass(&online(text, to, &cfg)?); 200 }
            "api" => { let (url, data, key) = api_request(text, to, &cfg, true); pieces(&url, &api_headers(&key), &data, 35_000, &mut pass)? }
            _ => {
                let (url, model, profile, managed) = self.server(&cfg)?;
                let mut ask = |structured| { let mut data = body(&profile, text, to, &model, structured); data["stream"] = true.into(); pieces(&url, &[JSON], &data.to_string(), 60_000, &mut pass) };
                let structured = managed && profile == "translategemma";
                match ask(structured)? { 400 | 422 | 500 if structured => ask(false)?, status => status }
            }
        };
        if status != 200 { return Err(format!("HTTP Error {status}")); }
        if !any { out(&self.with_engine(text, to, &engine)?); }
        Ok(())
    }
    /// Address, model name, profile, and whether it is the managed server.
    fn server(&self, cfg: &Value) -> Result<(String, String, String, bool), String> {
        let provider = set(cfg, "local_provider", "managed").to_lowercase();
        let kind = py::text(&cfg["local_model_profile"]);
        Ok(match provider.as_str() {
            "ollama" | "lmstudio" => {
                let (name, base) = if provider == "ollama" { ("Ollama", "http://127.0.0.1:11434") } else { ("LM Studio", "http://127.0.0.1:1234") };
                let model = set(cfg, &format!("local_{provider}_model"), "");
                if model.is_empty() { return Err(format!("未选择 {name} 模型")); }
                let used = profile(&kind, &model, &gguf::Header::default());
                (chat_address(&set(cfg, &format!("local_{provider}_url"), base)), model, used, false)
            }
            _ => {
                let active = self.active(cfg);
                let file = self.model_file(&active, cfg);
                let header = file.as_deref().map(gguf::header).unwrap_or_default();
                let name = file.as_deref().unwrap_or(Path::new(&active)).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (chat_address(&format!("http://127.0.0.1:{}", managed_port())), String::new(), profile(&kind, &name, &header), true)
            }
        })
    }
    fn local(&self, text: &str, to: &str, cfg: &Value) -> Answer {
        let (url, model, profile, managed) = self.server(cfg)?;
        let ask = |structured| {
            let data = body(&profile, text, to, &model, structured).to_string();
            https::send(&Request { url: &url, headers: &[JSON], body: Some(data.as_bytes()), timeout_ms: 60_000, proxy: false }).map_err(|e| e.to_string())
        };
        let structured = managed && profile == "translategemma";
        // Older servers do not know the structured message; the same request in plain words works there.
        let (status, raw) = match ask(structured)? { (400 | 422 | 500, _) if structured => ask(false)?, answer => answer };
        if status != 200 { return Err(format!("HTTP Error {status}")); }
        content(&raw)
    }
    /// Where models are looked for: the user's folder, the toolbox's own, then Hermes's.
    pub fn folders(&self, cfg: &Value) -> Vec<PathBuf> {
        let folder = py::text(&cfg["local_models_dir"]);
        Some(unquote(&folder)).filter(|f| !f.is_empty()).map(|f| Path::new(&f).components().collect()).into_iter()
            .chain([self.local.join(r"XiaoyuToolbox\models"), self.local.join(r"hermes\models")]).collect()
    }
    pub fn model_file(&self, active: &str, cfg: &Value) -> Option<PathBuf> {
        let wanted = PathBuf::from(unquote(active));
        if wanted.extension().is_some_and(|e| e.eq_ignore_ascii_case("gguf")) && wanted.is_file() { return Some(wanted); }
        let name = wanted.file_name()?;
        self.folders(cfg).into_iter().map(|d| d.join(name)).find(|p| p.is_file()).or_else(|| cfg["local_custom_models"].as_array()?.iter().map(|m| PathBuf::from(unquote(&py::text(m))))
            .find(|p| p.is_file() && p.file_name().is_some_and(|n| n.to_string_lossy().to_lowercase() == name.to_string_lossy().to_lowercase())))
    }
}
/// Address, body and `Authorization` (empty without a key).
fn api_request(text: &str, to: &str, cfg: &Value, stream: bool) -> (String, String, String) {
    let base = py::text(&cfg["api_endpoint"]);
    let base = if base.is_empty() { "https://api.openai.com/v1" } else { base.trim_end_matches('/') };
    let url = if base.ends_with("/chat/completions") { base.to_owned() } else { format!("{base}/chat/completions") };
    let model = Some(py::text(&cfg["api_model"])).filter(|m| !m.is_empty()).unwrap_or_else(|| "gpt-4o-mini".into());
    let data = json!({"model": model, "messages": [{"role": "system", "content": if chinese(to) { ZH } else { EN }}, {"role": "user", "content": text}], "temperature": 0.3, "max_tokens": 1024, "stream": stream}).to_string();
    (url, data, if py::truthy(&cfg["api_key"]) { format!("Bearer {}", py::text(&cfg["api_key"])) } else { String::new() })
}
fn api_headers(key: &str) -> Vec<(&str, &str)> { [JSON, ("Authorization", key)].into_iter().filter(|(_, v)| !v.is_empty()).collect() }
fn api(text: &str, to: &str, cfg: &Value) -> Answer {
    let (url, data, key) = api_request(text, to, cfg, false);
    content(&https::fetch(&Request { url: &url, headers: &api_headers(&key), body: Some(data.as_bytes()), timeout_ms: 35_000, proxy: false }).map_err(|e| e.to_string())?)
}
pub fn ready(cfg: &Value) -> Result<(), String> {
    match set(cfg, "local_provider", "managed").to_lowercase().as_str() {
        p @ ("ollama" | "lmstudio") => {
            let (name, base) = if p == "ollama" { ("Ollama", "http://127.0.0.1:11434") } else { ("LM Studio", "http://127.0.0.1:1234") };
            let url = set(cfg, &format!("local_{p}_url"), base);
            let url = url.trim_end_matches('/');
            if set(cfg, &format!("local_{p}_model"), "").is_empty() { return Err(format!("未选择 {name} 模型，请在「翻译引擎 → 本地模型」选择可用模型")); }
            let probe = if p == "ollama" { format!("{url}/api/tags") } else if url.ends_with("/v1") { format!("{url}/models") } else { format!("{url}/v1/models") };
            if alive(&probe, 800) { Ok(()) } else { Err(format!("{name} 服务未启动或不可达（{url}）")) }
        }
        _ if !managed_listens() => Err("本地模型后端未启动（8899 无监听），请启动模型或切换为云端/API引擎".into()),
        _ if !managed_answers(600) => Err("本地模型正在加载权重，请稍候几秒再试".into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn answers_of_the_services() {
        assert_eq!(google(r#"[[["你好 ","Hello"],["世界","x"],[null,null,"p"]],null]"#.as_bytes()), Ok("你好 世界".into()));
        assert_eq!(google(b"[null]"), Ok(String::new()));
        assert!(google(b"<html>").is_err());
        assert_eq!(mymemory(br#"{"responseData":{"translatedText":" hi "}}"#), Ok("hi".into()));
        assert_eq!(mymemory(br#"{"responseData":{"translatedText":"MYMEMORY WARNING: x"}}"#), Ok(String::new()));
        assert_eq!(baidu(br#"{"trans_result":[{"dst":"a"},{"dst":"b"}]}"#), Ok("a\nb".into()));
        assert_eq!(baidu(br#"{"error_code":"54001","error_msg":"Invalid Sign"}"#), Err("百度54001: Invalid Sign".into()));
        assert_eq!(baidu_words(br#"{"errno":0,"data":[{"k":"x","v":"n. y"}]}"#), Ok("n. y".into()));
        assert_eq!(md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(strip_think("a<think>x\ny</think>b <think>open"), "ab <think>open");
    }
    #[test]
    fn thoughts_are_removed_from_pieces() {
        let all = "a<b <think>x</thin y</think>译文<think>z</think>! <thi";
        for size in 1..12 {
            let mut f = ThinkFilter::default();
            let mut out = all.chars().collect::<Vec<_>>().chunks(size).map(|c| f.feed(&c.iter().collect::<String>())).collect::<String>();
            out += &f.end();
            assert_eq!(out, "a<b 译文! <thi", "{size}");
        }
        let mut f = ThinkFilter::default();
        assert_eq!((f.feed("ok<think>open"), f.end()), ("ok".into(), String::new()));
    }
    /// A made-up server on this computer; the answer is cut in the middle of a character.
    #[test]
    fn answers_come_in_pieces() {
        use std::io::{Read, Write};
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = server.local_addr().unwrap().port();
        let worker = std::thread::spawn(move || for (status, text) in [("200 OK", concat!(": hi\n\ndata: {\"choices\":[{\"delta\":{\"role\":\"a\"}}]}\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"<think>x</think>你\"}}]}\r\n\r\nbad\ndata: {\ndata: {\"choices\":[{\"delta\":{\"content\":\"好\"}}]}\n\ndata: [DONE]\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"no\"}}]}\n")), ("401 No", "")] {
            let (mut s, _) = server.accept().unwrap();
            let (mut ask, mut b) = (Vec::new(), [0; 4096]);
            while !String::from_utf8_lossy(&ask).ends_with('}') { let n = s.read(&mut b).unwrap(); ask.extend_from_slice(&b[..n]); }
            let ask = String::from_utf8_lossy(&ask).into_owned();
            assert!(ask.starts_with("POST /v1/chat/completions") && ask.contains("Authorization: Bearer test-key") && ask.contains("\"stream\":true"), "{ask}");
            let cut = text.find('你').map_or(0, |i| i + 1);
            s.write_all(format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", text.len()).as_bytes()).unwrap();
            for part in [&text.as_bytes()[..cut], &text.as_bytes()[cut..]] { s.write_all(part).unwrap(); s.flush().unwrap(); std::thread::sleep(Duration::from_millis(60)); }
        });
        let dir = std::env::temp_dir().join(format!("xy-stream-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), json!({"trans_engine": "api", "api_endpoint": format!("http://127.0.0.1:{port}/v1"), "api_key": "test-key"}).to_string()).unwrap();
        let t = Translator::new(&dir, &dir);
        let mut got = vec![];
        assert_eq!(t.stream("Hi", "zh", &mut |s| got.push(s.to_owned())), Ok(()));
        assert_eq!(got, ["你", "好"]);
        assert_eq!(t.stream("Hi", "zh", &mut |_| panic!("no text")), Err("HTTP Error 401".into()));
        worker.join().unwrap();
        let _ = fs::remove_dir_all(dir);
    }
    #[test]
    fn profiles() {
        let none = gguf::Header::default();
        for (name, want) in [("HY-MT1.5.gguf", "hy_mt"), ("translategemma-4b", "translategemma"), ("Qwen3.5-4B", "qwen_think"), ("llama", "generic_chat")] { assert_eq!(profile("auto", name, &none), want); }
        assert_eq!(profile("", "llama", &gguf::Header { thinks: true, ..none.clone() }), "qwen_think");
        assert_eq!(profile(" HY_MT ", "qwen3", &none), "hy_mt");
    }
    /// Expected text comes from `local_model_manager.build_translation_payload`; the other shapes are in `compare_translate.py`.
    #[test]
    fn structured_request() {
        let same = |text, to, want: &str| assert_eq!(body("translategemma", text, to, "", true), serde_json::from_str::<Value>(want).unwrap());
        same("Hi", "zh", r#"{"messages": [{"role": "user", "content": [{"type": "text", "source_lang_code": "en", "target_lang_code": "zh", "text": "Hi"}]}], "max_tokens": 400, "temperature": 0.3, "top_p": 0.9, "stream": false}"#);
        same("你好", "en", r#"{"messages": [{"role": "user", "content": [{"type": "text", "source_lang_code": "zh", "target_lang_code": "en", "text": "你好"}]}], "max_tokens": 400, "temperature": 0.3, "top_p": 0.9, "stream": false}"#);
    }
}
