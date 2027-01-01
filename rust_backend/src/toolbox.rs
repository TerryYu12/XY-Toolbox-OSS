//! Tools overview (`/api/stats/tools`), toolbox status/features/update (`/api/toolbox/*`), and DWM window frame theme (`/api/window/theme`).
use crate::{common, https, local, py, sources::Sources, stats::{Stats, Window}, translate};
use chrono::Local;
use serde_json::{json, Value};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    collections::HashMap,
    ffi::c_void,
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub(crate) const BUILD_VERSION: &str = include_str!("../../VERSION");
const UPDATE_CACHE_TTL_SECS: f64 = 3600.0;
const GITHUB_RELEASE_API: &str = "https://api.github.com/repos/TerryYu12/XY-Toolbox-OSS/releases/latest";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const MIN_ASSET_BYTES_PROD: u64 = 512 * 1024;
const MIN_ASSET_BYTES_LOOPBACK: u64 = 16;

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

#[derive(Clone, Debug)]
struct UpdateJob {
    stage: String,
    version: String,
    asset_name: String,
    package_kind: String,
    downloaded_bytes: u64,
    total_bytes: u64,
    speed_bps: u64,
    sha256_verified: bool,
    expected_sha256: String,
    staged_path: Option<PathBuf>,
    message: String,
    error: String,
}

impl UpdateJob {
    fn idle() -> Self {
        Self {
            stage: "idle".to_owned(),
            version: String::new(),
            asset_name: String::new(),
            package_kind: String::new(),
            downloaded_bytes: 0,
            total_bytes: 0,
            speed_bps: 0,
            sha256_verified: false,
            expected_sha256: String::new(),
            staged_path: None,
            message: String::new(),
            error: String::new(),
        }
    }

