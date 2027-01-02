//! Settings page helpers, HTTP client with status passthrough, and pure parsers.
use serde_json::{json, Value};
use std::{io::Read, time::Duration};

const MAX_BODY: u64 = 8 * 1024 * 1024;
const MAX_APPEARANCE_BODY: u64 = 16 * 1024 * 1024;

pub const POPUP_SCALE_MIN: f32 = 0.7;
pub const POPUP_SCALE_MAX: f32 = 1.8;
pub const POPUP_SCALE_STEP: f32 = 0.05;

pub const MODULE_GROUPS: [(&str, &str); 7] = [
    ("overview", "总览"),
    ("ai", "AI 专区"),
    ("agent", "Agent 专区"),
    ("games", "游戏专区"),
    ("tools", "实用工具"),
    ("system", "系统"),
    ("other", "其他"),
];

/// Dedicated client that surfaces 4xx/5xx JSON payloads instead of turning them into opaque errors.
pub fn client(timeout_secs: u64) -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .max_redirects(0)
        .proxy(None)
        .http_status_as_error(false)
        .build()
        .into()
}

pub fn get_json(agent: &ureq::Agent, port: u16, path: &str) -> Result<(u16, Value), String> {
    let mut resp = agent
        .get(&format!("http://127.0.0.1:{port}{path}"))
        .call()
        .map_err(|_| "本机 8790 服务未连接或请求超时".to_owned())?;
    let status = resp.status().as_u16();
    let limit = if path == "/api/appearance" {
        MAX_APPEARANCE_BODY
    } else {
        MAX_BODY
    };
    let mut bytes = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "读取本机接口失败".to_owned())?;
    if bytes.len() as u64 > limit {
        return Err("接口数据超出原生端上限".to_owned());
    }
    let value = match serde_json::from_slice::<Value>(&bytes) {
        Ok(v) => v,
        Err(_) if status == 200 => return Err("本机接口格式不兼容".to_owned()),
        Err(_) => Value::Null,
    };
    Ok((status, value))
}

pub fn post_json(
    agent: &ureq::Agent,
    port: u16,
    path: &str,
    body: &Value,
) -> Result<(u16, Value), String> {
    let mut resp = agent
        .post(&format!("http://127.0.0.1:{port}{path}"))
        .header("content-type", "application/json")
        .send(body.to_string().as_bytes())
        .map_err(|_| "本机 8790 服务未连接或请求超时".to_owned())?;
    let status = resp.status().as_u16();
    let mut bytes = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "响应读取失败".to_owned())?;
    if bytes.len() as u64 > MAX_BODY {
        return Err("响应超过体积限制".to_owned());
    }
    let value = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    Ok((status, value))
}

fn clipped_text(s: &str, limit: usize) -> String {
    let mut chars = s.chars();
    let mut out: String = chars.by_ref().take(limit).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub fn api_error_message(status: u16, body: &Value, fallback: &str) -> String {
    for key in ["error", "message"] {
        if let Some(msg) = body[key].as_str().map(str::trim).filter(|s| !s.is_empty()) {
            return clipped_text(msg, 160);
        }
    }
    format!("{fallback}（HTTP {status}）")
}

pub fn appearance_save_error(status: u16, body: &Value) -> String {
    if status == 409 {
        return "保存未确认：配置已被别处修改（409），已重新读取".to_owned();
    }
    format!("保存未确认：{}", api_error_message(status, body, "配置未保存"))
}

pub fn hotkey_save_error(status: u16, body: &Value) -> String {
    let fallback = if status == 409 {
        "键位冲突或已被别处修改，请刷新"
    } else {
        "键位未保存；请刷新并检查冲突"
    };
    api_error_message(status, body, fallback)
}

pub fn hotkey_desc(action: &str) -> &'static str {
    match action {
        "zh" => "选中文本翻成中文",
        "en" => "选中文本翻成英文",
        "ocr" => "框选屏幕文字识别并翻译",
        "clip" => "呼出工作台并直达剪贴板历史页",
        _ => "",
    }
}

