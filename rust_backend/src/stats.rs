//! Token statistics of the two SQLite sources, Hermes and CC Switch (`stats_api.py`).
//! CC Switch marks per row whether `input_tokens` already contains cache tokens; see `pure_input`.
use crate::{http::Query, py::{mtime, now, round, text}};
use chrono::{Local, NaiveTime, TimeZone};
use regex::Regex;
use rusqlite::{params_from_iter, types::ValueRef, Connection, Row};
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, sync::OnceLock};

/// Estimated costs above this are known bad rows; they are reported but left out of the total.
const SANE_COST: f64 = 1000.0;
pub struct Stats { hermes: PathBuf, ccs: PathBuf }
/// Seconds since the epoch; `None` leaves that side open.
#[derive(Clone, Copy)]
pub struct Window { pub since: Option<f64>, pub until: Option<f64> }

impl Window {
    /// `start`/`since` win over `days`; `days=1` is today from local midnight.
    pub fn from(q: &Query) -> Self {
        let seconds = |k: &str| q.get(k)?.trim().parse::<f64>().ok().filter(|t| *t > 0.0 && t.is_finite());
        let since = seconds("start").or_else(|| seconds("since")).or_else(|| match q.get("days")?.trim().parse::<i64>().ok()? {
            0 => None,
            1 => Local.from_local_datetime(&Local::now().date_naive().and_time(NaiveTime::MIN)).earliest().map(|d| d.timestamp() as f64),
            n => Some(now() - n as f64 * 86400.0),
        });
        Self { since, until: seconds("end").or_else(|| seconds("until")) }
    }
    pub fn holds(&self, t: Option<f64>) -> bool { self.since.is_none_or(|s| t.is_some_and(|t| t >= s)) && self.until.is_none_or(|u| t.is_some_and(|t| t <= u)) }
    pub fn sql(&self, column: &str) -> (Vec<String>, Vec<i64>) {
        let sides = [(self.since, ">="), (self.until, "<=")];
        sides.iter().filter_map(|(t, op)| t.map(|t| (format!("{column} {op} ?"), t as i64))).unzip()
    }
    /// Daily rollups only know the local date, so the first and last day count in full.
    fn days(&self) -> (Vec<String>, Vec<String>) {
        let sides = [(self.since, ">="), (self.until, "<=")];
        sides.iter().filter_map(|(t, op)| t.map(|t| (format!("date {op} ?"), local(t, "%Y-%m-%d")))).unzip()
    }
}
pub fn local(seconds: f64, format: &str) -> String { Local.timestamp_opt(seconds as i64, 0).single().map_or(String::new(), |d| d.format(format).to_string()) }
pub fn filter(conditions: &[String]) -> String { if conditions.is_empty() { String::new() } else { format!("WHERE {}", conditions.join(" AND ")) } }
fn open(path: &Path) -> rusqlite::Result<Connection> { crate::monitor::read_only(path) }
/// Missing and NULL count as zero.
pub fn int(row: &Row, i: usize) -> i64 { match row.get_ref(i) { Ok(ValueRef::Integer(n)) => n, Ok(ValueRef::Real(f)) => f as i64, _ => 0 } }
pub fn real(row: &Row, i: usize) -> f64 { match row.get_ref(i) { Ok(ValueRef::Integer(n)) => n as f64, Ok(ValueRef::Real(f)) => f, _ => 0.0 } }
fn ints<const N: usize>(row: &Row, from: usize) -> [i64; N] { std::array::from_fn(|i| int(row, from + i)) }
fn ratio(part: i64, whole: i64) -> f64 { if whole == 0 { 0.0 } else { round(part as f64 / whole as f64, 4) } }
fn pure_input(semantics: i64, input: i64, read: i64, created: i64) -> i64 { if semantics == 1 { (input - read - created).max(0) } else { input } }
fn message(e: rusqlite::Error) -> String { match e { rusqlite::Error::SqliteFailure(_, Some(m)) => m, e => e.to_string() } }
/// First-seen order is kept, because ties in the later sort depend on it.
pub fn add<const N: usize>(rows: &mut Vec<(Value, [i64; N])>, key: Value, values: [i64; N]) {
    match rows.iter_mut().find(|r| r.0 == key) { Some(r) => for (a, b) in r.1.iter_mut().zip(values) { *a += b }, None => rows.push((key, values)) }
}

