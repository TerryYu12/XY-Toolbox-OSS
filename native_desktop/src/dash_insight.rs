//! Dashboard cards over `/api/stats/insight`: what the sessions come to, and what was used most.
use crate::{dash_prefs::lookup_price, dashboard::{ModelPrice, app_short, calc_model_cost, format_compact, format_currency, format_int_commas, format_percent, format_relative}, DashHourBar, DashRankRow, DashTile};
use serde_json::{json, Value};
use std::collections::BTreeMap;

pub const TABS: [&str; 5] = ["sessions", "projects", "tools", "skills", "efforts"];
type Prices = BTreeMap<String, ModelPrice>;

fn n(v: &Value) -> i64 { v.as_i64().unwrap_or(0) }
fn s(v: &Value) -> &str { v.as_str().unwrap_or("") }
pub fn span(seconds: i64) -> String {
    let m = (seconds + 30) / 60;
    if m >= 60 { format!("{} 小时 {} 分", m / 60, m % 60) } else { format!("{m} 分钟") }
}
fn agent(id: &str) -> String { match id { "claude" => "Claude".into(), "hermes" => "Hermes".into(), "zcode" => "ZCode".into(), "opencode" => "OpenCode".into(), "antigravity" => "Antigravity".into(), _ => app_short(id) } }
fn day(date: &str) -> String { date.get(5..).unwrap_or(date).to_owned() }
/// Cost of the models that have a price; `None` when none has.
fn cost(models: &Value, prices: &Prices) -> Option<f64> {
    let f = |v: &Value| v.as_f64().unwrap_or(0.0);
    let priced: Vec<f64> = models.as_array()?.iter().filter_map(|m| Some(calc_model_cost(f(&m["input"]), f(&m["output"]), f(&m["cache_read"]), lookup_price(s(&m["model"]), prices)?.0))).collect();
    (!priced.is_empty()).then(|| priced.iter().sum())
}

/// What the card says while there is nothing to show yet.
pub fn status(v: Option<&Value>, error: Option<&str>) -> String {
    let Some(v) = v else { return error.unwrap_or("正在读取…").to_owned() };
    if v["ready"] == true { return error.unwrap_or("").to_owned(); }
    let (done, total) = (n(&v["progress"][0]), n(&v["progress"][1]));
    if total > 0 { format!("正在读会话文件 {done} / {total}") } else { "正在查找会话文件…".into() }
}

pub fn tiles(v: &Value) -> Vec<DashTile> {
    let tile = |value: String, label: &str, sub: String| DashTile { value: value.into(), label: label.into(), sub: sub.into() };
    let per = |a: i64, b: i64| if b > 0 { a / b } else { 0 };
    let busiest = &v["busiest"];
    vec![
        tile(format_int_commas(n(&v["sessions"])), "会话", if v["median"].is_null() { String::new() } else { format!("中位 {} Token", format_compact(n(&v["median"]) as f64)) }),
        tile(format_int_commas(n(&v["prompts"])), "提问", format!("每会话 {} 次", per(n(&v["prompts"]), n(&v["sessions"])))),
        tile(format_int_commas(n(&v["tool_calls"])), "工具调用", format!("每次提问 {} 次", per(n(&v["tool_calls"]), n(&v["prompts"])))),
        tile(span(n(&v["active"])), "活跃时长", format!("日均 {}", span(per(n(&v["active"]), n(&v["days"]))))),
        tile(format!("{} 天", n(&v["days"])), "使用天数", if busiest.is_object() { format!("最忙 {} · {}", day(s(&busiest["date"])), format_compact(n(&busiest["tokens"]) as f64)) } else { String::new() }),
        tile(format!("{} 天", n(&v["streak"])), "最长连续", format!("当前连续 {} 天", n(&v["streak_now"]))),
        tile(format_compact(n(&v["reasoning"]) as f64), "推理 Token", v["reasoning_share"].as_f64().map(|r| format!("占输出 {}", format_percent(r))).unwrap_or_default()),
        tile(format_compact(n(&v["context_avg"]) as f64), "平均上下文", format!("最高 {}", format_compact(n(&v["context_peak"]) as f64))),
    ]
}

/// The 24 hours of the day, and the busiest one in words.
pub fn hours(v: &Value) -> (Vec<DashHourBar>, String) {
    let list: Vec<i64> = v["hours"].as_array().into_iter().flatten().map(n).collect();
    let most = list.iter().copied().max().unwrap_or(0);
    let bars = list.iter().enumerate().map(|(h, t)| DashHourBar { part: if most > 0 { *t as f32 / most as f32 } else { 0.0 }, hint: format!("{h:02}:00  {}", format_compact(*t as f64)).into(), top: most > 0 && *t == most }).collect();
    (bars, list.iter().position(|t| most > 0 && *t == most).map(|h| format!("高峰 {h:02}:00–{:02}:00", h + 1)).unwrap_or_default())
}

