//! Reading side of the AI pages (`ai_hub.py`): news, briefings, leaderboards and the model catalogue.
//! The caches are written by the fetcher; `ai_static.json` holds the built-in snapshot and option lists.
use crate::{https, py};
use serde_json::{json, Map, Value};
use std::{collections::HashMap, fs, path::{Path, PathBuf}, sync::{Arc, LazyLock, Mutex}};

static BUILT_IN: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("ai_static.json")).expect("built-in AI data"));

type Stamp = (u64, u64);
pub struct Library { dir: PathBuf, files: Mutex<HashMap<&'static str, (Stamp, Arc<Value>)>> }

/// `max(1, min(int(text), top))`; anything `int()` refuses means `default`.
fn limit(text: &str, default: usize, top: i64) -> usize { text.trim().parse::<i64>().map_or(default, |n| n.clamp(1, top) as usize) }
fn needle(s: &str) -> String { s.to_lowercase().trim().to_owned() }
fn holds(v: &Value, s: &str) -> bool { v.as_str().is_some_and(|t| t.to_lowercase().contains(s)) }
fn filled(board: Option<&Value>) -> bool { board.is_some_and(|b| py::truthy(&b["items"])) }
fn first(items: [&Value; 2]) -> Value { items.into_iter().find(|v| py::truthy(v)).cloned().unwrap_or_else(|| json!("")) }

/// Picture hosts of the news sources. Others are only allowed once the fetcher has recorded them in a cache: this route
/// must not become a way to read any address through this computer.
const PICTURE_HOSTS: &[&str] = &[
    "twimg.com", "huggingface.co", "techcrunch.com", "theverge.com", "vox-cdn.com", "jiqizhixin.com", "qbitai.com", "the-decoder.com", "ithome.com", "wp.com"];
fn public_name(host: &str) -> bool { host.contains('.') && !host.ends_with(".local") && !host.contains([':', '[']) && !host.rsplit('.').next().is_some_and(|p| p.is_empty() || p.bytes().all(|b| b.is_ascii_digit())) }
/// The checked address, percent encoded, or `None` when it is not allowed.
fn picture_address(src: &str, recorded: &dyn Fn(&str) -> bool) -> Option<String> {
    let rest = src.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#', '\\']).next()?.to_lowercase();
    let known = PICTURE_HOSTS.iter().any(|h| host.strip_suffix(h).is_some_and(|p| p.is_empty() || p.ends_with('.')));
    let path = rest.split(['?', '#']).next()?;
    if path.contains("..") || rest.contains('\\') || !public_name(&host) || !(known || recorded(&host)) { return None; }
    Some(src.split('#').next()?.bytes().map(|b| if b.is_ascii_graphic() { (b as char).to_string() } else { format!("%{b:02X}") }).collect())
}
/// By file extension first, then by what the server says.
fn picture_type(address: &str, kind: &str) -> &'static str {
    let path = address.split('?').next().unwrap_or("").to_lowercase();
    let known = |s: &str| match s { "jpg" | "jpeg" => Some("image/jpeg"), "png" => Some("image/png"), "webp" => Some("image/webp"), "gif" => Some("image/gif"), _ => None };
    let kind = kind.to_lowercase();
    path.rsplit('/').next().and_then(|f| f.rsplit_once('.')).and_then(|(_, e)| known(e))
        .or_else(|| known(kind.split(';').next()?.trim().rsplit('/').next()?)).unwrap_or("image/png")
}