const ALIASES: [(&str, &str); 34] = [
    ("orchestrator (argon)", "Gemini 4 Argon"), ("orchestrator (gemini 4 argon)", "Gemini 4 Argon"), ("orchestrator (neon)", "Gemini 4 Neon"), ("orchestrator (gemini 4 neon)", "Gemini 4 Neon"),
    ("orchestrator (opus 5.5)", "Claude Opus 5.5"), ("orchestrator (claude opus 5.5)", "Claude Opus 5.5"), ("orchestrator (sonnet 5.5)", "Claude Sonnet 5.5"), ("orchestrator (claude sonnet 5.5)", "Claude Sonnet 5.5"),
    ("orchestrator (hydrogen)", "Gemini 4 Hydrogen"), ("orchestrator (gemini 4 hydrogen)", "Gemini 4 Hydrogen"), ("orchestrator (carbon)", "Gemini 4 Carbon"), ("orchestrator (gemini 4 carbon)", "Gemini 4 Carbon"),
    ("orchestrator (helium)", "Gemini 4 Helium"), ("orchestrator (gemini 4 helium)", "Gemini 4 Helium"), ("orchestrator (gemini helium)", "Gemini 4 Helium"),
    ("gemini (m668)", "Gemini 4 Argon"), ("gemini (m669)", "Orchestrator (Executor)"), ("gemini (m537)", "Gemini 4 Neon"), ("gemini (m532)", "Gemini 4 Neon"), ("gemini (m533)", "Gemini 4 Neon"), ("gemini (m534)", "Gemini 4 Neon"),
    ("gemini (m535)", "Gemini 4 Neon"), ("gemini (m530)", "Gemini 4 Hydrogen"), ("gemini (m531)", "Gemini 4 Hydrogen"), ("gemini-flash-worker-agy", "Orchestrator (Executor)"),
    ("gemini-pro-orchestrator-neon", "Gemini 4 Neon"), ("gemini-pro-orchestrator-argon", "Gemini 4 Argon"), ("gemini-pro-orchestrator-helium", "Gemini 4 Helium"),
    ("gemini-helium", "Gemini 4 Helium"), ("gemini-4-helium", "Gemini 4 Helium"), ("gemini-helium-tiered", "Gemini 4 Helium"), ("gemini-4-helium-tiered", "Gemini 4 Helium"),
    ("gemini helium", "Gemini 4 Helium"), ("gemini 4 helium", "Gemini 4 Helium"),
];
pub fn alias(name: &str) -> Option<String> { ALIASES.iter().find(|a| a.0 == name).map(|a| a.1.to_owned()) }
/// Drops trailing effort levels such as "(High)" and merges known aliases of one model.
pub fn model_name(label: &str) -> String {
    static EFFORT: OnceLock<Regex> = OnceLock::new();
    static HYPHEN_EFFORT: OnceLock<Regex> = OnceLock::new();
    static PLANNER: OnceLock<Regex> = OnceLock::new();
    let effort = EFFORT.get_or_init(|| Regex::new(concat!(r"(?i)\s*[\(（]\s*(?:(?:Thinking|Reasoning|Effort)\s*[:\-]\s*)?(?:(?:Extra|Very|Ultra|Super)[-\s]*(?:High|Low)|X+[-\s]*High|X+[-\s]*Low",
        r"|Non[-\s]*Thinking|No[-\s]*Thinking|Non[-\s]*Reasoning|No[-\s]*Reasoning|Deep[-\s]*Thinking|Extended[-\s]*Thinking|Adaptive[-\s]*Thinking",
        r"|High|Medium|Med|Low|Minimal|Min|Maximum|Max|Thinking|Reasoning|Adaptive|None|Off)(?:\s+(?:Thinking|Reasoning|Effort|Mode))?\s*[\)）]\s*$")).unwrap());
    let hyphen_effort = HYPHEN_EFFORT.get_or_init(|| Regex::new(r"(?i)-(?:minimal|min|low|medium|med|high|xhigh|max|maximum|thinking|reasoning)$").unwrap());
    let planner = PLANNER.get_or_init(|| Regex::new(r"(?i)^orchestrator(?:\s*[:：\-]\s*|\s+)(.+)$").unwrap());
    let mut name = label.trim();
    for _ in 0..3 {
        let shorter = effort.find(name).map_or(name, |m| name[..m.start()].trim());
        if shorter.is_empty() || shorter == name { break; }
        name = shorter;
    }
    if let Some(known) = alias(&name.to_lowercase()) { return known; }
    let mut slug = name;
    for _ in 0..3 {
        let shorter = hyphen_effort.find(slug).map_or(slug, |m| slug[..m.start()].trim());
        if shorter.is_empty() || shorter == slug { break; }
        slug = shorter;
    }
    if slug != name {
        if let Some(known) = alias(&slug.to_lowercase()) { return known; }
    }
    if let Some(m) = planner.captures(name) {
        let inner = m.get(1).map_or("", |m| m.as_str()).trim();
        let inner = [('(', ')'), ('（', '）')].iter().find_map(|(a, b)| inner.strip_prefix(*a)?.strip_suffix(*b)).unwrap_or(inner).trim();
        let low = inner.to_lowercase();
        if low == "executor" { return "Orchestrator (Executor)".into(); }
        if !low.is_empty() && !low.contains("executor") {
            if let Some(known) = alias(&format!("orchestrator ({low})")) { return known; }
            if ["gemini ", "claude ", "gpt"].iter().any(|p| low.starts_with(p)) { return inner.into(); }
        }
    }
    name.into()
}
fn model(row: &Row) -> Value {
    let raw = match row.get_ref(0) { Ok(ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(), Ok(ValueRef::Integer(n)) if n != 0 => n.to_string(), _ => String::new() };
    let name = model_name(if raw.is_empty() { "(unknown)" } else { &raw });
    if name.is_empty() { "(unknown)".into() } else { name.into() }
}

/// Hermes keeps one database for the default profile and one per named profile.
pub fn profiles(root: &Path) -> Vec<(String, PathBuf)> {
    let dir = root.join("profiles");

    let mut names = fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| dir.join(n).join("state.db").exists()).collect::<Vec<_>>();
    names.sort();
    std::iter::once(("default".into(), root.join("state.db"))).chain(names.into_iter().map(|n| { let db = dir.join(&n).join("state.db"); (n, db) })).collect()
}

