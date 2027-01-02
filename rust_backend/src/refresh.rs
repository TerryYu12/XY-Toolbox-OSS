//! Refresh of the news and leaderboard caches: routes, progress and the daily schedule (`ai_fetcher.py`).
//! Off unless started with `--fetch`: the Python service writes the same files.
use crate::{fetch::Net, news, py, rankings, translate::Translator};
use chrono::{Datelike, Timelike};
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, SystemTime}};

const HOUR: u32 = 19;
const STALE_HOURS: f64 = 20.0;
const SOURCES: [&str; 4] = ["aa", "arena", "livebench", "vals"];

pub struct Refresher { net: Net, dir: PathBuf, status: Mutex<Value> }

fn load(dir: &Path, name: &str) -> Value { fs::read(dir.join(name)).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_else(|| json!({})) }

impl Refresher {
    pub fn new(dir: &Path, replay: Option<&Path>) -> Self {
        Self { net: Net::new(replay), dir: dir.into(), status: Mutex::new(json!({"running": false, "started_at": null, "finished_at": null, "result": null, "error": null, "source": null})) }
    }
    /// A panic in one parser must neither skip the other steps nor end the daily schedule.
    fn all(&self, translator: &Translator) {
        let steps: [(&str, &dyn Fn()); 3] = [
            ("news", &|| { news::refresh_news(&self.net, &self.dir, translator); }),
            ("briefings", &|| { news::refresh_briefings(&self.net, &self.dir); }),
            ("rankings", &|| { rankings::refresh(&self.net, &self.dir, None); }),
        ];
        for (name, step) in steps {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(step)).is_err() { eprintln!("[refresh] {name} ended abnormally"); }
        }
    }
    /// Without a source: news, briefings, then every leaderboard.
    pub fn once(&self, translator: &Translator, source: Option<&str>) -> Value {
        let mut out = json!({});
        if source.is_none() {
            out["news"] = json!(news::refresh_news(&self.net, &self.dir, translator));
            out["briefings"] = json!(news::refresh_briefings(&self.net, &self.dir));
        }
        out["rankings"] = rankings::refresh(&self.net, &self.dir, source);
        out
    }
    /// `/api/ai/news/refresh`: everything, in the background.
    pub fn start_all(self: &Arc<Self>, translator: Arc<Translator>) -> Value {
        let me = self.clone();
        std::thread::spawn(move || me.all(&translator));
        json!({"ok": true, "hint": "抓取已在后台执行，几秒后刷新页面可见最新数据"})
    }
    /// `/api/ai/rankings/refresh`: every source or one model database; a running refresh is not started twice.
    pub fn start_rankings(self: &Arc<Self>, source: Option<&str>) -> (u16, Value) {
        if let Some(s) = source.filter(|s| !SOURCES.contains(s)) { return (400, json!({"ok": false, "error": format!("未知模型数据源: {s}")})); }
        {
            let mut status = self.status.lock().unwrap_or_else(|e| e.into_inner());
            if status["running"] == true { return (200, json!({"ok": true, "started": false, "hint": "已有刷新任务在运行"})); }
            *status = json!({"running": true, "started_at": self.net.stamp(), "finished_at": null, "result": null, "error": null, "source": source.unwrap_or("all")});
        }
        let (me, source) = (self.clone(), source.map(str::to_owned));
        std::thread::spawn(move || {
            // A panic in a parser must not leave the page waiting for ever.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| rankings::refresh(&me.net, &me.dir, source.as_deref())));
            let (result, error) = match result { Ok(r) => { let e = summary(&r["errors"]); (r, e) } Err(_) => (Value::Null, json!("排行榜刷新异常中止")) };
            let mut status = me.status.lock().unwrap_or_else(|e| e.into_inner());
            for (k, v) in [("running", json!(false)), ("finished_at", json!(me.net.stamp())), ("result", result), ("error", error)] { status[k] = v; }
        });
        (200, json!({"ok": true, "started": true, "hint": "抓取已在后台执行"}))
    }
    /// `/api/ai/rankings/refresh/status`
    pub fn status(&self, source: &str) -> Value {
        let mut out = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        out["cache_updated_at"] = load(&self.dir, "ai_rankings_cache.json")["updated_at"].clone();
        if source.is_empty() { return out; }
        let cache = load(&self.dir, "ai_models_cache.json");
        let data = &cache["sources"][source];
        let boards = data["boards"].as_object().filter(|b| source == "arena" && !b.is_empty());
        let board = boards.and_then(|b| b.get("text").filter(|t| py::truthy(t)).or_else(|| b.values().next())).unwrap_or(&Value::Null);
        for (name, key) in [("source_cache_updated_at", "updated_at"), ("published_at", "published_at")] {
            let found = [&board[key], &data[key]].into_iter().find(|v| py::truthy(v)).cloned();
            out[name] = found.unwrap_or_else(|| if boards.is_some() && key == "updated_at" { data[key].clone() } else { json!("") });
        }
        out
    }
    /// Daily at 19:00, once at the start when a cache is older than 20 hours. Exits cleanly when no AI module is installed or `wait` returns true.
    pub fn schedule(self: Arc<Self>, translator: Arc<Translator>, wanted: impl Fn() -> bool, wait: impl Fn(Duration) -> bool) {
        let age = |name: &str| fs::metadata(self.dir.join(name)).and_then(|m| m.modified()).ok().map_or(1e9, |t| SystemTime::now().duration_since(t).unwrap_or_default().as_secs_f64() / 3600.0);
        let (mut was_wanted, mut done) = (false, None);
        loop {
            let wanted = wanted();
            if !wanted { break; }
            let now = chrono::Local::now();
            if !was_wanted {
                // Like a freshly started scheduler, also after a module has been installed again.
                done = None;
                if ["ai_news_cache.json", "ai_rankings_cache.json", "ai_briefings_cache.json"].iter().any(|f| age(f) > STALE_HOURS) { self.all(&translator); }
            } else if (now.hour() == HOUR && done != Some(now.ordinal())) || (now.hour() > HOUR && done.is_none() && age("ai_news_cache.json") > STALE_HOURS) {
                self.all(&translator);
                done = Some(now.ordinal());
            }
            was_wanted = wanted;
            if wait(Duration::from_secs(600)) { break; }
        }
    }
}
/// The errors of one refresh in one line of at most 600 characters.
fn summary(errors: &Value) -> Value {
    let Some(errors) = errors.as_object().filter(|e| !e.is_empty()) else { return Value::Null };
    let all = errors.iter().map(|(k, v)| format!("{k}: {}", py::text(v))).collect::<Vec<_>>().join("; ");
    json!(if all.chars().count() <= 600 { all } else { format!("{}...", py::head(&all, 597)) })
}

#[test]
fn error_lines() {
    assert_eq!(summary(&json!({})), Value::Null);
    assert_eq!(summary(&json!({"a": "x", "b": "y"})), "a: x; b: y");
    assert_eq!(summary(&json!({"a": "字".repeat(700)})).as_str().unwrap().chars().count(), 600);
}