impl Library {
    pub fn new(dir: &Path) -> Self { Self { dir: dir.into(), files: Mutex::default() } }
    /// Parsed once per file version; the leaderboard caches are several megabytes.
    fn file(&self, name: &'static str) -> Option<Arc<Value>> {
        let path = self.dir.join(name);
        let meta = fs::metadata(&path).ok()?;
        let stamp = (meta.len(), py::mtime(&meta).to_bits());
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, v)) = files.get(name) { if *s == stamp { return Some(v.clone()); } }
        let v: Arc<Value> = Arc::new(serde_json::from_slice(&fs::read(path).ok()?).ok()?);
        files.insert(name, (stamp, v.clone()));
        Some(v)
    }

    /// Drops parsed JSON caches from RAM when their modules are uninstalled.
    pub fn evict(&self, names: &[&'static str]) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        for name in names {
            files.remove(name);
        }
        if files.is_empty() {
            files.shrink_to_fit();
        }
    }

    /// `/api/ai/image`: some sites forbid embedding their pictures in other pages, so this service fetches them.
    pub fn picture(&self, src: &str) -> Result<(&'static str, Vec<u8>), (u16, Value)> {
        let recorded = |host: &str| ["ai_news_cache.json", "ai_briefings_cache.json"].iter().any(|f| self.file(f).is_some_and(|c| c["image_hosts"].as_array().is_some_and(|l| l.iter().any(|h| h == host))));
        let Some(address) = picture_address(src, &recorded) else { return Err((400, json!({"error": "不支持的图片地址"}))) };
        let headers = [("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) XiaoyuToolbox/2.1"), ("Accept", "image/*")];
        match https::send_typed(&https::Request { url: &address, headers: &headers, body: None, timeout_ms: 30_000, proxy: true }) {
            Ok((200, kind, data)) => Ok((picture_type(&address, &kind), data)),
            Ok((status, ..)) => Err((502, json!({"error": format!("取图失败: HTTP Error {status}")}))),
            Err(e) => Err((502, json!({"error": format!("取图失败: {}", py::head(&e.to_string(), 120))}))),
        }
    }

    pub fn news(&self, category: &str, search: &str) -> Value {
        let cached = self.file("ai_news_cache.json");
        let cached = cached.as_deref().unwrap_or(&Value::Null);
        let (items, updated) = if py::truthy(&cached["items"]) { (&cached["items"], &cached["updated_at"]) }
            else if cached.is_array() && py::truthy(cached) { (cached, &Value::Null) } else { (&BUILT_IN["news"], &Value::Null) };
        let s = needle(search);
        let items = items.as_array().into_iter().flatten().filter(|n| {
            (category == "all" || category.is_empty() || n["category"] == category)
                && (s.is_empty() || holds(&n["title"], &s) || holds(&n["summary"], &s) || n["tags"].as_array().is_some_and(|t| t.iter().any(|t| holds(t, &s))))
        }).collect::<Vec<_>>();
        let updated = if py::truthy(updated) { updated.clone() } else { chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string().into() };
        json!({"status": "ok", "total": items.len(), "updated_at": updated, "category": category, "items": items})
    }

    pub fn briefings(&self, count: &str) -> Value {
        let Some(cached) = self.file("ai_briefings_cache.json").filter(|c| c.is_object()) else {
            return json!({"status": "ok", "source": "empty", "total": 0, "updated_at": "", "items": []});
        };
        let mut items = cached["items"].as_array().map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_default();
        items.sort_by(|a, b| b["published_at"].as_str().unwrap_or("").cmp(a["published_at"].as_str().unwrap_or("")));
        let field = |key: &str, default: &str| cached.get(key).cloned().unwrap_or_else(|| default.into());
        json!({"status": "ok", "source": "live", "provider": field("provider", "llmpk"), "total": items.len(), "updated_at": field("updated_at", ""),
            "source_url": field("source_url", ""), "items": items.iter().take(limit(count, 30, 100)).collect::<Vec<_>>()})
    }

    fn dimensions(&self) -> Value {
        let cached = self.file("ai_models_cache.json");
        let cached = cached.as_deref().unwrap_or(&Value::Null);
        let aa = &cached["sources"]["aa"];
        let dims = if py::truthy(aa) { &aa["dimensions"] } else { &cached["dimensions"] };
        if dims.as_array().is_some_and(|d| d.len() >= 8) { dims.clone() } else { BUILT_IN["dimensions"].clone() }
    }

    pub fn rankings(&self, asked: &str) -> Value {
        let cached = self.file("ai_rankings_cache.json");
        // A malformed board is ignored without hiding its valid siblings.
        let live = |id: &str| cached.as_deref().and_then(|c| c["rankings"].get(id)).filter(|b| b.is_object());
        let named = |prefix: &str| cached.as_deref().and_then(|c| c["rankings"].as_object()).into_iter().flatten()
            .filter(|(k, b)| k.starts_with(prefix) && b.is_object())
            .map(|(k, b)| {
                let name = [&b["subnav_name"], &b["name"]].into_iter().find(|v| py::truthy(v)).cloned().unwrap_or_else(|| k.as_str().into());
                json!({"id": k, "name": name})
            })
            .collect::<Vec<_>>();
        let sources = json!({"arena": named("arena__"), "livebench": named("livebench__"), "vals": BUILT_IN["vals"], "seal": BUILT_IN["seal"], "media": BUILT_IN["media"]});
        let snapshot = |id: &str| BUILT_IN["rankings"].get(id);
        let answer = |category: &str, data: Value, error: Option<String>| {
            let mut out = json!({"status": "ok", "category": category, "data": data, "available_categories": BUILT_IN["categories"], "capability_dimensions": self.dimensions(), "source_categories": sources});
            if let Some(e) = error { out["error"] = e.into(); }
            out
        };
        let mut id = match asked {
            "arena" => if live("arena__text__overall").is_none() && (live("arena").is_some() || snapshot("arena").is_some()) { "arena" } else { "arena__text__overall" },
            "livebench" => "livebench__overall",
            "vals" => "vals__index",
            "seal" => "seal__swe_bench_pro",
            "video" | "image" | "audio" | "multimodal" => BUILT_IN["media"][asked][0]["id"].as_str().unwrap_or(asked),
            other => other,
        };
        // The multimodal boards show the Arena vision and document boards under their own id.
        if let Some(arena) = match id { "multimodal__vision" => Some("arena__vision__overall"), "multimodal__document" => Some("arena__document__overall"), _ => None } {
            return match live(arena).filter(|b| filled(Some(b))) {
                Some(b) => { let mut b = b.clone(); b["source"] = "live".into(); answer(id, b, None) }
                None => answer(id, Value::Null, Some("该多模态榜尚未抓取（取自 LMArena 视觉 / 文档榜缓存），请点「刷新数据」重试".into())),
            };
        }
        if id == "capability" { id = ["cap_frontiercode", "cap_briefcase"].into_iter().find(|k| live(k).is_some()).unwrap_or("cap_gdpval"); }
        let starts = |list: &[&str]| list.iter().any(|p| id.starts_with(p));
        // A missing board must say so; falling through would show another board under this name.
        let missing = if live(id).is_none() && matches!(id, "aa_coding_agent" | "aa_cyber") { Some("该 AA 专项榜尚未抓取，请点「刷新数据」重试".to_owned()) }
            else if live(id).is_none() && starts(&["cap_"]) {
                let known = self.dimensions().as_array().is_some_and(|d| d.iter().any(|d| d["key"] == id[4..]));
                Some(if known { "能力榜数据尚未抓取（缓存缺失），请点「立即更新」重试".into() } else { format!("未知的能力维度：{}", &id[4..]) })
            }
            else if live(id).is_none() && starts(&["arena__", "livebench__"]) { Some("所选来源榜单尚未抓取，请点「刷新数据」重试".into()) }
            else if !filled(live(id)) && (id == "livecodebench" || starts(&["vals__", "seal__"])) { Some("所选代码 / 聚合榜单尚未抓取，请点「刷新数据」重试".into()) }
            else if !filled(live(id)) && starts(&["video__", "image__", "audio__"]) { Some("所选媒体榜单尚未抓取，请点「刷新数据」重试".into()) }
            else { None };
        if missing.is_some() { return answer(id, Value::Null, missing); }
        if live(id).is_none() && snapshot(id).is_none() { id = "overall"; }
        let with = |base: &Value, extra: &[(&str, Value)]| {
            let mut b = base.as_object().cloned().unwrap_or_else(Map::new);
            for (k, v) in extra { if !b.contains_key(*k) { b.insert((*k).into(), v.clone()); } }
            Value::Object(b)
        };
        let data = match (live(id), snapshot(id)) {
            (Some(b), _) if filled(Some(b)) => b.clone(),
            (_, Some(s)) => with(s, &[("source", "snapshot".into())]),
            (Some(b), None) => { let mut b = with(b, &[("name", id.into()), ("source", "live".into())]); b["items"] = json!([]); b }
            (None, None) => Value::Null,
        };
        answer(id, data, None)
    }

    pub fn models(&self, q: &str, count: &str, source: &str, board: &str) -> (u16, Value) {
        if !matches!(source, "aa" | "arena" | "livebench" | "vals") {
            return (400, json!({"status": "error", "error": format!("未知模型数据源: {source}"), "total": 0, "updated_at": "", "dimensions": [], "items": []}));
        }
        let default_dims = if source == "aa" { BUILT_IN["dimensions"].clone() } else { json!([]) };
        let empty = |board: &str| (200, json!({"status": "ok", "source": source, "board": board, "total": 0, "updated_at": "", "source_updated_at": "", "published_at": "", "dimensions": default_dims, "items": [], "board_options": []}));
        let Some(cached) = self.file("ai_models_cache.json") else { return empty(board) };
        // The older file held only the AA catalogue at top level.
        let data = if cached["sources"].is_object() { &cached["sources"][source] } else if source == "aa" { &*cached } else { &Value::Null };
        let (mut catalog, mut shown) = (data, board.to_owned());
        if source == "arena" {
            let boards = &data["boards"];
            catalog = &boards[board];
            if !py::truthy(catalog) {
                let Some(b) = Some(&boards["text"]).filter(|b| py::truthy(b)).or_else(|| boards.as_object()?.values().next()) else { return empty(board) };
                catalog = b;
                if let Some(name) = b["board"].as_str().filter(|n| !n.is_empty()) { shown = name.into(); }
                if !py::truthy(b) { return empty(&shown); }
            }
        }
        let s = needle(q);
        let models = catalog["models"].as_array().into_iter().flatten().filter(|m| s.is_empty() || holds(&m["name"], &s) || holds(&m["org"], &s)).collect::<Vec<_>>();
        let list = |v: &Value, default: Value| if py::truthy(v) { v.clone() } else { default };
        (200, json!({"status": "ok", "source": source, "board": if source == "arena" { Some(shown) } else { None }, "total": models.len(),
            "updated_at": first([&catalog["updated_at"], &data["updated_at"]]), "source_updated_at": data.get("updated_at").cloned().unwrap_or_else(|| "".into()),
            "published_at": first([&catalog["published_at"], &data["published_at"]]), "dimensions": list(&catalog["dimensions"], default_dims.clone()),
            "board_options": list(&data["board_options"], json!([])), "items": models.iter().take(limit(count, 300, 5000)).collect::<Vec<_>>()}))
    }
}

