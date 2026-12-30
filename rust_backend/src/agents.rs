//! Usage of further coding agents, read from the files each keeps on this computer. An agent that is not installed is
//! left out instead of being listed as empty. File formats and folder rules are ported from yetone/magpie
//! `internal/sessions` (MIT, Copyright (c) 2026 yetone); its rules for calls sent through its own gateway are
//! dropped, because no gateway log is counted here.
use crate::{homes, monitor::{cell, read_only}, py::{mtime, text, truthy}, sources::{contains, epoch, lines, parse_claude, refresh, walk, Cache, Call, Sources}, stats::{each, int, Window}, wsl::Wsl};
use rusqlite::Connection;
use serde_json::Value;
use std::{collections::{HashMap, HashSet}, fs::{self, Metadata}, path::{Path, PathBuf}, sync::{Arc, Mutex}};

/// Ids used in the page and in saved settings, with the names shown.
pub const AGENTS: [(&str, &str); 19] = [("gemini", "Gemini CLI"), ("qoder", "Qoder"), ("qoder_cn", "Qoder CN"), ("codebuddy", "CodeBuddy"), ("grok", "Grok Build"), ("kimi", "Kimi Code"),
    ("minimax_code", "MiniMax Code"), ("devin", "Devin"), ("droid", "Droid"), ("cline", "Cline"), ("stepcode", "StepCode"), ("raft", "Raft"), ("cindy", "Cindy"), ("liveagent", "LiveAgent"),
    ("alma", "Alma"), ("catpaw", "CatPaw"), ("dim", "Dim"), ("openmausbot", "OpenMausBot"), ("wsl", "WSL 里的 Agent")];
pub fn name(id: &str) -> Option<&'static str> { AGENTS.iter().find(|a| a.0 == id).map(|a| a.1) }

/// One call and what tells it from a copy of itself in another file; an empty key is never a copy.
pub(crate) type Rec = (String, Call);
type Files = Vec<(PathBuf, Metadata)>;
type Stamp = [(u64, i64); 2];

pub struct Agents { user: PathBuf, files: HashMap<&'static str, Cache<Vec<Rec>>>, stores: Mutex<HashMap<PathBuf, (Stamp, Arc<Vec<Rec>>)>>, wsl: Wsl }

impl Agents {
    /// `data` holds what was last read in WSL; without it WSL is left alone.
    pub fn new(user: &Path, data: Option<&Path>) -> Self { Self { wsl: Wsl::new(data), user: user.into(), files: AGENTS.iter().map(|a| (a.0, Cache::default())).collect(), stores: Mutex::default() } }
    fn dir(&self, var: &str, default: &str) -> PathBuf { homes::named(&self.user, var, default) }

