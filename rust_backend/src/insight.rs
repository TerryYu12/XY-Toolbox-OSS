//! What the sessions of the local agents come to: `/api/stats/insight`. Sessions, projects, tools, skills, reasoning effort,
//! hours of the day and streaks. The way it is counted follows yetone/magpie `internal/sessions` (MIT).
//!
//! Session files are large, so each is read once and then only from where it ended; what was found is kept in
//! `insight_cache.json` per file and local day. A request never waits: it gets what is known and starts a newer look.
use crate::{homes, http::Query, monitor::read_only, py, sources::{contains, epoch, walk, Call, Sources}, stats::{each, int, local, model_name, profiles, real, Window}};
use rusqlite::Row;
use serde_json::{json, Map, Value};
use std::{collections::{BTreeMap, BTreeSet, HashMap, HashSet}, fs, io::{BufRead, BufReader, Seek, SeekFrom}, path::{Path, PathBuf}, sync::{Arc, Mutex}, time::{Duration, Instant}};

const RESCAN: Duration = Duration::from_secs(120);
/// A longer pause between two lines is not work.
const IDLE: f64 = 300.0;
const VERSION: i64 = 1;
/// calls, input, output, cache read, cache write, reasoning (part of output)
type Tokens = [i64; 6];

#[derive(Clone, Default, PartialEq, Debug)]
struct Day { models: BTreeMap<String, Tokens>, prompts: i64, active: i64, hours: BTreeMap<i64, i64>, tools: BTreeMap<String, i64>, skills: BTreeMap<String, i64>, effort: BTreeMap<String, [i64; 2]>, peak: i64 }
/// One session file, or one session of a database. `end` and what follows is where reading goes on.
#[derive(Clone, Default, PartialEq, Debug)]
struct Part { agent: String, session: String, parent: String, title: String, cwd: String, last: f64, days: BTreeMap<String, Day>, end: u64, size: u64, time: i64, message: String, model: String, effort: String, sum: [i64; 4], said: f64 }

fn side(t: &Tokens) -> i64 { t[1] + t[2] + t[3] + t[4] }
impl Day {
    fn spend(&mut self, hour: i64, model: &str, effort: &str, t: Tokens) {
        let m = self.models.entry(model.into()).or_default();
        for i in 0..6 { m[i] += t[i]; }
        *self.hours.entry(hour).or_default() += side(&t);
        self.peak = self.peak.max(t[1] + t[3] + t[4]);
        if !effort.is_empty() { let e = self.effort.entry(format!("{model}\t{effort}")).or_default(); e[0] += t[0]; e[1] += t[2]; }
    }
}
fn when(ts: f64) -> (String, i64) { let s = local(ts, "%Y-%m-%d %H"); (s[..s.len().min(10)].into(), s.get(11..).and_then(|h| h.parse().ok()).unwrap_or(0)) }
fn text(v: &Value) -> String { v.as_str().unwrap_or("").to_owned() }
fn bump(map: &mut BTreeMap<String, i64>, key: &str, n: i64) { if !key.is_empty() && n != 0 { *map.entry(key.into()).or_default() += n; } }
/// A session's first words as its name. Text the client put in (tags, notes for the model) is not one.
fn opening(s: &str) -> String { let line = s.trim().lines().next().unwrap_or("").trim(); if line.starts_with(['<', '#', '[', '{']) { String::new() } else { py::head(line, 60).into() } }

impl Part {
    fn day(&mut self, ts: f64) -> (&mut Day, i64) { let (d, h) = when(ts); (self.days.entry(d).or_default(), h) }
    /// Time at work: the pauses between lines, as long as they are short.
    fn tick(&mut self, ts: f64) {
        let gap = ts - self.said;
        if self.said > 0.0 && gap > 0.0 && gap < IDLE { self.day(ts).0.active += gap.round() as i64; }
        self.said = self.said.max(ts);
        self.last = self.last.max(ts);
    }

    fn claude(&mut self, line: &[u8], sub: bool) {
        // Copies of requests and other records are most of the file; their kind stands first.
        if let Some(rest) = line.strip_prefix(b"{\"type\":\"") {
            if rest.starts_with(b"custom-title\"") || rest.starts_with(b"ai-title\"") {
                let v: Value = serde_json::from_slice(line).unwrap_or_default();
                let t = py::either(&[&v["customTitle"], &v["aiTitle"]]);
                if !t.is_empty() && !sub { self.title = t; }
                return;
            }
            if !rest.starts_with(b"assistant\"") && !rest.starts_with(b"user\"") { return; }
        }
        let Ok(d) = serde_json::from_slice::<Value>(line) else { return };
        let kind = d["type"].as_str().unwrap_or("");
        if !matches!(kind, "assistant" | "user") { return; }
        let id = text(&d["sessionId"]);
        if self.session.is_empty() { self.session = id.clone(); }
        // A resumed session begins with a copy of the one before.
        if !id.is_empty() && id != self.session { return; }
        let Some(ts) = epoch(&d["timestamp"]) else { return };
        if self.cwd.is_empty() { self.cwd = text(&d["cwd"]); }
        self.agent = if d["version"] == "999.0.0-local" { "cc_haha" } else { "claude" }.into();
        let side_chain = sub || d["isSidechain"] == true;
        if side_chain { self.last = self.last.max(ts); } else { self.tick(ts); }
        let (message, blocks) = (&d["message"], d["message"]["content"].as_array());
        if kind == "user" {
            let first = blocks.and_then(|b| b.first());
            let said = message["content"].as_str().or_else(|| first.and_then(|b| b["text"].as_str())).unwrap_or("");
            let typed = d["isMeta"] != true && !side_chain && !first.is_some_and(|b| b["type"] == "tool_result") && !said.trim_start().starts_with('<') && (!said.is_empty() || first.is_some());
            if typed { self.day(ts).0.prompts += 1; if self.title.is_empty() { self.title = opening(said); } }
            return;
        }
        for b in blocks.into_iter().flatten().filter(|b| b["type"] == "tool_use") {
            let name = text(&b["name"]);
            let day = self.day(ts).0;
            if name == "Skill" { bump(&mut day.skills, b["input"]["skill"].as_str().unwrap_or(""), 1); }
            bump(&mut day.tools, &name, 1);
        }
        let (u, id) = (&message["usage"], text(&message["id"]));
        let t = [1, py::int(&u["input_tokens"]), py::int(&u["output_tokens"]), py::int(&u["cache_read_input_tokens"]), py::int(&u["cache_creation_input_tokens"]), py::int(&u["output_tokens_details"]["thinking_tokens"])];
        // One answer is written as several lines, each with the whole usage.
        if side(&t) == 0 || (!id.is_empty() && id == self.message) { return; }
        self.message = id;
        let (model, effort) = (text(&message["model"]), text(&d["effort"]));
        let (day, hour) = self.day(ts);
        day.spend(hour, &model, &effort, t);
    }

