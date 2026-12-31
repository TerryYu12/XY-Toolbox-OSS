//! Tools overview (`/api/stats/tools`), toolbox status/features/update (`/api/toolbox/*`), and DWM window frame theme (`/api/window/theme`).
use crate::{https, local, py, sources::Sources, stats::{Stats, Window}, translate};
use chrono::Local;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

pub(crate) const BUILD_VERSION: &str = include_str!("../../VERSION");
const UPDATE_CACHE_TTL_SECS: f64 = 3600.0;
const GITHUB_RELEASE_API: &str = "https://api.github.com/repos/TerryYu12/XY-Toolbox-OSS/releases/latest";

#[link(name = "user32")]
extern "system" {
    fn FindWindowW(class_name: *const u16, window_name: *const u16) -> *mut c_void;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmSetWindowAttribute(
        hwnd: *mut c_void,
        dw_attribute: u32,
        pv_attribute: *const c_void,
        cb_attribute: u32,
    ) -> i32;
}

pub struct Toolbox {
    data_dir: PathBuf,
    update_cache: Mutex<(f64, Option<Value>)>,
}

impl Toolbox {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            update_cache: Mutex::new((0.0, None)),
        }
    }

    pub fn app_version(&self) -> String {
        for cand in [self.data_dir.join("VERSION"), PathBuf::from("VERSION")] {
            if let Ok(s) = fs::read_to_string(cand) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_owned();
                }
            }
        }
        // 只下载单个 exe 时旁边没有 VERSION，用编译时的版本号，否则检查更新永远没有结果
        BUILD_VERSION.trim().to_owned()
    }

    pub fn status(
        &self,
        listen_port: u16,
        cfg: &Value,
        trans_cfg: &Value,
        translate: &translate::Translator,
        local: &Arc<local::Local>,
    ) -> Value {
        let local_st = local.status(false);
        let ready = translate::ready(trans_cfg).is_ok() || local_st["running"].as_bool() == Some(true);
        let model = translate.active(trans_cfg);


        json!({
            "app_name": "小宇工具箱",
            "version": self.app_version(),
            "generated_at": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "features": features_list(),
            "hotkeys": {
                "zh": cfg["hotkey_zh"].as_str().unwrap_or("ctrl+shift+t"),
                "en": cfg["hotkey_en"].as_str().unwrap_or("ctrl+shift+e"),
                "ocr": cfg["hotkey_ocr"].as_str().unwrap_or("ctrl+alt+s"),
                "clip": cfg["hotkey_clip"].as_str().unwrap_or("ctrl+alt+v"),
            },
            "stats_port": listen_port,
            "trans_config": trans_cfg,
            "proxy_health": {"ok": local_st["running"].as_bool().unwrap_or(false)},
            "translate": {
                "running": ready,
                "port": translate::managed_port(),
                "engine": trans_cfg["trans_engine"].as_str().unwrap_or("cloud"),
                "provider": trans_cfg["local_provider"].as_str().unwrap_or("managed"),
                "model": model,
            },
            "ocr": {"available": true, "engine": "Windows.Media.Ocr"},
        })
    }

    pub fn check_update(&self, force: bool) -> Value {
        let now = unix_now_f64();
        let cur_ver = self.app_version();
        if !force {
            let guard = self.update_cache.lock().unwrap();
            if let (ts, Some(ref data)) = *guard {
                if now - ts < UPDATE_CACHE_TTL_SECS {
                    return data.clone();
                }
            }
        }

        let url = std::env::var("XY_TOOLBOX_RELEASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| GITHUB_RELEASE_API.to_owned());
        let ua = format!("XiaoyuToolbox/{cur_ver}");
        let req = https::Request {
            url: &url,
            headers: &[("User-Agent", &ua), ("Accept", "application/vnd.github.v3+json")],
            body: None,
            timeout_ms: 4_000,
            proxy: !is_loopback_url(&url),
        };

        let res = match https::send_full(&req, 2 << 20) {
            Ok(ans) if ans.status == 200 => match serde_json::from_slice::<Value>(&ans.body) {
                Ok(data) => {
                    let tag_name = data["tag_name"].as_str().unwrap_or("");
                    let latest_ver = if tag_name.is_empty() {
                        "unknown"
                    } else {
                        tag_name.trim_start_matches(['v', 'V'])
                    };
                    let cur_t = parse_version(&cur_ver);
                    let lat_t = parse_version(latest_ver);
                    let has_update = !lat_t.is_empty() && !cur_t.is_empty() && lat_t > cur_t;

                    let mut download_url = data["html_url"].as_str().unwrap_or("").to_owned();
                    if let Some(assets) = data["assets"].as_array() {
                        for asset in assets {
                            let name = asset["name"].as_str().unwrap_or("").to_lowercase();
                            if name.ends_with(".zip") || name.ends_with(".exe") {
                                if let Some(bdu) = asset["browser_download_url"].as_str().filter(|s| !s.is_empty()) {
                                    download_url = bdu.to_owned();
                                    break;
                                }
                            }
                        }
                    }

                    json!({
                        "ok": true,
                        "has_update": has_update,
                        "current_version": cur_ver,
                        "latest_version": latest_ver,
                        "release_title": data["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(tag_name),
                        "release_notes": data["body"].as_str().unwrap_or(""),
                        "release_url": data["html_url"].as_str().unwrap_or(""),
                        "download_url": download_url,
                        "published_at": data["published_at"].as_str().unwrap_or(""),
                        "checked_at": now,
                    })
                }
                Err(e) => json!({
                    "ok": false,
                    "error": format!("检查更新失败: {}", py::head(&e.to_string(), 80)),
                    "current_version": cur_ver,
                    "checked_at": now,
                }),
            },
            Ok(ans) if ans.status == 404 => json!({
                "ok": true,
                "has_update": false,
                "current_version": cur_ver,
                "latest_version": cur_ver,
                "message": "当前已是最新版本（暂无已发布的 Release）",
                "checked_at": now,
            }),
            Ok(ans) if ans.status == 403 => json!({
                "ok": false,
                "error": "GitHub API 访问受限（请求超频），请稍后再试",
                "current_version": cur_ver,
                "checked_at": now,
            }),
            Ok(ans) => json!({
                "ok": false,
                "error": format!("检查更新失败 (HTTP {})", ans.status),
                "current_version": cur_ver,
                "checked_at": now,
            }),
            Err(e) => json!({
                "ok": false,
                "error": format!("无法连接到更新服务: {}", py::head(&e.to_string(), 80)),
                "current_version": cur_ver,
                "checked_at": now,
            }),
        };

        let mut guard = self.update_cache.lock().unwrap();
        *guard = (now, Some(res.clone()));
        res
    }

    fn theme_pref_file(&self) -> PathBuf {
        self.data_dir.join("window_theme.txt")
    }

    pub fn window_theme_pref(&self) -> String {
        fs::read_to_string(self.theme_pref_file())
            .ok()
            .map(|s| s.trim().to_lowercase())
            .filter(|v| matches!(v.as_str(), "dark" | "light"))
            .unwrap_or_else(|| "dark".into())
    }

    pub fn get_window_theme(&self) -> Value {
        json!({"ok": true, "theme": self.window_theme_pref()})
    }

    pub fn set_window_theme(&self, body: &Value) -> (u16, Value) {
        let mode = body["theme"].as_str().unwrap_or("").trim().to_lowercase();
        if !matches!(mode.as_str(), "dark" | "light") {
            return (400, json!({"ok": false, "error": "theme 需为 dark/light"}));
        }
        let _ = py::replace_file(&self.theme_pref_file(), mode.as_bytes());
        let applied = apply_dwm_to_titles(&["XY-Toolbox", "小宇工具箱"], mode == "dark");
        (200, json!({"ok": true, "theme": mode, "applied": applied}))
    }
}

pub fn features() -> Value {
    json!({"features": features_list()})
}

fn features_list() -> Value {
    json!([
        {
            "id": "translate", "name": "翻译专区", "icon": "translate",
            "desc": "本地离线大模型 / 云端极速 / 自定义 AI API 三引擎自由切换，支持划词即译与框选 OCR",
            "page": "#/translate", "ready": true
        },
        {
            "id": "ai", "name": "AI 专区", "icon": "sparkles",
            "desc": "每日全球 AI 前沿快讯速递，多维度权威大模型天梯排行榜（综合/代码/开源/性价比）",
            "page": "#/ai", "ready": true
        },
        {
            "id": "agent", "name": "Agent 专区", "icon": "cpu",
            "desc": "Token 多源聚合记账与缓存分析，CommandCode 多账号一键切换与反代路由",
            "page": "#/agent", "ready": true
        },
        {
            "id": "tokens", "name": "Token 统计 (直达)", "icon": "chart",
            "desc": "各 AI 工具与 Agent 的 Token 消耗明细、缓存命中率及成本精确核算",
            "page": "#/agent/token", "ready": true
        }
    ])
}

pub fn tools_overview(stats: &Stats, sources: &Sources, window: Window) -> Value {
    let mut tools = Vec::new();
    for a in stats.agents(window) {
        if !a["error"].is_null() {
            continue;
        }
        let name = a["name"].as_str().unwrap_or("default");
        let inp = a["input"].as_i64().unwrap_or(0);
        let out = a["output"].as_i64().unwrap_or(0);
        let cr = a["cache_read"].as_i64().unwrap_or(0);
        let cw = a["cache_write"].as_i64().unwrap_or(0);
        let reqs = a["api_calls"].as_i64().filter(|n| *n > 0).unwrap_or_else(|| a["sessions"].as_i64().unwrap_or(0));
        tools.push(json!({
            "name": format!("Hermes·{name}"),
            "group": "Hermes",
            "available": true,
            "source": "hermes:sessions",
            "requests": reqs,
            "sessions": a["sessions"].as_i64().unwrap_or(0),
            "input": inp,
            "output": out,
            "cache_read": cr,
            "cache_write": cw,
            "total_tokens": inp + out + cr + cw,
            "cache_hit_rate": a["cache_hit_rate"].as_f64().unwrap_or(0.0),
            "cost_usd": a["cost_usd"],
            "cost_anomaly": a["cost_anomaly"].as_bool().unwrap_or(false),
        }));
    }

    let grp_map: HashMap<&str, (&str, &str)> = [
        ("claude", ("Claude", "claude:native")),
        ("cc_haha", ("Claude", "cc_haha:native")),
        ("opencode", ("OpenCode", "opencode:native")),
        ("xiaomi_mimo", ("Xiaomi MiMo", "xiaomi_mimo:native")),
        ("workbuddy", ("WorkBuddy", "workbuddy:native")),
        ("codex", ("Codex", "codex:native")),
        ("dsh", ("DSH", "dsh:native")),
        ("zcode", ("ZCode", "zcode:native")),
        ("pi", ("Pi", "pi:native")),
        ("antigravity", ("Antigravity", "antigravity:native")),
    ]
    .into_iter()
    .collect();

    for src in sources.all(window) {
        let id = src["id"].as_str().unwrap_or("");
        let native = format!("{id}:native");
        // Agents beyond the built-in ones only get a card once they have been used.
        let Some((group, source_tag)) = grp_map.get(id).copied().or_else(|| crate::agents::name(id).filter(|_| src["has_data"] == true).map(|n| (n, native.as_str()))) else { continue };
        let available = src["available"].as_bool().unwrap_or(false);
        let has_data = src["has_data"].as_bool().unwrap_or(false);
        if matches!(id, "opencode" | "xiaomi_mimo" | "workbuddy") && !(available && has_data) {
            continue;
        }
        let models = src["models"].as_array().cloned().unwrap_or_default();
        let (mut inp, mut out, mut cr, mut cw, mut cc, mut denom) = (0i64, 0i64, 0i64, 0i64, 0i64, 0i64);
        for m in &models {
            inp += m["input"].as_i64().unwrap_or(0);
            out += m["output"].as_i64().unwrap_or(0);
            cr += m["cache_read"].as_i64().unwrap_or(0);
            cw += m["cache_write"].as_i64().unwrap_or(0);
            cc += m["cache_creation"].as_i64().unwrap_or(0);
            denom += m["cache_denominator"].as_i64().unwrap_or(0);
        }
        let hit_rate = if denom > 0 { py::round(cr as f64 / denom as f64 * 100.0, 1) } else { 0.0 };
        tools.push(json!({
            "name": src["name"].as_str().unwrap_or(group),
            "app_type": id,
            "group": group,
            "available": available,
            "source": source_tag,
            "requests": src["requests"].as_i64().unwrap_or(0),
            "sessions": src["sessions"].as_i64().unwrap_or(0),
            "input": inp,
            "output": out,
            "cache_read": cr,
            "cache_write": cw,
            "cache_creation": cc,
            "total_tokens": src["total_tokens"].as_i64().unwrap_or(0),
            "cache_hit_rate": hit_rate,
            "models_count": models.len(),
            "cost_usd": Value::Null,
        }));
    }

    json!({
        "generated_at": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
        "since": window.since,
        "until": window.until,
        "tools": tools,
    })
}

pub fn parse_version(v: &str) -> Vec<u64> {
    let clean = v.trim().trim_start_matches(['v', 'V']);
    clean
        .split('.')
        .filter_map(|seg| {
            let digits: String = seg.chars().take_while(|c| c.is_ascii_digit()).collect();
            (!digits.is_empty()).then(|| digits.parse::<u64>().ok()).flatten()
        })
        .collect()
}

fn apply_dwm_to_titles(titles: &[&str], enable: bool) -> bool {
    if matches!(std::env::var("XY_NO_DWM").ok().as_deref(), Some(v) if !v.is_empty() && v != "0") {
        return false;
    }
    let val: i32 = i32::from(enable);
    for title in titles {
        let w_title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        unsafe {
            let hwnd = FindWindowW(std::ptr::null(), w_title.as_ptr());
            if hwnd.is_null() {
                continue;
            }
            for attr in [20u32, 19u32] {
                if DwmSetWindowAttribute(hwnd, attr, (&raw const val).cast(), 4) == 0 {
                    return true;
                }
            }
        }
    }
    false
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let name = match host.rsplit_once(':') { Some((n, _)) if !n.ends_with(']') => n, _ => host };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

fn unix_now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_and_window_theme_validation() {
        assert_eq!(parse_version("v1.2.10-beta"), vec![1, 2, 10]);
        assert!(parse_version("v1.2.10") > parse_version("1.2.9"));

        let base = std::env::temp_dir().join(format!("xy-toolbox-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        std::env::set_var("XY_NO_DWM", "1");

        let tb = Toolbox::new(&base);
        assert_eq!(tb.get_window_theme()["theme"], "dark");
        if !Path::new("VERSION").exists() {
            assert_eq!(tb.app_version(), BUILD_VERSION.trim());
        }
        fs::write(base.join("VERSION"), "9.9.9\n").unwrap();
        assert_eq!(tb.app_version(), "9.9.9");
        let (code_bad, bad) = tb.set_window_theme(&json!({"theme": "sepia"}));
        assert_eq!(code_bad, 400);
        assert_eq!(bad["ok"], false);

        let (code_ok, ok) = tb.set_window_theme(&json!({"theme": "light"}));
        assert_eq!(code_ok, 200);
        assert_eq!(ok["theme"], "light");
        assert_eq!(tb.get_window_theme()["theme"], "light");

        let feats = features();
        assert_eq!(feats["features"].as_array().unwrap().len(), 4);

        let _ = fs::remove_dir_all(&base);
    }
}
