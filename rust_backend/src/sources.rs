//! Usage sources behind `/api/stats/model-sources`: every local agent projected to the same model rows.
//! A source that cannot be read is reported as unavailable; it never becomes a silent zero.
use crate::{agents::{self, Agents}, antigravity::Antigravity, homes, monitor::{cell, read_only}, py::{self, mtime, text, truthy}, stats::{add, each, filter, int, model_name, profiles, Window}};
use serde_json::{json, Value};
use std::{collections::{HashMap, HashSet}, env, fs::{self, Metadata}, io::{BufRead, BufReader, Read}, path::{Path, PathBuf}, sync::{Arc, Mutex}, thread};

/// requests, sessions, input, output, reasoning, cache read, cache write, cache creation, cache denominator, total
type Usage = [i64; 10];
type Models = Vec<(Value, Usage)>;
type Res<T> = Result<T, Box<dyn std::error::Error>>;
/// Parsed files keyed by path; an entry is valid while size and whole-second mtime stay the same.
pub type Cache<T> = Mutex<HashMap<PathBuf, ((u64, i64), Arc<T>)>>;

pub struct Sources { home: PathBuf, data: PathBuf, claude: Cache<Vec<Claude>>, codex: Cache<Codex>, dsh: Cache<Vec<Call>>, antigravity: Antigravity, pub(crate) agents: Agents }
/// One request. `total` is only set when the client reports its own; `latency` is in milliseconds.
#[derive(Clone, Default)]
pub struct Call { pub ts: f64, pub model: String, pub input: i64, pub output: i64, pub read: i64, pub write: i64, pub session: String, pub total: i64, pub latency: i64, pub cost: f64, pub failed: bool }
pub struct Claude { pub key: String, pub entrypoint: String, pub haha: bool, pub call: Call }
#[derive(Default)]
pub struct Codex { pub total: Option<[i64; 5]>, pub fallback: Vec<(String, [i64; 5])>, pub events: Vec<Call> }

const NAMES: &[(&str, &str)] = &[("claude", "Claude 本机直读"), ("cc_haha", "cc-haha"), ("dsh", "DSH"), ("hermes", "Hermes"), ("codex", "Codex"), ("zcode", "ZCode"), ("pi", "Pi / OMP"),
    ("opencode", "OpenCode"),
    ("xiaomi_mimo", "Xiaomi MiMo 桌面端"), ("workbuddy", "WorkBuddy"), ("antigravity", "Antigravity")];

fn usage(requests: i64, input: i64, output: i64, read: i64, write: i64, created: i64) -> Usage {
    let side = input + read + write + created;
    [requests, 0, input, output, 0, read, write, created, side, side + output]
}
fn push(models: &mut Models, name: &str, row: Usage) {
    let raw = match name.trim() { "" => "(unknown)", n => n };
    let name = model_name(raw);
    add(models, if name.is_empty() { "(unknown)" } else { &name }.into(), row);
}
fn result(id: &str, mut models: Models, available: bool, reason: &str, note: &str) -> Value {
    models.sort_by(|a, b| b.1[9].cmp(&a.1[9]).then_with(|| a.0.as_str().cmp(&b.0.as_str())));
    let sum = |i: usize| models.iter().map(|m| m.1[i]).sum::<i64>();
    let has_data = models.iter().any(|m| m.1[0] != 0 || m.1[1] != 0 || m.1[9] != 0);
    let reason = if available && !has_data && reason.is_empty() { "该时间范围内没有模型用量" } else { reason };
    json!({"id": id, "name": NAMES.iter().find(|n| n.0 == id).map(|n| n.1).or_else(|| agents::name(id)), "available": available, "has_data": has_data, "reason": (!reason.is_empty()).then_some(reason), "note": note,
        "total_tokens": sum(9), "requests": sum(0), "sessions": sum(1),
        "models": models.iter().map(|(m, u)| json!({"model": m, "requests": u[0], "sessions": u[1], "input": u[2], "output": u[3], "reasoning": u[4], "cache_read": u[5], "cache_write": u[6],
            "cache_creation": u[7], "cache_denominator": u[8], "total_tokens": u[9]})).collect::<Vec<_>>()})
}
/// Model rows of single calls, for agents that only have those.
pub(crate) fn from_calls<'a>(id: &str, calls: impl Iterator<Item = &'a Call>, note: &str) -> Value {
    let mut models = Models::new();
    for c in calls { push(&mut models, &c.model, usage(1, c.input, c.output, c.read, c.write, 0)); }
    result(id, models, true, "", note)
}
fn missing(id: &str, reason: &str) -> Value { result(id, Vec::new(), false, reason, "") }

/// First key that is present and not null, as `int(float(value))`; text that is not a number counts as 0.
fn number(v: &Value, keys: &[&str]) -> i64 {
    match keys.iter().map(|k| &v[*k]).find(|v| !v.is_null()) {
        Some(Value::String(s)) => s.trim().parse::<f64>().map_or(0, |n| n as i64),
        Some(Value::Bool(b)) => *b as i64,
        Some(v) => v.as_f64().map_or(0, |n| n as i64),
        None => 0,
    }
}
fn or(a: i64, b: i64) -> i64 { if a == 0 { b } else { a } }
/// input, output, reasoning, cache read, cache write, reported total; reads the naming styles of all clients.
fn fields(u: &Value) -> [i64; 6] {
    let cache = &u["cache"];
    [number(u, &["input", "input_tokens", "inputTokens", "totalInputTokens"]), number(u, &["output", "output_tokens", "outputTokens", "totalOutputTokens"]),
        number(u, &["reasoning", "reasoning_tokens", "reasoningTokens"]),
        or(number(u, &["cache_read", "cache_read_tokens", "cacheRead", "cacheReadTokens", "cached_input_tokens", "totalCachedTokens"]), number(cache, &["read", "cache_read", "cacheRead"])),
        or(number(u, &["cache_write", "cache_write_tokens", "cacheWrite", "cacheWriteTokens"]), number(cache, &["write", "cache_write", "cacheWrite"])),
        number(u, &["total_tokens", "totalTokens", "computed_total_tokens"])]
}
fn from_fields([input, output, reasoning, read, write, total]: [i64; 6]) -> Usage {
    let side = input + read + write;
    [1, 0, input, output, reasoning, read, write, 0, side, or(total, side + output + reasoning)]
}
pub(crate) fn epoch(v: &Value) -> Option<f64> {
    let positive = |n: f64| { let n = if n > 1e11 { n / 1000.0 } else { n }; (n > 0.0).then_some(n) };
    match v {
        Value::Object(o) => ["created", "timestamp", "updated", "started", "start"].iter().find_map(|k| epoch(o.get(*k)?)),
        Value::Number(n) => positive(n.as_f64()?),
        Value::Bool(b) => positive(*b as u8 as f64),
        Value::String(s) => {
            let s = s.trim();
            if s.starts_with('{') { if let Ok(o @ Value::Object(_)) = serde_json::from_str(s) { return epoch(&o); } }
            if let Ok(n) = s.parse() { return positive(n); }
            py::time(&s.into()).map(|d| d.timestamp_micros() as f64 / 1e6)
        }
        _ => None,
    }
}
fn first_epoch(items: &[&Value]) -> Option<f64> { items.iter().find_map(|v| epoch(v).filter(|t| *t != 0.0)) }
fn either<'a>(items: &[&'a Value]) -> &'a Value { items.iter().find(|v| truthy(v)).copied().unwrap_or(&Value::Null) }
fn object(v: &Value) -> Option<Value> { v.as_str().and_then(|s| serde_json::from_str::<Value>(s).ok()).filter(|v| v.as_object().is_some_and(|o| !o.is_empty())) }