    fn codex(&mut self, line: &[u8]) {
        let head = &line[..line.len().min(260)];
        let ts = head.windows(13).position(|w| w == b"\"timestamp\":\"").and_then(|i| std::str::from_utf8(&line[i + 13..]).ok().or_else(|| std::str::from_utf8(head.get(i + 13..i + 37)?).ok())).and_then(|s| s.split('"').next()).and_then(|s| epoch(&json!(s)));
        if let Some(ts) = ts { self.tick(ts); }
        let has = |w: &str| contains(head, w);
        let call = has("_call\"");
        if !(call || has("\"session_meta\"") || has("\"turn_context\"") || has("\"token_count\"") || has("\"task_started\"") || (self.title.is_empty() && has("\"role\":\"user\""))) { return; }
        let Ok(d) = serde_json::from_slice::<Value>(line) else { return };
        let (p, Some(ts)) = (&d["payload"], ts) else { return };
        match (d["type"].as_str().unwrap_or(""), p["type"].as_str().unwrap_or("")) {
            // A fork repeats the head of the session it came from.
            ("session_meta", _) if self.session.is_empty() => {
                (self.session, self.cwd) = (text(&p["id"]), text(&p["cwd"]));
                self.parent = py::either(&[&p["parent_thread_id"], &p["source"]["subagent"]["thread_spawn"]["parent_thread_id"]]);
            }
            ("turn_context", _) => {
                if p["model"].is_string() { self.model = text(&p["model"]); }
                self.effort = text(&p["effort"]);
                if self.cwd.is_empty() { self.cwd = text(&p["cwd"]); }
            }
            (_, "task_started") if self.parent.is_empty() => self.day(ts).0.prompts += 1,
            (_, "message") => if let Some(s) = p["content"][0]["text"].as_str() { self.title = opening(s); },
            (_, "token_count") => {
                const KEYS: [&str; 4] = ["input_tokens", "cached_input_tokens", "cache_write_input_tokens", "output_tokens"];
                let info = &p["info"];
                let sum = KEYS.map(|k| py::int(&info["total_token_usage"][k]));
                if sum == self.sum { return; }
                self.sum = sum;
                let u = &info["last_token_usage"];
                let [input, read, write, output] = KEYS.map(|k| py::int(&u[k]));
                let t = [1, if read > input { input } else { input - read }, output, read, write, py::int(&u["reasoning_output_tokens"])];
                let (model, effort) = (if self.model.is_empty() { "未识别模型".into() } else { self.model.clone() }, self.effort.clone());
                let (day, hour) = self.day(ts);
                day.spend(hour, &model, &effort, t);
            }
            (_, kind) if call => {
                let name = if p["name"].is_string() { text(&p["name"]) } else { kind.trim_end_matches("_call").into() };
                let name = match p["namespace"].as_str() { Some(n) if n.starts_with("mcp__") => format!("{}__{name}", n.trim_end_matches('_')), _ => name };
                let day = self.day(ts).0;
                if name != "apply_patch" { for s in skills_read(&py::either(&[&p["arguments"], &p["input"]])) { bump(&mut day.skills, &s, 1); } }
                bump(&mut day.tools, &name, 1);
            }
            _ => {}
        }
    }

    fn store(&self) -> Value {
        let days: Map<String, Value> = self.days.iter().map(|(d, x)| (d.clone(), json!([x.models, x.prompts, x.active, x.hours.iter().collect::<Vec<_>>(), x.tools, x.skills, x.effort, x.peak]))).collect();
        json!([self.agent, self.session, self.parent, self.title, self.cwd, self.last, days, self.end, self.size, self.time, self.message, self.model, self.effort, self.sum, self.said])
    }
    fn load(v: &Value) -> Option<Self> {
        let numbers = |v: &Value| v.as_array().into_iter().flatten().map(py::int).collect::<Vec<_>>();
        let counts = |v: &Value| v.as_object().into_iter().flatten().map(|(k, n)| (k.clone(), py::int(n))).collect();
        let days = v[6].as_object()?.iter().map(|(d, x)| (d.clone(), Day {
            models: x[0].as_object().into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), numbers(t).try_into().ok()?))).collect(),
            prompts: py::int(&x[1]), active: py::int(&x[2]), hours: x[3].as_array().into_iter().flatten().map(|h| (py::int(&h[0]), py::int(&h[1]))).collect(), tools: counts(&x[4]), skills: counts(&x[5]),
            effort: x[6].as_object().into_iter().flatten().filter_map(|(k, t)| Some((k.clone(), numbers(t).try_into().ok()?))).collect(), peak: py::int(&x[7]),
        })).collect();
        Some(Part { agent: text(&v[0]), session: text(&v[1]), parent: text(&v[2]), title: text(&v[3]), cwd: text(&v[4]), last: v[5].as_f64()?, days, end: v[7].as_u64()?, size: v[8].as_u64()?, time: v[9].as_i64()?,
            message: text(&v[10]), model: text(&v[11]), effort: text(&v[12]), sum: numbers(&v[13]).try_into().ok()?, said: v[14].as_f64()? })
    }
}