fn parse_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_i32_exact_in(v: &Value, low: i32, high: i32) -> Option<i32> {
    let n = v
        .as_u64()
        .and_then(|x| i32::try_from(x).ok())
        .or_else(|| v.as_str().and_then(|s| {
            let t = s.trim();
            t.parse::<i32>().ok().filter(|n| n.to_string() == t)
        }))?;
    (low..=high).contains(&n).then_some(n)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BgInfo {
    pub known: bool,
    pub has_image: bool,
    pub opacity: Option<i64>,
    pub brightness: Option<i64>,
    pub zoom: Option<i64>,
}

/// Extracts only read-only background metadata; the image data URL itself is dropped immediately.
pub fn parse_bg_info(data: &Value) -> BgInfo {
    let Some(cfg) = data.get("config").and_then(Value::as_object) else {
        return BgInfo::default();
    };
    let has_image = cfg
        .get("bgImage")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    BgInfo {
        known: true,
        has_image,
        opacity: cfg.get("bgOpacity").and_then(parse_i64).filter(|n| (0..=100).contains(n)),
        brightness: cfg.get("bgBrightness").and_then(parse_i64).filter(|n| (50..=150).contains(n)),
        zoom: cfg.get("bgZoom").and_then(parse_i64).filter(|n| (100..=250).contains(n)),
    }
}

pub fn bg_status_text(info: Option<&BgInfo>) -> &'static str {
    match info {
        Some(i) if i.known && i.has_image => "已设置",
        Some(i) if i.known => "未设置",
        _ => "不可用",
    }
}

pub fn fmt_opt_percent(v: Option<i64>) -> String {
    v.map_or_else(|| "暂无数据".to_owned(), |n| format!("{n}%"))
}