#[test]
fn only_known_pictures() {
    let recorded = |h: &str| h == "cdn.sierra.ai" || h == "10.0.0.1";
    let check = |s: &str| picture_address(s, &recorded);
    for good in ["https://pbs.twimg.com/a?format=webp", "https://twimg.com/x.png", "https://CDN.sierra.ai/x"] { assert_eq!(check(good).as_deref(), Some(good)); }
    assert_eq!(check("https://i0.wp.com/图 a.png#x").as_deref(), Some("https://i0.wp.com/%E5%9B%BE%20a.png"));
    for bad in ["", "http://twimg.com/x", "https://eviltwimg.com/x", "https://twimg.com.evil.com/x", "https://a@twimg.com:1/x", "https://twimg.com/../x", "https://10.0.0.1/x", "https://localhost/x", "https://twimg.com:8443/x",
        "https://evil.com\\.twimg.com/x", "https://evil.com?.twimg.com", "https://evil.com#.twimg.com", "https://user@evil.com/.twimg.com"] { assert_eq!(check(bad), None, "{bad}"); }
    for (address, kind, want) in [("https://a/x.JPG?y=.png", "", "image/jpeg"), ("https://a/x", "image/webp; q", "image/webp"), ("https://a.gif/x", "text/html", "image/png")] { assert_eq!(picture_type(address, kind), want); }
}