/// Names of the skills whose SKILL.md a command reads: the folder it lies in, each once.
fn skills_read(command: &str) -> BTreeSet<String> {
    let parts: Vec<_> = command.split("SKILL.md").collect();
    parts.iter().take(parts.len().saturating_sub(1)).filter_map(|p| {
        let path = p.strip_suffix('/').or_else(|| p.strip_suffix('\\'))?.trim_end_matches('\\');
        let name = path.rsplit(['/', '\\', ' ', '"', '\'']).next()?;
        (!name.is_empty() && !name.contains(['*', '$', '>', '%'])).then(|| name.to_owned())
    }).collect()
}

/// Reads what was added to a file since `old`; a file that was rewritten or shortened is read anew.
fn read(path: &Path, size: u64, time: i64, old: Option<&Part>, codex: bool) -> Part {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    let packed = name.ends_with(".zst");
    let mut part = old.filter(|o| !packed && o.end <= size).cloned().unwrap_or_default();
    let sub = !codex && (name.starts_with("agent-") || path.components().any(|c| c.as_os_str() == "subagents"));
    if codex { part.agent = "codex".into(); }
    (part.size, part.time) = (size, time);
    let Ok(mut file) = fs::File::open(path) else { return part };
    if !codex && !sub && part.session.is_empty() { let stem = name.trim_end_matches(".jsonl"); if stem.len() == 36 { part.session = stem.into(); } }
    if file.seek(SeekFrom::Start(part.end)).is_err() { return part; }
    let mut reader: Box<dyn BufRead> = if packed { match zstd::Decoder::new(file) { Ok(d) => Box::new(BufReader::with_capacity(1 << 18, d)), Err(_) => return part } } else { Box::new(BufReader::with_capacity(1 << 18, file)) };
    let mut line = Vec::new();
    while let Ok(n) = reader.read_until(b'\n', &mut line) {
        // The last line may still be being written: it is read next time.
        if n == 0 || (!packed && line.last() != Some(&b'\n')) { break; }
        part.end += n as u64;
        if codex { part.codex(&line) } else { part.claude(&line, sub) }
        line.clear();
    }
    if sub { part.title.clear(); }
    part
}

/// Kind of a tool, whichever agent named it.
fn category(name: &str) -> &'static str {
    match name {
        "Bash" | "BashOutput" | "KillShell" | "KillBash" | "PowerShell" | "exec" | "exec_command" | "shell" | "shell_command" | "local_shell" | "write_stdin" | "unified_exec" | "bash" | "powershell" | "terminal" | "process" | "wait" => "终端",
        "Edit" | "MultiEdit" | "NotebookEdit" | "apply_patch" | "edit" | "str_replace" | "patch" | "Write" | "write_file" | "create" | "write" => "改文件",
        "Read" | "NotebookRead" | "view_image" | "read_file" | "view" | "read" => "读文件",
        "Glob" | "LS" | "list_dir" | "glob" | "find" | "ls" | "Grep" | "grep" | "grep_files" | "search" | "search_files" => "查找",
        "WebSearch" | "WebFetch" | "web_search" | "web_fetch" | "web_extract" | "webfetch" => "联网",
        "Task" | "Agent" | "TodoWrite" | "TodoRead" | "todo" | "update_plan" | "spawn_agent" | "send_input" | "close_agent" | "Workflow" | "delegate_task" | "TaskCreate" | "TaskUpdate" => "计划与子代理",
        "Skill" | "skill_view" | "skills_list" | "skill" => "技能",
        n if n.starts_with("mcp_") => "MCP",
        _ => "其他",
    }
}

#[derive(Default)]
struct State { loaded: bool, scanning: bool, at: Option<Instant>, done: usize, total: usize, files: HashMap<String, Arc<Part>>, rows: Vec<Part> }
pub struct Insight { user: PathBuf, file: PathBuf, state: Arc<Mutex<State>> }

impl Insight {
    pub fn new(user: &Path, data: &Path) -> Self { Self { user: user.into(), file: data.join("insight_cache.json"), state: Arc::default() } }

    pub fn view(&self, sources: &Arc<Sources>, q: &Query) -> Value {
        let window = Window::from(q);
        let date = |t: Option<i64>, none: &str| t.map_or(none.to_owned(), |t| when(t as f64).0);
        let (from, to) = (date(window.since.map(|t| t as i64), ""), date(window.until.map(|t| t as i64), "9999"));
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.loaded {
            s.loaded = true;
            let v: Value = fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
            if v["version"] == VERSION { s.files = v["files"].as_object().into_iter().flatten().filter_map(|(k, p)| Some((k.clone(), Arc::new(Part::load(p)?)))).collect(); }
        }
        if !s.scanning && s.at.is_none_or(|t| t.elapsed() >= RESCAN) {
            s.scanning = true;
            let (user, file, state, sources) = (self.user.clone(), self.file.clone(), self.state.clone(), sources.clone());
            std::thread::spawn(move || {
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| scan(&user, &file, &state, &sources))).is_err() { eprintln!("[insight] scan ended abnormally"); }
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                (s.scanning, s.at) = (false, Some(Instant::now()));
            });
        }
        let parts: Vec<&Part> = s.files.values().map(|p| &**p).chain(&s.rows).collect();
        let mut out = overview(&parts, &from, &to, &when(py::now()).0);
        out["ready"] = json!(s.at.is_some());
        out["progress"] = json!([s.done, s.total]);
        out["note"] = json!("按本地日期统计。会话、提问、工具来自 Claude、Codex、Hermes、ZCode、OpenCode 的本机记录；其他 Agent 只计 Token。Hermes 的 Token 记在模型首次使用那天；Codex 只计逐次记录，OpenCode 只计会话库，会比模型占比略少。");
        out
    }
}