pub fn demo_bg_info() -> BgInfo {
    BgInfo {
        known: true,
        has_image: false,
        opacity: Some(100),
        brightness: Some(100),
        zoom: Some(100),
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppearanceView {
    pub font_family: String,
    pub font_scale: String,
    pub card_opacity: Option<i32>,
    pub card_blur: Option<i32>,
    pub font_editable: bool,
    pub scale_editable: bool,
    pub opacity_editable: bool,
    pub blur_editable: bool,
    pub editable: bool,
    pub bg: Option<BgInfo>,
}

pub fn parse_appearance_view(data: &Value, bg: Option<BgInfo>) -> AppearanceView {
    let cfg = &data["config"];
    let editable = data["editable"].as_bool() == Some(true);
    let font_family = cfg["fontFamily"]
        .as_str()
        .filter(|s| matches!(*s, "default" | "yahei" | "simsun" | "kaiti"))
        .unwrap_or("")
        .to_owned();
    let font_scale = match &cfg["fontScale"] {
        Value::String(s) if crate::theme::FONT_SCALES.contains(&s.as_str()) => s.clone(),
        Value::Number(n) => {
            let s = n.to_string();
            if crate::theme::FONT_SCALES.contains(&s.as_str()) { s } else { String::new() }
        }
        _ => String::new(),
    };
    let card_opacity = parse_i32_exact_in(&cfg["cardOpacity"], 0, 100);
    let card_blur = parse_i32_exact_in(&cfg["cardBlur"], 0, 24);
    AppearanceView {
        font_editable: editable && !font_family.is_empty(),
        scale_editable: editable && !font_scale.is_empty(),
        opacity_editable: editable && card_opacity.is_some(),
        blur_editable: editable && card_blur.is_some(),
        font_family,
        font_scale,
        card_opacity,
        card_blur,
        editable,
        bg,
    }
}

pub fn module_group_key(id: &str) -> &'static str {
    match id {
        "dashboard" => "overview",
        "ai-briefing" | "ai-news" | "ai-rankings" | "ai-compare" => "ai",
        "agent" | "agent-codex" | "agent-antigravity" | "agent-monitor" | "agent-qcode"
        | "agent-mimo" | "agent-workbuddy" | "agent-opencode" | "agent-beautify" => "agent",
        "games" => "games",
        "cleaner" | "a6-monitor" | "nodes" | "translate" | "clipboard" | "totem-glyph" => "tools",
        "status" => "system",
        _ => "other",
    }
}

pub fn module_group_label(key: &str) -> &'static str {
    MODULE_GROUPS
        .iter()
        .find(|(k, _)| *k == key)
        .map_or("其他", |(_, label)| *label)
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleItemView {
    pub id: String,
    pub name: String,
    pub group_key: String,
    pub group_label: String,
    pub state: String,
    pub core: bool,
    pub installed: bool,
    pub side_effect: String,
    pub data_files: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleGroupView {
    pub key: String,
    pub label: String,
    pub items: Vec<ModuleItemView>,
}

/// Parses module state; core modules never expose `dataFiles` or `sideEffect`.
pub fn parse_modules(data: &Value) -> Result<Vec<ModuleItemView>, &'static str> {
    if !data.is_object() || data["ok"].as_bool() == Some(false) {
        return Err("模块状态接口返回异常");
    }
    let items = data["modules"].as_array().ok_or("模块状态接口缺少列表")?;
    let mut out = Vec::new();
    for m in items.iter().take(80) {
        let (Some(installed), Some(core)) = (m["installed"].as_bool(), m["core"].as_bool()) else {
            continue;
        };
        let id = m["id"].as_str().unwrap_or("").trim();
        let name = m["name"].as_str().unwrap_or("").trim();
        let display_name = if name.is_empty() {
            if id.is_empty() { "未命名模块" } else { id }
        } else {
            name
        };
        let group_key = module_group_key(id);
        let state = if core {
            "内置"
        } else if installed {
            "已安装"
        } else {
            "未安装"
        };
        let side_effect = if core {
            String::new()
        } else {
            clipped_text(m["sideEffect"].as_str().unwrap_or("").trim(), 300)
        };
        let data_files = if core {
            Vec::new()
        } else {
            m["dataFiles"]
                .as_array()
                .into_iter()
                .flatten()
                .take(16)
                .filter_map(|f| f["path"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| clipped_text(s, 100))
                .collect()
        };
        out.push(ModuleItemView {
            id: clipped_text(id, 64),
            name: clipped_text(display_name, 64),
            group_key: group_key.to_owned(),
            group_label: module_group_label(group_key).to_owned(),
            state: state.to_owned(),
            core,
            installed: core || installed,
            side_effect,
            data_files,
        });
    }
    Ok(out)
}

pub fn group_modules(items: &[ModuleItemView], query: &str) -> Vec<ModuleGroupView> {
    let needle = query.trim().to_lowercase();
    let mut groups = Vec::new();
    for (key, label) in MODULE_GROUPS {
        let matched: Vec<ModuleItemView> = items
            .iter()
            .filter(|item| item.group_key == key)
            .filter(|item| {
                needle.is_empty()
                    || item.name.to_lowercase().contains(&needle)
                    || item.id.to_lowercase().contains(&needle)
                    || item.group_label.to_lowercase().contains(&needle)
                    || item.state.to_lowercase().contains(&needle)
            })
            .cloned()
            .collect();
        if !matched.is_empty() {
            groups.push(ModuleGroupView {
                key: key.to_owned(),
                label: label.to_owned(),
                items: matched,
            });
        }
    }
    groups
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct QuotaPaths {
    pub codex: String,
    pub claude: String,
    /// What the backend uses while the fields above are empty; empty when nothing was found.
    pub found_codex: String,
    pub found_claude: String,
}

/// Mirrors `rust_backend/src/quota.rs` path normalization (paths only, never reads credentials).
pub fn clean_quota_path(raw: &str) -> String {
    raw.trim().trim_matches('"').trim_matches('\'').trim().chars().take(520).collect()
}

pub fn quota_validate_paths(paths: &QuotaPaths) -> Result<(), &'static str> {
    for p in [&paths.codex, &paths.claude] {
        if p.chars().any(|c| c.is_control()) {
            return Err("路径包含非法控制字符");
        }
    }
    Ok(())
}

pub fn parse_quota_config(data: &Value) -> Result<QuotaPaths, String> {
    if !data.is_object() || data["ok"].as_bool() == Some(false) {
        return Err(api_error_message(0, data, "额度配置接口返回失败"));
    }
    let paths = data["paths"]
        .as_object()
        .ok_or_else(|| "额度配置接口缺少 paths 字段".to_owned())?;
    let codex = paths.get("codex").and_then(Value::as_str).map(clean_quota_path).unwrap_or_default();
    let claude = paths.get("claude").and_then(Value::as_str).map(clean_quota_path).unwrap_or_default();
    let found = |k: &str| data["detected"][k].as_str().map(clean_quota_path).unwrap_or_default();
    Ok(QuotaPaths { codex, claude, found_codex: found("codex"), found_claude: found("claude") })
}

pub fn quota_save_request(codex: &str, claude: &str, clear: bool) -> Result<Value, &'static str> {
    let paths = if clear {
        QuotaPaths::default()
    } else {
        QuotaPaths {
            codex: clean_quota_path(codex),
            claude: clean_quota_path(claude),
            ..Default::default()
        }
    };
    quota_validate_paths(&paths)?;
    Ok(json!({
        "paths": {
            "codex": paths.codex,
            "claude": paths.claude,
        }
    }))
}

pub fn normalize_popup_scale(raw: f64) -> Option<f32> {
    if !raw.is_finite() {
        return None;
    }
    let clamped = raw.clamp(POPUP_SCALE_MIN as f64, POPUP_SCALE_MAX as f64);
    let steps = ((clamped - POPUP_SCALE_MIN as f64) / POPUP_SCALE_STEP as f64).round();
    let snapped = POPUP_SCALE_MIN as f64 + steps * POPUP_SCALE_STEP as f64;
    let rounded = (snapped * 100.0).round() / 100.0;
    Some((rounded as f32).clamp(POPUP_SCALE_MIN, POPUP_SCALE_MAX))
}

pub fn parse_popup_scale(data: &Value) -> Result<f32, String> {
    if !data.is_object() || data["ok"].as_bool() != Some(true) {
        return Err(api_error_message(0, data, "浮窗缩放接口返回失败"));
    }
    let raw = data["scale"]
        .as_f64()
        .ok_or_else(|| "浮窗缩放接口缺少 scale 字段".to_owned())?;
    if !raw.is_finite() || raw <= 0.0 {
        return Err("浮窗缩放数值无效".to_owned());
    }
    normalize_popup_scale(raw).ok_or_else(|| "浮窗缩放数值无效".to_owned())
}

pub fn popup_scale_request(scale: f32) -> Result<Value, &'static str> {
    let snapped = normalize_popup_scale(scale as f64).ok_or("浮窗缩放数值无效")?;
    let rounded = (snapped as f64 * 100.0).round() / 100.0;
    Ok(json!({ "scale": rounded }))
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServiceItemView {
    pub name: String,
    pub detail: String,
    pub state: String,
    /// 1 = ok, 0 = unknown/unavailable, -1 = offline/error
    pub level: i32,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ToolboxStatusView {
    pub version: String,
    pub services: Vec<ServiceItemView>,
}

pub fn parse_toolbox_status(data: &Value) -> Result<ToolboxStatusView, String> {
    if !data.is_object() || data["ok"].as_bool() == Some(false) {
        return Err("工具箱状态接口返回异常".to_owned());
    }
    let version = data["version"]
        .as_str()
        .map(str::trim)
        .map(|s| s.trim_start_matches(['v', 'V']))
        .filter(|s| !s.is_empty())
        .map_or_else(|| "暂无数据".to_owned(), |s| format!("v{}", clipped_text(s, 32)));

    let mut services = Vec::new();
    if let Some(trans) = data["translate"].as_object() {
        let model = trans
            .get("model")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("本地模型");
        let provider = trans
            .get("provider")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "managed");
        let endpoint = if let Some(p) = provider {
            clipped_text(p, 48)
        } else if let Some(port) = trans.get("port").and_then(Value::as_u64) {
            format!("端口 {port}")
        } else {
            "端口未知".to_owned()
        };
        let (state, level) = match trans.get("running").and_then(Value::as_bool) {
            Some(true) => ("运行中", 1),
            Some(false) => ("未就绪", -1),
            None => ("未知", 0),
        };
        services.push(ServiceItemView {
            name: "本地翻译引擎".to_owned(),
            detail: format!("{} ({endpoint})", clipped_text(model, 64)),
            state: state.to_owned(),
            level,
        });
    } else {
        services.push(ServiceItemView {
            name: "本地翻译引擎".to_owned(),
            detail: "暂无数据".to_owned(),
            state: "不可用".to_owned(),
            level: 0,
        });
    }

    if let Some(ocr) = data["ocr"].as_object() {
        let engine = ocr
            .get("engine")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("未报告引擎");
        let (state, level) = match ocr.get("available").and_then(Value::as_bool) {
            Some(true) => ("可用", 1),
            Some(false) => ("不可用", -1),
            None => ("未知", 0),
        };
        services.push(ServiceItemView {
            name: "离线 OCR 识别".to_owned(),
            detail: clipped_text(engine, 64),
            state: state.to_owned(),
            level,
        });
    } else {
        services.push(ServiceItemView {
            name: "离线 OCR 识别".to_owned(),
            detail: "暂无数据".to_owned(),
            state: "不可用".to_owned(),
            level: 0,
        });
    }

    if let Some(port) = data["stats_port"].as_u64().filter(|p| *p > 0) {
        services.push(ServiceItemView {
            name: "统计服务端口".to_owned(),
            detail: format!("http://127.0.0.1:{port}/ (端口 {port})"),
            state: "监听中".to_owned(),
            level: 1,
        });
    } else {
        services.push(ServiceItemView {
            name: "统计服务端口".to_owned(),
            detail: "暂无数据".to_owned(),
            state: "未报告".to_owned(),
            level: 0,
        });
    }

    Ok(ToolboxStatusView { version, services })
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SourceHealthView {
    pub summary: String,
    pub summary_level: i32,
    pub items: Vec<ServiceItemView>,
}

pub fn parse_stats_health(data: &Value) -> Result<SourceHealthView, String> {
    if !data.is_object() || data["ok"].as_bool() == Some(false) {
        return Err("数据源健康接口返回异常".to_owned());
    }
    let mut items = Vec::new();
    let hermes_level;
    if let Some(list) = data["hermes"].as_array() {
        if list.is_empty() {
            hermes_level = 0;
            items.push(ServiceItemView {
                name: "Hermes State DB".to_owned(),
                detail: "未发现 Profile".to_owned(),
                state: "暂无数据".to_owned(),
                level: 0,
            });
        } else {
            let ok_count = list.iter().filter(|h| h["ok"].as_bool() == Some(true)).count();
            let mut total_mb = 0.0_f64;
            let mut has_size = false;
            let mut names = Vec::new();
            for h in list.iter().take(24) {
                if let Some(mb) = h["size_mb"].as_f64().filter(|x| x.is_finite() && *x >= 0.0) {
                    total_mb += mb;
                    has_size = true;
                }
                if h["ok"].as_bool() == Some(true) {
                    if let Some(name) = h["agent"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                        names.push(clipped_text(name, 24));
                    }
                }
            }
            let size_part = if has_size {
                format!(" ({total_mb:.1} MB)")
            } else {
                String::new()
            };
            let name_part = if names.is_empty() {
                String::new()
            } else {
                format!(" · {}", names.join(", "))
            };
            hermes_level = if ok_count == list.len() { 1 } else if ok_count > 0 { 0 } else { -1 };
            let state = if ok_count == list.len() {
                "正常"
            } else if ok_count > 0 {
                "部分异常"
            } else {
                "不可用"
            };
            items.push(ServiceItemView {
                name: "Hermes State DB".to_owned(),
                detail: format!("{ok_count} / {} 个 Profile 可读{size_part}{name_part}", list.len()),
                state: state.to_owned(),
                level: hermes_level,
            });
        }
    } else {
        hermes_level = 0;
        items.push(ServiceItemView {
            name: "Hermes State DB".to_owned(),
            detail: "暂无数据".to_owned(),
            state: "不可用".to_owned(),
            level: 0,
        });
    }

    let ccs_level;
    if let Some(ccs) = data["ccs"].as_object() {
        let size_part = ccs
            .get("size_mb")
            .and_then(Value::as_f64)
            .filter(|x| x.is_finite() && *x >= 0.0)
            .map_or_else(String::new, |mb| format!(" ({mb:.2} MB)"));
        let mtime_part = ccs
            .get("mtime")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(String::new, |t| format!(" · 更新 {t}"));
        let (state, detail, level) = match ccs.get("ok").and_then(Value::as_bool) {
            Some(true) => ("正常", format!("只读连接{size_part}{mtime_part}"), 1),
            Some(false) => ("不可用", format!("未发现或不可读{size_part}"), -1),
            None => ("未知", format!("状态未报告{size_part}"), 0),
        };
        ccs_level = level;
        items.push(ServiceItemView {
            name: "CCS SQLite (cc-switch.db)".to_owned(),
            detail,
            state: state.to_owned(),
            level,
        });
    } else {
        ccs_level = 0;
        items.push(ServiceItemView {
            name: "CCS SQLite (cc-switch.db)".to_owned(),
            detail: "暂无数据".to_owned(),
            state: "不可用".to_owned(),
            level: 0,
        });
    }

    let (summary, summary_level) = if hermes_level == 1 && ccs_level == 1 {
        ("全部正常", 1)
    } else if hermes_level == -1 || ccs_level == -1 {
        ("部分异常", -1)
    } else {
        ("部分未报告", 0)
    };
    Ok(SourceHealthView {
        summary: summary.to_owned(),
        summary_level,
        items,
    })
}

pub fn fixture_quota_config() -> Value {
    json!({"ok": true, "paths": {"codex": "", "claude": ""}})
}

pub fn fixture_popup_scale() -> Value {
    json!({"ok": true, "scale": 1.0})
}

pub fn fixture_toolbox_status() -> Value {
    json!({
        "version": "2.5.8",
        "stats_port": 8790,
        "translate": {"running": false, "port": 8899, "model": "演示本地模型", "provider": "managed"},
        "ocr": {"available": true, "engine": "Windows.Media.Ocr"}
    })
}

pub fn fixture_stats_health() -> Value {
    json!({
        "hermes": [{"agent": "default", "ok": true, "size_mb": 12.4}],
        "ccs": {"ok": true, "size_mb": 3.8, "mtime": "2026-12-20 09:00"}
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bg_info_preserves_missing_fields_without_zeroing() {
        let missing = parse_bg_info(&json!({"config": {}}));
        assert!(missing.known && !missing.has_image);
        assert_eq!((missing.opacity, missing.brightness, missing.zoom), (None, None, None));
        assert_eq!(bg_status_text(Some(&missing)), "未设置");
        assert_eq!(fmt_opt_percent(missing.opacity), "暂无数据");
        assert_eq!(bg_status_text(None), "不可用");

        let set = parse_bg_info(&json!({
            "config": {
                "bgImage": "data:image/jpeg;base64,/9j/abc",
                "bgOpacity": 80,
                "bgBrightness": 110,
                "bgZoom": 150
            }
        }));
        assert!(set.known && set.has_image);
        assert_eq!((set.opacity, set.brightness, set.zoom), (Some(80), Some(110), Some(150)));
        assert_eq!(bg_status_text(Some(&set)), "已设置");
        assert_eq!(fmt_opt_percent(set.zoom), "150%");

        let out_of_range = parse_bg_info(&json!({"config": {"bgOpacity": 999, "bgBrightness": 10}}));
        assert_eq!((out_of_range.opacity, out_of_range.brightness), (None, None));
    }

    #[test]
    fn appearance_view_handles_missing_and_read_only() {
        let view = parse_appearance_view(
            &json!({"exists": true, "editable": false, "config": {"theme": "dark", "fontFamily": "kaiti", "fontScale": "1.1", "cardOpacity": 88}}),
            None,
        );
        assert!(!view.editable && !view.font_editable && !view.opacity_editable && !view.blur_editable);
        assert_eq!(view.font_family, "kaiti");
        assert_eq!(view.font_scale, "1.1");
        assert_eq!(view.card_opacity, Some(88));
        assert_eq!(view.card_blur, None);

        let editable = parse_appearance_view(
            &json!({"exists": true, "editable": true, "config": {"fontFamily": "default", "fontScale": "1", "cardOpacity": 0, "cardBlur": 24}}),
            None,
        );
        assert!(editable.font_editable && editable.scale_editable && editable.opacity_editable && editable.blur_editable);
        assert_eq!((editable.card_opacity, editable.card_blur), (Some(0), Some(24)));
        for scale in ["0.85", "1.4", "1.55", "1.75"] {
            let v = parse_appearance_view(&json!({"exists": true, "editable": true, "config": {"fontScale": scale}}), None);
            assert!(v.scale_editable, "scale {scale} should stay editable");
            assert_eq!(v.font_scale, scale);
        }
        let bad_scale = parse_appearance_view(&json!({"exists": true, "editable": true, "config": {"fontScale": "2.5"}}), None);
        assert!(!bad_scale.scale_editable && bad_scale.font_scale.is_empty());
        assert!(appearance_save_error(409, &json!({})).contains("保存未确认"));
        assert!(appearance_save_error(409, &json!({})).contains("409"));
        assert_eq!(hotkey_save_error(409, &json!({"error": "热键已被占用"})), "热键已被占用");
    }

    #[test]
    fn modules_group_and_filter_without_leaking_data_files() {
        assert!(parse_modules(&json!({})).is_err());
        assert!(parse_modules(&json!({"ok": false, "modules": []})).is_err());
        assert!(parse_modules(&json!({"ok": true, "modules": []})).unwrap().is_empty());

        let parsed = parse_modules(&json!({
            "ok": true,
            "modules": [
                {"id": "dashboard", "name": "仪表盘", "core": true, "installed": true, "dataFiles": [{"path": "secret"}]},
                {"id": "ai-news", "name": "实时快讯", "core": false, "installed": true, "sideEffect": "停止定时抓取", "dataFiles": [{"path": "实时快讯缓存"}]},
                {"id": "fixture", "name": "合成模块", "core": false, "installed": false},
                {"id": "broken", "name": "缺少字段"}
            ]
        }))
        .unwrap();
        assert_eq!(parsed.len(), 3);
        assert!(!format!("{parsed:?}").contains("secret"));
        assert_eq!(parsed[1].side_effect, "停止定时抓取");
        assert_eq!(parsed[1].data_files, vec!["实时快讯缓存"]);

        let all = group_modules(&parsed, "");
        assert_eq!(all.iter().map(|g| g.key.as_str()).collect::<Vec<_>>(), ["overview", "ai", "other"]);
        assert_eq!(group_modules(&parsed, "快讯").len(), 1);
        assert_eq!(group_modules(&parsed, "未安装")[0].items[0].id, "fixture");
        assert!(group_modules(&parsed, "不存在").is_empty());
    }

    #[test]
    fn quota_config_validates_paths_only() {
        assert!(parse_quota_config(&json!({"ok": true})).is_err());
        assert!(parse_quota_config(&json!({"ok": false, "error": "拒绝"})).is_err());
        let ok = parse_quota_config(&json!({"ok": true, "paths": {"codex": " \"C:\\a\\auth.json\" ", "claude": ""}})).unwrap();
        assert_eq!(ok.codex, "C:\\a\\auth.json");
        assert_eq!(ok.claude, "");
        assert_eq!(quota_save_request("x", "y", true).unwrap(), json!({"paths": {"codex": "", "claude": ""}}));
        assert!(quota_save_request("bad\npath", "", false).is_err());
    }

    #[test]
    fn popup_scale_snaps_and_rejects_missing() {
        assert!(parse_popup_scale(&json!({"ok": true})).is_err());
        assert!(parse_popup_scale(&json!({"ok": false, "scale": 1.0})).is_err());
        assert_eq!(parse_popup_scale(&json!({"ok": true, "scale": 1.03})).unwrap(), 1.05);
        assert_eq!(parse_popup_scale(&json!({"ok": true, "scale": 0.2})).unwrap(), 0.7);
        assert_eq!(parse_popup_scale(&json!({"ok": true, "scale": 2.5})).unwrap(), 1.8);
        assert_eq!(popup_scale_request(1.22).unwrap(), json!({"scale": 1.2}));
    }

    #[test]
    fn toolbox_status_and_health_handle_empty_and_normal() {
        let empty_tb = parse_toolbox_status(&json!({})).unwrap();
        assert_eq!(empty_tb.version, "暂无数据");
        assert!(empty_tb.services.iter().all(|s| s.detail == "暂无数据"));

        let tb = parse_toolbox_status(&fixture_toolbox_status()).unwrap();
        assert_eq!(tb.version, "v2.5.8");
        assert_eq!(tb.services[0].state, "未就绪");
        assert_eq!(tb.services[1].state, "可用");
        assert_eq!(tb.services[2].state, "监听中");

        let empty_h = parse_stats_health(&json!({})).unwrap();
        assert_eq!(empty_h.summary, "部分未报告");
        assert!(empty_h.items.iter().all(|s| s.detail == "暂无数据"));

        let empty_hermes = parse_stats_health(&json!({"hermes": [], "ccs": {"ok": false}})).unwrap();
        assert_eq!(empty_hermes.items[0].state, "暂无数据");
        assert_eq!(empty_hermes.summary, "部分异常");

        let h = parse_stats_health(&fixture_stats_health()).unwrap();
        assert_eq!(h.summary, "全部正常");
        assert!(h.items[0].detail.contains("12.4 MB"));
        assert!(h.items[1].detail.contains("3.80 MB"));
    }
}