/// Files below `dir` whose lower-case name passes `keep`. Links are not followed.
pub(crate) fn walk(dir: &Path, hidden: bool, keep: &dyn Fn(&str) -> bool, out: &mut Vec<(PathBuf, Metadata)>) {
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = e.file_name().to_string_lossy().to_lowercase();
        if !hidden && name.starts_with('.') { continue; }
        match e.file_type() {
            Ok(t) if t.is_dir() => walk(&e.path(), hidden, keep, out),
            Ok(_) if keep(&name) => if let Ok(m) = fs::metadata(e.path()) { out.push((e.path(), m)); },
            _ => {}
        }
    }
}
fn folders(dir: &Path, prefix: &str) -> Vec<PathBuf> {
    fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| { let n = e.file_name().to_string_lossy().to_lowercase(); !n.starts_with('.') && n.starts_with(prefix) }).map(|e| e.path()).filter(|p| p.is_dir()).collect()
}
pub(crate) fn lines(path: &Path, mut f: impl FnMut(&[u8])) -> std::io::Result<()> { each_line(BufReader::with_capacity(1 << 18, fs::File::open(path)?), &mut f) }
fn each_line(mut reader: impl BufRead, f: &mut dyn FnMut(&[u8])) -> std::io::Result<()> {
    let mut line = Vec::new();
    while reader.read_until(b'\n', &mut line)? > 0 { f(&line); line.clear(); }
    Ok(())
}
pub(crate) fn contains(line: &[u8], word: &str) -> bool {
    let w = word.as_bytes();
    let mut rest = line;
    while let Some(i) = rest.iter().position(|b| *b == w[0]) {
        if rest[i..].starts_with(w) { return true; }
        rest = &rest[i + 1..];
    }
    false
}
/// Parses new and changed files on several threads and returns every cached file that still exists.
pub fn refresh<T: Send + Sync>(cache: &Cache<T>, files: &[(PathBuf, Metadata)], after: Option<f64>, parse: impl Fn(&Path) -> T + Sync) -> Vec<(PathBuf, i64, Arc<T>)> {
    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
    let key = |m: &Metadata| (m.len(), mtime(m) as i64);
    let mut stale: Vec<_> = files.iter().filter(|(p, m)| after.is_none_or(|t| mtime(m) >= t) && cache.get(p).is_none_or(|c| c.0 != key(m))).collect();
    stale.sort_by_key(|f| std::cmp::Reverse(f.1.len()));
    let queue = Mutex::new(stale.iter());
    let parsed = thread::scope(|s| {
        let workers: Vec<_> = (0..thread::available_parallelism().map_or(2, |n| n.get() / 2).clamp(1, 8)).map(|_| s.spawn(|| {
            let mut out = Vec::new();
            loop {
                let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some((path, meta)) = next else { return out };
                out.push((path.clone(), (key(meta), Arc::new(parse(path)))));
            }
        })).collect();
        workers.into_iter().flat_map(|w| w.join().unwrap_or_default()).collect::<Vec<_>>()
    });
    cache.extend(parsed);
    let live: HashSet<_> = files.iter().map(|f| &f.0).collect();
    cache.retain(|p, _| live.contains(p));
    files.iter().filter_map(|(p, _)| cache.get(p).map(|c| (p.clone(), c.0.1, c.1.clone()))).collect()
}

