//! Rust backend. Migrated routes are answered here; everything else is relayed to the Python service.
//! Both ports are mandatory so a test run can never reach the production service by default.
mod agents;
mod ai;
mod ai_prompt;
mod antigravity;
mod antigravity_switcher;
mod appearance;
pub mod clash_inspector;
pub mod clash_nodes;
pub mod clipboard;
mod codex;
pub mod epic;
mod fetch;
pub mod common;
mod gguf;
mod homes;
pub mod hotkeys;
mod http;
mod https;
pub mod local;
mod insight;
mod modules;
mod yaml_lite;
mod cleaner;
mod monitor;
mod news;
mod parquet;
mod pulse;
mod py;
mod quota;
mod quota_more;
mod rankings;
mod refresh;
mod sources;
mod stats;
mod sysmon;
mod toolbox;
pub mod totem;
pub mod translate;
mod weather;
mod wsl;

use serde_json::{json, Value};
use std::{net::{Ipv4Addr, TcpListener}, path::PathBuf, sync::{Arc, Condvar, Mutex}, time::{Duration, Instant}};

struct WorkerState { running: bool, stop: bool, gen: u64 }
/// Wakeable stop/spawn coordinator so uninstalled modules keep zero background threads alive.
pub(crate) struct WorkerCtl { state: Mutex<WorkerState>, wake: Condvar }
struct WorkerExit(Arc<WorkerCtl>, u64);
impl Drop for WorkerExit {
    fn drop(&mut self) {
        let mut s = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.gen == self.1 { s.running = false; }
    }
}
impl WorkerCtl {
    pub(crate) fn new() -> Arc<Self> { Arc::new(Self { state: Mutex::new(WorkerState { running: false, stop: false, gen: 0 }), wake: Condvar::new() }) }
    fn start(self: &Arc<Self>, f: impl FnOnce(u64, WorkerExit) + Send + 'static) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.running && !s.stop { return; }
        s.gen = s.gen.wrapping_add(1);
        let gen = s.gen;
        s.running = true;
        s.stop = false;
        drop(s);
        let exit = WorkerExit(self.clone(), gen);
        std::thread::spawn(move || f(gen, exit));
    }
    fn stop(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.stop = true;
        self.wake.notify_all();
    }
    fn wait(&self, gen: u64, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.stop || s.gen != gen { return true; }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else { return false };
            let (next, _) = self.wake.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner());
            s = next;
        }
    }
}
const AI_MODULES: [&str; 4] = ["ai-news", "ai-briefing", "ai-rankings", "ai-compare"];

/// What the program with the tray and the windows does for the pages.
pub trait Desktop: Send + Sync {
    /// Shows the translation window in this size; false when it cannot.
    fn preview(&self, scale: f64) -> bool;
    fn show_window(&self) -> bool;
    /// Notifies the desktop shell when a module is installed or uninstalled so UI-owned threads can exit or start.
    fn sync_module(&self, _id: &str, _installed: bool) {}
}
/// `desktop` also moves hotkeys and window requests here; only for the program that owns the tray.
pub struct Options { pub native_tools: bool, pub listen: u16, pub upstream: u16, pub data: PathBuf, pub clipboard: bool, pub fetch: bool, pub replay: Option<PathBuf>, pub model_port: Option<u16>, pub desktop: Option<Arc<dyn Desktop>> }

pub struct App { 
codex: Option<Arc<codex::Codex>>, 
antigravity_sw: Option<Arc<antigravity_switcher::Antigravity>>, 
clash_inspector: Option<clash_inspector::ClashInspector>, clash_nodes: Option<Arc<clash_nodes::ClashNodes>>, tools: Option<Arc<cleaner::Cleaner>>, pub(crate) data_dir: PathBuf, local_appdata: PathBuf, listen_port: u16, sysmon: sysmon::Sysmon, toolbox: toolbox::Toolbox, pub totem: Arc<totem::TotemModels>, pub hotkeys: hotkeys::Hotkeys, desktop: Option<Arc<dyn Desktop>>,  pub translate: Arc<translate::Translator>, pub local: Arc<local::Local>, pub refresh: Option<Arc<refresh::Refresher>>, pub epic: Option<Arc<epic::Epic>>, pub ai: ai::Library, pub clipboard: Option<clipboard::History>, clipboard_ctl: Arc<WorkerCtl>, refresh_ctl: Arc<WorkerCtl>, epic_ctl: Arc<WorkerCtl>, schedule_enabled: bool, pub appearance: appearance::Store, pub monitor: monitor::Monitor, pub quota: quota::Quota, pub stats: stats::Stats, pub sources: Arc<sources::Sources>, insight: insight::Insight, pub pulse: pulse::Pulse, pub weather: weather::Weather, pub upstream: u16 }