pub fn ranks(v: &Value, tab: usize, prices: &Prices, now: f64) -> Vec<DashRankRow> {
    let items: Vec<&Value> = v[if tab == 0 { "top_sessions" } else { TABS[tab.min(4)] }].as_array().into_iter().flatten().collect();
    let size = |r: &Value| n(&r[if tab < 2 { "tokens" } else { "calls" }]);
    let most = items.iter().map(|r| size(r)).max().unwrap_or(0).max(1);
    let folder = |p: &str| p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("").to_owned();
    items.iter().enumerate().map(|(i, r)| {
        let (name, sub, extra) = match tab {
            0 => {
                let place = folder(s(&r["cwd"]));
                let name = if s(&r["title"]).is_empty() { format!("未命名会话{}", if place.is_empty() { String::new() } else { format!(" · {place}") }) } else { s(&r["title"]).to_owned() };
                let sub = [agent(s(&r["agent"])), place, format!("{} 次提问", n(&r["prompts"])), format_relative(n(&r["last"]) as f64, now)];
                (name, sub.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · "), cost(&r["models"], prices).map(format_currency).unwrap_or_default())
            }
            1 => (folder(s(&r["path"])), format!("{} 个会话 · {} · {}", n(&r["sessions"]), span(n(&r["active"])), s(&r["path"])), cost(&r["models"], prices).map(format_currency).unwrap_or_default()),
            2 => (tool_name(s(&r["name"])), format!("{} · {} 个会话", s(&r["category"]), n(&r["sessions"])), String::new()),
            3 => (s(&r["name"]).to_owned(), format!("{} 个会话 · 最近 {}", n(&r["sessions"]), day(s(&r["last"]))), String::new()),
            _ => (format!("{} · {}", s(&r["model"]), s(&r["effort"])), format!("输出 {}", format_compact(n(&r["output"]) as f64)), String::new()),
        };
        DashRankRow { index: (i + 1) as i32, name: name.into(), sub: sub.into(), extra: extra.into(), share: size(r) as f32 / most as f32,
            value: if tab < 2 { format_compact(size(r) as f64) } else { format!("{} 次", format_int_commas(size(r))) }.into() }
    }).collect()
}
/// `mcp__server__tool` is shown as `server / tool`.
fn tool_name(name: &str) -> String { name.strip_prefix("mcp__").and_then(|r| r.split_once("__")).map_or_else(|| name.to_owned(), |(a, b)| format!("{a} / {b}")) }

pub fn demo() -> Value {
    let models = |k: i64| json!([{"model": "claude-sonnet-5-5", "input": 9000 * k, "output": 6000 * k, "cache_read": 210_000 * k, "cache_write": 0}]);
    json!({"ready": true, "progress": [0, 0], "sessions": 46, "prompts": 318, "tool_calls": 4120, "active": 93_600, "days": 7, "streak": 23, "streak_now": 23, "median": 38_000, "reasoning": 96_000, "reasoning_share": 0.31,
        "context_avg": 84_000, "context_peak": 412_000, "busiest": {"date": "2026-12-20", "tokens": 1_200_000},
        "hours": [40, 10, 0, 0, 0, 0, 0, 20, 90, 180, 240, 210, 120, 160, 260, 310, 280, 200, 110, 140, 230, 250, 170, 90],
        "top_sessions": [
            {"agent": "claude", "title": "重构登录流程", "cwd": "D:\\work\\shop-web", "last": 1_798_600_000, "tokens": 820_000, "prompts": 24, "models": models(3)},
            {"agent": "codex", "title": "补全接口测试", "cwd": "D:\\work\\shop-api", "last": 1_798_500_000, "tokens": 540_000, "prompts": 17, "models": models(2)},
            {"agent": "claude", "title": "排查内存泄漏", "cwd": "D:\\work\\shop-api", "last": 1_798_400_000, "tokens": 310_000, "prompts": 9, "models": models(1)}],
        "projects": [{"path": "D:\\work\\shop-api", "sessions": 21, "active": 41_000, "tokens": 1_700_000, "models": models(6)}, {"path": "D:\\work\\shop-web", "sessions": 18, "active": 36_000, "tokens": 1_400_000, "models": models(5)}],
        "tools": [{"name": "Bash", "category": "终端", "calls": 2140, "sessions": 40}, {"name": "Edit", "category": "改文件", "calls": 860, "sessions": 31}, {"name": "mcp__browser__navigate", "category": "MCP", "calls": 120, "sessions": 6}],
        "skills": [{"name": "code-review", "calls": 14, "sessions": 9, "last": "2026-12-19"}],
        "efforts": [{"model": "claude-sonnet-5-5", "effort": "high", "calls": 640, "output": 210_000}, {"model": "gpt-6", "effort": "medium", "calls": 280, "output": 98_000}]})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn cards_say_what_the_sessions_came_to() {
        let v = demo();
        let t = tiles(&v);
        assert_eq!((t.len(), t[0].value.as_str(), t[2].sub.as_str(), t[3].value.as_str()), (8, "46", "每次提问 12 次", "26 小时 0 分"));
        let (bars, peak) = hours(&v);
        assert_eq!((bars.len(), bars[15].top, peak.as_str()), (24, true, "高峰 15:00–16:00"));
        assert!(tiles(&json!({})).iter().all(|t| !t.value.is_empty()));
        assert_eq!(hours(&json!({})).0.len(), 0);
    }
    #[test] fn every_tab_ranks_its_rows() {
        let v = demo();
        for tab in 0..5 { let r = ranks(&v, tab, &Prices::new(), 1_798_700_000.0); assert!(!r.is_empty() && r[0].share == 1.0 && !r[0].name.is_empty() && !r[0].value.is_empty(), "tab {tab}"); }
        assert!(ranks(&v, 0, &Prices::new(), 0.0)[0].sub.contains("shop-web"));
        assert!(ranks(&v, 0, &Prices::new(), 0.0)[0].extra.contains('$'));
        assert_eq!(ranks(&v, 2, &Prices::new(), 0.0)[2].name.as_str(), "browser / navigate");
        assert!(ranks(&json!({}), 1, &Prices::new(), 0.0).is_empty());
    }
    #[test] fn says_how_far_reading_is() {
        assert_eq!(status(None, None), "正在读取…");
        assert_eq!(status(Some(&json!({"ready": false, "progress": [3, 9]})), None), "正在读会话文件 3 / 9");
        assert_eq!(status(Some(&demo()), None), "");
    }
}
