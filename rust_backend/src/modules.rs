//! Module installation state, route gate, and safe install/uninstall (`module_runtime.py`).
use crate::{appearance::Store, clipboard};
use serde_json::{json, Value};
use std::path::{Component, Path};

const CORE: [&str; 4] = ["dashboard", "status", "agent-codex", "agent-monitor"];
const DEFAULT_INSTALLED: &[&str] = &[
    "ai-briefing", "ai-news", "ai-rankings", "ai-compare", "translate", "cleaner", "totem-glyph",
];
const MODULES: &[(&str, &str)] = &[
    ("dashboard", "仪表盘"), ("ai-briefing", "每日要闻"), ("ai-news", "实时快讯"), ("ai-rankings", "模型天梯"), ("ai-compare", "模型对比"),
    ("agent-codex", "OpenAI 专区"), ("agent-monitor", "实时监控"),
    ("cleaner", "磁盘清理"),
    ("nodes", "节点检测"), ("translate", "翻译引擎"), ("clipboard", "剪贴板历史"), ("totem-glyph", "图片转矢量"), ("status", "设置"), ("games", "Epic喜加一"),
];

fn side_effect(id: &str) -> &'static str {
    match id {
        _ => "",
    }
}

#[derive(Clone, Copy)]
enum Root { Data, LocalAppData }

/// (root, relative path, display name, is_dir)
fn file_specs(id: &str) -> &'static [(Root, &'static str, &'static str, bool)] {
    match id {
        "clipboard" => &[(Root::Data, "clipboard_cache.json", "剪贴板历史记录", false)],
        "ai-briefing" => &[(Root::Data, "ai_briefings_cache.json", "每日要闻缓存", false)],
        "ai-news" => &[(Root::Data, "ai_news_cache.json", "实时快讯缓存", false)],
        "ai-rankings" => &[
            (Root::Data, "ai_rankings_cache.json", "模型天梯缓存", false),
            (Root::Data, "ai_media_metadata_cache.json", "榜单媒体元数据", false),
        ],
        "ai-compare" => &[(Root::Data, "ai_models_cache.json", "模型对比缓存", false)],
        "nodes" => &[
            (Root::Data, "clash_node_audit_cache.json", "节点审计缓存", false),
            (Root::Data, "clash_node_history", "节点历史快照目录", true),
            (Root::Data, "clash_node_reports", "节点检测报告目录（含节点凭据）", true),
        ],
        "cleaner" => &[(Root::LocalAppData, "diskcleaner\\winapp2.ini", "winapp2 社区规则库（可重新下载）", false)],
        "totem-glyph" => &[(Root::LocalAppData, "XiaoyuToolbox\\models\\totem", "图片转矢量人像漫画化模型（约 7.3 MB，可重新下载）", true)],
        "games" => &[(Root::Data, "epic_claimer_cache.json", "Epic 周免检测缓存与领取记录", false)],
        _ => &[],
    }
}

/// Module that owns a migrated route; its pages answer 404 while it is not installed.
pub fn owner(path: &str) -> Option<&'static str> {
    [
        ("/api/clashnodes/", "nodes"),
        ("/api/clash/inspector/", "nodes"),
        ("/api/cleaner/", "cleaner"),
        ("/api/ai/news", "ai-news"),
        ("/api/ai/briefings", "ai-briefing"),
        ("/api/ai/rankings", "ai-rankings"),
        ("/api/ai/models", "ai-compare"),
        ("/api/games/", "games"),
        ("/api/clipboard/", "clipboard"),
        ("/api/translate", "translate"),
        ("/api/totem/", "totem-glyph"),
    ]
    .into_iter()
    .find(|(p, _)| path.starts_with(p))
    .map(|(_, id)| id)
}

pub fn is_installed(raw: &Value, id: &str) -> bool {
    CORE.contains(&id)
        || raw["modules"]["installed"]
            .as_array()
            .map_or(DEFAULT_INSTALLED.contains(&id), |ids| ids.iter().any(|v| v == id))
}

fn current_ids(raw: &Value) -> Vec<String> {
    match raw["modules"]["installed"].as_array() {
        Some(ids) => ids
            .iter()
            .filter_map(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        None => DEFAULT_INSTALLED.iter().map(|s| (*s).to_owned()).collect(),
    }
}

pub fn installed(raw: &Value) -> Vec<String> {
    current_ids(raw)
}

/// `raw` is the stored appearance file; a missing or damaged table means the default set.
pub fn state(raw: &Value) -> Value {
    let installed = current_ids(raw);
    let modules = MODULES
        .iter()
        .map(|(id, name)| {
            let core = CORE.contains(id);
            let is_on = core || installed.iter().any(|v| v == id);
            json!({
                "id": id,
                "name": name,
                "core": core,
                "installed": is_on,
                "sideEffect": side_effect(id),
                "dataFiles": file_specs(id)
                    .iter()
                    .map(|(_, _, label, dir)| json!({"path": label, "dir": dir}))
                    .collect::<Vec<_>>(),
            })
        })
        .collect::<Vec<_>>();
    json!({"ok": true, "installed": installed, "modules": modules})
}

fn safe_delete_target(base: &Path, rel: &str) -> Result<std::path::PathBuf, String> {
    let p = Path::new(rel);
    if p.is_absolute() || !p.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err("路径越出数据目录".into());
    }
    let full = base.join(p);
    let mut cur = base.to_path_buf();
    for comp in p.components() {
        cur.push(comp);
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                return Err("拒绝删除符号链接".into());
            }
        }
    }
    Ok(full)
}