    /// Calls from `since` on, oldest file first; `None` when the agent keeps nothing here.
    pub fn calls(&self, id: &'static str, since: Option<f64>) -> Option<Vec<Call>> {
        let roaming = homes::roaming(&self.user);
        let log = |root: PathBuf, keep: &dyn Fn(&Path, &str) -> bool, parse: fn(&Path) -> Vec<Rec>| self.logs(id, vec![root], since, keep, parse);
        let jsonl = |_: &Path, n: &str| n.ends_with(".jsonl");
        let found = match id {
            "gemini" => log(self.dir("GEMINI_CLI_HOME", "").join(".gemini").join("tmp"), &|p, n| n.starts_with("session-") && (n.ends_with(".json") || n.ends_with(".jsonl")) && inside(p, "chats"), gemini),
            "qoder" => log(self.dir("QODER_CONFIG_DIR", ".qoder").join("projects"), &jsonl, claude_lines),
            "qoder_cn" => log(self.dir("QODERCN_CONFIG_DIR", ".qoder-cn").join("projects"), &jsonl, claude_lines),
            "codebuddy" => log(self.dir("CODEBUDDY_CONFIG_DIR", ".codebuddy").join("projects"), &jsonl, codebuddy),
            "grok" => log(self.dir("GROK_HOME", ".grok").join("sessions"), &|_, n| n == "updates.jsonl", grok),
            "kimi" => self.logs(id, self.kimi_roots(&roaming), since, &|_, n| n == "wire.jsonl", kimi),
            "minimax_code" => log(self.minimax(&roaming).join("v2").join("sessions"), &|p, n| n.ends_with(".jsonl") && (n.starts_with("messages") || n.starts_with('g') && inside(p, "snapshots")), minimax),
            "devin" => {
                let mut roots = vec![roaming.join("devin").join("cli")];
                roots.extend(homes::variable(&self.user, "DEVIN_SESSIONS_DIR").map(|d| d.join("cli")));
                let logs = self.logs(id, roots.iter().map(|r| r.join("sessions")).collect(), since, &|_, n| n == "log.jsonl", devin_log);
                roots.iter().map(|r| self.store(&r.join("sessions.db"), devin_store)).fold(logs, join)
            }
            "droid" => log(self.dir("FACTORY_HOME_OVERRIDE", "").join(".factory").join("sessions"), &|_, n| n.ends_with(".settings.json"), droid),
            "cline" => log(homes::variable(&self.user, "CLINE_SESSION_DATA_DIR").unwrap_or_else(|| homes::variable(&self.user, "CLINE_DATA_DIR").unwrap_or_else(|| self.dir("CLINE_DIR", ".cline").join("data")).join("sessions")),
                &|_, n| n.ends_with(".messages.json"), cline),
            "stepcode" => {
                let mut roots = vec![homes::variable(&self.user, "STEP_CODING_AGENT_DIR").unwrap_or_else(|| self.user.join(".stepcode").join("agent")).join("sessions")];
                roots.extend(homes::variable(&self.user, "STEP_CODING_AGENT_SESSION_DIR"));
                self.logs(id, roots, since, &jsonl, pi_lines)
            }
            "raft" => log(self.dir("SLOCK_HOME", ".slock").join("agents"), &|p, n| n.ends_with(".jsonl") && (inside(p, ".pi-sessions") || inside(p, ".builtin-sessions")), pi_lines),
            "cindy" => self.logs(id, ["Cindy", "CindyGlobal"].map(|d| roaming.join(d).join("pi-agent-home")).into(), since, &|p, n| n.ends_with(".jsonl") && inside(p, "sessions"), pi_lines),
            "liveagent" => log(self.liveagent().join("sessions"), &|_, n| n == "session.jsonl", liveagent),
            "alma" => self.store(&roaming.join("alma").join("chat_threads.db"), alma),
            "catpaw" => self.store(&self.user.join(".sankuai").join("CatPawAI").join("sqliteDB").join("globalCache.sqlite"), catpaw),
            "dim" => self.store(&self.dir("DIMCODE_HOME", ".dimcode-alpha").join("rust").join("dimcode.sqlite"), dim),
            "openmausbot" => log(self.dir("OMB_DATA_DIR", ".openmausbot").join("usage"), &jsonl, openmausbot),
            "wsl" => self.wsl.calls().map(|c| vec![c]),
            _ => None,
        }?;
        let mut seen = HashSet::new();
        Some(found.iter().flat_map(|f| f.iter()).filter(|(key, c)| since.is_none_or(|t| c.ts >= t) && (key.is_empty() || seen.insert(key.as_str()))).map(|r| r.1.clone()).collect())
    }
    /// Calls of every installed agent, for the time based views.
    pub fn all(&self, since: f64) -> Vec<(&'static str, Vec<Call>)> { AGENTS.iter().filter_map(|(id, _)| Some((*id, self.calls(id, Some(since))?))).collect() }

    fn logs(&self, id: &'static str, roots: Vec<PathBuf>, since: Option<f64>, keep: &dyn Fn(&Path, &str) -> bool, parse: fn(&Path) -> Vec<Rec>) -> Option<Vec<Arc<Vec<Rec>>>> {
        let mut files = Files::new();
        for root in roots.iter().filter(|r| r.is_dir()) { walk(root, true, &|n| n.ends_with(".jsonl") || n.ends_with(".json"), &mut files); }
        files.retain(|(p, _)| p.file_name().is_some_and(|n| keep(p, &n.to_string_lossy().to_lowercase())));
        if files.is_empty() { return None; }
        files.sort_by(|a, b| mtime(&a.1).total_cmp(&mtime(&b.1)).then_with(|| a.0.cmp(&b.0)));
        // Files last written before the window hold nothing in it; a day of slack covers clock changes.
        Some(refresh(&self.files[id], &files, since.map(|t| t - 86_400.0), parse).into_iter().map(|f| f.2).collect())
    }
    /// A database is read again when it or its write-ahead log changed.
    fn store(&self, path: &Path, read: fn(&Connection, &Path) -> rusqlite::Result<Vec<Rec>>) -> Option<Vec<Arc<Vec<Rec>>>> {
        let mut log = path.as_os_str().to_owned();
        log.push("-wal");
        let stamp = |p: &Path| fs::metadata(p).map_or((0, 0), |m| (m.len(), (mtime(&m) * 1e3) as i64));
        let now = [stamp(path), stamp(Path::new(&log))];
        if now[0] == (0, 0) { return None; }
        let mut held = self.stores.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = held.get(path).filter(|h| h.0 == now) { return Some(vec![v.clone()]); }
        match read_only(path).and_then(|db| read(&db, path)) {
            Ok(v) => { let v = Arc::new(v); held.insert(path.into(), (now, v.clone())); Some(vec![v]) }
            // Busy or half written: what was read last still stands.
            Err(_) => Some(held.get(path).map(|h| h.1.clone()).into_iter().collect()),
        }
    }
    fn kimi_roots(&self, roaming: &Path) -> Vec<PathBuf> {
        let desktop = roaming.join("kimi-desktop");
        let moved = json(&desktop.join("daimon-storage.json"))["shareDir"].as_str().map(PathBuf::from).filter(|p| p.is_absolute());
        let shares = moved.into_iter().chain([desktop.join("daimon-share"), self.user.join(".kimi")]);
        std::iter::once(self.dir("KIMI_CODE_HOME", ".kimi-code").join("sessions")).chain(shares.map(|s| s.join("daimon").join("runtime").join("kimi-code").join("home").join("sessions"))).collect()
    }
    fn minimax(&self, roaming: &Path) -> PathBuf {
        let moved = || [("MiniMax", "minimax-agent-cn-config.json"), ("MiniMax Agent", "minimax-agent-config.json")].iter()
            .find_map(|(d, f)| json(&roaming.join(d).join(f))["config"]["localRuntimeDataParentDir"].as_str().map(|p| PathBuf::from(p.trim())).filter(|p| p.is_absolute()));
        homes::variable(&self.user, "MINIMAX_DATA_DIR").or_else(|| homes::variable(&self.user, "MAVIS_DATA_DIR")).unwrap_or_else(|| moved().unwrap_or_else(|| self.user.clone()).join(".minimax"))
    }
    fn liveagent(&self) -> PathBuf {
        let default = self.user.join(".liveagent");
        homes::variable(&self.user, "LIVEAGENT_HOME").or_else(|| homes::variable(&self.user, "K_BRAIN_HOME"))
            .or_else(|| json(&default.join("data-dir.json"))["path"].as_str().map(PathBuf::from).filter(|p| p.is_absolute())).unwrap_or(default)
    }
}
fn join(a: Option<Vec<Arc<Vec<Rec>>>>, b: Option<Vec<Arc<Vec<Rec>>>>) -> Option<Vec<Arc<Vec<Rec>>>> { match (a, b) { (Some(mut a), Some(b)) => { a.extend(b); Some(a) } (a, b) => a.or(b) } }
fn inside(p: &Path, folder: &str) -> bool { p.parent().is_some_and(|d| d.components().any(|c| c.as_os_str().eq_ignore_ascii_case(folder))) }
fn json(p: &Path) -> Value { fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
fn folder(p: &Path) -> String { p.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default() }
fn n(v: &Value) -> i64 { v.as_i64().or_else(|| v.as_f64().map(|f| f as i64)).unwrap_or(0).max(0) }
fn first(values: &[&Value]) -> i64 { values.iter().map(|v| n(v)).find(|x| *x > 0).unwrap_or(0) }

/// `input` as the clients here report it holds the cached part; `pure` input never does.
fn call(ts: Option<f64>, model: &str, pure: i64, output: i64, read: i64, write: i64, session: &str) -> Option<Call> {
    let ts = ts.filter(|_| pure + output + read + write > 0)?;
    Some(Call { ts, model: model.trim().into(), input: pure, output, read, write, session: session.into(), ..Default::default() })
}
fn inclusive(ts: Option<f64>, model: &str, input: i64, output: i64, read: i64, write: i64, session: &str) -> Option<Call> { call(ts, model, (input - read - write).max(0), output, read, write, session) }
/// Every line that holds `word` and is JSON.
fn each_json(path: &Path, word: &str, mut f: impl FnMut(Value)) { let _ = lines(path, |l| if contains(l, word) { if let Ok(v) = serde_json::from_slice(l) { f(v); } }); }

fn claude_lines(path: &Path) -> Vec<Rec> { parse_claude(path).into_iter().map(|c| (c.key, c.call)).collect() }
fn pi_lines(path: &Path) -> Vec<Rec> {
    let Ok(meta) = fs::metadata(path) else { return Vec::new() };
    // A forked session starts with copies of the calls before the fork.
    Sources::pi_calls_of(&[(path.into(), meta)]).into_iter().map(|c| (format!("{}:{}:{}:{}:{}", c.ts, c.model, c.input, c.output, c.read), c)).collect()
}

/// A chat is one JSON document, or lines that add, replace and take back messages. A message is written again as it grows.
fn gemini(path: &Path) -> Vec<Rec> {
    let mut chat = Vec::<(String, Value)>::new();
    let put = |chat: &mut Vec<(String, Value)>, m: &Value| {
        let id = text(&m["id"]);
        if id.is_empty() { return; }
        match chat.iter_mut().find(|c| c.0 == id) { Some(c) => c.1 = m.clone(), None => chat.push((id, m.clone())) }
    };
    let mut take = |v: &Value| {
        for m in v["messages"].as_array().into_iter().flatten() { put(&mut chat, m); }
        if let Some(all) = v["$set"]["messages"].as_array() { chat.clear(); for m in all { put(&mut chat, m); } }
        if let Some(i) = v["$rewindTo"].as_str().and_then(|id| chat.iter().position(|c| c.0 == id)) { chat.truncate(i + 1); }
        if let Some(gone) = v["$patch"]["removeIds"].as_array() { chat.retain(|c| !gone.iter().any(|g| g == &c.0)); }
        if truthy(&v["type"]) { put(&mut chat, v); }
    };
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("json")) { take(&json(path)); } else { let _ = lines(path, |l| if let Ok(v) = serde_json::from_slice(l) { take(&v); }); }
    let session = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    chat.into_iter().filter_map(|(id, m)| {
        let t = &m["tokens"];
        Some((format!("{session}:{id}"), inclusive(epoch(&m["timestamp"]), &text(&m["model"]), n(&t["input"]), n(&t["output"]) + n(&t["thoughts"]), n(&t["cached"]), 0, &session)?))
    }).collect()
}

fn codebuddy(path: &Path) -> Vec<Rec> {
    let mut out = Vec::<Rec>::new();
    let details = |v: &Value| match v { Value::Array(a) => a.iter().map(|d| n(&d["cached_tokens"])).sum(), v => n(&v["cached_tokens"]) };
    each_json(path, "\"usage\"", |l| {
        let (p, u) = (&l["providerData"], &l["providerData"]["usage"]);
        if !u.is_object() { return; }
        let read = details(&u["inputTokensDetails"]) + details(&u["input_tokens_details"]);
        let model = [&p["model"], &p["requestModelId"]].into_iter().map(text).find(|m| !m.is_empty()).unwrap_or_default();
        let Some(c) = inclusive(epoch(&l["timestamp"]), &model, first(&[&u["inputTokens"], &u["input_tokens"]]), first(&[&u["outputTokens"], &u["output_tokens"]]), read,
            first(&[&u["cacheCreationTokens"], &u["cache_creation_input_tokens"]]), &text(&l["sessionId"])) else { return };
        let key = text(&p["messageId"]);
        // Lines of one reply repeat its id with growing numbers; the last one is right.
        match out.last_mut().filter(|r| !key.is_empty() && r.0 == key) { Some(r) => r.1 = c, None => out.push((key, c)) }
    });
    out
}

fn grok(path: &Path) -> Vec<Rec> {
    let session = folder(path);
    let summary = json(&path.with_file_name("summary.json"));
    // A session made from another starts with a copy of its turns.
    let since = truthy(&summary["parent_session_id"]).then(|| epoch(&summary["created_at"])).flatten().map_or(0.0, f64::floor);
    let mut out = Vec::new();
    each_json(path, "\"turn_completed\"", |l| {
        let u = &l["params"]["update"];
        let ts = epoch(&l["timestamp"]);
        if u["sessionUpdate"] != "turn_completed" || ts.is_none_or(|t| t < since) { return; }
        let mut add = |model: &str, v: &Value| if let Some(c) = inclusive(ts, model, n(&v["inputTokens"]), n(&v["outputTokens"]), n(&v["cachedReadTokens"]), n(&v["cacheCreationTokens"]), &session) { out.push((String::new(), c)); };
        match u["usage"]["modelUsage"].as_object().filter(|m| !m.is_empty()) {
            Some(models) => for (name, v) in models { add(name, v); },
            None => add(summary["current_model_id"].as_str().unwrap_or("grok"), &u["usage"]),
        }
    });
    out
}

fn kimi(path: &Path) -> Vec<Rec> {
    let (agent, mut out) = (folder(path), Vec::new());
    let session = path.ancestors().nth(3).and_then(Path::file_name).map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    each_json(path, "\"usage.record\"", |l| {
        let u = &l["usage"];
        if l["type"] != "usage.record" || !u.is_object() || ["inputOther", "output", "inputCacheRead", "inputCacheCreation"].iter().any(|k| u[*k].as_i64().unwrap_or(0) < 0) { return; }
        let Some(c) = call(epoch(&l["time"]), &text(&l["model"]), n(&u["inputOther"]), n(&u["output"]), n(&u["inputCacheRead"]), n(&u["inputCacheCreation"]), &session) else { return };
        let who = l["agentId"].as_str().filter(|a| !a.is_empty()).unwrap_or(&agent);
        out.push((format!("{who}:{}:{}:{}/{}/{}/{}", l["time"], c.model, c.input, c.output, c.read, c.write), c));
    });
    out
}

fn minimax(path: &Path) -> Vec<Rec> {
    let mut out = Vec::new();
    each_json(path, "\"usage\"", |l| {
        let (m, u) = (&l["message"], &l["message"]["usage"]);
        if m["role"] != "assistant" { return; }
        if let Some(c) = call(epoch(&m["timestamp"]), &text(&m["model"]), n(&u["input"]), n(&u["output"]), n(&u["cacheRead"]), n(&u["cacheWrite"]), "") { out.push((text(&l["message_id"]), c)); }
    });
    out
}

fn devin(m: &Value) -> Option<Rec> {
    let (d, u) = (&m["metadata"], &m["metadata"]["metrics"]);
    if m["role"] != "assistant" || !truthy(&d["request_id"]) { return None; }
    let mut c = call(epoch(&d["created_at"]), &text(&d["generation_model"]), n(&u["input_tokens"]), n(&u["output_tokens"]), n(&u["cache_read_tokens"]), n(&u["cache_creation_tokens"]), "")?;
    c.latency = n(&u["total_time_ms"]);
    Some((text(&d["request_id"]), c))
}
fn devin_log(path: &Path) -> Vec<Rec> { let mut out = Vec::new(); each_json(path, "\"request_id\"", |l| if l["kind"] == "node" { out.extend(devin(&l["node"]["message"])); }); out }
fn devin_store(db: &Connection, _: &Path) -> rusqlite::Result<Vec<Rec>> {
    let mut out = Vec::new();
    each(db, "SELECT chat_message FROM message_nodes WHERE chat_message LIKE '%request_id%' ORDER BY row_id", &[0i64; 0], |r| out.extend(row_json(r, 0).as_ref().and_then(devin)))?;
    Ok(out)
}

/// Droid only keeps one running total per session, beside the transcript that tells when it last answered.
fn droid(path: &Path) -> Vec<Rec> {
    let set = json(path);
    let u = &set["tokenUsage"];
    let id = path.file_name().unwrap_or_default().to_string_lossy().trim_end_matches(".settings.json").to_owned();
    let mut last = None;
    let _ = lines(&path.with_file_name(format!("{id}.jsonl")), |l| if contains(l, "\"timestamp\"") { if let Ok(v) = serde_json::from_slice::<Value>(l) { if v["type"] == "message" { last = epoch(&v["timestamp"]).or(last); } } });
    let model = text(&set["model"]);
    let named = model.strip_prefix("custom:").map(|m| m.split("-[").next().unwrap_or(m).to_owned()).unwrap_or(model);
    let ts = last.or_else(|| fs::metadata(path).ok().map(|m| mtime(&m)));
    call(ts, if named.is_empty() { "droid" } else { &named }, n(&u["inputTokens"]), n(&u["outputTokens"]), n(&u["cacheReadTokens"]), n(&u["cacheCreationTokens"]), &id).map(|c| (id.clone(), c)).into_iter().collect()
}

fn cline(path: &Path) -> Vec<Rec> {
    let session = folder(path);
    // A fork starts with a copy of the session it was made from.
    let since = epoch(&json(&path.with_file_name(format!("{session}.json")))["metadata"]["fork"]["forkedAt"]).unwrap_or(0.0);
    json(path)["messages"].as_array().into_iter().flatten().filter(|m| m["role"] == "assistant").filter_map(|m| {
        let u = &m["metrics"];
        let ts = epoch(&m["ts"]).filter(|t| *t >= since);
        Some((String::new(), inclusive(ts, &text(&m["modelInfo"]["id"]), n(&u["inputTokens"]), n(&u["outputTokens"]), n(&u["cacheReadTokens"]), n(&u["cacheWriteTokens"]), &session)?))
    }).collect()
}

/// Replies carry their own usage; the session's totals also hold what its subagents and side requests spent.
fn liveagent(path: &Path) -> Vec<Rec> {
    let session = folder(path);
    let (mut meta, mut out, mut last) = (Value::Null, Vec::new(), None);
    let mut told = HashMap::<String, [i64; 4]>::new();
    let parts = |u: &Value| { let read = first(&[&u["prompt_tokens_details"]["cached_tokens"], &u["prompt_cache_hit_tokens"]]); let write = n(&u["prompt_cache_write_tokens"]); [(n(&u["prompt_tokens"]) - read - write).max(0), n(&u["completion_tokens"]), read, write] };
    let short = |label: &str| label.rsplit_once(" @ ").map_or(label, |l| l.0).trim().to_owned();
    let _ = lines(path, |l| {
        let Ok(v) = serde_json::from_slice::<Value>(l) else { return };
        let p = &v["payload"];
        if v["type"] == "session_meta" { if meta.is_null() { meta = p.clone(); } return; }
        let m = &p["message"];
        if v["type"] != "message" || !m["usage"].is_object() { return; }
        let label = match text(&m["model"]) { s if s.is_empty() => format!("{} @ {}", text(&meta["model"]), text(&meta["provider"])), s => s };
        let u = parts(&m["usage"]);
        for (a, b) in told.entry(label.clone()).or_default().iter_mut().zip(u) { *a += b; }
        if truthy(&meta["forked_from"]) && !truthy(&meta["task_id"]) && n(&p["seq"]) <= n(&meta["fork_seq"]) { return; }
        let ts = epoch(&m["sent_at"]);
        last = ts.or(last);
        if let Some(c) = call(ts, &short(&label), u[0], u[1], u[2], u[3], &session) { out.push((String::new(), c)); }
    });
    // A subagent's own file repeats what its parent already counts.
    if truthy(&meta["task_id"]) && truthy(&meta["forked_from"]) { return Vec::new(); }
    let when = last.or_else(|| epoch(&meta["updated_at"]));
    for (key, whole) in [("model_usage", true), ("sub_usage", false)] {
        for (label, u) in meta[key].as_object().into_iter().flatten() {
            let mut u = parts(u);
            if whole { if let Some(t) = told.get(label) { for (a, b) in u.iter_mut().zip(t) { *a = (*a - b).max(0); } } }
            if let Some(c) = call(when, &short(label), u[0], u[1], u[2], u[3], &session) { out.push((String::new(), c)); }
        }
    }
    out
}

/// Runs of command line agents are counted in those agents' own files; only calls made straight to an API are new here.
fn openmausbot(path: &Path) -> Vec<Rec> {
    const DIRECT: [&str; 9] = ["cerebras", "greenference", "modelgo", "grok", "groq", "meta", "minimax", "mistral", "openai-compat"];
    let mut out = Vec::new();
    each_json(path, "\"driverKind\"", |l| if DIRECT.iter().any(|d| l["driverKind"] == *d) {
        if let Some(c) = inclusive(epoch(&l["at"]), &text(&l["model"]), n(&l["input"]), n(&l["output"]), n(&l["cachedInput"]), n(&l["cacheWrite"]), &text(&l["threadId"])) { out.push((String::new(), c)); }
    });
    out
}

fn row_json(r: &rusqlite::Row, i: usize) -> Option<Value> { match cell(r, i).ok()? { Value::String(s) => serde_json::from_str(&s).ok(), v @ Value::Object(_) => Some(v), _ => None } }
fn columns(db: &Connection, table: &str) -> HashSet<String> { let mut out = HashSet::new(); let _ = each(db, &format!("PRAGMA table_info(\"{table}\")"), &[0i64; 0], |r| out.extend(r.get::<_, String>(1))); out }

fn alma(db: &Connection, _: &Path) -> rusqlite::Result<Vec<Rec>> {
    let mut out = Vec::new();
    for table in ["usage_records", "aux_usage_records"] {
        let has = columns(db, table);
        if !has.contains("timestamp") { continue; }
        let pick = |name: &str| if has.contains(name) { format!("\"{name}\"") } else { "NULL".into() };
        each(db, &format!("SELECT timestamp, {}, {}, {}, {}, {}, {}, {} FROM {table}", pick("model"), pick("provider_id"), pick("input_tokens"), pick("output_tokens"), pick("cached_input_tokens"), pick("cache_write_input_tokens"), pick("thread_id")), &[0i64; 0], |r| {
            let word = |i| cell(r, i).map(|v| text(&v)).unwrap_or_default();
            let (model, provider) = (word(1), word(2));
            // Stored as provider:model, a plugin's as plugin:<plugin>:<provider>:model.
            let prefix = if provider.is_empty() { model.split(':').next().unwrap_or("").to_owned() } else { provider };
            let short = model.strip_prefix(&format!("{prefix}:")).filter(|s| !s.is_empty()).map_or(model.as_str(), |s| if prefix == "plugin" { s.splitn(3, ':').nth(2).unwrap_or(s) } else { s });
            if let Some(c) = inclusive(cell(r, 0).ok().as_ref().and_then(epoch), short, int(r, 3), int(r, 4), int(r, 5), int(r, 6), &word(7)) { out.push((String::new(), c)); }
        })?;
    }
    Ok(out)
}

fn catpaw(db: &Connection, _: &Path) -> rusqlite::Result<Vec<Rec>> {
    // One response is spread over several messages that repeat its usage; the largest one is complete.
    let mut out = Vec::<Rec>::new();
    let mut at = HashMap::<String, usize>::new();
    each(db, "SELECT conversation_id, create_time, content FROM t_ui_messages WHERE content LIKE '%tokenUsage%' ORDER BY create_time", &[0i64; 0], |r| {
        let Some(m) = row_json(r, 2) else { return };
        let (u, talk) = (&m["tokenUsage"], cell(r, 0).map(|v| text(&v)).unwrap_or_default());
        let separate = ["cache_read_tokens", "cacheReadTokens"].iter().find_map(|k| u[*k].as_i64());
        let read = separate.unwrap_or_else(|| n(&u["prompt_tokens_details"]["cached_tokens"])).max(0);
        let input = if separate.is_some() { n(&u["prompt_tokens"]) } else { (n(&u["prompt_tokens"]) - read).max(0) };
        let model = [&m["actualUseModelName"], &m["submitEditorState"]["selectedModelName"]].into_iter().map(text).find(|m| !m.is_empty()).unwrap_or_default();
        let Some(c) = call(cell(r, 1).ok().as_ref().and_then(epoch), &model, input, n(&u["completion_tokens"]), read, first(&[&u["cache_write_tokens"], &u["cacheWriteTokens"]]), &talk) else { return };
        let key = match text(&m["responseId"]) { id if id.is_empty() => format!("{talk}|{}|{}|{}|{}", c.input, c.output, c.read, c.write), id => id };
        let size = |c: &Call| c.input + c.output + c.read + c.write;
        match at.get(&key) { Some(i) => if size(&c) > size(&out[*i].1) { out[*i].1 = Call { ts: out[*i].1.ts, ..c }; }, None => { at.insert(key.clone(), out.len()); out.push((key, c)); } }
    })?;
    Ok(out)
}

fn dim(db: &Connection, _: &Path) -> rusqlite::Result<Vec<Rec>> {
    let (mut models, mut out, mut at) = (HashMap::<String, String>::new(), Vec::<Rec>::new(), HashMap::<String, usize>::new());
    // Events up to a fork are copies of the session it was made from.
    each(db, "SELECT e.session_id, e.kind, e.body FROM timeline_events e LEFT JOIN (SELECT session_id, MAX(sequence) AS at FROM timeline_events WHERE kind = 'session/forked' AND branch_id = 'main' GROUP BY session_id) f
        ON f.session_id = e.session_id AND e.branch_id = 'main' WHERE e.kind IN ('model/call', 'model/usage') AND (f.at IS NULL OR e.sequence > f.at) ORDER BY e.session_id, e.branch_id, e.sequence", &[0i64; 0], |r| {
        let Some(body) = row_json(r, 2) else { return };
        let (session, kind) = (cell(r, 0).map(|v| text(&v)).unwrap_or_default(), cell(r, 1).map(|v| text(&v)).unwrap_or_default());
        let packed = body["records"].as_array().filter(|_| body["encoding"] == "output");
        let events: Vec<&Value> = packed.map_or_else(|| vec![&body["record"]["event"]], |r| r.iter().map(|x| &x["event"]).collect());
        for e in events {
            let d = &e["data"];
            let request = text(&d["request_id"]);
            let key = if request.is_empty() { format!("{session}#{}", text(&e["id"])) } else { format!("{session}/{request}") };
            if kind == "model/call" { let m = text(&d["request"]["modelId"]); if !m.is_empty() { models.insert(key, m); } continue; }
            let u = &d["usage"];
            let Some(c) = inclusive(epoch(&e["create_at"]), models.get(&key).map_or("", |m| m), n(&u["promptTokens"]), n(&u["completionTokens"]), n(&u["cacheReadTokens"]), n(&u["cacheWriteTokens"]), &session) else { continue };
            let size = |c: &Call| c.input + c.output + c.read + c.write;
            match at.get(&key) { Some(i) => if size(&c) > size(&out[*i].1) { out[*i].1 = c; }, None => { at.insert(key.clone(), out.len()); out.push((key, c)); } }
        }
    })?;
    Ok(out)
}

impl Sources {
    /// Model rows of the installed agents of this module, in the shape of the built-in sources.
    pub(crate) fn further(&self, window: Window) -> Vec<Value> {
        AGENTS.iter().filter_map(|(id, _)| {
            let calls = self.agents.calls(id, window.since)?;
            Some(crate::sources::from_calls(id, calls.iter().filter(|c| window.holds(Some(c.ts))), "读取该 Agent 自己的本机会话记录；格式解析参考 yetone/magpie。"))
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Home(PathBuf);
    impl Home {
        fn new(name: &str) -> Self { let d = std::env::temp_dir().join(format!("xy-agents-{name}-{}", std::process::id())); let _ = fs::remove_dir_all(&d); fs::create_dir_all(&d).unwrap(); Self(d) }
        fn put(&self, file: &str, body: &str) -> &Self { let p = self.0.join(file); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, body).unwrap(); self }
        fn db(&self, file: &str, sql: &str) -> &Self { self.put(file, ""); Connection::open(self.0.join(file)).unwrap().execute_batch(sql).unwrap(); self }
        /// model, input, output, cache read, cache write
        fn read(&self, id: &'static str) -> Vec<(String, [i64; 4])> { Agents::new(&self.0, None).calls(id, None).expect("agent not found").into_iter().map(|c| { assert!(c.ts > 1.7e9 && c.ts < 1.9e9, "{}", c.ts); (c.model, [c.input, c.output, c.read, c.write]) }).collect() }
    }
    impl Drop for Home { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }
    fn one(model: &str, tokens: [i64; 4]) -> Vec<(String, [i64; 4])> { vec![(model.into(), tokens)] }

    #[test] fn nothing_installed() { let h = Home::new("none"); assert!(Agents::new(&h.0, None).all(0.0).is_empty()); }
    #[test] fn gemini_chats() {
        let h = Home::new("gemini");
        h.put(".gemini/tmp/p1/chats/session-a.json", r#"{"sessionId":"a","messages":[{"id":"u","type":"user","timestamp":"2026-12-01T00:00:00Z"},{"id":"g","type":"gemini","model":"gemini-4-pro","timestamp":"2026-12-01T00:00:05Z","tokens":{"input":100,"output":10,"cached":60,"thoughts":5,"total":115}}]}"#);
        assert_eq!(h.read("gemini"), one("gemini-4-pro", [40, 15, 60, 0]));
        h.put(".gemini/tmp/p1/chats/session-a.json", "{}").put(".gemini/tmp/p2/chats/session-b.jsonl", concat!(
            r#"{"id":"g","type":"gemini","model":"m","timestamp":"2026-12-01T00:00:05Z","tokens":{"input":1,"output":1}}"#, "\n",
            r#"{"id":"g","type":"gemini","model":"m","timestamp":"2026-12-01T00:00:05Z","tokens":{"input":9,"output":2}}"#, "\n",
            r#"{"id":"x","type":"gemini","model":"m","timestamp":"2026-12-01T00:00:06Z","tokens":{"input":7,"output":7}}"#, "\n", r#"{"$rewindTo":"g"}"#, "\n"));
        assert_eq!(h.read("gemini"), one("m", [9, 2, 0, 0]));
    }
    #[test] fn line_logs() {
        let h = Home::new("lines");
        h.put(".qoder/projects/p/s.jsonl", r#"{"type":"assistant","timestamp":"2026-12-01T00:00:00Z","sessionId":"s","message":{"id":"m","model":"q","usage":{"input_tokens":3,"output_tokens":4}}}"#)
            .put(".codebuddy/projects/p/s.jsonl", concat!(r#"{"timestamp":1791696952640,"sessionId":"s","providerData":{"messageId":"m","model":"glm","usage":{"inputTokens":50,"outputTokens":1,"inputTokensDetails":[{"cached_tokens":20}]}}}"#, "\n",
                r#"{"timestamp":1791696952650,"sessionId":"s","providerData":{"messageId":"m","model":"glm","usage":{"inputTokens":50,"outputTokens":9,"inputTokensDetails":[{"cached_tokens":20}]}}}"#))
            .put(".grok/sessions/w/s/updates.jsonl", r#"{"timestamp":1793540091,"params":{"update":{"sessionUpdate":"turn_completed","usage":{"inputTokens":97708,"outputTokens":435,"cachedReadTokens":82304,"cacheCreationTokens":0,"modelUsage":{"grok-code":{"inputTokens":97708,"outputTokens":435,"cachedReadTokens":82304}}}}}}"#)
            .put(".kimi-code/sessions/w/s/agents/main/wire.jsonl", concat!(r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":5,"output":3,"inputCacheRead":7},"time":1791696952640}"#, "\n",
                r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":-5,"output":3},"time":1791696952641}"#, "\n", r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":5,"output":3}}"#))
            .put(".kimi-code/sessions/w/copy/agents/main/wire.jsonl", r#"{"type":"usage.record","model":"kimi-code/k3","usage":{"inputOther":5,"output":3,"inputCacheRead":7},"time":1791696952640}"#)
            .put(".minimax/v2/sessions/2026/12/11/x-session_YQ/messages.jsonl", r#"{"message_id":"1","message":{"role":"assistant","model":"MiniMax-M3","timestamp":1791696952640,"usage":{"input":10,"output":2,"cacheRead":4,"cacheWrite":1}}}"#)
            .put("AppData/Roaming/devin/cli/sessions/s/log.jsonl", r#"{"kind":"node","node":{"message":{"role":"assistant","metadata":{"request_id":"r","generation_model":"swe-2","created_at":"2026-12-01T00:00:00Z","metrics":{"input_tokens":2143,"output_tokens":44,"cache_read_tokens":10112}}}}}"#)
            .put(".openmausbot/usage/2026-12.jsonl", concat!(r#"{"at":"2026-12-01T00:00:00Z","threadId":"t","driverKind":"groq","model":"l","input":10,"output":1,"cachedInput":4}"#, "\n", r#"{"at":"2026-12-01T00:00:00Z","threadId":"t","driverKind":"claude","model":"c","input":10,"output":1}"#));
        for (id, want) in [("qoder", one("q", [3, 4, 0, 0])), ("codebuddy", one("glm", [30, 9, 20, 0])), ("grok", one("grok-code", [15404, 435, 82304, 0])), ("kimi", one("kimi-code/k3", [5, 3, 7, 0])),
            ("minimax_code", one("MiniMax-M3", [10, 2, 4, 1])), ("devin", one("swe-2", [2143, 44, 10112, 0])), ("openmausbot", one("l", [6, 1, 4, 0]))] { assert_eq!(h.read(id), want, "{id}"); }
        assert_eq!(Agents::new(&h.0, None).all(1.79e9).len(), 7);
    }
    #[test] fn totals_forks_and_pi_family() {
        let h = Home::new("forks");
        let pi = r#"{"type":"message","timestamp":"2026-12-01T00:00:00Z","message":{"role":"assistant","model":"p","timestamp":1791696952640,"usage":{"input":1,"output":2,"cacheRead":3,"cacheWrite":4}}}"#;
        h.put(".factory/sessions/w/d.settings.json", r#"{"model":"custom:GLM-5-[Z.ai]-0","tokenUsage":{"inputTokens":30750,"outputTokens":113,"cacheReadTokens":5}}"#)
            .put(".factory/sessions/w/d.jsonl", concat!(r#"{"type":"session_start","id":"d"}"#, "\n", r#"{"type":"message","id":"1","timestamp":"2026-10-30T03:02:08.518Z"}"#))
            .put(".cline/data/sessions/s/s.json", r#"{"metadata":{"fork":{"forkedAt":"2026-12-01T00:00:00Z"}}}"#)
            .put(".cline/data/sessions/s/s.messages.json", r#"{"messages":[{"role":"assistant","ts":1764547200000,"modelInfo":{"id":"old"},"metrics":{"inputTokens":9,"outputTokens":9}},{"role":"assistant","ts":1796169600000,"modelInfo":{"id":"c"},"metrics":{"inputTokens":10,"outputTokens":2,"cacheReadTokens":4,"cacheWriteTokens":1}}]}"#)
            .put(".stepcode/agent/sessions/p/s.jsonl", pi).put(".slock/agents/a/.pi-sessions/s.jsonl", pi).put("AppData/Roaming/Cindy/pi-agent-home/sessions/s.jsonl", pi)
            .put(".liveagent/sessions/p/s/session.jsonl", concat!(r#"{"type":"session_meta","payload":{"id":"s","model":"k","provider":"x","updated_at":"2026-12-01T00:00:00Z","model_usage":{"k @ x":{"prompt_tokens":30,"completion_tokens":5}},"sub_usage":{"h @ x":{"prompt_tokens":7,"completion_tokens":1}}}}"#, "\n",
                r#"{"type":"message","payload":{"seq":1,"message":{"role":"assistant","sent_at":"2026-12-01T00:00:00Z","usage":{"prompt_tokens":20,"completion_tokens":3}}}}"#));
        assert_eq!(h.read("droid"), one("GLM-5", [30750, 113, 5, 0]));
        assert_eq!(h.read("cline"), one("c", [5, 2, 4, 1]));
        for id in ["stepcode", "raft", "cindy"] { assert_eq!(h.read(id), one("p", [1, 2, 3, 4]), "{id}"); }
        assert_eq!(h.read("liveagent"), [("k".into(), [20, 3, 0, 0]), ("k".into(), [10, 2, 0, 0]), ("h".into(), [7, 1, 0, 0])]);
    }
    #[test] fn databases() {
        let h = Home::new("db");
        h.db("AppData/Roaming/alma/chat_threads.db", "CREATE TABLE usage_records(thread_id, model, provider_id, timestamp, input_tokens, cached_input_tokens, output_tokens); INSERT INTO usage_records VALUES('t', 'openai:gpt', 'openai', '2026-12-01T00:00:00Z', 10, 4, 2);")
            .db(".sankuai/CatPawAI/sqliteDB/globalCache.sqlite", r#"CREATE TABLE t_ui_messages(conversation_id, create_time, content);
                INSERT INTO t_ui_messages VALUES('c', 1791696952640, '{"responseId":"r","actualUseModelName":"longcat","tokenUsage":{"prompt_tokens":10,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":4}}}');
                INSERT INTO t_ui_messages VALUES('c', 1791696952650, '{"responseId":"r","actualUseModelName":"longcat","tokenUsage":{"prompt_tokens":10,"completion_tokens":8,"prompt_tokens_details":{"cached_tokens":4}}}');"#)
            .db(".dimcode-alpha/rust/dimcode.sqlite", r#"CREATE TABLE timeline_events(session_id, branch_id, sequence, kind, body);
                INSERT INTO timeline_events VALUES('s', 'main', 1, 'model/usage', '{"record":{"event":{"create_at":1791696952640,"data":{"request_id":"old","usage":{"promptTokens":99}}}}}');
                INSERT INTO timeline_events VALUES('s', 'main', 2, 'session/forked', '{}');
                INSERT INTO timeline_events VALUES('s', 'main', 3, 'model/call', '{"record":{"event":{"data":{"request_id":"r","request":{"modelId":"dim-1"}}}}}');
                INSERT INTO timeline_events VALUES('s', 'main', 4, 'model/usage', '{"encoding":"output","records":[{"event":{"create_at":1791696952640,"data":{"request_id":"r","usage":{"promptTokens":10,"completionTokens":2,"cacheReadTokens":4}}}}]}');"#)
            .db("AppData/Roaming/devin/cli/sessions.db", r#"CREATE TABLE message_nodes(row_id INTEGER PRIMARY KEY, chat_message TEXT);
                INSERT INTO message_nodes VALUES(1, '{"role":"assistant","metadata":{"request_id":"r","generation_model":"swe-2","created_at":"2026-12-01T00:00:00Z","metrics":{"input_tokens":2,"output_tokens":3}}}');"#);
        assert_eq!(h.read("alma"), one("gpt", [6, 2, 4, 0]));
        assert_eq!(h.read("catpaw"), one("longcat", [6, 8, 4, 0]));
        assert_eq!(h.read("dim"), one("dim-1", [6, 2, 4, 0]));
        assert_eq!(h.read("devin"), one("swe-2", [2, 3, 0, 0]));
    }
}