pub(crate) fn parse_claude(path: &Path) -> Vec<Claude> {
    let mut out = Vec::new();
    let _ = lines(path, |line| {
        if !contains(line, "\"usage\"") || !contains(line, "\"assistant\"") { return; }
        let Ok(d) = serde_json::from_slice::<Value>(line) else { return };
        let (message, u) = (&d["message"], &d["message"]["usage"]);
        let [input, output, read, write] = ["input_tokens", "output_tokens", "cache_read_input_tokens", "cache_creation_input_tokens"].map(|k| py::int(&u[k]));
        if d["type"] != "assistant" || [input, output, read, write] == [0; 4] { return; }
        let Some(ts) = d["timestamp"].as_str().and_then(|_| py::time(&d["timestamp"])).map(|t| t.timestamp() as f64) else { return };
        let (session, model) = (text(&d["sessionId"]), text(&message["model"]));
        let id = py::either(&[&message["id"], &d["uuid"]]);
        out.push(Claude { key: if id.is_empty() { format!("{session}:{ts}:{model}") } else { id }, entrypoint: match text(&d["entrypoint"]) { e if e.is_empty() => "sdk-cli".into(), e => e },
            haha: d["version"] == "999.0.0-local", call: Call { ts, model, input, output, read, write, session, ..Default::default() } });
    });
    out
}
pub(crate) fn parse_codex(path: &Path) -> Codex {
    let mut state = Rollout::default();
    let Ok(file) = fs::File::open(path) else { return Codex::default() };
    let read = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zst")) {
        zstd::Decoder::new(file).and_then(|d| each_line(BufReader::with_capacity(1 << 18, d), &mut |l| state.line(l)))
    } else { each_line(BufReader::with_capacity(1 << 18, file), &mut |l| state.line(l)) };
    if read.is_err() { return Codex::default(); }
    state.finish()
}
/// One rollout file. Its last cumulative total is authoritative; single responses only decide how it is
/// split over models and time, because resumed sessions lose part of them.
#[derive(Default)]
struct Rollout { last: Vec<u8>, seen_last: bool, requests: i64, model: String, snapshot: Option<[i64; 4]>, models: Vec<(Value, [i64; 5])>, events: Vec<Call> }
const CODEX_KEYS: [&str; 4] = ["input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens"];
impl Rollout {
    fn line(&mut self, line: &[u8]) {
        if contains(line, "\"turn_context\"") {
            if let Ok(e) = serde_json::from_slice::<Value>(line) { if e["type"] == "turn_context" && truthy(&e["payload"]["model"]) { self.model = text(&e["payload"]["model"]); } }
        }
        if contains(line, "\"last_token_usage\"") {
            self.requests += 1;
            self.seen_last = true;
            self.last = line.to_vec();
            let Ok(e) = serde_json::from_slice::<Value>(line) else { return };
            let info = &e["payload"]["info"];
            let snapshot = CODEX_KEYS.map(|k| py::int(&info["total_token_usage"][k]));
            if self.snapshot == Some(snapshot) { return; } // the same event is sometimes written twice
            self.snapshot = Some(snapshot);
            let [input, cached, write, output] = CODEX_KEYS.map(|k| py::int(&info["last_token_usage"][k]));
            let model = if self.model.is_empty() { "未识别模型" } else { &self.model };
            add(&mut self.models, model.into(), [1, input, cached, write, output]);
            if let Some(ts) = epoch(&e["timestamp"]) {
                let pure = if cached > input { input } else { input - cached };
                self.events.push(Call { ts, model: model.into(), input: pure, output, read: cached, write, ..Default::default() });
            }
        } else if !self.seen_last && self.last.is_empty() && contains(line, "total_token_usage") { self.last = line.to_vec(); }
    }
    fn finish(self) -> Codex {
        let last = serde_json::from_slice::<Value>(&self.last).unwrap_or_default();
        let total = &last["payload"]["info"]["total_token_usage"];
        if !truthy(total) { return Codex { events: self.events, ..Default::default() }; }
        let sums = CODEX_KEYS.map(|k| py::int(&total[k]));
        let weight = |v: &[i64; 5]| v[1] + if v[2] > v[1] { v[2] } else { 0 } + v[4];
        let whole: i64 = self.models.iter().map(|m| weight(&m.1)).sum();
        let fallback = if whole > 0 {
            self.models.iter().map(|(name, v)| { let share = weight(v) as f64 / whole as f64; let part = sums.map(|s| (s as f64 * share).round_ties_even() as i64); (text(name), [v[0], part[0], part[1], part[2], part[3]]) }).collect()
        } else if sums[0] != 0 || sums[3] != 0 { vec![("未识别模型".into(), [self.requests, sums[0], sums[1], sums[2], sums[3]])] } else { Vec::new() };
        Codex { total: Some([self.requests, sums[0], sums[1], sums[2], sums[3]]), fallback, events: self.events }
    }
}
fn parse_dsh(path: &Path) -> Vec<Call> {
    let mut raw = Vec::new();
    match fs::File::open(path).and_then(zstd::Decoder::new).and_then(|mut d| d.read_to_end(&mut raw)) {
        Err(e) if e.kind() != std::io::ErrorKind::UnexpectedEof => return Vec::new(), // an unfinished last frame is normal while DSH runs
        _ => {}
    }
    let session = path.parent().and_then(Path::file_name).map_or(String::new(), |n| n.to_string_lossy().into_owned());
    let (mut first, mut current, mut out) = (String::new(), String::new(), Vec::new());
    for line in raw.split(|b| *b == b'\n') {
        if !["\"assistant/message\"", "\"model/selection\"", "\"request/context\"", "\"session/title-llm-request\""].iter().any(|k| contains(line, k)) { continue; }
        let Ok(r) = serde_json::from_slice::<Value>(line) else { continue };
        let d = &r["data"];
        let mut seen = |m: &Value| { let m = text(m); if first.is_empty() { first = m.clone(); } m };
        match r["type"].as_str() {
            Some("model/selection" | "request/context") => { let m = seen(&d["model"]); if !m.is_empty() { current = m; } }
            Some("session/title-llm-request") => { seen(&d["route"]["model"]); }
            Some("assistant/message") if truthy(&d["usage"]) => {
                let Some(ts) = epoch(&r["time"]) else { continue };
                let m = seen(&d["message"]["source"]["model"]);
                if !m.is_empty() { current = m; }
                let [input, output, read, write] = ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"].map(|k| py::int(&d["usage"][k]));
                let times: Vec<_> = d["stream"].as_array().into_iter().flatten().filter_map(|c| c["time"].as_f64()).collect();
                let latency = if times.len() < 2 { 0 } else { (times.iter().copied().fold(f64::MIN, f64::max) - times.iter().copied().fold(f64::MAX, f64::min)) as i64 };
                out.push(Call { ts, model: current.clone(), input, output, read, write, session: session.clone(), latency, ..Default::default() });
            }
            _ => {}
        }
    }
    if first.is_empty() { first = "deepseek-chat".into(); }
    for c in &mut out { if c.model.is_empty() { c.model = first.clone(); } }
    out
}