fn scan(user: &Path, file: &Path, state: &Mutex<State>, sources: &Sources) {
    let lock = || state.lock().unwrap_or_else(|e| e.into_inner());
    let mut found: Vec<(PathBuf, u64, i64, bool)> = Vec::new();
    let mut claude = Vec::new();
    for home in homes::claude(user).into_iter().chain(homes::cowork(user)) { walk(&home.join("projects"), true, &|n| n.ends_with(".jsonl"), &mut claude); }
    // A session moved to another folder leaves its files behind under the same names: the longest one holds all of it.
    claude.sort_by_key(|f| std::cmp::Reverse(f.1.len()));
    let mut names = HashSet::new();
    claude.retain(|f| names.insert(f.0.file_name().map(|n| n.to_owned())));
    for (list, codex) in [(claude, false), (sources.codex_files(), true)] { found.extend(list.into_iter().map(|(p, m)| (p, m.len(), py::mtime(&m) as i64, codex))); }
    let key = |p: &Path| p.to_string_lossy().into_owned();
    let (rows, titles) = (databases(user, sources), codex_titles(user));
    let mut todo: Vec<_> = {
        let mut s = lock();
        let live: HashSet<_> = found.iter().map(|f| key(&f.0)).collect();
        s.files.retain(|k, _| live.contains(k));
        s.rows = rows;
        found.into_iter().filter(|f| s.files.get(&key(&f.0)).is_none_or(|p| (p.size, p.time) != (f.1, f.2))).collect()
    };
    // Newest first, so that the short ranges are right early.
    todo.sort_by_key(|f| std::cmp::Reverse(f.2));
    { let mut s = lock(); (s.done, s.total) = (0, todo.len()); }
    let changed = !todo.is_empty();
    let queue = Mutex::new(todo.iter());
    std::thread::scope(|scope| for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get() / 4).clamp(1, 3) { scope.spawn(|| loop {
        let next = queue.lock().unwrap_or_else(|e| e.into_inner()).next();
        let Some((path, size, time, codex)) = next else { return };
        let old = lock().files.get(&key(path)).cloned();
        let part = read(path, *size, *time, old.as_deref(), *codex);
        let mut s = lock();
        s.files.insert(key(path), Arc::new(part));
        s.done += 1;
    }); });
    let files = { let mut s = lock(); for p in s.files.values_mut().filter(|p| p.agent == "codex") { if let Some(t) = titles.get(&p.session).filter(|t| **t != p.title) { Arc::make_mut(p).title = t.clone(); } } s.files.clone() };
    if changed { let _ = py::replace_file(file, json!({"version": VERSION, "files": files.iter().map(|(k, p)| (k.clone(), p.store())).collect::<Map<_, _>>()}).to_string().as_bytes()); }
}

/// Names the Codex app gave its threads; the last one counts.
fn codex_titles(user: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for home in homes::codex(user) { for l in fs::read_to_string(home.join("session_index.jsonl")).unwrap_or_default().lines() {
        let v: Value = serde_json::from_str(l).unwrap_or_default();
        if let (Some(id), Some(name)) = (v["id"].as_str(), v["thread_name"].as_str().filter(|n| !n.is_empty())) { out.insert(id.to_owned(), name.to_owned()); }
    } }
    out
}

/// Agents that keep their sessions in a database, and those of which only the calls are known.
fn databases(user: &Path, sources: &Sources) -> Vec<Part> {
    let mut out = Vec::new();
    for (_, path) in profiles(&homes::hermes(user)).into_iter().filter(|p| p.1.exists()) { out.extend(hermes(&path).unwrap_or_default()); }
    out.extend(zcode(&homes::zcode(user).join("db").join("db.sqlite")).unwrap_or_default());
    for path in homes::data(user, "opencode", "opencode.db") { out.extend(opencode(&path).unwrap_or_default()); }
    let mut calls: Vec<(&str, Vec<Call>)> = sources.agents.all(0.0);
    calls.extend([("dsh", sources.dsh_calls(0.0)), ("pi", sources.pi_calls(0.0)), ("xiaomi_mimo", sources.mimo_calls(0.0)), ("workbuddy", sources.workbuddy_calls(0.0)), ("antigravity", sources.antigravity_calls(0.0))]);
    for (agent, calls) in calls { out.extend(from_calls(agent, calls)); }
    out
}
fn from_calls(agent: &str, calls: Vec<Call>) -> Vec<Part> {
    let mut parts = BTreeMap::<String, Part>::new();
    for c in calls {
        let p = parts.entry(c.session.clone()).or_insert_with(|| Part { agent: agent.into(), session: c.session.clone(), ..Default::default() });
        p.last = p.last.max(c.ts);
        let (day, hour) = p.day(c.ts);
        // A trace that only knows its total counts as input.
        let input = if c.input + c.output + c.read + c.write == 0 { c.total } else { c.input };
        day.spend(hour, &c.model, "", [1, input, c.output, c.read, c.write, 0]);
    }
    parts.into_values().collect()
}
type Rows = rusqlite::Result<Vec<Part>>;
fn string(r: &Row, i: usize) -> String { r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default() }
const NONE: &[i64] = &[];