fn delete_data(id: &str, data_dir: &Path, local_appdata: &Path, steps: &mut Vec<String>) -> Vec<String> {
    let mut removed = Vec::new();
    let mut failed = Vec::new();
    for &(root, rel, label, is_dir) in file_specs(id) {
        let base = match root {
            Root::Data => data_dir,
            Root::LocalAppData => local_appdata,
        };
        let full = match safe_delete_target(base, rel) {
            Ok(p) => p,
            Err(e) => {
                failed.push(format!("{label}: {e}"));
                continue;
            }
        };
        let Ok(meta) = std::fs::symlink_metadata(&full) else { continue };
        let res = if is_dir && meta.is_dir() {
            std::fs::remove_dir_all(&full)
        } else if !is_dir && meta.is_file() {
            std::fs::remove_file(&full)
        } else {
            continue;
        };
        match res {
            Ok(()) => removed.push((*label).to_owned()),
            Err(e) => failed.push(format!("{label}: {e}")),
        }
    }
    if !removed.is_empty() {
        steps.push(format!("已删除数据: {}", removed.join("、")));
    }
    if !failed.is_empty() {
        steps.push(format!("删除失败: {}", failed.join("；")));
    }
    removed
}

pub fn install(id: &str, store: &Store, clipboard: Option<&clipboard::History>) -> (u16, Value) {
    let mut steps: Vec<String> = Vec::new();
    if !MODULES.iter().any(|(m, _)| *m == id) {
        return (400, json!({"ok": false, "error": "模块不存在", "steps": steps}));
    }
    let raw = store.read_raw().unwrap_or(Value::Null);
    let mut rest: Vec<String> = current_ids(&raw).into_iter().filter(|x| x != id).collect();
    rest.push(id.to_owned());
    if let Err(e) = store.set_modules_installed(rest) {
        return (400, json!({"ok": false, "error": format!("安装表写入失败: {e}"), "steps": steps}));
    }
    steps.push("安装表已更新并落盘（接口即刻放行）".into());
    if id == "clipboard" {
        if let Some(c) = clipboard {
            c.follow_module(true);
            steps.push("剪贴板监听已恢复".into());
        }
    }
    (200, json!({"ok": true, "module": id, "steps": steps}))
}

pub fn uninstall(
    id: &str,
    delete_data_flag: bool,
    data_dir: &Path,
    local_appdata: &Path,
    store: &Store,
    clipboard: Option<&clipboard::History>,
) -> (u16, Value) {
    let mut steps = Vec::new();
    if CORE.contains(&id) || !MODULES.iter().any(|(m, _)| *m == id) {
        return (
            400,
            json!({"ok": false, "error": "模块不存在或为核心模块，不可卸载", "steps": steps, "deleted": []}),
        );
    }
    let raw = store.read_raw().unwrap_or(Value::Null);
    let rest: Vec<String> = current_ids(&raw).into_iter().filter(|x| x != id).collect();
    if let Err(e) = store.set_modules_installed(rest) {
        return (
            400,
            json!({"ok": false, "error": format!("安装表写入失败: {e}"), "steps": steps, "deleted": []}),
        );
    }
    steps.push("安装表已更新并落盘（接口即刻物理隔离）".into());
    if id == "clipboard" {
        if let Some(c) = clipboard {
            c.follow_module(false);
            steps.push("剪贴板监听已停止".into());
        }
    }
    let deleted = if delete_data_flag {
        delete_data(id, data_dir, local_appdata, &mut steps)
    } else {
        Vec::new()
    };
    (200, json!({"ok": true, "module": id, "steps": steps, "deleted": deleted}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_uninstall_preserves_appearance_and_deletes_only_allowlisted() {
        let dir = std::env::temp_dir().join(format!("xy-mod-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let data = dir.join("data");
        let local = dir.join("local");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        std::fs::write(data.join("ai_news_cache.json"), "{}").unwrap();
        std::fs::write(data.join("keep.txt"), "keep").unwrap();

        let app_file = local.join("XiaoyuToolbox").join("appearance.json");
        std::fs::create_dir_all(app_file.parent().unwrap()).unwrap();
        std::fs::write(&app_file, r#"{"theme":"sepia"}"#).unwrap();
        let store = Store::new(app_file.clone());

        let (c, _) = uninstall("dashboard", false, &data, &local, &store, None);
        assert_eq!(c, 400);
        let (c, _) = install("no-such-mod", &store, None);
        assert_eq!(c, 400);

        let (c, v) = uninstall("ai-news", true, &data, &local, &store, None);
        assert_eq!(c, 200);
        assert_eq!(v["ok"], true);
        assert!(!data.join("ai_news_cache.json").exists());
        assert!(data.join("keep.txt").exists());
        let raw = store.read_raw().unwrap();
        assert_eq!(raw["theme"], "sepia");
        assert!(!is_installed(&raw, "ai-news"));

        let (c, v) = install("ai-news", &store, None);
        assert_eq!(c, 200);
        assert_eq!(v["ok"], true);
        assert!(is_installed(&store.read_raw().unwrap(), "ai-news"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