impl App {
    /// `None` means the route has not been migrated yet.
    fn migrated(&self, method: &str, path: &str) -> bool {
        if self.clash_inspector.is_some() && path.starts_with("/api/clash/inspector/") && method == "GET" { return true; }
        if self.clash_nodes.is_some() && path.starts_with("/api/clashnodes/") && matches!(method, "GET" | "POST") { return true; }
        if self.codex.is_some() && matches!((method, path),
            ("GET", "/api/codex/status" | "/api/codex/quota")
            | ("POST", "/api/codex/switch" | "/api/codex/save_current" | "/api/codex/profile/save" | "/api/codex/profile/delete" | "/api/codex/reorder" | "/api/codex/profile/move" | "/api/codex/exchange_rt" | "/api/codex/refresh_token")
        ) { return true; }
        if self.antigravity_sw.is_some() && matches!((method, path),
            ("GET", "/api/antigravity/status" | "/api/antigravity/quota" | "/api/antigravity/quotas")
            | ("POST", "/api/antigravity/switch" | "/api/antigravity/save_current" | "/api/antigravity/exchange_rt" | "/api/antigravity/profile/save" | "/api/antigravity/profile/delete" | "/api/antigravity/reorder" | "/api/antigravity/profile/move" | "/api/antigravity/restart")
        ) { return true; }
        if self.tools.is_some() && matches!((method,path),
            ("POST","/api/modules/install"|"/api/modules/uninstall"|"/api/quota/refresh"|"/api/window/theme"|"/api/toolbox/update/download"|"/api/toolbox/update/cancel"|"/api/toolbox/update/install")|
            ("GET","/api/stats/tools"|"/api/toolbox/status"|"/api/toolbox/features"|"/api/toolbox/check_update"|"/api/toolbox/update/status"|"/api/window/theme")|
            ("GET","/api/cleaner/drives"|"/api/cleaner/status"|"/api/cleaner/result"|"/api/cleaner/report"|"/api/cleaner/rules"|"/api/cleaner/protected_paths") |
            ("POST","/api/cleaner/scan"|"/api/cleaner/select"|"/api/cleaner/clean"|"/api/cleaner/protect_path")
        ) {return true;}
        if matches!((method, path), ("GET" | "POST", "/api/hotkeys" | "/api/popup/scale" | "/api/window/show")) { return self.desktop.is_some(); }
        if matches!((method, path), ("GET", "/api/clipboard/history") | ("POST", "/api/clipboard/action")) { return self.clipboard.is_some(); }
        if matches!((method, path), ("POST", "/api/ai/news/refresh" | "/api/ai/rankings/refresh") | ("GET", "/api/ai/rankings/refresh/status")) { return self.refresh.is_some(); }
        if matches!((method, path), ("GET", "/api/games/epic") | ("POST", "/api/games/epic/refresh" | "/api/games/epic/claim" | "/api/games/epic/auto" | "/api/games/epic/optout")) { return self.epic.is_some(); }
        matches!((method, path), ("GET" | "POST", "/api/appearance" | "/api/appearance/scalars" | "/api/quota/config") | ("GET", "/api/totem/models/status") | ("POST", "/api/totem/models/download" | "/api/totem/models/cancel" | "/api/totem/models/delete" | "/api/totem/convert") | ("GET", "/api/translate/local/status") | ("POST", "/api/translate/local/select" | "/api/translate/local/toggle" | "/api/translate/local/pick" | "/api/translate/local/runtime/install" | "/api/translate/local/model/download" | "/api/translate/local/download/cancel" | "/api/translate/local/model/delete") | ("GET" | "POST", "/api/translate/config") | ("POST", "/api/translate") | ("GET", "/api/ai/image" | "/api/ai/news" | "/api/ai/briefings" | "/api/ai/rankings" | "/api/ai/models" | "/api/modules/state" | "/api/agent-monitor/state" | "/api/quota/overview" | "/api/toolbox/ai_prompt"
            | "/api/stats/health" | "/api/stats/insight" | "/api/stats/summary" | "/api/stats/agents" | "/api/stats/models" | "/api/stats/daily" | "/api/stats/model-sources" | "/api/stats/pulse" | "/api/stats/rate-series" | "/api/stats/daily-heatmap" | "/api/weather" | "/api/sysmon" | "/api/webui/version") | ("OPTIONS", _))
    }
    /// The one migrated route that does not answer in JSON.
    fn picture(&self, query: &http::Query) -> Result<(&'static str, Vec<u8>), (u16, Value)> {
        // Shared by the news and briefing pages, so any AI module keeps it.
        if !["ai-news", "ai-briefing", "ai-rankings", "ai-compare"].iter().any(|id| self.installed(id)) { return Err((404, json!({"error": "not found"}))); }
        self.ai.picture(query.get("u").unwrap_or(""))
    }
    pub(crate) fn clashnodes_download(&self, path: &str, query: &http::Query) -> Option<Result<(&'static str, String, Vec<u8>), (u16, Value)>> {
        let cn = self.clash_nodes.as_ref()?;
        if !self.installed("nodes") {
            return Some(Err((404, json!({"error": "not found"}))));
        }
        Some(match path {
            "/api/clashnodes/export" => {
                let fk = query.get("filter").filter(|v| !v.is_empty()).unwrap_or("all");
                let kw = query.get("q").unwrap_or("");
                let (filename, blob) = cn.export_csv(fk, kw);
                Ok(("text/csv; charset=utf-8", filename, blob))
            }
            "/api/clashnodes/report" => match cn.build_report() {
                Ok((filename, text)) => Ok(("text/markdown; charset=utf-8", filename, text.into_bytes())),
                Err(e) => Err((400, json!({"error": e}))),
            },
            "/api/clashnodes/export-config" => match cn.export_config() {
                Ok((filename, text)) => Ok(("application/x-yaml; charset=utf-8", filename, text.into_bytes())),
                Err(e) => Err((400, json!({"error": e}))),
            },
            _ => return None,
        })
    }
    fn answer(self: &Arc<Self>, method: &str, path: &str, query: &http::Query, body: http::Body) -> (u16, Value) {
        if modules::owner(path).is_some_and(|id| !self.installed(id)) { return (404, json!({"error": "not found"})); }
        let arg = |name: &str, default: &'static str| query.get(name).filter(|v| !v.is_empty()).unwrap_or(default).to_owned();
        if path.starts_with("/api/codex/") {
            if let Some(codex) = &self.codex {
                let force = matches!(query.get("force"), Some("1" | "true"));
                return codex.answer(method, path, query.get("id"), force, body.object());
            }
        }
        if path.starts_with("/api/antigravity/") {
            if let Some(ag) = &self.antigravity_sw {
                let force = matches!(query.get("force"), Some("1" | "true"));
                return ag.answer(method, path, query.get("id"), force, body.object());
            }
        }
        if path.starts_with("/api/clash/inspector/") {
            if let Some(ci) = &self.clash_inspector {
                let flag = |k: &str| matches!(query.get(k), Some("1" | "true"));
                return match (method, path) {
                    ("GET", "/api/clash/inspector/current") => (200, ci.probe_current_ip(flag("force"))),
                    ("GET", "/api/clash/inspector/trace") => {
                        let domain = query.get("domain").unwrap_or("");
                        if domain.is_empty() { (400, json!({"ok": false, "error": "domain 参数必填"})) }
                        else { (200, ci.trace_target_website(domain)) }
                    }
                    ("GET", "/api/clash/inspector/dns") => (200, ci.probe_dns_diagnostics()),
                    ("GET", "/api/clash/inspector/ip") => {
                        let ip = query.get("ip").map(str::trim).unwrap_or("");
                        if ip.is_empty() { (400, json!({"ok": false, "error": "ip 参数必填"})) }
                        else { (200, ci.probe_ip_info(ip)) }
                    }
                    ("GET", "/api/clash/inspector/cfscore") => {
                        let side = query.get("side").filter(|s| !s.is_empty()).unwrap_or("direct");
                        if side != "proxy" && side != "direct" { (400, json!({"ok": false, "error": "side 只能是 proxy/direct"})) }
                        else { (200, ci.probe_cf_score(side, flag("force"))) }
                    }
                    ("GET", "/api/clash/inspector/neighbors") => (200, ci.probe_neighbors()),
                    _ => (404, json!({"error": "not found"})),
                };
            }
        }
        if path.starts_with("/api/clashnodes/") {
            if let Some(cn) = &self.clash_nodes {
                return match (method, path) {
                    ("GET", "/api/clashnodes/env") => match cn.env_status() {
                        Ok(v) => (200, v),
                        Err(e) => (400, json!({"error": e})),
                    },
                    ("GET", "/api/clashnodes/status") => (200, cn.status()),
                    ("GET", "/api/clashnodes/results") => (200, cn.results(&arg("filter", "all"), &arg("q", ""))),
                    ("GET", "/api/clashnodes/history") => {
                        if let Some(node) = query.get("node").filter(|s| !s.is_empty()) {
                            match cn.history_node(node, 60) {
                                Ok(v) => (200, v),
                                Err(e) => (400, json!({"error": e})),
                            }
                        } else {
                            let limit_str = query.get("limit").unwrap_or("30");
                            match limit_str.trim().parse::<i64>() {
                                Ok(limit) => (200, cn.history_rounds(limit)),
                                Err(_) => (400, json!({"error": "limit 必须是整数"})),
                            }
                        }
                    }
                    ("GET", "/api/clashnodes/health") => {
                        let online = matches!(query.get("online"), Some("1" | "true"));
                        match cn.health_check(online) {
                            Ok(v) => (200, v),
                            Err(e) => (500, json!({"error": format!("体检失败: {e}")})),
                        }
                    }
                    ("GET", "/api/clashnodes/writeback") => match cn.writeback_preview() {
                        Ok(v) => (200, v),
                        Err(e) => (400, json!({"error": e})),
                    },
                    ("POST", "/api/clashnodes/config") => match cn.save_config(&body.object()) {
                        Ok(v) => (200, v),
                        Err(e) => (400, json!({"error": e})),
                    },
                    ("POST", "/api/clashnodes/start") => {
                        let obj = body.object();
                        let action = obj.get("action").and_then(Value::as_str);
                        let res = match action {
                            Some("start") => cn.start_scan(obj.get("subscriptions")).map(|started| json!({"ok": true, "started": started})),
                            Some("stop") => Ok(cn.stop_scan()),
                            Some("reset") => cn.reset_results(),
                            Some("retest") => {
                                let node = obj.get("node").and_then(Value::as_str).map(str::trim).unwrap_or("");
                                if node.is_empty() {
                                    Err("retest 必须带 node（节点名或 probe 编号）".into())
                                } else {
                                    cn.retest(node).map(|r| json!({"ok": true, "result": r}))
                                }
                            }
                            Some("writeback_apply") => {
                                if !py::truthy(obj.get("confirm").unwrap_or(&Value::Null)) {
                                    Err("写回/移除必须带 confirm=true（写前会备份并校验）".into())
                                } else {
                                    cn.writeback_apply()
                                }
                            }
                            Some("writeback_remove") => {
                                if !py::truthy(obj.get("confirm").unwrap_or(&Value::Null)) {
                                    Err("写回/移除必须带 confirm=true（写前会备份并校验）".into())
                                } else {
                                    cn.writeback_remove()
                                }
                            }
                            _ => Err(format!("未知 action: {:?}（支持 start/stop/reset/retest/writeback_apply/writeback_remove）", action.unwrap_or(""))),
                        };
                        match res {
                            Ok(v) => (200, v),
                            Err(e) => (400, json!({"error": e})),
                        }
                    }
                    _ => (404, json!({"error": "not found"})),
                };
            }
        }
        if let Some(cleaner) = &self.tools {
            if let Some(route) = path.strip_prefix("/api/cleaner/") { return cleaner.answer(method, route, body.object()); }
        }
        match (method, path) {
            ("GET", "/api/ai/news") => (200, self.ai.news(&arg("category", "all"), &arg("search", ""))),
            ("GET", "/api/ai/briefings") => (200, self.ai.briefings(&arg("limit", "30"))),
            ("GET", "/api/ai/rankings") => (200, self.ai.rankings(&arg("category", "overall"))),
            ("GET", "/api/ai/models") => self.ai.models(&arg("q", ""), &arg("limit", "300"), &arg("source", "aa"), &arg("board", "text")),
            (_, "/api/ai/news/refresh" | "/api/ai/rankings/refresh" | "/api/ai/rankings/refresh/status") => {
                let Some(refresh) = &self.refresh else { return (404, json!({"error": "not found"})) };
                match path {
                    "/api/ai/news/refresh" => (200, refresh.start_all(self.translate.clone())),
                    "/api/ai/rankings/refresh" => refresh.start_rankings(query.get("source").filter(|s| !s.is_empty())),
                    _ => (200, refresh.status(query.get("source").unwrap_or(""))),
                }
            }
            (_, p) if p.starts_with("/api/games/epic") => {
                let Some(epic) = &self.epic else { return (404, json!({"error": "not found"})) };
                (200, match p {
                    "/api/games/epic" => epic.state(),
                    "/api/games/epic/refresh" => epic.refresh(true),
                    "/api/games/epic/auto" => epic.set_auto(py::truthy(&body.object()["enabled"])),
                    "/api/games/epic/optout" => {
                        let obj = body.object();
                        let opt_out = py::truthy(&obj["optOut"]);
                        let mut ids: Vec<String> = obj["offerIds"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect();
                        if ids.is_empty() {
                            if let Some(one) = obj["offerId"].as_str() {
                                ids.push(one.to_owned());
                            }
                        }
                        epic.set_opt_out(&ids, opt_out)
                    }
                    _ => epic.claim(body.object()["offerIds"].as_array().map(Vec::as_slice), false),
                })
            }
            ("GET", "/api/hotkeys") => (200, self.hotkeys.state()),
            ("POST", "/api/hotkeys") => self.hotkeys.save(&body.object()),
            ("GET", "/api/popup/scale") => (200, json!({"ok": true, "scale": self.hotkeys.scale()})),
            ("POST", "/api/popup/scale") => match self.hotkeys.set_scale(&body.object()["scale"]) {
                Ok(scale) => (200, json!({"ok": true, "scale": scale, "preview": self.desktop.as_ref().is_some_and(|d| d.preview(scale))})),
                Err(answer) => answer,
            },
            (_, "/api/window/show") => (200, json!({"ok": self.desktop.as_ref().is_some_and(|d| d.show_window()), "status": "invoked"})),
            ("GET", "/api/appearance") => (200, self.appearance.load()),
            ("GET", "/api/appearance/scalars") => self.appearance.scalars(),
            ("POST", "/api/appearance") => match body {
                http::Body::Empty => (400, json!({"error": "外观配置为空"})),
                http::Body::TooLarge => (413, json!({"error": "外观配置过大"})),
                http::Body::Data(b) => match serde_json::from_slice(&b) {
                    Ok(v) => self.appearance.save(&v),
                    Err(_) => (400, json!({"error": "外观配置 JSON 无效"})),
                },
            },
            ("POST", "/api/appearance/scalars") => match body {
                http::Body::Empty | http::Body::TooLarge => (400, json!({"ok": false, "error": "局部外观配置体积无效"})),
                http::Body::Data(b) => match serde_json::from_slice(&b) {
                    Ok(v) => self.appearance.patch(&v),
                    Err(_) => (400, json!({"ok": false, "error": "局部外观配置 JSON 无效"})),
                },
            },
            ("GET", "/api/totem/models/status") => (200, self.totem.status()),
            ("POST", "/api/totem/models/download") => self.totem.start_download(),
            ("POST", "/api/totem/models/cancel") => self.totem.cancel(),
            ("POST", "/api/totem/models/delete") => self.totem.delete_models(),
            ("POST", "/api/totem/convert") => self.totem.convert(&body.object()),
            ("GET", "/api/translate/config") => (200, self.translate.config()),
            ("POST", "/api/translate/config") => (200, self.translate.save(&body.object())),
            ("GET", "/api/translate/local/status") => (200, self.local.status(["1", "true", "yes"].contains(&arg("probe", "").to_lowercase().as_str()))),
            ("POST", p) if p.starts_with("/api/translate/local/") => self.local.act(&p["/api/translate/local/".len()..], &body.object()),
            ("POST", "/api/translate") => self.translate.translate(&body.object()),
            (_, "/api/clipboard/history" | "/api/clipboard/action") => {
                let Some(clipboard) = self.clipboard.as_ref() else { return (404, json!({"error": "not found"})) };
                clipboard.follow_module(true);
                if method == "GET" { return (200, clipboard.view()); }
                clipboard.act(&body.object())
            }
            ("GET", "/api/modules/state") => (200, modules::state(&self.appearance.read_raw().unwrap_or(Value::Null))),
            ("POST", "/api/modules/install") if self.tools.is_some() => {
                let obj = body.object();
                let id = obj["id"].as_str().unwrap_or("");
                let (code, mut val) = modules::install(id, &self.appearance, self.clipboard.as_ref());
                if code == 200 {
                    let mut extra = Vec::new();
                    self.apply_module_hooks(id, true, &mut extra);
                    if let Some(arr) = val["steps"].as_array_mut() {
                        for s in extra { arr.push(json!(s)); }
                    }
                }
                (code, val)
            }
            ("POST", "/api/modules/uninstall") if self.tools.is_some() => {
                let obj = body.object();
                let id = obj["id"].as_str().unwrap_or("");
                let del = py::truthy(&obj["deleteData"]);
                let (code, mut val) = modules::uninstall(id, del, &self.data_dir, &self.local_appdata, &self.appearance, self.clipboard.as_ref());
                if code == 200 {
                    let mut extra = Vec::new();
                    self.apply_module_hooks(id, false, &mut extra);
                    if let Some(arr) = val["steps"].as_array_mut() {
                        for s in extra { arr.push(json!(s)); }
                    }
                }
                (code, val)
            }
            ("GET", "/api/sysmon") => (200, self.sysmon.card()),
            ("GET", "/api/webui/version") => (200, self.sysmon.version()),
            ("GET", "/api/stats/health") => (200, self.stats.health()),
            ("GET", "/api/stats/summary") => (200, self.stats.summary(stats::Window::from(query))),
            ("GET", "/api/stats/agents") => (200, self.stats.agents(stats::Window::from(query)).into()),
            ("GET", "/api/stats/models") => (200, self.stats.models(stats::Window::from(query)).into()),
            ("GET", "/api/stats/model-sources") => {
                let window = stats::Window::from(query);
                (200, serde_json::json!({"generated_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), "since": window.since, "until": window.until, "sources": self.sources.all(window),
                    "note": "各来源均直读本机 Agent 客户端原生数据（已剔除 CCS 重复记账）；总量由所选来源模型明细求和。"}))
            }
            ("GET", "/api/stats/insight") => (200, self.insight.view(&self.sources, query)),
            ("GET", "/api/stats/pulse") => (200, self.pulse.pulse(&self.sources)),
            ("GET", "/api/stats/rate-series") => self.pulse.rates(&self.sources, query),
            ("GET", "/api/stats/daily-heatmap") => (200, self.pulse.heatmap(&self.sources, query)),
            ("GET", "/api/weather") => (200, self.weather.card(query.get("city").unwrap_or(""))),
            ("GET", "/api/stats/daily") => (200, self.stats.daily().into()),
            ("GET", "/api/stats/tools") if self.tools.is_some() => (200, toolbox::tools_overview(&self.stats, &self.sources, stats::Window::from(query))),
            ("GET", "/api/toolbox/features") if self.tools.is_some() => (200, toolbox::features()),
            ("GET", "/api/toolbox/ai_prompt") => {
                let port = query.get("port").and_then(|s| s.parse::<u16>().ok()).filter(|&p| p > 0).unwrap_or(if self.listen_port > 0 { self.listen_port } else { 8790 });
                let installed = modules::installed(&self.appearance.read_raw().unwrap_or(Value::Null));
                (200, ai_prompt::build(port, &installed))
            }
            ("GET", "/api/toolbox/status") if self.tools.is_some() => (200, py::without_secrets(self.toolbox.status(self.listen_port, &self.hotkeys.settings(), &self.translate.config(), &self.translate, &self.local))),
            ("GET", "/api/toolbox/check_update") if self.tools.is_some() => {
                let force = matches!(query.get("force"), Some("1" | "true" | "True"));
                (200, self.toolbox.check_update(force))
            }
            ("GET", "/api/toolbox/update/status") if self.tools.is_some() => (200, self.toolbox.update_status()),
            ("POST", "/api/toolbox/update/download") if self.tools.is_some() => self.toolbox.start_update_download(),
            ("POST", "/api/toolbox/update/cancel") if self.tools.is_some() => (200, self.toolbox.cancel_update_download()),
            ("POST", "/api/toolbox/update/install") if self.tools.is_some() => self.toolbox.install_staged_update(),
            ("GET", "/api/window/theme") if self.tools.is_some() => (200, self.toolbox.get_window_theme()),
            ("POST", "/api/window/theme") if self.tools.is_some() => self.toolbox.set_window_theme(&body.object()),
            ("POST", "/api/quota/refresh") if self.tools.is_some() => (200, self.quota.refresh()),
            ("GET", "/api/quota/overview") => self.quota.overview(),
            ("GET", "/api/quota/config") => (200, self.quota.config()),
            // Like Python's generic POST handling, an unreadable body counts as an empty object.
            ("POST", "/api/quota/config") => self.quota.save(&if let http::Body::Data(b) = body { serde_json::from_slice(&b).unwrap_or(Value::Null) } else { Value::Null }),
            ("GET", "/api/agent-monitor/state") => (200, self.monitor.state(query.get("limit"), query.get("fingerprint").unwrap_or(""), query.get("worker").unwrap_or("all"))),
            _ => (404, json!({"error": "not found"})),
        }
    }
    pub fn installed(&self, module: &str) -> bool { modules::is_installed(&self.appearance.read_raw().unwrap_or(Value::Null), module) }
    fn ensure_clipboard_worker(self: &Arc<Self>) {
        if self.clipboard.is_none() || !self.installed("clipboard") { return; }
        let app = self.clone();
        self.clipboard_ctl.start(move |gen, _exit| loop {
            if !app.installed("clipboard") { break; }
            if let Some(c) = &app.clipboard { c.follow_module(true); c.poll(); }
            if app.clipboard_ctl.wait(gen, clipboard::POLL) { break; }
        });
    }
    fn ensure_refresh_worker(self: &Arc<Self>) {
        let Some(refresh) = self.refresh.clone() else { return };
        if !self.schedule_enabled || !AI_MODULES.iter().any(|id| self.installed(id)) { return; }
        let app = self.clone();
        self.refresh_ctl.start(move |gen, _exit| {
            let ctl = app.refresh_ctl.clone();
            refresh.schedule(app.translate.clone(), || AI_MODULES.iter().any(|id| app.installed(id)), |dur| ctl.wait(gen, dur));
        });
    }
    fn ensure_epic_worker(self: &Arc<Self>) {
        let Some(epic) = self.epic.clone() else { return };
        if !self.schedule_enabled || !self.installed("games") { return; }
        let app = self.clone();
        self.epic_ctl.start(move |gen, _exit| {
            let ctl = app.epic_ctl.clone();
            epic.schedule(|| app.installed("games"), |dur| ctl.wait(gen, dur));
        });
    }
    fn apply_module_hooks(self: &Arc<Self>, id: &str, install: bool, steps: &mut Vec<String>) {
        match id {
            "clipboard" => {
                if install {
                    self.ensure_clipboard_worker();
                    if self.hotkeys.reload() { steps.push("剪贴板热键已重载".into()); }
                } else {
                    self.clipboard_ctl.stop();
                    if self.hotkeys.reload() { steps.push("剪贴板热键已注销".into()); }
                    steps.push("剪贴板轮询线程已退出并释放内存".into());
                }
            }
            "translate" => {
                if install {
                    if let Some(d) = &self.desktop { d.sync_module("translate", true); }
                    if self.hotkeys.reload() { steps.push("划词/OCR 热键已恢复（本地模型保持按需启动）".into()); }
                } else {
                    if let Some(d) = &self.desktop { d.sync_module("translate", false); }
                    if self.hotkeys.reload() { steps.push("划词/OCR 热键已注销".into()); }
                    let stopped = self.local.stop_managed();
                    steps.push(if stopped { "本地翻译服务(8899)已停止".into() } else { "已请求停止本地翻译服务(8899)".into() });
                }
            }
            "ai-briefing" | "ai-news" | "ai-rankings" | "ai-compare" => {
                if install {
                    self.ensure_refresh_worker();
                } else {
                    let caches: &[&str] = match id {
                        "ai-briefing" => &["ai_briefings_cache.json"],
                        "ai-news" => &["ai_news_cache.json"],
                        "ai-rankings" => &["ai_rankings_cache.json", "ai_media_metadata_cache.json"],
                        _ => &["ai_models_cache.json"],
                    };
                    self.ai.evict(caches);
                    steps.push("已释放模块内存缓存".into());
                    if !AI_MODULES.iter().any(|m| self.installed(m)) {
                        self.refresh_ctl.stop();
                        steps.push("AI 定时抓取已停止".into());
                    }
                }
            }
            "games" => {
                if install {
                    self.ensure_epic_worker();
                } else {
                    self.epic_ctl.stop();
                    steps.push("Epic 自动巡检已停止".into());
                }
            }
            "nodes" if !install => {
                if let Some(n) = &self.clash_nodes {
                    n.release_memory();
                    steps.push("节点检测已停止并释放内存缓存".into());
                }
            }
            "cleaner" if !install => {
                if let Some(c) = &self.tools {
                    c.release_memory();
                    steps.push("磁盘清理扫描缓存已释放".into());
                }
            }
            "totem-glyph" if !install => {
                let _ = self.totem.cancel();
                steps.push("图片转矢量模型下载任务已取消".into());
            }
            _ => {}
        }
    }
    fn body_limit(path: &str) -> usize { if path == "/api/appearance/scalars" { 4096 } else { 12_000_000 } }
}

/// `--data <folder> [--replay <folder>] --once <source|all>`: one refresh in the foreground, result in `result.json`; for `tools/compare_fetch.py`.
pub fn refresh_once(args: &[String], source: &str) {
    let folder = |name: &str| args.windows(2).find(|a| a[0] == name).map(|a| PathBuf::from(&a[1]));
    let data = folder("--data").expect("no data directory");
    let result = refresh::Refresher::new(&data, folder("--replay").as_deref()).once(&translate::Translator::new(&data, &data), Some(source).filter(|s| *s != "all"));
    std::fs::write(data.join("result.json"), result.to_string()).expect("cannot write the result");
}

/// Starts the service on its own threads. Both ports are the caller's choice, nothing falls back to the production port.
pub fn start(options: Options) -> std::io::Result<Arc<App>> {
    let Options { native_tools, listen, upstream, data, clipboard, fetch, replay, model_port, desktop } = options;
    if upstream != 0 && listen == upstream { return Err(std::io::Error::other("a service cannot relay to itself")); }
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, listen))?;
    let root = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).ok_or_else(|| std::io::Error::other("LOCALAPPDATA is not set"))?;
    let user = std::env::var_os("USERPROFILE").map(PathBuf::from).ok_or_else(|| std::io::Error::other("USERPROFILE is not set"))?;
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(|| user.join("AppData").join("Roaming"));
    let clipboard = clipboard.then(|| clipboard::History::new(data.join("clipboard_cache.json"), Box::new(clipboard::System)));
    let refresh = (replay.is_some() || fetch).then(|| Arc::new(refresh::Refresher::new(&data, replay.as_deref())));
    let epic = refresh.is_some().then(|| Arc::new(epic::Epic::new(&data, replay.as_deref())));
    if let Some(p) = model_port { translate::MANAGED_PORT.store(p, std::sync::atomic::Ordering::Relaxed); }
    let translate = Arc::new(translate::Translator::new(&data, &root));
    let tools = native_tools.then(|| Arc::new(cleaner::Cleaner::new(&root)));
    let codex = native_tools.then(|| Arc::new(codex::Codex::new(&data, &user)));
    let antigravity_sw = native_tools.then(|| Arc::new(antigravity_switcher::Antigravity::new(&data, &user, &root)));
    let clash_inspector = native_tools.then(|| clash_inspector::ClashInspector::new(&data, &appdata));
    let clash_nodes = native_tools.then(|| clash_nodes::ClashNodes::new(&data, &appdata, &root));
    let monitor = monitor::Monitor::new(upstream, &data, codex.clone(), antigravity_sw.clone());
    let app = Arc::new(App {
codex, antigravity_sw, clash_inspector, clash_nodes, tools, data_dir: data.clone(), local_appdata: root.clone(), listen_port: listen, sysmon: sysmon::Sysmon::new(&data), toolbox: toolbox::Toolbox::new(&data), totem: Arc::new(totem::TotemModels::new(&root)), hotkeys: hotkeys::Hotkeys::new(&data), desktop, local: Arc::new(local::Local::new(translate.clone())), translate, refresh, epic, ai: ai::Library::new(&data), clipboard, clipboard_ctl: WorkerCtl::new(), refresh_ctl: WorkerCtl::new(), epic_ctl: WorkerCtl::new(), schedule_enabled: replay.is_none() && fetch, stats: stats::Stats::new(&user), sources: Arc::new(sources::Sources::new(&user, &data)), insight: insight::Insight::new(&user, &data), pulse: pulse::Pulse::new(&user, &data), weather: weather::Weather::default(), quota: quota::Quota::new(upstream, &data, &user, &root, &appdata, native_tools), monitor, appearance: appearance::Store::new(root.join("XiaoyuToolbox").join("appearance.json")), upstream });
    // Reading all logs once takes several seconds; do it before the first page asks. Recent data first.
    let warm = app.clone();
    std::thread::spawn(move || { warm.pulse.pulse(&warm.sources); warm.sources.all(stats::Window { since: None, until: None }); });
    app.ensure_clipboard_worker();
    app.ensure_refresh_worker();
    app.ensure_epic_worker();
    let served = app.clone();
    std::thread::spawn(move || http::serve(listener, served));
    Ok(app)
}