impl Stats {
    pub fn new(user: &Path) -> Self { Self { hermes: crate::homes::hermes(user), ccs: user.join(".cc-switch").join("cc-switch.db") } }
    fn profiles(&self) -> Vec<(String, PathBuf)> { profiles(&self.hermes) }
    pub fn health(&self) -> Value {
        let file = |name: Option<&str>, path: &Path, digits| {
            let meta = fs::metadata(path).ok();
            let mut v = json!({"path": path.to_string_lossy(), "ok": meta.is_some(), "size_mb": meta.as_ref().map_or(0.0, |m| round(m.len() as f64 / 1e6, digits)),
                "mtime": meta.as_ref().map(|m| local(mtime(m), "%Y-%m-%d %H:%M"))});
            if let Some(n) = name { v["agent"] = n.into(); }
            v
        };
        json!({"hermes": self.profiles().iter().map(|(n, p)| file(Some(n), p, 1)).collect::<Vec<_>>(), "ccs": file(None, &self.ccs, 2)})
    }
    pub fn agents(&self, window: Window) -> Vec<Value> {
        self.profiles().into_iter().filter(|p| p.1.exists())
            .filter_map(|(name, db)| hermes(&name, &db, window).unwrap_or_else(|e| Some(json!({"name": name, "error": message(e)})))).collect()
    }
    pub fn summary(&self, window: Window) -> Value {
        let agents = self.agents(window);
        let total = |k: &str| agents.iter().map(|a| a[k].as_i64().unwrap_or(0)).sum::<i64>();
        let odd = |a: &&Value| a["cost_anomaly"] == true;
        let cost = |bad: bool| agents.iter().filter(|a| odd(a) == bad).map(|a| a["cost_usd"].as_f64().unwrap_or(0.0)).fold(0.0, |x, y| x + y);
        json!({"generated_at": Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), "since": window.since, "until": window.until,
            "hermes": {"agents": agents.iter().filter(|a| a.get("error").is_none()).count(), "sessions": total("sessions"), "input": total("input"), "output": total("output"),
                "cache_read": total("cache_read"), "cache_write": total("cache_write"), "reasoning": total("reasoning"), "cost_usd": round(cost(false), 4),
                "cost_anomaly_agents": agents.iter().filter(odd).map(|a| a["name"].clone()).collect::<Vec<_>>(), "cost_anomaly_usd": round(cost(true), 2)},
            "ccs": self.totals(window).unwrap_or_else(|| json!({}))})
    }
    fn ccs(&self) -> Option<Connection> { self.ccs.exists().then(|| open(&self.ccs).ok()).flatten() }

    /// Proxied requests plus the usage CC Switch synchronised from client logs. A table that is missing
    /// in some CC Switch version only empties its own part.
    fn totals(&self, window: Window) -> Option<Value> {
        let db = self.ccs()?;
        let (conditions, args) = window.sql("created_at");
        let scope = filter(&conditions);
        let mut p = [0i64; 5]; // requests, input, output, read, created
        let _ = each(&db, &format!("SELECT input_token_semantics, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens) FROM proxy_request_logs {scope} GROUP BY input_token_semantics"), &args, |r| {
            let [n, input, output, read, created] = ints(r, 1);
            for (a, b) in p.iter_mut().zip([n, pure_input(int(r, 0), input, read, created), output, read, created]) { *a += b; }
        });
        let (mut cost, mut latency, mut good) = (0.0, [0.0; 2], 0);
        let _ = each(&db, &format!("SELECT SUM(CAST(total_cost_usd AS REAL)) FROM proxy_request_logs {scope}"), &args, |r| cost = real(r, 0));
        let _ = each(&db, &format!("SELECT AVG(latency_ms), AVG(first_token_ms) FROM proxy_request_logs {scope}"), &args, |r| latency = [real(r, 0), real(r, 1)]);
        let joined = if scope.is_empty() { "WHERE" } else { "AND" };
        let _ = each(&db, &format!("SELECT COUNT(*) FROM proxy_request_logs {scope} {joined} status_code BETWEEN 200 AND 299"), &args, |r| good = int(r, 0));
        let (conditions, days) = window.days();
        let (mut s, mut synced_cost) = ([0i64; 5], 0.0);
        let _ = each(&db, &format!("SELECT SUM(request_count), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens), SUM(CAST(total_cost_usd AS REAL)) FROM usage_daily_rollups {}", filter(&conditions)), &days, |r| {
            s = ints(r, 0);
            synced_cost = real(r, 5);
        });
        let mut apps = Vec::<(Value, [i64; 5])>::new();
        let _ = each(&db, &format!("SELECT app_type, input_token_semantics, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens) FROM proxy_request_logs {scope} GROUP BY app_type, input_token_semantics"), &args, |r| {
            let [n, input, output, read, created] = ints(r, 2);
            let app = r.get::<_, Option<String>>(0).ok().flatten();
            add(&mut apps, json!(app), [n, pure_input(int(r, 1), input, read, created), output, read, created]);
        });
        let [requests, input, output, read, created]: [i64; 5] = std::array::from_fn(|i| p[i] + s[i]);
        Some(json!({"requests": requests, "requests_proxy": p[0], "requests_session": s[0], "success_requests": good, "input": input, "output": output, "cache_read": read, "cache_creation": created,
            "cache_hit_rate": ratio(read, input + read + created), "cost_usd": round(cost + synced_cost, 4), "cost_usd_proxy": round(cost, 4),
            "avg_latency_ms": latency[0].round_ties_even() as i64, "avg_first_token_ms": latency[1].round_ties_even() as i64,
            "by_app_type": apps.into_iter().map(|(app, [n, input, output, read, created])| json!({"app_type": app, "requests": n, "input": input, "output": output, "cache_read": read, "cache_creation": created,
                "cache_hit_rate": ratio(read, input + read + created)})).collect::<Vec<_>>()}))
    }
    pub fn models(&self, window: Window) -> Vec<Value> {
        let Some(db) = self.ccs() else { return Vec::new() };
        let (conditions, args) = window.sql("created_at");
        let mut rows = Vec::<(Value, [i64; 5])>::new();
        let _ = each(&db, &format!("SELECT model, input_token_semantics, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens) FROM proxy_request_logs {} GROUP BY model, input_token_semantics", filter(&conditions)), &args, |r| {
            let [n, input, output, read, created] = ints(r, 2);
            add(&mut rows, model(r), [n, pure_input(int(r, 1), input, read, created), output, read, created]);
        });
        rows.sort_by_key(|(_, [_, input, output, read, _])| -(input + output + read));
        rows.into_iter().take(20).map(|(name, [n, input, output, read, created])| json!({"model": name, "requests": n, "input": input, "output": output, "cache_read": read, "cache_creation": created,
            "total_tokens": input + output + read + created, "cache_hit_rate": ratio(read, input + read + created)})).collect()
    }
    /// The last 60 local days that have proxied requests.
    pub fn daily(&self) -> Vec<Value> {
        const DAY: &str = "date(created_at, 'unixepoch', 'localtime')";
        let Some(db) = self.ccs() else { return Vec::new() };
        let date = |r: &Row| json!(r.get::<_, Option<String>>(0).ok().flatten());
        let mut days = Vec::<(Value, [i64; 5])>::new();
        let _ = each(&db, &format!("SELECT {DAY} AS d, input_token_semantics, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens), SUM(cache_creation_tokens) FROM proxy_request_logs GROUP BY d, input_token_semantics"), &[0i64; 0], |r| {
            let [n, input, output, read, created] = ints(r, 2);
            add(&mut days, date(r), [n, pure_input(int(r, 1), input, read, created), output, read, created]);
        });
        let (mut costs, mut good) = (Vec::<(Value, f64)>::new(), Vec::<(Value, i64)>::new());
        let cost = "SUM(CAST(total_cost_usd AS REAL))";
        let _ = each(&db, &format!("SELECT date, {cost} FROM usage_daily_rollups GROUP BY date"), &[0i64; 0], |r| costs.push((date(r), real(r, 1))))
            .and_then(|_| each(&db, &format!("SELECT {DAY} AS d, {cost} FROM proxy_request_logs GROUP BY d"), &[0i64; 0], |r| costs.push((date(r), real(r, 1)))));
        let _ = each(&db, &format!("SELECT {DAY} AS d, COUNT(*) FROM proxy_request_logs WHERE status_code BETWEEN 200 AND 299 GROUP BY d"), &[0i64; 0], |r| good.push((date(r), int(r, 1))));
        days.sort_by_cached_key(|d| text(&d.0));
        let skip = days.len().saturating_sub(60);
        days.into_iter().skip(skip).map(|(day, [n, input, output, read, created])| json!({"requests": n, "success": good.iter().find(|g| g.0 == day).map_or(0, |g| g.1), "input": input, "output": output,
            "cache_read": read, "cache_creation": created, "cost_usd": round(costs.iter().filter(|c| c.0 == day).fold(0.0, |sum, c| sum + c.1), 4), "date": day})).collect()
    }
}
pub fn each<T: rusqlite::ToSql>(db: &Connection, sql: &str, args: &[T], mut f: impl FnMut(&Row)) -> rusqlite::Result<()> {
    let mut query = db.prepare(sql)?;
    let mut rows = query.query(params_from_iter(args))?;
    while let Some(row) = rows.next()? { f(row); }
    Ok(())
}