/// Assistant messages of an OpenCode style database: time, role, model, tokens, usage, message time, timestamp, provider.
/// Newer versions write `session_message`; `message` keeps the history before that. Message text is never loaded.
fn messages(path: &Path) -> Res<Vec<Vec<Value>>> {
    let db = read_only(path)?;
    let mut tables = Vec::new();
    each(&db, "SELECT name FROM sqlite_master WHERE type='table'", &[0i64; 0], |r| tables.extend(r.get::<_, String>(0)))?;
    let (mut out, mut seen) = (Vec::new(), HashSet::new());
    let mut found = false;
    for table in ["session_message", "message"] {
        if !tables.iter().any(|t| t == table) { continue; }
        found = true;
        let new = table == "session_message";
        let mut columns = Vec::new();
        each(&db, &format!("PRAGMA table_info(\"{table}\")"), &[0i64; 0], |r| columns.extend(r.get::<_, String>(1)))?;
        let pick = |names: &[&str]| names.iter().find(|n| columns.iter().any(|c| c == *n)).map(|n| format!("\"{n}\""));
        let data = pick(&["data", "data_json", "payload"]).ok_or("no data column")?;
        let field = |paths: &[&str]| format!("COALESCE({})", paths.iter().map(|p| format!("CASE WHEN json_valid({data}) THEN json_extract({data}, '$.{p}') END")).collect::<Vec<_>>().join(", "));
        let both = |name: &str| { let info = format!("info.{name}"); if new { field(&[name, &info]) } else { field(&[&info, name]) } };
        let role = if new { pick(&["type", "role"]) } else { None }.unwrap_or_else(|| both("role"));
        let (model, provider) = if new { (field(&["model.id", "info.modelID", "modelID", "info.model", "model"]), field(&["model.providerID", "providerID", "info.providerID"])) }
            else { (field(&["info.modelID", "modelID", "info.model", "model"]), field(&["info.providerID", "providerID"])) };
        let null = || "NULL".to_owned();
        let sql = format!("SELECT {}, {}, {role}, {model}, {}, {}, {}, {}, {provider} FROM {table}", pick(&["id"]).unwrap_or_else(null),
            pick(&["time_created", "created_at", "timestamp"]).unwrap_or_else(null), both("tokens"), both("usage"), both("time"), both("timestamp"));
        let mut query = db.prepare(&sql)?;
        let mut rows = query.query([])?;
        while let Some(r) = rows.next()? {
            let id = cell(r, 0)?;
            if truthy(&id) { if new { seen.insert(id.to_string()); } else if seen.contains(&id.to_string()) { continue; } }
            out.push((1..9).map(|i| cell(r, i)).collect::<Result<_, _>>()?);
        }
    }
    if found { Ok(out) } else { Err("no message table".into()) }
}
/// Token fields per assistant message in the window: time, model, fields.
type Entry = (f64, String, [i64; 6]);
type Routed = (Entry, i64, &'static str);
fn message_entries(path: &Path, window: Window) -> Res<Vec<Entry>> {
    Ok(messages(path)?.into_iter().filter_map(|m| {
        let tokens = object(&m[3]).or_else(|| object(&m[4]))?;
        let ts = first_epoch(&[&m[5], &m[0], &m[6]]);
        if m[1] != "assistant" || !window.holds(ts) { return None; }
        let mut f = fields(&tokens);
        f[5] = 0; // these clients define the total as the sum of its parts
        let (name, provider) = (text(&m[2]), text(&m[7]));
        Some((ts.unwrap_or(0.0), if provider.is_empty() || name.is_empty() { name } else { format!("{provider}/{name}") }, f))
    }).collect())
}
fn to_call((ts, model, [input, output, reasoning, read, write, total]): Entry) -> Call { Call { ts, model, input, output: output + reasoning, read, write, total, ..Default::default() } }
/// The model rows of one WorkBuddy trace; some versions only keep model names and put the numbers at the root.
fn trace_models(trace: &Value) -> Vec<(String, [i64; 6])> {
    let info = &trace["modelInfo"];
    let root = [number(info, &["totalInputTokens", "inputTokens", "input_tokens"]), number(info, &["totalOutputTokens", "outputTokens", "output_tokens"]), 0,
        number(info, &["totalCachedTokens", "cachedTokens", "cacheRead", "cacheReadTokens"]), 0, number(trace, &["totalTokens", "total_tokens"])];
    let row = |name: &Value, u: &Value| (text(name), fields(u));
    let mut rows = match &info["models"] {
        Value::Array(a) => a.iter().filter_map(|m| match m {
            Value::Object(_) => Some(row(either(&[&m["model"], &m["modelName"], &m["name"]]), either(&[&m["usage"], &m["tokens"], m]))),
            Value::String(s) => Some((s.clone(), [0; 6])),
            _ => None,
        }).collect(),
        m @ Value::Object(o) if ["model", "modelName", "name", "inputTokens", "totalInputTokens", "totalTokens", "usage", "tokens"].iter().any(|k| o.contains_key(*k)) =>
            vec![row(either(&[&m["model"], &m["modelName"]]), either(&[&m["usage"], &m["tokens"], m]))],
        Value::Object(o) => o.iter().map(|(name, u)| (name.clone(), fields(u))).collect(),
        _ => Vec::new(),
    };
    if rows.is_empty() { rows.push(row(either(&[&info["model"], &info["modelName"], &trace["model"]]), info)); }
    if rows.iter().all(|r| r.1 == [0; 6]) {
        if rows.len() > 1 { rows = vec![("(multiple models)".into(), root)]; } else { rows[0].1 = root; }
    } else if let [(_, f)] = &mut rows[..] { if f[5] == 0 { f[5] = or(root[5], f[..5].iter().sum()); } }
    rows
}

fn trace_time(t: &Value) -> Option<f64> { first_epoch(&[&t["timestamp"], &t["createdAt"], &t["created_at"], &t["startTime"], &t["time"]]) }

impl Sources {
    pub fn new(user: &Path, data: &Path) -> Self { Self { home: user.into(), data: data.into(), claude: Cache::default(), codex: Cache::default(), dsh: Cache::default(), antigravity: Antigravity::new(user, data), agents: Agents::new(user, Some(data)) } }
    fn roaming(&self, parts: &str) -> Option<PathBuf> { env::var_os("APPDATA").filter(|v| !v.is_empty()).map(|v| parts.split('/').fold(PathBuf::from(v), |p, x| p.join(x))) }

    pub fn all(&self, window: Window) -> Vec<Value> {
        // The clients share nothing, so the slowest one decides how long a request takes.
        let claude = std::sync::OnceLock::new();
        let rows = || claude.get_or_init(|| self.claude_rows(window));
        let read = |id: &str| match id {
            "claude" => Ok(claude_source("claude", rows(), "本机 ~/.claude/projects 逐条记账，已按消息 id 去重；entrypoint 区分 CLI 与桌面端，二者合并在本来源；cc-haha 会话另立来源。")),
            "cc_haha" => Ok(claude_source("cc_haha", rows(), "cc-haha 桌面启动器会话（~/.claude/projects 中 version=999.0.0-local），与 Claude 来源同源拆分，不含重复记账。")),
            "dsh" => Ok(self.dsh(window)), "hermes" => self.hermes(window), "codex" => Ok(self.codex(window)), "zcode" => self.zcode(window), "pi" => Ok(self.pi(window)),
            "opencode" => self.opencode(window),
            "xiaomi_mimo" => self.mimo(window), "workbuddy" => Ok(self.workbuddy(window)), _ => Ok(self.antigravity(window)),
        }.unwrap_or_else(|_: Box<dyn std::error::Error>| missing(id, "读取失败；其他来源仍可统计"));
        thread::scope(|s| {
            let more = s.spawn(|| self.further(window));
            let jobs: Vec<_> = NAMES.iter().map(|(id, _)| (*id, s.spawn(|| read(id)))).collect();
            jobs.into_iter().map(|(id, job)| job.join().unwrap_or_else(|_| missing(id, "读取失败；其他来源仍可统计"))).chain(more.join().unwrap_or_default()).collect()
        })
    }
    /// Calls inside the window. One message can be copied into several session files; the first path wins.
    fn claude_rows(&self, window: Window) -> Vec<(bool, String, Call)> { let mut rows = self.claude_files(window.since); rows.retain(|r| window.holds(Some(r.2.ts))); rows }
    fn claude_files(&self, since: Option<f64>) -> Vec<(bool, String, Call)> {
        let mut files = Vec::new();
        for home in homes::claude(&self.home).into_iter().chain(homes::cowork(&self.home)) { walk(&home.join("projects"), true, &|n| n.ends_with(".jsonl"), &mut files); }
        files.sort_by_cached_key(|f| f.0.to_string_lossy().into_owned());
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for (_, _, rows) in refresh(&self.claude, &files, since.map(f64::floor), parse_claude) {
            for r in rows.iter() {
                if !seen.insert(r.key.clone()) { continue; }
                let c = &r.call;
                out.push((r.haha, r.entrypoint.clone(), c.clone()));
            }
        }
        out
    }
    fn dsh_files(&self, since: Option<f64>) -> Vec<Arc<Vec<Call>>> {
        let mut files = Vec::new();
        for workspace in folders(&homes::dsh(&self.home).join("sessions"), "") { for session in folders(&workspace, "") {
            files.extend(fs::read_dir(session).into_iter().flatten().flatten().filter(|e| { let n = e.file_name().to_string_lossy().to_lowercase(); n.starts_with("session") && n.ends_with(".jsonl.zstd") })
                .filter_map(|e| Some((e.path(), fs::metadata(e.path()).ok()?))));
        } }
        refresh(&self.dsh, &files, since, parse_dsh).into_iter().filter(|f| since.is_none_or(|t| f.1 as f64 >= t)).map(|f| f.2).collect()
    }
    fn dsh(&self, window: Window) -> Value {
        let mut models = Models::new();
        for rows in self.dsh_files(window.since) { for c in rows.iter().filter(|c| window.holds(Some(c.ts))) { push(&mut models, &c.model, usage(1, c.input, c.output, c.read, c.write, 0)); } }
        result("dsh", models, true, "", "本机 ~/.dsh/sessions 逐条 assistant/message usage；input 为纯 input（缓存读单列），模型名取会话内 request/context 或 model/selection。")
    }
    fn hermes(&self, window: Window) -> Res<Value> {
        let (mut models, mut found) = (Models::new(), false);
        for (_, path) in profiles(&homes::hermes(&self.home)) {
            if !path.exists() { continue; }
            found = true;
            let db = read_only(&path)?;
            let (mut detailed, mut activity) = (false, "COALESCE(ended_at, started_at, 0)");
            each(&db, "SELECT name FROM sqlite_master WHERE type='table'", &[0i64; 0], |r| detailed |= r.get::<_, String>(0).is_ok_and(|n| n == "session_model_usage"))?;
            each(&db, "PRAGMA table_info(sessions)", &[0i64; 0], |r| if r.get::<_, String>(1).is_ok_and(|n| n == "last_activity_at") {
                activity = "MAX(COALESCE(last_activity_at, 0), COALESCE(ended_at, 0), COALESCE(started_at, 0))";
            })?;
            let (conditions, args) = window.sql(activity);
            let scope = filter(&conditions);
            const SUMS: &str = "SUM(COALESCE(input_tokens,0)), SUM(COALESCE(output_tokens,0)), SUM(COALESCE(cache_read_tokens,0)), SUM(COALESCE(cache_write_tokens,0))";
            let sql = if detailed {
                let within = if scope.is_empty() { String::new() } else { format!("WHERE session_id IN (SELECT id FROM sessions {scope})") };
                format!("SELECT model, COUNT(DISTINCT session_id), {SUMS}, SUM(COALESCE(api_call_count,0)), SUM(COALESCE(reasoning_tokens,0)) FROM session_model_usage {within} GROUP BY model")
            } else { format!("SELECT model, COUNT(*), {SUMS}, 0, 0 FROM sessions {scope} GROUP BY model") };
            each(&db, &sql, &args, |r| {
                let mut u = usage(int(r, 6), int(r, 2), int(r, 3), int(r, 4), int(r, 5), 0);
                (u[1], u[4]) = (int(r, 1), int(r, 7));
                u[9] += u[4];
                push(&mut models, &cell(r, 0).map(|v| text(&v)).unwrap_or_default(), u);
            })?;
        }
        Ok(if found { result("hermes", models, true, "", "Hermes session 的 reasoning 属于 output 子集，不另行重复累加。") } else { missing("hermes", "未发现本机数据") })
    }
    /// File time and contents of rollouts with an event in the window (without events: with a file time in the window).
    pub fn rollouts(&self, window: Window) -> Vec<(i64, Arc<Codex>)> {
        self.codex_list(&self.codex_files(), window)
    }
    pub(crate) fn codex_files(&self) -> Vec<(PathBuf, Metadata)> {
        let (mut plain, mut packed) = (Vec::new(), Vec::new());
        let homes = homes::codex(&self.home);
        let mut days: Vec<_> = homes.iter().map(|h| h.join("sessions")).collect();
        for _ in 0..3 { days = days.iter().flat_map(|d| folders(d, "")).collect(); }
        for dir in days.into_iter().chain(homes.iter().map(|h| h.join("archived_sessions"))) {
            for e in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = e.file_name().to_string_lossy().to_lowercase();
                let list = if !name.starts_with("rollout-") { continue } else if name.ends_with(".jsonl") { &mut plain } else if name.ends_with(".jsonl.zst") { &mut packed } else { continue };
                if let Ok(m) = fs::metadata(e.path()) { list.push((e.path(), m)); }
            }
        }
        let stem = |p: &Path| p.to_string_lossy().to_lowercase().trim_end_matches(".zst").to_owned();
        let known: HashSet<_> = plain.iter().map(|f| stem(&f.0)).collect();
        plain.extend(packed.into_iter().filter(|f| !known.contains(&stem(&f.0))));
        // A home copied for another account carries the same sessions; file names hold the session id.
        if homes.len() > 1 { let mut seen = HashSet::new(); plain.retain(|f| seen.insert(f.0.file_name().map(|n| stem(Path::new(n))))); }
        plain
    }
    fn codex_list(&self, files: &[(PathBuf, Metadata)], window: Window) -> Vec<(i64, Arc<Codex>)> {
        // Long sessions can keep an old file time on Windows, hence the two extra days.
        refresh(&self.codex, files, window.since.map(|t| t - 172800.0), parse_codex).into_iter()
            .filter(|(_, modified, c)| if c.events.is_empty() { window.holds(Some(*modified as f64)) } else { c.events.iter().any(|e| window.holds(Some(e.ts))) }).map(|r| (r.1, r.2)).collect()
    }
    fn codex(&self, window: Window) -> Value {
        let mut grouped = Vec::<(Value, [i64; 5])>::new(); // requests, input, cached, write, output
        let mut files = 0;
        for (_, c) in self.rollouts(window) {
            let Some([_, sums @ ..]) = c.total else { continue };
            files += 1;
            let mut parts = Vec::<(Value, [i64; 2])>::new();
            for e in &c.events {
                let name = model_name(&e.model);
                let (weight, inside) = (e.input + e.output + e.read + e.write, window.holds(Some(e.ts)));
                add(&mut parts, if name.is_empty() { e.model.as_str().into() } else { name.into() }, if inside { [inside as i64, weight] } else { [0, 0] });
            }
            let whole: i64 = c.events.iter().map(|e| e.input + e.output + e.read + e.write).sum();
            if whole > 0 {
                for (name, [n, weight]) in parts {
                    let [a, b, w, o] = sums.map(|s| ((s as i128 * weight as i128) as f64 / whole as f64).round_ties_even() as i64);
                    add(&mut grouped, name, [n, a, b, w, o]);
                }
            } else { for (name, row) in &c.fallback { let short = model_name(name); add(&mut grouped, if short.is_empty() { name.as_str().into() } else { short.into() }, *row); } }
        }
        if files == 0 { return missing("codex", "未找到 Codex 会话 rollout 文件"); }
        let mut models = Models::new();
        for (name, [n, input, cached, write, output]) in grouped { push(&mut models, &text(&name), inclusive(n, input, output, cached, write, None)); }
        result("codex", models, true, "", "rollout 按逐响应事件时间戳把文件累计分摊进时间窗，长寿会话仅窗口内增量计入当前窗口；input 已含缓存时不重复累加，少量 cache_read > input 的上游按分离缓存计。")
    }
    fn zcode(&self, window: Window) -> Res<Value> {
        const NOTE: &str = "ZCode 的 input 已含 cache_read；总量使用其权威 computed_total_tokens。";
        let mut rows = Vec::<(Value, [i64; 6])>::new(); // requests, input, output, read, write, total
        let cli = homes::zcode(&self.home);
        let path = cli.join("db").join("db.sqlite");
        let from_db = path.exists();
        if from_db {
            let db = read_only(&path)?;
            let (mut conditions, mut args) = (Vec::new(), Vec::new());
            for (t, op) in [(window.since, ">="), (window.until, "<=")] { if let Some(t) = t { conditions.push(format!("started_at {op} ?")); args.push((t * 1000.0) as i64); } }
            let scope = filter(&conditions);
            each(&db, &format!("SELECT COUNT(*) FROM model_usage {scope}"), &args, |_| {})?;
            let _ = each(&db, &format!("SELECT model_id, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens), 0, SUM(computed_total_tokens) FROM model_usage {scope} GROUP BY model_id"), &args, |r| {
                let name = cell(r, 0).map(|v| text(&v)).unwrap_or_default();
                add(&mut rows, model_name(if name.is_empty() { "(unknown)" } else { &name }).into(), std::array::from_fn(|i| int(r, i + 1)));
            });
        } else {
            let root = cli.join("agents");
            if !root.is_dir() { return Ok(missing("zcode", "ZCode 数据目录不存在")); }
            let mut turns = HashMap::new();
            for file in folders(&root, "sess_").iter().flat_map(|s| folders(s, "agent_")).map(|a| a.join("transcript.jsonl")) {
                let _ = lines(&file, |line| {
                    if !contains(&line.to_ascii_lowercase(), "token") { return; }
                    let Ok(d) = serde_json::from_slice::<Value>(line) else { return };
                    if !d.is_object() || !window.holds(first_epoch(&[&d["timestamp"], &d["createdAt"], &d["created_at"]])) { return; }
                    let (turn, p) = (d["turnId"].to_string(), &d["payload"]);
                    match d["type"].as_str() {
                        Some("model_request" | "model_network_status") => {
                            let name = match &p["model"] { Value::String(s) => s.rsplit('/').next().unwrap_or("").to_owned(), m => py::either(&[&m["modelId"], &m["model"]]) };
                            if !name.is_empty() && truthy(&d["turnId"]) { turns.insert(turn, name); }
                        }
                        Some("model_complete") if truthy(&p["usage"]) => {
                            let u = ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"].map(|k| py::int(&p["usage"][k]));
                            let name = model_name(turns.get(&turn).map_or("(unknown)", |n| n));
                            add(&mut rows, name.into(), [1, u[0], u[1], u[2], u[3], u.iter().sum()]);
                        }
                        _ => {}
                    }
                });
            }
        }
        let mut models = Models::new();
        for (name, [n, input, output, read, write, total]) in rows { push(&mut models, &text(&name), inclusive(n, input, output, read, write, Some(total))); }
        let extra = if from_db { "" } else { " 当前使用 transcript 兜底，有限时间窗只统计带时间戳的记录。" };
        Ok(result("zcode", models, true, "", &format!("{NOTE}{extra}")))
    }
    fn pi_files(&self) -> Option<Vec<(PathBuf, Metadata)>> {
        let mut roots = homes::pi(&self.home);
        roots.retain(|d| d.is_dir());
        if roots.is_empty() { return None; }
        let mut files = Vec::new();
        for d in &roots { walk(d, false, &|n| n.ends_with(".jsonl"), &mut files); }
        let mut seen = HashSet::new();
        files.retain(|f| seen.insert(f.0.clone()));
        Some(files)
    }
    /// Hands every usage entry in the window to `put` and returns how many files could be opened and how many files or lines were unreadable.
    fn pi_entries(files: &[(PathBuf, Metadata)], window: Window, mut put: impl FnMut(Entry, f64)) -> (usize, usize) {
        let (mut opened, mut errors) = (0, 0);
        for (path, meta) in files {
            if window.since.is_some_and(|t| mtime(meta) < t) { opened += 1; continue; }
            let mut bad = 0;
            let read = lines(path, |line| {
                if line.trim_ascii().is_empty() { return; }
                let Ok(e) = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)) else { bad += 1; return };
                let m = &e["message"];
                let u = match e["type"].as_str() {
                    Some("message") if m["role"] == "assistant" => either(&[&m["usage"], &e["usage"]]),
                    Some("usage" | "compaction" | "branch_summary") => either(&[&e["usage"], &e["tokens"], &m["usage"]]),
                    _ => return,
                };
                let ts = first_epoch(&[&m["timestamp"], &e["timestamp"], &m["time"], &e["time"]]);
                if !u.is_object() || !window.holds(ts) { return; }
                let cost = u["cost"].get("total").unwrap_or(&u["cost_usd"]).as_f64().unwrap_or(0.0);
                put((ts.unwrap_or(0.0), text(either(&[&m["model"], &m["modelID"], &e["model"], &e["modelID"]])), fields(u)), cost);
            });
            if read.is_ok() { opened += 1; } else { errors += 1; }
            errors += bad;
        }
        (opened, errors)
    }
    fn pi(&self, window: Window) -> Value {
        let Some(files) = self.pi_files() else { return missing("pi", "未发现 Pi / OMP session 目录") };
        let mut models = Models::new();
        let (opened, errors) = Self::pi_entries(&files, window, |e, _| push(&mut models, &e.1, from_fields(e.2)));
        if !files.is_empty() && opened == 0 { return missing("pi", "Pi / OMP session 文件无法读取"); }
        let (reason, usable) = (if errors > 0 { format!("有 {errors} 条记录无法读取") } else { String::new() }, errors == 0 || !models.is_empty());
        result("pi", models, usable, &reason, "读取 Pi 及 OMP 本机会话（~/.pi 与 ~/.omp）assistant usage、compaction 等用量字段；有限时间窗按消息时间过滤。")
    }
    fn opencode_paths(&self) -> impl Iterator<Item = PathBuf> {
        homes::data(&self.home, "opencode", "opencode.db").into_iter().filter(|p| p.is_file())
    }
    fn mimo_paths(&self) -> impl Iterator<Item = PathBuf> {
        homes::data(&self.home, "mimocode", "mimocode.db").into_iter().chain([self.roaming("Xiaomi MiMo/mimocode/mimocode.db"), self.roaming("Xiaomi MiMo/mimocode.db")].into_iter().flatten()).filter(|p| p.is_file())
    }
    /// Messages of the current database, desktop sessions rescued from an old log, and requests through a local router.
    /// Besides the entry: cache creation, and the name the live views show when the model is unknown.
    fn opencode_entries(&self, window: Window) -> Res<Vec<Routed>> {
        let mut out = Vec::new();
        if let Some(p) = self.opencode_paths().next() { out.extend(message_entries(&p, window)?.into_iter().map(|e| (e, 0, ""))); }
        let saved = fs::read(self.data.join("opencode_wal_salvage.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
        for r in saved["rows"].as_array().into_iter().flatten().filter(|r| window.holds(r["ts"].as_f64())) {
            let n = |k: &str| py::int(&r[k]);
            out.push(((r["ts"].as_f64().unwrap_or(0.0), text(&r["model"]), [n("input"), n("output"), n("reasoning"), n("cache_read"), n("cache_write"), 0]), 0, "opencode"));
        }
        Ok(out)
    }
    fn opencode(&self, window: Window) -> Res<Value> {
        let mut models = Models::new();
        for ((_, name, f), created, _) in self.opencode_entries(window)? {
            let mut u = usage(1, f[0], f[1], f[3], f[4], created);
            (u[4], u[9]) = (f[2], u[9] + f[2]);
            push(&mut models, &name, u);
        }
        if models.is_empty() && self.opencode_paths().next().is_none() { return Ok(missing("opencode", "未发现 OpenCode 本机数据库")); }
        Ok(result("opencode", models, true, "", "assistant message 总量按 input + output + reasoning + cache read/write 汇总；含 WAL 残页抢救的桌面端会话（2026-11-29 一次性固化）；有限时间窗按消息时间过滤。"))
    }
    fn mimo(&self, window: Window) -> Res<Value> {
        let Some(path) = self.mimo_paths().next() else { return Ok(missing("xiaomi_mimo", "未发现 Xiaomi MiMo 桌面端 mimocode.db")) };
        let mut models = Models::new();
        for (_, name, f) in message_entries(&path, window)? { push(&mut models, &name, from_fields(f)); }
        Ok(result("xiaomi_mimo", models, true, "", "直接读取 Xiaomi MiMo 桌面端共享的 MiMo-Code 数据库，按官方 stats.ts 口径求和。有限时间窗按消息时间过滤。"))
    }

    // Single calls for the time based views, from `since` on. Clients whose files are cached return whole files
    // changed since then, so callers filter by time themselves.
    /// The first value is the name used in the page.
    pub fn claude_calls(&self, since: f64) -> Vec<(&'static str, Call)> {
        let mut out: Vec<_> = self.claude_files(Some(since)).into_iter().map(|(haha, entry, c)| (if haha { "cc_haha" } else if entry == "claude-desktop" { "claude-desktop" } else { "claude" }, c)).collect();
        out.sort_by(|a, b| a.1.ts.total_cmp(&b.1.ts));
        out
    }
    pub fn dsh_calls(&self, since: f64) -> Vec<Call> { self.dsh_files(Some(since)).iter().flat_map(|f| f.iter().cloned()).collect() }
    pub fn codex_calls(&self, since: f64) -> Vec<Call> { self.rollouts(Window { since: Some(since), until: None }).iter().flat_map(|f| f.1.events.iter().cloned()).collect() }
    pub fn pi_calls(&self, since: f64) -> Vec<Call> {
        let mut out = Vec::new();
        Self::pi_entries(&self.pi_files().unwrap_or_default(), Window { since: Some(since), until: None }, |mut e, cost| { if e.1.is_empty() { e.1 = "pi".into(); } out.push(Call { cost, ..to_call(e) }); });
        out
    }
    /// Calls in session files of the Pi family, whichever agent wrote them.
    pub(crate) fn pi_calls_of(files: &[(PathBuf, Metadata)]) -> Vec<Call> {
        let mut out = Vec::new();
        Self::pi_entries(files, Window { since: None, until: None }, |e, cost| out.push(Call { cost, ..to_call(e) }));
        out
    }
    pub fn opencode_calls(&self, since: f64) -> Vec<Call> {
        self.opencode_entries(Window { since: Some(since), until: None }).unwrap_or_default().into_iter().map(|(mut e, created, unknown)| { if e.1.is_empty() { e.1 = unknown.into(); } let mut c = to_call(e); c.write += created; c }).collect()
    }
    pub fn mimo_calls(&self, since: f64) -> Vec<Call> {
        self.mimo_paths().next().and_then(|p| message_entries(&p, Window { since: Some(since), until: None }).ok()).unwrap_or_default().into_iter().map(to_call).collect()
    }
    /// One entry per trace and model, without a model name.
    pub fn workbuddy_calls(&self, since: f64) -> Vec<Call> {
        let mut files = Vec::new();
        for home in homes::workbuddy(&self.home) { walk(&home.join("traces"), false, &|n| n.starts_with("trace_") && n.ends_with(".json"), &mut files); }
        files.iter().filter(|f| mtime(&f.1) >= since).filter_map(|f| serde_json::from_str::<Value>(&String::from_utf8_lossy(&fs::read(&f.0).ok()?)).ok())
            .filter_map(|t| Some((trace_time(&t).filter(|ts| *ts >= since)?, trace_models(&t)))).flat_map(|(ts, rows)| rows.into_iter().map(move |(_, f)| to_call((ts, String::new(), f)))).collect()
    }
    pub fn antigravity_calls(&self, since: f64) -> Vec<Call> { self.antigravity.calls(since) }
    pub fn antigravity_days(&self, first: &str) -> Vec<(String, [i64; 4])> { self.antigravity.days(first) }
    /// When the files of clients without a cheap newest entry were last written.
    pub fn last_writes(&self) -> Vec<(&'static str, f64)> {
        let newest = |files: &mut dyn Iterator<Item = PathBuf>| files.filter_map(|p| fs::metadata(p).ok()).map(|m| mtime(&m)).fold(0.0, f64::max);
        vec![("codex", newest(&mut self.codex_files().into_iter().map(|f| f.0))), ("pi", newest(&mut self.pi_files().unwrap_or_default().into_iter().map(|f| f.0))),
            ("opencode", newest(&mut self.opencode_paths())), ("xiaomi_mimo", newest(&mut self.mimo_paths()))]
    }
    fn workbuddy(&self, window: Window) -> Value {
        let roots: Vec<_> = homes::workbuddy(&self.home).into_iter().map(|h| h.join("traces")).filter(|d| d.is_dir()).collect();
        if roots.is_empty() { return missing("workbuddy", "未发现 WorkBuddy traces 目录"); }
        let mut files = Vec::new();
        for root in &roots { walk(root, false, &|n| n.starts_with("trace_") && n.ends_with(".json"), &mut files); }
        let (mut models, mut errors) = (Models::new(), 0);
        for (path, _) in &files {
            let Some(t) = fs::read(path).ok().and_then(|b| serde_json::from_str::<Value>(&String::from_utf8_lossy(&b)).ok()) else { errors += 1; continue };
            if !t.is_object() || !window.holds(trace_time(&t)) { continue; }
            for (name, f) in trace_models(&t) { push(&mut models, &name, from_fields(f)); }
        }
        if !files.is_empty() && errors == files.len() { return missing("workbuddy", "WorkBuddy trace 文件无法读取"); }
        let (reason, usable) = (if errors > 0 { format!("有 {errors} 个 trace 文件无法读取") } else { String::new() }, errors == 0 || !models.is_empty());
        result("workbuddy", models, usable, &reason, "用量来自 ~/.workbuddy/traces/**/trace_*.json；session_usage.used 是上下文状态，不作为累计用量。有限时间窗按 trace 时间过滤，无时间戳文件只计入全部历史。")
    }
    fn antigravity(&self, window: Window) -> Value {
        let Some(rows) = self.antigravity.models(window) else { return missing("antigravity", "未找到 Antigravity 会话数据") };
        let mut models = Models::new();
        for (name, [n, input, output, read]) in rows { push(&mut models, &name, usage(n, input, output, read, 0, 0)); }
        result("antigravity", models, true, "", "Antigravity 本地 LS RPC + 会话持久化缓存记账；有限时间窗按会话活动时间过滤。")
    }
}
/// OpenAI style clients: input already contains cache reads, except for a few upstreams that report more cache than input.
fn inclusive(n: i64, input: i64, output: i64, read: i64, write: i64, total: Option<i64>) -> Usage {
    let side = if read > input { input + read } else { input };
    [n, 0, input, output, 0, read, write, 0, side, total.unwrap_or(side + output)]
}
fn claude_source(id: &str, rows: &[(bool, String, Call)], note: &str) -> Value {
    let mut models = Models::new();
    for (_, _, c) in rows.iter().filter(|r| r.0 == (id == "cc_haha")) { push(&mut models, &c.model, usage(1, c.input, c.output, c.read, 0, c.write)); }
    result(id, models, true, "", note)
}
