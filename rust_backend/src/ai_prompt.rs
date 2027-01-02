//! Compact & full AI prompt builder describing XiaoyuToolbox local HTTP APIs.

use serde_json::{json, Value};

fn has(installed: &[String], id: &str) -> bool {
    installed.iter().any(|s| s == id)
}

pub fn build(port: u16, installed: &[String]) -> Value {
    let base = format!("http://127.0.0.1:{port}");
    let has_totem = has(installed, "totem-glyph");
    let has_translate = has(installed, "translate");
    let has_clipboard = has(installed, "clipboard");
    let has_cleaner = has(installed, "cleaner");
    let has_nodes = has(installed, "nodes");


    let mut compact_lines = vec![
        format!("你可以直接调用本机运行中的小宇工具箱 HTTP API（基址 {base}，仅限回环直连，勿走系统代理）："),
        "- curl 示例：`curl --noproxy '*' -s ...`；PowerShell 请设 `HttpClientHandler.UseProxy = $false`；Python 用 `ProxyHandler({})`".into(),
        "- 安全原则：只读查询直接调；切换账号、重启客户端、删除/卸载或写配置仅在明确收到指令时执行；绝不直接读取账号凭据原文文件。".into(),
        String::new(),
        "常用接口：".into(),
        "- Codex 账号：`GET /api/codex/status` | `GET /api/codex/quota?force=1` | `POST /api/codex/switch` `{\"target\":\"账号名或big\"}` | `POST /api/codex/save_current` `{\"name\":\"...\"}`".into(),
        "- Antigravity 账号：`GET /api/antigravity/status` | `GET /api/antigravity/quotas` | `POST /api/antigravity/switch` `{\"target\":\"账号名或id\",\"restart\":true}`".into(),
        "- 额度与监控：`GET /api/quota/overview` | `POST /api/quota/refresh` | `GET /api/agent-monitor/state` | `GET /api/modules/state` | `GET /api/toolbox/status`".into(),
    ];

    let mut full_lines = vec![
        format!("你当前接入了本机运行中的「小宇工具箱」本地 HTTP 接口（{base}），请优先通过下列接口完成查状态、切号、翻译与图像处理，不要直接读取本机明文凭据文件或改内部配置。"),
        String::new(),
        "## 一、访问约束（必读）".into(),
        format!("1. 仅限本机回环直连 `{base}`，务必绕过系统代理："),
        "   - bash / curl：`curl --noproxy '*' -s ...`".into(),
        "   - PowerShell：`Invoke-RestMethod` 可能走代理，优先用 `HttpClientHandler` 且 `UseProxy = $false`".into(),
        "   - Python：`urllib.request.build_opener(urllib.request.ProxyHandler({}))`".into(),
        "2. 操作权限：只读接口（status / quota / overview / state）可直接调用；写操作（switch / delete / uninstall / restart / save）仅在用户明确要求时调用，执行后回读状态确认。".into(),
        "3. 返回 `404` 多半表示该功能模块已在「设置 -> 模块状态」卸载，先查 `GET /api/modules/state` 确认。".into(),
        String::new(),
        "## 二、核心接口（已按当前安装模块裁剪）".into(),
        "- Codex 账号：`GET /api/codex/status`（列账号与当前激活项）、`GET /api/codex/quota?force=1`（刷额度）、`POST /api/codex/switch` `{\"target\":\"big 或账号名/id\"}`、`POST /api/codex/save_current` `{\"name\":\"...\"}`、`POST /api/codex/refresh_token` `{\"id\":\"...\"}`".into(),
        "- Antigravity 账号：`GET /api/antigravity/status`、`GET /api/antigravity/quotas`、`POST /api/antigravity/switch` `{\"target\":\"名称/id\",\"restart\":true}`、`POST /api/antigravity/restart`".into(),
        "- 总览与系统：`GET /api/quota/overview`、`POST /api/quota/refresh`、`GET /api/agent-monitor/state`、`GET /api/stats/summary`、`GET /api/modules/state`、`GET /api/toolbox/status`".into(),
    ];

    if has_totem {
        compact_lines.push("- 图片转矢量：`GET /api/totem/models/status` | `POST /api/totem/models/download` | `POST /api/totem/convert` `{\"input_path\":\"C:/.../a.png\",\"style\":\"original|anime|manhwa|shards|words\",\"format\":\"svg|png\",\"output_path\":\"可选\"}`".into());
        full_lines.extend([
            String::new(),
            "### 图片转矢量（totem-glyph）".into(),
            "- 模型检查/拉取：`GET /api/totem/models/status`、`POST /api/totem/models/download`（真人照片转日漫需先就绪约 7.3 MB 模型；插画或 original 无需模型）".into(),
            "- 图片转换：`POST /api/totem/convert`，Body 示例：".into(),
            "  `{\"input_path\":\"C:/path/in.png\",\"style\":\"shards\",\"format\":\"svg\",\"output_path\":\"C:/path/out.svg\",\"title\":\"JIYU\",\"inks\":32,\"detail\":0.6}`".into(),
            "  - `style`: `original`（原样矢量）/ `anime`（日漫）/ `manhwa`（韩漫）/ `shards`（日漫碎片海报）/ `words`（日漫文字海报）".into(),
            "  - `format`: `svg` 或 `png`（省略 `output_path` 时默认写回输入图同目录 `<原名>-<style>.<format>`）".into(),
        ]);
    }
    if has_translate {
        compact_lines.push("- 翻译引擎：`GET /api/translate/config` | `POST /api/translate` `{\"text\":\"...\",\"to\":\"zh|en\",\"engine\":\"cloud|api|local\"}`".into());
        full_lines.push("- 翻译引擎：`GET /api/translate/config`、`POST /api/translate` `{\"text\":\"...\",\"to\":\"zh|en\"}`（可选 `\"engine\":\"cloud|api|local\"`）".into());
    }
    if has_clipboard {
        compact_lines.push("- 剪贴板历史：`GET /api/clipboard/history` | `POST /api/clipboard/action` `{\"action\":\"copy\",\"id\":1}`".into());
        full_lines.push("- 剪贴板历史：`GET /api/clipboard/history`、`POST /api/clipboard/action`（仅在明确操作时 delete/clear）".into());
    }
    if has_cleaner {
        full_lines.push("- 磁盘清理（只读查状态）：`GET /api/cleaner/drives`、`GET /api/cleaner/status`、`GET /api/cleaner/result`".into());
    }
    if has_nodes {
        full_lines.push("- 节点检测：`GET /api/clashnodes/env`、`GET /api/clash/inspector/current`".into());
    }


    json!({
        "ok": true,
        "port": port,
        "installed": installed,
        "compact": compact_lines.join("\n"),
        "full": full_lines.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_reflects_installed_modules_and_port() {
        let with_totem = build(18790, &["totem-glyph".into(), "translate".into()]);
        let compact = with_totem["compact"].as_str().unwrap();
        let full = with_totem["full"].as_str().unwrap();
        assert!(compact.contains("http://127.0.0.1:18790"));
        assert!(compact.contains("/api/codex/switch"));
        assert!(compact.contains("/api/totem/convert"));
        assert!(full.contains("/api/translate"));

        let without_totem = build(8790, &[]);
        assert!(!without_totem["compact"].as_str().unwrap().contains("/api/totem/convert"));
        assert!(without_totem["compact"].as_str().unwrap().contains("http://127.0.0.1:8790"));
    }
}