/// One Hermes profile. A session belongs to the window by its latest activity, so long sessions still
/// count today; per-model rows, where the schema has them, replace the session totals.
fn hermes(name: &str, path: &Path, window: Window) -> rusqlite::Result<Option<Value>> {
    let db = open(path)?;
    let (mut detailed, mut columns) = (false, Vec::new());
    each(&db, "SELECT name FROM sqlite_master WHERE type='table'", &[0i64; 0], |r| detailed |= r.get::<_, String>(0).is_ok_and(|n| n == "session_model_usage"))?;
    each(&db, "PRAGMA table_info(sessions)", &[0i64; 0], |r| columns.extend(r.get::<_, String>(1)))?;
    let has = |c: &str| columns.iter().any(|x| x == c);
    let activity = if has("last_activity_at") { "MAX(COALESCE(last_activity_at, 0), COALESCE(ended_at, 0), COALESCE(started_at, 0))" } else { "COALESCE(ended_at, started_at, 0)" };
    let (conditions, args) = window.sql(activity);
    let scope = filter(&conditions);
    let sum = |names: &[&str]| names.iter().map(|n| format!("SUM(COALESCE({n},0))")).collect::<Vec<_>>().join(", ");
    let calls = if has("api_call_count") { "SUM(COALESCE(api_call_count,0))" } else { "0" };
    let (mut n, mut t, mut messages, mut costs) = (0, [0i64; 5], [0i64; 3], [0.0; 2]); // t: input, output, read, write, reasoning
    let sql = format!("SELECT COUNT(*), {}, {calls} FROM sessions {scope}", sum(&["input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "reasoning_tokens", "message_count", "tool_call_count", "estimated_cost_usd", "actual_cost_usd"]));
    // An unreadable sessions table means "no sessions", not an error.
    if each(&db, &sql, &args, |r| { n = int(r, 0); t = ints(r, 1); messages = [int(r, 6), int(r, 7), int(r, 10)]; costs = [real(r, 8), real(r, 9)]; }).is_err() || n == 0 { return Ok(None); }
    let mut calls = messages[2];
    let mut models = Vec::<(Value, [i64; 4])>::new();
    let model_sums = sum(&["input_tokens", "output_tokens", "cache_read_tokens"]);
    let sql = if detailed {
        let within = if scope.is_empty() { String::new() } else { format!("WHERE session_id IN (SELECT id FROM sessions {scope})") };
        each(&db, &format!("SELECT {} FROM session_model_usage {within}", sum(&["input_tokens", "output_tokens", "cache_read_tokens", "cache_write_tokens", "reasoning_tokens", "api_call_count"])), &args, |r| {
            if !matches!(r.get_ref(0), Ok(ValueRef::Null)) { t = ints(r, 0); calls = calls.max(int(r, 5)); }
        })?;
        format!("SELECT model, COUNT(DISTINCT session_id), {model_sums} FROM session_model_usage {within} GROUP BY model")
    } else { format!("SELECT model, COUNT(*), {model_sums} FROM sessions {scope} GROUP BY model") };
    each(&db, &sql, &args, |r| add(&mut models, model(r), ints(r, 1)))?;
    models.sort_by_key(|m| -m.1[1]);
    let [input, output, read, write, reasoning] = t;
    let cost = round(costs[0], 6);
    Ok(Some(json!({"name": name, "sessions": n, "api_calls": if calls == 0 { n } else { calls }, "input": input, "output": output, "cache_read": read, "cache_write": write, "reasoning": reasoning,
        "cost_usd": cost, "cost_anomaly": cost > SANE_COST, "actual_cost_usd": round(costs[1], 6), "messages": messages[0], "tool_calls": messages[1], "cache_hit_rate": ratio(read, input + read + write),
        "models": models.into_iter().take(8).map(|(m, [n, input, output, read])| json!({"model": m, "sessions": n, "input": input, "output": output, "cache_read": read})).collect::<Vec<_>>()})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn model_names_merge_like_python() {
        for (raw, name) in [("gpt-6.2 (High)", "gpt-6.2"), ("X（Extra High Thinking） (low)", "X"), ("(High)", "(High)"), ("Orchestrator (Neon) (Medium)", "Gemini 4 Neon"), ("orchestrator: GPT-9", "GPT-9"),
            ("Orchestrator - executor", "Orchestrator (Executor)"), ("orchestrator foo", "orchestrator foo"), (" Gemini (M668) ", "Gemini 4 Argon"), ("a (Preview)", "a (Preview)"),
            ("gemini-helium-high", "Gemini 4 Helium"), ("gemini-helium-xhigh", "Gemini 4 Helium"), ("gemini-helium-low", "Gemini 4 Helium"), ("gemini-4-helium", "Gemini 4 Helium"), ("Orchestrator (Helium)", "Gemini 4 Helium"), ("Gemini Helium (High)", "Gemini 4 Helium")] { assert_eq!(model_name(raw), name, "{raw}"); }
    }
    #[test] fn cached_input_is_removed_once() { assert_eq!((pure_input(1, 100, 60, 10), pure_input(1, 10, 60, 0), pure_input(2, 100, 60, 10)), (30, 0, 100)); }
}