fn hermes(path: &Path) -> Rows {
    let db = read_only(path)?;
    let mut columns = HashSet::new();
    each(&db, "PRAGMA table_info(sessions)", NONE, |r| { columns.insert(string(r, 1)); })?;
    let or = |c: &str, none: &str| if columns.contains(c) { c.to_owned() } else { none.into() };
    let mut parts = BTreeMap::<String, Part>::new();
    each(&db, &format!("SELECT id, {}, {}, {}, started_at, COALESCE({}, started_at), model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, {} FROM sessions", or("parent_session_id", "''"), or("title", "''"), or("cwd", "''"), or("ended_at", "NULL"), or("reasoning_tokens", "0")), NONE, |r| {
        let mut p = Part { agent: "hermes".into(), session: string(r, 0), parent: string(r, 1), title: string(r, 2), cwd: string(r, 3), last: real(r, 5), ..Default::default() };
        let t = [1, int(r, 7), int(r, 8), int(r, 9), int(r, 10), int(r, 11)];
        if side(&t) > 0 { let model = string(r, 6); let (day, hour) = p.day(real(r, 4)); day.spend(hour, &model, "", t); day.peak = 0; }
        parts.insert(p.session.clone(), p);
    })?;
    // Later versions keep the usage per model, with what was spent beside the main model.
    let mut by_model = BTreeMap::<String, Vec<(String, f64, Tokens)>>::new();
    let _ = each(&db, "SELECT session_id, model, first_seen, api_call_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens FROM session_model_usage", NONE,
        |r| by_model.entry(string(r, 0)).or_default().push((string(r, 1), real(r, 2), [int(r, 3), int(r, 4), int(r, 5), int(r, 6), int(r, 7), int(r, 8)])));
    for (id, rows) in by_model {
        let Some(p) = parts.get_mut(&id).filter(|_| rows.iter().any(|r| side(&r.2) > 0)) else { continue };
        p.days.clear();
        for (model, ts, t) in rows { let (day, hour) = p.day(if ts > 0.0 { ts } else { p.last }); day.spend(hour, &model, "", t); day.peak = 0; }
    }
    each(&db, "SELECT session_id, role, COALESCE(tool_name, ''), date(timestamp, 'unixepoch', 'localtime'), COUNT(*), MAX(timestamp) FROM messages WHERE role IN ('user', 'tool') GROUP BY 1, 2, 3, 4", NONE, |r| {
        let Some(p) = parts.get_mut(&string(r, 0)) else { return };
        p.last = p.last.max(real(r, 5));
        let day = p.days.entry(string(r, 3)).or_default();
        if string(r, 1) == "user" { day.prompts += int(r, 4); } else { bump(&mut day.tools, &string(r, 2), int(r, 4)); }
    })?;
    Ok(parts.into_values().collect())
}
fn zcode(path: &Path) -> Rows {
    if !path.exists() { return Ok(Vec::new()); }
    let db = read_only(path)?;
    let mut parts = BTreeMap::<String, Part>::new();
    each(&db, "SELECT id, COALESCE(parent_id, ''), title, directory, time_updated / 1000.0 FROM session", NONE, |r| {
        let p = Part { agent: "zcode".into(), session: string(r, 0), parent: string(r, 1), title: string(r, 2), cwd: string(r, 3), last: real(r, 4), ..Default::default() };
        parts.insert(p.session.clone(), p);
    })?;
    let new = |id: &str| Part { agent: "zcode".into(), session: id.into(), ..Default::default() };
    each(&db, "SELECT session_id, started_at / 1000.0, model_id, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, reasoning_tokens FROM model_usage", NONE, |r| {
        let id = string(r, 0);
        let p = parts.entry(id.clone()).or_insert_with(|| new(&id));
        // Input includes what came from the cache.
        let (input, read) = (int(r, 3), int(r, 5));
        let t = [1, if read > input { input } else { input - read }, int(r, 4), read, int(r, 6), int(r, 7)];
        let (day, hour) = p.day(real(r, 1));
        if side(&t) > 0 { day.spend(hour, &string(r, 2), "", t); }
    })?;
    let mut count = |sql: &str, prompt: bool| each(&db, sql, NONE, |r| if let Some(p) = parts.get_mut(&string(r, 0)) {
        let day = p.days.entry(string(r, 1)).or_default();
        if prompt { day.prompts += int(r, 3); } else { bump(&mut day.tools, &string(r, 2), int(r, 3)); }
    });
    let _ = count("SELECT session_id, date(started_at / 1000, 'unixepoch', 'localtime'), tool_name, COUNT(*) FROM tool_usage GROUP BY 1, 2, 3", false);
    let _ = count("SELECT session_id, date(time_created / 1000, 'unixepoch', 'localtime'), '', COUNT(*) FROM message WHERE json_extract(data, '$.role') = 'user' GROUP BY 1, 2", true);
    Ok(parts.into_values().collect())
}
fn opencode(path: &Path) -> Rows {
    if !path.exists() { return Ok(Vec::new()); }
    let db = read_only(path)?;
    let mut parts = BTreeMap::<String, Part>::new();
    each(&db, "SELECT id, COALESCE(parent_id, ''), title, directory, time_updated / 1000.0 FROM session", NONE, |r| {
        let p = Part { agent: "opencode".into(), session: string(r, 0), parent: string(r, 1), title: string(r, 2), cwd: string(r, 3), last: real(r, 4), ..Default::default() };
        parts.insert(p.session.clone(), p);
    })?;
    let mut held = Vec::new();
    each(&db, "SELECT session_id, time_created / 1000.0, data FROM message", NONE, |r| held.push((string(r, 0), real(r, 1), string(r, 2))))?;
    for (id, ts, data) in held {
        let (Some(p), Ok(m)) = (parts.get_mut(&id), serde_json::from_str::<Value>(&data)) else { continue };
        let (day, hour) = p.day(ts);
        if m["role"] == "user" { day.prompts += 1; continue; }
        let u = &m["tokens"];
        let t = [1, py::int(&u["input"]), py::int(&u["output"]) + py::int(&u["reasoning"]), py::int(&u["cache"]["read"]), py::int(&u["cache"]["write"]), py::int(&u["reasoning"])];
        if side(&t) > 0 { day.spend(hour, &py::either(&[&m["modelID"], &m["model"]["modelID"]]), "", t); }
    }
    let _ = each(&db, "SELECT session_id, date(time_created / 1000, 'unixepoch', 'localtime'), json_extract(data, '$.tool'), COUNT(*) FROM part WHERE json_extract(data, '$.type') = 'tool' GROUP BY 1, 2, 3", NONE,
        |r| if let Some(p) = parts.get_mut(&string(r, 0)) { bump(&mut p.days.entry(string(r, 1)).or_default().tools, &string(r, 2), int(r, 3)); });
    Ok(parts.into_values().collect())
}