    fn to_json(&self) -> Value {
        let percent = if self.total_bytes > 0 {
            ((self.downloaded_bytes as f64 / self.total_bytes as f64) * 100.0).clamp(0.0, 100.0)
        } else if matches!(self.stage.as_str(), "verifying" | "ready" | "installing") {
            100.0
        } else {
            0.0
        };
        json!({
            "ok": self.stage != "error",
            "stage": self.stage,
            "version": self.version,
            "asset_name": self.asset_name,
            "package_kind": self.package_kind,
            "downloaded_bytes": self.downloaded_bytes,
            "total_bytes": self.total_bytes,
            "percent": (percent * 10.0).round() / 10.0,
            "speed_bps": self.speed_bps,
            "sha256_verified": self.sha256_verified,
            "message": self.message,
            "error": self.error,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ChosenAsset {
    kind: String,
    name: String,
    url: String,
    size: u64,
    sha256_url: String,
    checksums_url: String,
}

pub struct Toolbox {
    data_dir: PathBuf,
    update_cache: Mutex<(f64, Option<Value>)>,
    update_job: Arc<Mutex<UpdateJob>>,
    update_cancel: Arc<AtomicBool>,
}

impl Toolbox {
    pub fn new(data_dir: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            update_cache: Mutex::new((0.0, None)),
            update_job: Arc::new(Mutex::new(UpdateJob::idle())),
            update_cancel: Arc::new(AtomicBool::new(false)),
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
                    let mut exe_asset_name = String::new();
                    let mut exe_download_url = String::new();
                    let mut exe_asset_size = 0u64;
                    let mut exe_sha256_url = String::new();
                    let mut zip_asset_name = String::new();
                    let mut zip_download_url = String::new();
                    let mut zip_asset_size = 0u64;
                    let mut zip_sha256_url = String::new();
                    let mut checksums_url = String::new();
                    if let Some(assets) = data["assets"].as_array() {
                        for asset in assets {
                            let raw_name = asset["name"].as_str().unwrap_or("").trim();
                            let name = raw_name.to_lowercase();
                            let bdu = asset["browser_download_url"].as_str().unwrap_or("").trim();
                            let size = asset["size"].as_u64().unwrap_or(0);
                            if bdu.is_empty() {
                                continue;
                            }
                            if name == "checksums.txt" {
                                checksums_url = bdu.to_owned();
                            } else if name.ends_with(".exe.sha256") {
                                exe_sha256_url = bdu.to_owned();
                            } else if name.ends_with(".zip.sha256") {
                                zip_sha256_url = bdu.to_owned();
                            } else if name.ends_with(".exe") && exe_download_url.is_empty() {
                                exe_asset_name = raw_name.to_owned();
                                exe_download_url = bdu.to_owned();
                                exe_asset_size = size;
                            } else if name.ends_with(".zip") && zip_download_url.is_empty() {
                                zip_asset_name = raw_name.to_owned();
                                zip_download_url = bdu.to_owned();
                                zip_asset_size = size;
                            }
                        }
                    }
                    if !zip_download_url.is_empty() {
                        download_url = zip_download_url.clone();
                    } else if !exe_download_url.is_empty() {
                        download_url = exe_download_url.clone();
                    }
                    let in_app_supported = !exe_download_url.is_empty() || !zip_download_url.is_empty();

                    json!({
                        "ok": true,
                        "has_update": has_update,
                        "current_version": cur_ver,
                        "latest_version": latest_ver,
                        "release_title": data["name"].as_str().filter(|s| !s.is_empty()).unwrap_or(tag_name),
                        "release_notes": data["body"].as_str().unwrap_or(""),
                        "release_url": data["html_url"].as_str().unwrap_or(""),
                        "download_url": download_url,
                        "exe_asset_name": exe_asset_name,
                        "exe_download_url": exe_download_url,
                        "exe_asset_size": exe_asset_size,
                        "exe_sha256_url": exe_sha256_url,
                        "zip_asset_name": zip_asset_name,
                        "zip_download_url": zip_download_url,
                        "zip_asset_size": zip_asset_size,
                        "zip_sha256_url": zip_sha256_url,
                        "checksums_url": checksums_url,
                        "in_app_supported": in_app_supported,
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

    pub fn update_status(&self) -> Value {
        self.update_job.lock().unwrap().to_json()
    }

    pub fn cancel_update_download(&self) -> Value {
        self.update_cancel.store(true, SeqCst);
        let mut guard = self.update_job.lock().unwrap();
        if matches!(guard.stage.as_str(), "downloading" | "verifying") {
            guard.stage = "cancelled".to_owned();
            guard.speed_bps = 0;
            guard.message = "已取消下载".to_owned();
        }
        json!({"ok": true, "stage": guard.stage})
    }

    pub fn start_update_download(&self) -> (u16, Value) {
        {
            let guard = self.update_job.lock().unwrap();
            if matches!(guard.stage.as_str(), "downloading" | "verifying" | "installing") {
                return (200, guard.to_json());
            }
        }

        let cached = {
            let guard = self.update_cache.lock().unwrap();
            guard.1.clone()
        };
        let check = cached.unwrap_or_else(|| self.check_update(false));
        if check["ok"].as_bool() != Some(true) || check["has_update"].as_bool() != Some(true) {
            return (400, json!({"ok": false, "error": "当前没有可下载的新版本"}));
        }

        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.data_dir.clone());
        let Some(asset) = choose_update_asset(&check, &exe_dir) else {
            return (400, json!({"ok": false, "error": "该版本未附带可下载的安装包资产"}));
        };

        let allow_loopback = std::env::var("XY_TOOLBOX_RELEASE_URL")
            .ok()
            .is_some_and(|u| is_loopback_url(u.trim()));
        if !is_allowed_update_url(&asset.url, allow_loopback) {
            return (400, json!({"ok": false, "error": "更新包下载地址不在白名单内"}));
        }

        let latest_ver = check["latest_version"].as_str().unwrap_or("").trim().to_owned();
        let stage_dir = update_staging_dir(&self.data_dir, &latest_ver);
        if let Err(e) = fs::create_dir_all(&stage_dir) {
            return (500, json!({"ok": false, "error": format!("无法创建更新缓存目录: {e}")}));
        }

        self.update_cancel.store(false, SeqCst);
        {
            let mut guard = self.update_job.lock().unwrap();
            *guard = UpdateJob {
                stage: "downloading".to_owned(),
                version: latest_ver.clone(),
                asset_name: asset.name.clone(),
                package_kind: asset.kind.clone(),
                downloaded_bytes: 0,
                total_bytes: asset.size,
                speed_bps: 0,
                sha256_verified: false,
                expected_sha256: String::new(),
                staged_path: None,
                message: "正在连接下载服务器…".to_owned(),
                error: String::new(),
            };
        }

        let job_arc = self.update_job.clone();
        let cancel_flag = self.update_cancel.clone();
        let cur_ver = self.app_version();
        std::thread::spawn(move || {
            run_update_download_worker(
                job_arc,
                cancel_flag,
                asset,
                stage_dir,
                cur_ver,
                allow_loopback,
            );
        });

        (200, self.update_job.lock().unwrap().to_json())
    }

    pub fn install_staged_update(&self) -> (u16, Value) {
        let (package_kind, version, staged_path, sha256_verified, expected_sha256) = {
            let guard = self.update_job.lock().unwrap();
            if guard.stage != "ready" {
                return (400, json!({"ok": false, "error": "更新包尚未下载或校验完成"}));
            }
            let Some(path) = guard.staged_path.clone() else {
                return (400, json!({"ok": false, "error": "缺少已暂存的安装包路径"}));
            };
            (
                guard.package_kind.clone(),
                guard.version.clone(),
                path,
                guard.sha256_verified,
                guard.expected_sha256.clone(),
            )
        };

        if !staged_path.is_file() {
            return (400, json!({"ok": false, "error": "暂存的更新包文件不存在"}));
        }

        if sha256_verified && !expected_sha256.is_empty() {
            match sha256_hex_file(&staged_path) {
                Ok(actual) if actual.eq_ignore_ascii_case(&expected_sha256) => {}
                Ok(_) => return (400, json!({"ok": false, "error": "安装前复验 SHA-256 失败，文件可能已损坏"})),
                Err(e) => return (500, json!({"ok": false, "error": format!("无法读取安装包校验: {e}")})),
            }
        }

        let target_exe = match std::env::current_exe() {
            Ok(p) => p,
            Err(e) => return (500, json!({"ok": false, "error": format!("无法定位当前程序路径: {e}")})),
        };
        let stage_dir = staged_path.parent().unwrap_or_else(|| Path::new("."));
        let script_path = stage_dir.join("apply_update.ps1");
        let script = build_apply_script(
            std::process::id(),
            &target_exe,
            &staged_path,
            &package_kind,
            &version,
            stage_dir,
        );
        let mut raw = vec![0xEFu8, 0xBB, 0xBF];
        raw.extend_from_slice(script.as_bytes());
        if let Err(e) = fs::write(&script_path, raw) {
            return (500, json!({"ok": false, "error": format!("写入更新脚本失败: {e}")}));
        }

        if std::env::var("XY_TOOLBOX_UPDATE_DRY_RUN").ok().as_deref() == Some("1") {
            let mut guard = self.update_job.lock().unwrap();
            guard.stage = "installing".to_owned();
            guard.message = "正在应用更新并重启…".to_owned();
            return (
                200,
                json!({
                    "ok": true,
                    "restarting": true,
                    "dry_run": true,
                    "script_path": script_path.to_string_lossy(),
                    "message": "正在应用更新并重启…"
                }),
            );
        }

        #[cfg(windows)]
        {
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File"])
                .arg(&script_path)
                .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
            if let Err(e) = cmd.spawn() {
                return (500, json!({"ok": false, "error": format!("启动更新器失败: {e}")}));
            }
        }
        #[cfg(not(windows))]
        {
            let _ = Command::new("pwsh").arg(&script_path).spawn();
        }

        {
            let mut guard = self.update_job.lock().unwrap();
            guard.stage = "installing".to_owned();
            guard.message = "正在应用更新并重启…".to_owned();
        }

        (
            200,
            json!({
                "ok": true,
                "restarting": true,
                "message": "正在应用更新并重启…"
            }),
        )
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

fn is_allowed_update_url(url: &str, allow_loopback: bool) -> bool {
    let u = url.trim();
    if u.is_empty() || u.len() > 4096 || u.contains(['\\', '"']) || u.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = u.strip_prefix("https://").or_else(|| allow_loopback.then(|| u.strip_prefix("http://")).flatten()) else {
        return false;
    };
    let host = rest.split(['/', '?']).next().unwrap_or("");
    if host.is_empty() || host.contains('@') {
        return false;
    }
    if allow_loopback && is_loopback_url(u) {
        return true;
    }
    let low = u.to_ascii_lowercase();
    low.starts_with("https://github.com/terryyu12/xy-toolbox-oss/")
        || low.starts_with("https://objects.githubusercontent.com/")
        || low.starts_with("https://release-assets.githubusercontent.com/")
}

fn choose_update_asset(data: &Value, exe_dir: &Path) -> Option<ChosenAsset> {
    let exe_url = data["exe_download_url"].as_str().unwrap_or("").trim();
    let exe_name = data["exe_asset_name"].as_str().unwrap_or("").trim();
    let exe_size = data["exe_asset_size"].as_u64().unwrap_or(0);
    let exe_sha = data["exe_sha256_url"].as_str().unwrap_or("").trim();

    let zip_url = data["zip_download_url"].as_str().unwrap_or("").trim();
    let zip_name = data["zip_asset_name"].as_str().unwrap_or("").trim();
    let zip_size = data["zip_asset_size"].as_u64().unwrap_or(0);
    let zip_sha = data["zip_sha256_url"].as_str().unwrap_or("").trim();

    let checksums_url = data["checksums_url"].as_str().unwrap_or("").trim().to_owned();
    let has_webui = exe_dir.join("webui").is_dir();

    if has_webui && !zip_url.is_empty() {
        return Some(ChosenAsset {
            kind: "zip".to_owned(),
            name: if zip_name.is_empty() { "XiaoyuToolbox-OSS.zip".to_owned() } else { zip_name.to_owned() },
            url: zip_url.to_owned(),
            size: zip_size,
            sha256_url: zip_sha.to_owned(),
            checksums_url,
        });
    }
    if !exe_url.is_empty() {
        return Some(ChosenAsset {
            kind: "exe".to_owned(),
            name: if exe_name.is_empty() { "XiaoyuToolbox-OSS.exe".to_owned() } else { exe_name.to_owned() },
            url: exe_url.to_owned(),
            size: exe_size,
            sha256_url: exe_sha.to_owned(),
            checksums_url,
        });
    }
    if !zip_url.is_empty() {
        return Some(ChosenAsset {
            kind: "zip".to_owned(),
            name: if zip_name.is_empty() { "XiaoyuToolbox-OSS.zip".to_owned() } else { zip_name.to_owned() },
            url: zip_url.to_owned(),
            size: zip_size,
            sha256_url: zip_sha.to_owned(),
            checksums_url,
        });
    }
    None
}

fn sanitize_path_token(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if clean.is_empty() || clean.starts_with('.') {
        fallback.to_owned()
    } else {
        clean
    }
}

fn update_staging_dir(data_dir: &Path, version: &str) -> PathBuf {
    let ver_dir = format!("v{}", sanitize_path_token(version, "latest"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|s| !s.is_empty()) {
        PathBuf::from(local).join("XiaoyuToolbox").join("updates").join(ver_dir)
    } else {
        data_dir.join("updates").join(ver_dir)
    }
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn parse_sha256_text(text: &str, asset_name: &str) -> Option<String> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    if !asset_name.is_empty() {
        let target = Path::new(asset_name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(asset_name);
        for line in &lines {
            let mut parts = line.split_whitespace();
            let Some(hash) = parts.next().filter(|h| is_hex64(h)) else { continue };
            if let Some(file_tok) = parts.next() {
                let norm = file_tok.trim_start_matches('*');
                let base = Path::new(norm).file_name().and_then(|n| n.to_str()).unwrap_or(norm);
                if base.eq_ignore_ascii_case(target) {
                    return Some(hash.to_ascii_lowercase());
                }
            }
        }
    }
    if lines.len() == 1 {
        let first = lines[0].split_whitespace().next().unwrap_or("");
        if is_hex64(first) {
            return Some(first.to_ascii_lowercase());
        }
    }
    None
}

fn sha256_hex_file(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| e.to_string())?;
    let digest = common::sha256(&bytes)?;
    Ok(digest.iter().map(|b| format!("{b:02x}")).collect())
}

fn fetch_expected_sha256(asset: &ChosenAsset, cur_ver: &str, allow_loopback: bool) -> Result<Option<String>, String> {
    let ua = format!("XiaoyuToolbox/{cur_ver}");
    for url in [&asset.sha256_url, &asset.checksums_url] {
        let u = url.trim();
        if u.is_empty() {
            continue;
        }
        if !is_allowed_update_url(u, allow_loopback) {
            return Err("校验文件地址不在白名单内".to_owned());
        }
        let req = https::Request {
            url: u,
            headers: &[("User-Agent", &ua)],
            body: None,
            timeout_ms: 8_000,
            proxy: !is_loopback_url(u),
        };
        let ans = https::send_full(&req, 512 * 1024).map_err(|e| format!("拉取 SHA-256 校验文件失败: {e}"))?;
        if ans.status != 200 {
            return Err(format!("拉取 SHA-256 校验文件失败 (HTTP {})", ans.status));
        }
        let txt = String::from_utf8_lossy(&ans.body);
        if let Some(hex) = parse_sha256_text(&txt, &asset.name) {
            return Ok(Some(hex));
        }
    }
    Ok(None)
}

fn fail_update_job(job_arc: &Arc<Mutex<UpdateJob>>, err: impl Into<String>) {
    let msg = err.into();
    let mut guard = job_arc.lock().unwrap();
    guard.stage = "error".to_owned();
    guard.speed_bps = 0;
    guard.error = msg.clone();
    guard.message = msg;
}

fn run_update_download_worker(
    job_arc: Arc<Mutex<UpdateJob>>,
    cancel_flag: Arc<AtomicBool>,
    asset: ChosenAsset,
    stage_dir: PathBuf,
    cur_ver: String,
    allow_loopback: bool,
) {
    let safe_name = sanitize_path_token(&asset.name, if asset.kind == "zip" { "update.zip" } else { "update.exe" });
    let final_path = stage_dir.join(&safe_name);
    let part_path = stage_dir.join(format!("{safe_name}.part"));
    let _ = fs::remove_file(&part_path);

    let ua = format!("XiaoyuToolbox/{cur_ver}");
    let headers = [("User-Agent", ua.as_str())];
    let routes: &[bool] = if is_loopback_url(&asset.url) { &[false] } else { &[true, false] };
    let mut last_err = String::from("无法连接下载服务器");
    let mut downloaded_ok = false;

    for &use_proxy in routes {
        if cancel_flag.load(SeqCst) {
            let _ = fs::remove_file(&part_path);
            return;
        }
        let req = https::Request {
            url: &asset.url,
            headers: &headers,
            body: None,
            timeout_ms: 25_000,
            proxy: use_proxy,
        };
        let mut stream = match https::open(&req) {
            Ok(s) => s,
            Err(e) => {
                last_err = format!("下载连接失败: {}", py::head(&e.to_string(), 80));
                continue;
            }
        };
        if stream.status != 200 {
            last_err = format!("下载失败 (HTTP {})", stream.status);
            continue;
        }

        let total = if stream.length() > 0 { stream.length() } else { asset.size };
        {
            let mut guard = job_arc.lock().unwrap();
            guard.total_bytes = total;
            guard.downloaded_bytes = 0;
            guard.message = "正在下载更新包…".to_owned();
        }

        let copy_res = (|| -> Result<u64, String> {
            let mut file = fs::File::create(&part_path).map_err(|e| format!("创建临时文件失败: {e}"))?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = 0u64;
            let mut win_bytes = 0u64;
            let mut win_start = Instant::now();
            let mut last_push = Instant::now();
            let mut speed = 0u64;

            loop {
                if cancel_flag.load(SeqCst) {
                    return Err("CANCELLED".to_owned());
                }
                let n = stream.read(&mut buf).map_err(|e| format!("读取下载流失败: {e}"))?;
                if n == 0 {
                    break;
                }
                file.write_all(&buf[..n]).map_err(|e| format!("写入更新包失败: {e}"))?;
                got += n as u64;
                win_bytes += n as u64;
                let elapsed = win_start.elapsed().as_secs_f64();
                if elapsed >= 0.4 {
                    speed = (win_bytes as f64 / elapsed) as u64;
                    win_bytes = 0;
                    win_start = Instant::now();
                } else if speed == 0 && elapsed > 0.05 {
                    speed = (win_bytes as f64 / elapsed) as u64;
                }
                if last_push.elapsed().as_millis() >= 200 {
                    let mut guard = job_arc.lock().unwrap();
                    guard.downloaded_bytes = got;
                    if total > 0 {
                        guard.total_bytes = total;
                    }
                    guard.speed_bps = speed;
                    last_push = Instant::now();
                }
            }
            file.flush().map_err(|e| format!("刷新磁盘缓存失败: {e}"))?;
            if total > 0 && got < total {
                return Err(format!("下载未完成 ({got}/{total} 字节)"));
            }
            Ok(got)
        })();

        match copy_res {
            Ok(got) => {
                let mut guard = job_arc.lock().unwrap();
                guard.downloaded_bytes = got;
                guard.total_bytes = total.max(got);
                guard.speed_bps = 0;
                guard.stage = "verifying".to_owned();
                guard.message = "正在校验安装包完整性…".to_owned();
                downloaded_ok = true;
                break;
            }
            Err(e) if e == "CANCELLED" => {
                let _ = fs::remove_file(&part_path);
                return;
            }
            Err(e) => {
                let _ = fs::remove_file(&part_path);
                last_err = e;
            }
        }
    }

    if !downloaded_ok {
        fail_update_job(&job_arc, last_err);
        return;
    }

    if cancel_flag.load(SeqCst) {
        let _ = fs::remove_file(&part_path);
        return;
    }

    let min_bytes = if allow_loopback { MIN_ASSET_BYTES_LOOPBACK } else { MIN_ASSET_BYTES_PROD };
    let bytes_head = fs::read(&part_path).unwrap_or_default();
    if (bytes_head.len() as u64) < min_bytes {
        let _ = fs::remove_file(&part_path);
        fail_update_job(&job_arc, "下载的文件过小，可能不是有效安装包");
        return;
    }
    let valid_magic = if asset.kind == "zip" {
        bytes_head.starts_with(b"PK\x03\x04")
    } else {
        bytes_head.starts_with(b"MZ")
    };
    if !valid_magic {
        let _ = fs::remove_file(&part_path);
        fail_update_job(&job_arc, "安装包文件头校验失败，已自动清理");
        return;
    }

    let expected_hex = match fetch_expected_sha256(&asset, &cur_ver, allow_loopback) {
        Ok(v) => v,
        Err(e) => {
            let _ = fs::remove_file(&part_path);
            fail_update_job(&job_arc, e);
            return;
        }
    };

    let mut verified = false;
    let mut expected_str = String::new();
    if let Some(expected) = expected_hex {
        match sha256_hex_file(&part_path) {
            Ok(actual) if actual.eq_ignore_ascii_case(&expected) => {
                verified = true;
                expected_str = expected;
            }
            Ok(actual) => {
                let _ = fs::remove_file(&part_path);
                fail_update_job(
                    &job_arc,
                    format!("SHA-256 校验不匹配（期望 {}…，实际 {}…）", &expected[..8], &actual[..8]),
                );
                return;
            }
            Err(e) => {
                let _ = fs::remove_file(&part_path);
                fail_update_job(&job_arc, format!("计算 SHA-256 失败: {e}"));
                return;
            }
        }
    }

    let _ = fs::remove_file(&final_path);
    if let Err(e) = fs::rename(&part_path, &final_path) {
        let _ = fs::remove_file(&part_path);
        fail_update_job(&job_arc, format!("保存更新包失败: {e}"));
        return;
    }

    let mut guard = job_arc.lock().unwrap();
    guard.stage = "ready".to_owned();
    guard.sha256_verified = verified;
    guard.expected_sha256 = expected_str;
    guard.staged_path = Some(final_path);
    guard.error.clear();
    guard.message = if verified {
        "新版已下载并校验通过，可立即安装并重启".to_owned()
    } else {
        "新版已下载完成，可立即安装并重启".to_owned()
    };
}

fn ps_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "''"))
}

fn build_apply_script(
    pid: u32,
    target_exe: &Path,
    staged_path: &Path,
    package_kind: &str,
    version: &str,
    stage_dir: &Path,
) -> String {
    let target_dir = target_exe.parent().unwrap_or_else(|| Path::new("."));
    let backup_exe = target_exe.with_extension("exe.bak-update");
    let extract_dir = stage_dir.join("extracted");
    let err_log = stage_dir.join("install_error.log");
    let clean_ver = version.trim().trim_start_matches(['v', 'V']).replace('\'', "''");

    let replace_block = if package_kind == "zip" {
        format!(
            r#"    if (Test-Path -LiteralPath $extractDir) {{ Remove-Item -LiteralPath $extractDir -Recurse -Force -ErrorAction SilentlyContinue }}
    New-Item -ItemType Directory -Force -Path $extractDir | Out-Null
    Expand-Archive -LiteralPath $stagedPath -DestinationPath $extractDir -Force
    $newExe = Get-ChildItem -LiteralPath $extractDir -Filter '*.exe' -File | Select-Object -First 1
    if (-not $newExe) {{ throw '压缩包内未找到可执行文件' }}
    $copied = $false
    for ($i = 0; $i -lt 15; $i++) {{
        try {{
            Copy-Item -LiteralPath $newExe.FullName -Destination $targetExe -Force
            $copied = $true
            break
        }} catch {{
            Start-Sleep -Milliseconds 300
        }}
    }}
    if (-not $copied) {{ throw '覆盖目标程序失败（文件被占用）' }}
    $newWebui = Join-Path $extractDir 'webui'
    if (Test-Path -LiteralPath $newWebui) {{
        $dstWebui = Join-Path $targetDir 'webui'
        New-Item -ItemType Directory -Force -Path $dstWebui | Out-Null
        Copy-Item -Path (Join-Path $newWebui '*') -Destination $dstWebui -Recurse -Force
    }}
    foreach ($meta in @('VERSION', 'README.md', 'LICENSE')) {{
        $srcMeta = Join-Path $extractDir $meta
        if (Test-Path -LiteralPath $srcMeta) {{
            Copy-Item -LiteralPath $srcMeta -Destination (Join-Path $targetDir $meta) -Force
        }}
    }}"#
        )
    } else {
        format!(
            r#"    $copied = $false
    for ($i = 0; $i -lt 15; $i++) {{
        try {{
            Copy-Item -LiteralPath $stagedPath -Destination $targetExe -Force
            $copied = $true
            break
        }} catch {{
            Start-Sleep -Milliseconds 300
        }}
    }}
    if (-not $copied) {{ throw '覆盖目标程序失败（文件被占用）' }}
    $verFile = Join-Path $targetDir 'VERSION'
    if ((Test-Path -LiteralPath $verFile) -and '{clean_ver}') {{
        [System.IO.File]::WriteAllText($verFile, '{clean_ver}' + "`n", (New-Object System.Text.UTF8Encoding($false)))
    }}"#
        )
    };

    format!(
        r#"$ErrorActionPreference = 'Stop'
$oldPid = {pid}
$targetExe = {target_exe}
$targetDir = {target_dir}
$backupExe = {backup_exe}
$stagedPath = {staged_path}
$extractDir = {extract_dir}
$errLog = {err_log}

for ($w = 0; $w -lt 150; $w++) {{
    if (-not (Get-Process -Id $oldPid -ErrorAction SilentlyContinue)) {{ break }}
    Start-Sleep -Milliseconds 200
}}
Start-Sleep -Milliseconds 250

try {{
    if (Test-Path -LiteralPath $targetExe) {{
        Copy-Item -LiteralPath $targetExe -Destination $backupExe -Force
    }}
{replace_block}
    if (Test-Path -LiteralPath $backupExe) {{
        Remove-Item -LiteralPath $backupExe -Force -ErrorAction SilentlyContinue
    }}
    Start-Process -FilePath $targetExe -WorkingDirectory $targetDir
}} catch {{
    $msg = "[$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')] $_"
    try {{ [System.IO.File]::WriteAllText($errLog, $msg, (New-Object System.Text.UTF8Encoding($false))) }} catch {{}}
    if (Test-Path -LiteralPath $backupExe) {{
        try {{ Copy-Item -LiteralPath $backupExe -Destination $targetExe -Force }} catch {{}}
    }}
    if (Test-Path -LiteralPath $targetExe) {{
        try {{ Start-Process -FilePath $targetExe -WorkingDirectory $targetDir }} catch {{}}
    }}
}}
"#,
        pid = pid,
        target_exe = ps_quote(target_exe),
        target_dir = ps_quote(target_dir),
        backup_exe = ps_quote(&backup_exe),
        staged_path = ps_quote(staged_path),
        extract_dir = ps_quote(&extract_dir),
        err_log = ps_quote(&err_log),
        replace_block = replace_block,
    )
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

    static UPDATE_ENV_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn sha256_parser_url_whitelist_asset_choice_and_apply_script_work() {
        let txt = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  other.zip\n\
                   0123456789abcdef0123456789abcdef0123456789abcdef0123456789ABCDEF  XiaoyuToolbox-OSS.exe\n";
        assert_eq!(
            parse_sha256_text(txt, "XiaoyuToolbox-OSS.exe").as_deref(),
            Some("0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef")
        );
        assert_eq!(
            parse_sha256_text("FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF  app.exe\n", "app.exe").as_deref(),
            Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff")
        );

        assert!(is_allowed_update_url("https://github.com/TerryYu12/XY-Toolbox-OSS/releases/download/v3.1.0/a.exe", false));
        assert!(is_allowed_update_url("https://objects.githubusercontent.com/github-production-release-asset/123", false));
        assert!(!is_allowed_update_url("https://evil.example.com/a.exe", false));
        assert!(!is_allowed_update_url("http://127.0.0.1:9999/a.exe", false));
        assert!(is_allowed_update_url("http://127.0.0.1:9999/a.exe", true));

        let tmp = std::env::temp_dir().join(format!("xy-asset-choice-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let meta = json!({
            "exe_asset_name": "XiaoyuToolbox-OSS.exe",
            "exe_download_url": "https://github.com/TerryYu12/XY-Toolbox-OSS/releases/download/v3.1.0/XiaoyuToolbox-OSS.exe",
            "exe_asset_size": 100,
            "exe_sha256_url": "",
            "zip_asset_name": "XiaoyuToolbox-OSS-v3.1.0-win-x64.zip",
            "zip_download_url": "https://github.com/TerryYu12/XY-Toolbox-OSS/releases/download/v3.1.0/XiaoyuToolbox-OSS-v3.1.0-win-x64.zip",
            "zip_asset_size": 200,
            "zip_sha256_url": "",
            "checksums_url": ""
        });
        assert_eq!(choose_update_asset(&meta, &tmp).unwrap().kind, "exe");
        fs::create_dir_all(tmp.join("webui")).unwrap();
        assert_eq!(choose_update_asset(&meta, &tmp).unwrap().kind, "zip");

        let script = build_apply_script(
            42,
            Path::new(r"C:\测试 目录\O'Reilly\XiaoyuToolbox.exe"),
            Path::new(r"C:\cache\XiaoyuToolbox-OSS.exe"),
            "exe",
            "3.1.0",
            Path::new(r"C:\cache"),
        );
        assert!(script.contains("'C:\\测试 目录\\O''Reilly\\XiaoyuToolbox.exe'"));
        assert!(script.contains("$oldPid = 42"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn loopback_in_app_update_download_sha256_and_dry_run_install_work() {
        use std::io::BufRead;
        use std::net::TcpListener;
        use std::time::Duration;

        let _env_guard = UPDATE_ENV_LOCK.lock().unwrap();
        let exe_bytes = b"MZ\x90\x00\x03\x00\x00\x00mock-exe-payload-for-sha256-verify";
        let digest = common::sha256(exe_bytes).unwrap();
        let hex: String = digest.iter().map(|b| format!("{b:02x}")).collect();
        let sha_body = format!("{hex}  XiaoyuToolbox-OSS.exe\n");

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let base_url = format!("http://127.0.0.1:{port}");
        let release_json = json!({
            "tag_name": "v9.9.1",
            "name": "v9.9.1 Test Release",
            "body": "Test notes",
            "html_url": format!("{base_url}/release"),
            "published_at": "2026-12-31T08:00:00Z",
            "assets": [
                {
                    "name": "XiaoyuToolbox-OSS.exe",
                    "size": exe_bytes.len(),
                    "browser_download_url": format!("{base_url}/XiaoyuToolbox-OSS.exe")
                },
                {
                    "name": "XiaoyuToolbox-OSS.exe.sha256",
                    "size": sha_body.len(),
                    "browser_download_url": format!("{base_url}/XiaoyuToolbox-OSS.exe.sha256")
                }
            ]
        })
        .to_string();

        let srv = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    continue;
                }
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
                        break;
                    }
                }
                let (ct, body): (&str, Vec<u8>) = if path == "/latest" {
                    ("application/json", release_json.as_bytes().to_vec())
                } else if path == "/XiaoyuToolbox-OSS.exe" {
                    ("application/octet-stream", exe_bytes.to_vec())
                } else if path == "/XiaoyuToolbox-OSS.exe.sha256" {
                    ("text/plain", sha_body.as_bytes().to_vec())
                } else {
                    ("text/plain", b"not found".to_vec())
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
            }
        });

        let data_dir = std::env::temp_dir().join(format!("xy-inapp-upd-{}", std::process::id()));
        let _ = fs::remove_dir_all(&data_dir);
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join("VERSION"), "3.0.0\n").unwrap();

        std::env::set_var("XY_TOOLBOX_RELEASE_URL", format!("{base_url}/latest"));
        std::env::set_var("XY_TOOLBOX_UPDATE_DRY_RUN", "1");

        let tb = Toolbox::new(&data_dir);
        let chk = tb.check_update(true);
        assert_eq!(chk["has_update"], true);
        assert_eq!(chk["in_app_supported"], true);

        let (code, _) = tb.start_update_download();
        assert_eq!(code, 200);

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut final_status = Value::Null;
        while Instant::now() < deadline {
            final_status = tb.update_status();
            let st = final_status["stage"].as_str().unwrap_or("");
            if matches!(st, "ready" | "error" | "cancelled") {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(final_status["stage"], "ready", "status={final_status}");
        assert_eq!(final_status["sha256_verified"], true);

        let (icode, ires) = tb.install_staged_update();
        assert_eq!(icode, 200, "ires={ires}");
        assert_eq!(ires["restarting"], true);
        assert_eq!(ires["dry_run"], true);
        let script_path = PathBuf::from(ires["script_path"].as_str().unwrap());
        let raw_script = fs::read(&script_path).unwrap();
        assert!(raw_script.starts_with(&[0xEF, 0xBB, 0xBF]));

        // Tamper test: bad sha256 must fail verification.
        let listener2 = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port2 = listener2.local_addr().unwrap().port();
        let base2 = format!("http://127.0.0.1:{port2}");
        let bad_sha = "0000000000000000000000000000000000000000000000000000000000000000  XiaoyuToolbox-OSS.exe\n";
        let rel2 = json!({
            "tag_name": "v9.9.2",
            "html_url": format!("{base2}/release"),
            "assets": [
                {"name": "XiaoyuToolbox-OSS.exe", "size": exe_bytes.len(), "browser_download_url": format!("{base2}/XiaoyuToolbox-OSS.exe")},
                {"name": "XiaoyuToolbox-OSS.exe.sha256", "size": bad_sha.len(), "browser_download_url": format!("{base2}/XiaoyuToolbox-OSS.exe.sha256")}
            ]
        })
        .to_string();
        let srv2 = std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((mut stream, _)) = listener2.accept() else { break };
                let mut reader = std::io::BufReader::new(&mut stream);
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap_or(0) == 0 { continue; }
                let path = line.split_whitespace().nth(1).unwrap_or("/");
                loop {
                    let mut h = String::new();
                    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" { break; }
                }
                let body: Vec<u8> = match path {
                    "/latest" => rel2.as_bytes().to_vec(),
                    "/XiaoyuToolbox-OSS.exe" => exe_bytes.to_vec(),
                    _ => bad_sha.as_bytes().to_vec(),
                };
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = stream.write_all(&body);
            }
        });
        std::env::set_var("XY_TOOLBOX_RELEASE_URL", format!("{base2}/latest"));
        let tb2 = Toolbox::new(&data_dir);
        let chk2 = tb2.check_update(true);
        assert_eq!(chk2["has_update"], true);
        let (code2, _) = tb2.start_update_download();
        assert_eq!(code2, 200);
        let deadline2 = Instant::now() + Duration::from_secs(5);
        let mut st2 = Value::Null;
        while Instant::now() < deadline2 {
            st2 = tb2.update_status();
            if matches!(st2["stage"].as_str().unwrap_or(""), "ready" | "error") {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert_eq!(st2["stage"], "error", "st2={st2}");
        assert!(st2["error"].as_str().unwrap_or("").contains("SHA-256"));

        std::env::remove_var("XY_TOOLBOX_RELEASE_URL");
        std::env::remove_var("XY_TOOLBOX_UPDATE_DRY_RUN");
        let _ = fs::remove_dir_all(update_staging_dir(&data_dir, "9.9.1"));
        let _ = fs::remove_dir_all(update_staging_dir(&data_dir, "9.9.2"));
        let _ = fs::remove_dir_all(&data_dir);
        let _ = srv.join();
        let _ = srv2.join();
    }
}