/// A session with its subagents, or a project, over the days asked for.
#[derive(Default)]
struct Sum { models: BTreeMap<String, Tokens>, active: i64, prompts: i64, tools: i64, tokens: i64 }
impl Sum {
    fn add(&mut self, d: &Day) {
        for (m, t) in &d.models { let short = model_name(m); let x = self.models.entry(if short.is_empty() { m.clone() } else { short }).or_default(); for i in 0..6 { x[i] += t[i]; } self.tokens += side(t); }
        (self.active, self.prompts, self.tools) = (self.active + d.active, self.prompts + d.prompts, self.tools + d.tools.values().sum::<i64>());
    }
    fn put(&self, v: &mut Value) {
        v["tokens"] = json!(self.tokens); v["active"] = json!(self.active); v["prompts"] = json!(self.prompts); v["tools"] = json!(self.tools);
        // Enough for the page to work out the cost with the user's own prices.
        v["models"] = self.models.iter().map(|(m, t)| json!({"model": m, "input": t[1], "output": t[2], "cache_read": t[3], "cache_write": t[4]})).collect();
    }
}

fn overview(parts: &[&Part], from: &str, to: &str, today: &str) -> Value {
    let owner: HashMap<(&str, &str), &str> = parts.iter().filter(|p| !p.parent.is_empty()).map(|p| ((p.agent.as_str(), p.session.as_str()), p.parent.as_str())).collect();
    let known: HashSet<(&str, &str)> = parts.iter().map(|p| (p.agent.as_str(), p.session.as_str())).collect();
    // The conversation at the top: a subagent's work belongs to the one that asked for it.
    let top = |p: &Part| { let mut id = p.session.clone(); for _ in 0..20 { match owner.get(&(p.agent.as_str(), id.as_str())) { Some(up) if known.contains(&(p.agent.as_str(), *up)) && *up != id => id = (*up).into(), _ => break } } id };
    let mut sessions = BTreeMap::<(String, String), (Sum, String, String, f64)>::new();
    let (mut all, mut hours, mut week, mut dates) = (Sum::default(), [0i64; 24], [0i64; 7], BTreeMap::<String, i64>::new());
    let (mut tools, mut skills) = (BTreeMap::<String, (i64, HashSet<String>)>::new(), BTreeMap::<String, (i64, HashSet<String>, String)>::new());
    let (mut efforts, mut peak, mut agents) = (BTreeMap::<String, [i64; 2]>::new(), 0, BTreeMap::<String, i64>::new());
    for p in parts {
        let root = top(p);
        let mut counted = false;
        let mut sum = Sum::default();
        for (date, d) in p.days.range(from.to_owned()..).take_while(|d| d.0.as_str() <= to) {
            counted = true;
            sum.add(d);
            let tokens: i64 = d.models.values().map(side).sum();
            *dates.entry(date.clone()).or_default() += tokens;
            if let Ok(day) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") { week[chrono::Datelike::weekday(&day).num_days_from_monday() as usize] += tokens; }
            for (h, n) in &d.hours { hours[(*h).clamp(0, 23) as usize] += n; }
            for (t, n) in &d.tools { let x = tools.entry(t.clone()).or_default(); x.0 += n; x.1.insert(root.clone()); }
            for (t, n) in &d.skills { let x = skills.entry(t.clone()).or_default(); x.0 += n; x.1.insert(root.clone()); if x.2 < *date { x.2 = date.clone(); } }
            for (e, n) in &d.effort { let x = efforts.entry(e.clone()).or_default(); x[0] += n[0]; x[1] += n[1]; }
            peak = peak.max(d.peak);
        }
        if !counted { continue; }
        *agents.entry(p.agent.clone()).or_default() += sum.tokens;
        for (m, t) in &sum.models { let x = all.models.entry(m.clone()).or_default(); for i in 0..6 { x[i] += t[i]; } }
        (all.tokens, all.active, all.prompts, all.tools) = (all.tokens + sum.tokens, all.active + sum.active, all.prompts + sum.prompts, all.tools + sum.tools);
        if p.session.is_empty() { continue; }
        let s = sessions.entry((p.agent.clone(), root.clone())).or_default();
        for (m, t) in &sum.models { let x = s.0.models.entry(m.clone()).or_default(); for i in 0..6 { x[i] += t[i]; } }
        (s.0.tokens, s.0.active, s.0.prompts, s.0.tools) = (s.0.tokens + sum.tokens, s.0.active + sum.active, s.0.prompts + sum.prompts, s.0.tools + sum.tools);
        // Files of subagents carry the id of their session but no name.
        if !p.title.is_empty() && (p.session == root || s.1.is_empty()) { s.1 = p.title.clone(); }
        if !p.cwd.is_empty() && (p.session == root || s.2.is_empty()) { s.2 = p.cwd.clone(); }
        s.3 = s.3.max(p.last);
    }
    sessions.retain(|_, s| s.0.tokens > 0 || s.0.prompts > 0);
    let mut projects = BTreeMap::<String, (Sum, i64, String)>::new();
    for (sum, _, cwd, _) in sessions.values().filter(|s| !s.2.is_empty()) {
        let path = cwd.replace('/', "\\");
        let p = projects.entry(path.trim_end_matches('\\').to_lowercase()).or_default();
        if p.2.is_empty() { p.2 = path; }
        p.1 += 1;
        for (m, t) in &sum.models { let x = p.0.models.entry(m.clone()).or_default(); for i in 0..6 { x[i] += t[i]; } }
        (p.0.tokens, p.0.active, p.0.prompts, p.0.tools) = (p.0.tokens + sum.tokens, p.0.active + sum.active, p.0.prompts + sum.prompts, p.0.tools + sum.tools);
    }
    let mut spent: Vec<i64> = sessions.values().map(|s| s.0.tokens).filter(|t| *t > 0).collect();
    spent.sort_unstable();
    let used: Vec<&String> = dates.iter().filter(|d| *d.1 > 0).map(|d| d.0).collect();
    let (longest, current) = streaks(&used, today);
    let t = all.models.values().fold([0i64; 6], |mut a, t| { for i in 0..6 { a[i] += t[i]; } a });
    let share = |part: i64, whole: i64| if whole > 0 { json!(part as f64 / whole as f64) } else { Value::Null };
    let first = |mut v: Vec<Value>, key: &str, n: usize| { v.sort_by_key(|x| std::cmp::Reverse(x[key].as_i64())); v.truncate(n); v };
    json!({
        "tokens": all.tokens, "calls": t[0], "sessions": sessions.len(), "prompts": all.prompts, "tool_calls": all.tools, "active": all.active, "reasoning": t[5], "reasoning_share": share(t[5], t[2]),
        "context_avg": if t[0] > 0 { (t[1] + t[3] + t[4]) / t[0] } else { 0 }, "context_peak": peak, "median": spent.get(spent.len() / 2),
        "days": used.len(), "streak": longest, "streak_now": current, "busiest": dates.iter().max_by_key(|d| d.1).filter(|d| *d.1 > 0).map(|d| json!({"date": d.0, "tokens": d.1})),
        "hours": hours, "weekdays": week, "agents": agents,
        "top_sessions": first(sessions.iter().map(|((agent, id), s)| { let mut v = json!({"agent": agent, "id": id, "title": s.1, "cwd": s.2, "last": s.3 as i64}); s.0.put(&mut v); v }).collect(), "tokens", 40),
        "project_count": projects.len(), "projects": first(projects.values().map(|p| { let mut v = json!({"path": p.2, "sessions": p.1}); p.0.put(&mut v); v }).collect(), "tokens", 40),
        "tool_count": tools.len(), "tools": first(tools.iter().map(|(n, t)| json!({"name": n, "category": category(n), "calls": t.0, "sessions": t.1.len()})).collect(), "calls", 40),
        "skill_count": skills.len(), "skills": first(skills.iter().map(|(n, t)| json!({"name": n, "calls": t.0, "sessions": t.1.len(), "last": t.2})).collect(), "calls", 40),
        "efforts": first(efforts.iter().map(|(k, n)| { let (m, e) = k.split_once('\t').unwrap_or((k, "")); json!({"model": m, "effort": e, "calls": n[0], "output": n[1]}) }).collect(), "calls", 40),
    })
}
/// The longest run of days, and the one that lasts until today or yesterday.
fn streaks(days: &[&String], today: &str) -> (i64, i64) {
    let date = |s: &str| chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
    let (mut longest, mut run, mut before) = (0, 0, None::<chrono::NaiveDate>);
    for d in days.iter().filter_map(|d| date(d)) {
        run = if before.is_some_and(|b| (d - b).num_days() == 1) { run + 1 } else { 1 };
        longest = longest.max(run);
        before = Some(d);
    }
    (longest, if before.zip(date(today)).is_some_and(|(b, t)| (t - b).num_days() <= 1) { run } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn part(name: &str, codex: bool, body: &str) -> (PathBuf, Part) {
        let dir = std::env::temp_dir().join(format!("xy-insight-{}-{}", std::process::id(), name.replace(['.', '/'], "_")));
        let path = dir.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        let p = read(&path, body.len() as u64, 1, None, codex);
        (path, p)
    }
    const ID: &str = "0b1c2d3e-0000-4000-8000-000000000001";
    fn claude_file() -> String {
        let user = |t: &str, text: &str| json!({"parentUuid": null, "type": "user", "sessionId": ID, "timestamp": t, "cwd": "F:\\work\\demo", "message": {"content": text}}).to_string();
        let said = |t: &str, id: &str, session: &str, block: Value| json!({"parentUuid": null, "type": "assistant", "sessionId": session, "timestamp": t, "effort": "high", "message": {"id": id, "model": "claude-opus-5-6", "content": [block], "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 100, "output_tokens_details": {"thinking_tokens": 2}}}}).to_string();
        [user("2026-12-01T04:00:00Z", "修一下登录"), user("2026-12-01T04:00:01Z", "<local-command>x</local-command>"),
            said("2026-12-01T04:01:00Z", "a", ID, json!({"type": "text", "text": "ok"})),
            said("2026-12-01T04:01:00Z", "a", ID, json!({"type": "tool_use", "name": "Skill", "input": {"skill": "pdf"}})), // same answer, second line
            said("2026-12-01T04:30:00Z", "b", ID, json!({"type": "tool_use", "name": "Bash", "input": {}})), // after a long pause
            said("2026-12-01T04:30:00Z", "z", "another-session", json!({"type": "text", "text": "copied"})),
            r#"{"type":"api-request-blob","message":{"role":"user"}}"#.into()].join("\n") + "\n"
    }
    #[test] fn claude_session() {
        let (path, p) = part(&format!("{ID}.jsonl"), false, &claude_file());
        let d = p.days.values().next().unwrap();
        assert_eq!((p.days.len(), p.title.as_str(), p.cwd.as_str(), d.prompts, d.active), (1, "修一下登录", "F:\\work\\demo", 1, 60));
        assert_eq!(d.models["claude-opus-5-6"], [2, 20, 10, 200, 0, 4]);
        assert_eq!((d.tools["Bash"], d.skills["pdf"], d.effort["claude-opus-5-6\thigh"], d.peak), (1, 1, [2, 10], 110));
        assert_eq!(Part::load(&p.store()).unwrap(), p);
        // Growing: only the new lines are read, and an unfinished one waits.
        let more = claude_file().lines().nth(4).unwrap().replace("\"b\"", "\"c\"");
        fs::write(&path, claude_file() + &more + "\n" + "{\"parentUuid\":").unwrap();
        let grown = read(&path, fs::metadata(&path).unwrap().len(), 2, Some(&p), false);
        assert_eq!(grown.days.values().next().unwrap().models["claude-opus-5-6"][0], 3);
        assert_eq!(grown.end as usize, claude_file().len() + more.len() + 1);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }
    #[test] fn codex_session_and_its_subagent() {
        let file = |id: &str, parent: Value| [
            json!({"timestamp": "2026-12-01T04:00:00Z", "type": "session_meta", "payload": {"id": id, "parent_thread_id": parent, "cwd": "F:\\work\\demo"}}),
            json!({"timestamp": "2026-12-01T04:00:00Z", "type": "event_msg", "payload": {"type": "task_started"}}),
            json!({"timestamp": "2026-12-01T04:00:01Z", "type": "turn_context", "payload": {"model": "gpt-6", "effort": "low"}}),
            json!({"timestamp": "2026-12-01T04:00:02Z", "type": "response_item", "payload": {"type": "message", "role": "user", "content": [{"text": "写个脚本"}]}}),
            json!({"timestamp": "2026-12-01T04:00:03Z", "type": "response_item", "payload": {"type": "function_call", "name": "exec", "arguments": "cat ~/.codex/skills/docs/SKILL.md"}}),
            json!({"timestamp": "2026-12-01T04:00:04Z", "type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 50}, "last_token_usage": {"input_tokens": 50, "cached_input_tokens": 20, "output_tokens": 7, "reasoning_output_tokens": 3}}}}),
            json!({"timestamp": "2026-12-01T04:00:04Z", "type": "event_msg", "payload": {"type": "token_count", "info": {"total_token_usage": {"input_tokens": 50}, "last_token_usage": {"input_tokens": 50}}}}),
        ].map(|v| v.to_string()).join("\n") + "\n";
        let (path, main) = part("rollout-main.jsonl", true, &file("t1", Value::Null));
        let (path2, sub) = part("rollout-sub.jsonl", true, &file("t2", json!("t1")));
        let d = main.days.values().next().unwrap();
        assert_eq!((d.models["gpt-6"], d.prompts, d.tools["exec"], d.skills["docs"], main.title.as_str()), ([1, 30, 7, 20, 0, 3], 1, 1, 1, "写个脚本"));
        let v = overview(&[&main, &sub], "", "9999", "2026-12-01");
        assert_eq!((&v["sessions"], &v["prompts"], &v["tokens"], &v["tool_calls"]), (&json!(1), &json!(1), &json!(114), &json!(2)));
        assert_eq!((&v["projects"][0]["sessions"], &v["tools"][0]["category"], &v["tools"][0]["sessions"]), (&json!(1), &json!("终端"), &json!(1)));
        assert_eq!((&v["streak"], &v["streak_now"], &v["context_peak"]), (&json!(1), &json!(1), &json!(50)));
        assert_eq!(overview(&[&main], "2026-12-05", "9999", "2026-12-05")["sessions"], 0);
        for p in [path, path2] { let _ = fs::remove_dir_all(p.parent().unwrap()); }
    }
    #[test] fn runs_of_days() {
        let d = ["2026-12-01", "2026-12-02", "2026-12-03", "2026-12-05"].map(String::from);
        assert_eq!(streaks(&d.iter().collect::<Vec<_>>(), "2026-12-06"), (3, 1));
        assert_eq!(streaks(&d.iter().collect::<Vec<_>>(), "2026-12-09"), (3, 0));
    }
    #[test] fn skills_named_by_folder() {
        assert_eq!(skills_read(r#"cat "C:\\s\\a-b\\SKILL.md"; cat x/pdf/SKILL.md; find -name SKILL.md; ls */SKILL.md"#).into_iter().collect::<Vec<_>>(), ["a-b", "pdf"]);
    }
}
