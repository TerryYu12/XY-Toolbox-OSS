//! Read-only live view of Codex, Antigravity CLI and Claude sub-agents, ported from `agent_monitor.py`.
use crate::py::{clip, either, head, int, local, millis, mtime, now, round, seconds_between, splitlines, text, truthy, unified_diff};
use regex::Regex;
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::{collections::{hash_map::DefaultHasher, HashMap, HashSet, VecDeque}, fs, hash::{Hash, Hasher}, io::{BufRead, BufReader, Read, Seek, SeekFrom},
    path::{Path, PathBuf}, sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant, UNIX_EPOCH}};

const PARSE_CACHE: usize = 128;
struct Homes { codex: PathBuf, agy: PathBuf, claude: PathBuf, data: PathBuf }
type Signature = (u128, u64);
#[derive(Default)]
struct Cache { clock: u64, parsed: HashMap<(&'static str, PathBuf), (Signature, u64, Value)> }
pub struct Monitor {
    homes: Homes,
    upstream: u16,
    codex: Option<Arc<crate::codex::Codex>>,
    antigravity_sw: Option<Arc<crate::antigravity_switcher::Antigravity>>,
    cache: Mutex<Cache>,
    accounts: Mutex<Option<(Instant, Value)>>,
}

macro_rules! pattern { ($re:literal) => {{ static RE: OnceLock<Regex> = OnceLock::new(); RE.get_or_init(|| Regex::new($re).unwrap()) }} }

impl Monitor {
    /// `data` is the toolbox data directory (`runtime/agent_monitor` lives there).
    pub fn new(
        upstream: u16,
        data: &Path,
        codex: Option<Arc<crate::codex::Codex>>,
        antigravity_sw: Option<Arc<crate::antigravity_switcher::Antigravity>>,
    ) -> Self {
        let user = std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default();
        let home = |name: &str, default: PathBuf| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or(default);
        Self { upstream, codex, antigravity_sw, cache: Mutex::default(), accounts: Mutex::default(), homes: Homes {
            codex: crate::homes::codex(&user).swap_remove(0), agy: home("AGY_CLI_HOME", user.join(".gemini").join("antigravity-cli")),
            claude: home("CLAUDE_HOME", crate::homes::claude(&user).swap_remove(0)), data: home("AGENT_MONITOR_HOME", data.join("runtime").join("agent_monitor")) } }
    }

    pub fn state(&self, limit: Option<&str>, fingerprint: &str, worker: &str) -> Value {
        let limit = match limit.map_or(Some(45), |v| v.trim().parse::<i64>().ok()) { None | Some(0) => 45, Some(n) => n.clamp(1, 120) } as usize;
        let worker = if ["codex", "agy", "claude"].contains(&worker) { worker } else { "all" };
        let sources = Sources::scan(&self.homes);
        let current = sources.fingerprint(&self.homes, limit, worker);
        if fingerprint == current { return json!({"changed": false, "fingerprint": current, "server_time_ms": (now() * 1000.0) as i64}); }

        let dispatches = json_list(&self.homes.data.join("dispatches.json"));
        let each = limit.clamp(20, 30);
        let mut sessions = self.codex(each, &dispatches, &sources);
        sessions.extend(self.agy(each, &dispatches, &sources));
        sessions.extend(sources.claude.iter().filter(|f| f.size >= 100).take(each).filter_map(|f| self.parsed("claude", &f.path, claude_subagent)));
        sessions.sort_by_key(|s| std::cmp::Reverse((s["status"] == "running", int(&s["updated_ms"]))));
        sessions.truncate(limit);
        let count = |w: &str| sessions.iter().filter(|s| s["worker"] == w).count();
        let counts = json!({"all": sessions.len(), "codex": count("codex"), "agy": count("agy"), "claude": count("claude")});
        if worker != "all" { sessions.retain(|s| s["worker"] == worker); }
        json!({"changed": true, "fingerprint": current, "generated_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(),
            "server_time_ms": (now() * 1000.0) as i64, "counts": counts, "codex_quota": codex_quota(&sources.recent_rollouts(4)),
            "active_accounts": self.active_accounts(), "sessions": sessions})
    }

    /// Parsed file, reused while its size and modification time stay the same.
    fn parsed(&self, kind: &'static str, path: &Path, parse: impl FnOnce(&Path) -> Option<Value>) -> Option<Value> {
        let meta = fs::metadata(path).ok()?;
        let signature = signature(&meta);
        let key = (kind, path.to_path_buf());
        let lock = || self.cache.lock().unwrap_or_else(|e| e.into_inner());
        {
            let mut cache = lock();
            cache.clock += 1;
            let clock = cache.clock;
            if let Some(hit) = cache.parsed.get_mut(&key).filter(|h| h.0 == signature) { hit.1 = clock; return Some(hit.2.clone()); }
        }
        let value = parse(path)?;
        let mut cache = lock();
        cache.clock += 1;
        let clock = cache.clock;
        cache.parsed.insert(key, (signature, clock, value.clone()));
        while cache.parsed.len() > PARSE_CACHE {
            let Some(oldest) = cache.parsed.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| k.clone()) else { break };
            cache.parsed.remove(&oldest);
        }
        Some(value)
    }

    /// Resolves active Codex & Antigravity account labels directly from Rust switchers (falling back to Python only when enabled).
    fn active_accounts(&self) -> Value {
        let mut cached = self.accounts.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, value)) = cached.as_ref().filter(|c| c.0.elapsed() < Duration::from_secs(15)) { let _ = at; return value.clone(); }
        let value = if self.codex.is_some() || self.antigravity_sw.is_some() {
            let (mut codex_email, mut codex_plan, mut agy_label, mut agy_email) = (String::new(), String::new(), String::new(), String::new());
            if let Some(c) = &self.codex {
                let cs = c.status();
                codex_email = cs["current_active"]["email"].as_str().unwrap_or("").to_owned();
                codex_plan = cs["current_active"]["plan_type"].as_str().unwrap_or("").to_owned();
            }
            if let Some(ag) = &self.antigravity_sw {
                let ags = ag.status(false, false);
                agy_email = ags["current_active"]["email"].as_str().unwrap_or("").to_owned();
                let aid = ags["active_profile_id"].as_str().unwrap_or("");
                if !aid.is_empty() {
                    agy_label = ags["profiles"].as_array()
                        .and_then(|arr| arr.iter().find(|p| p["id"].as_str() == Some(aid)))
                        .and_then(|p| p["name"].as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(aid)
                        .to_owned();
                }
            }
            json!({"codex_email": codex_email, "codex_plan": codex_plan, "agy_label": agy_label, "agy_email": agy_email})
        } else if self.upstream != 0 {
            let reply = crate::http::fetch(self.upstream, "/api/agent-monitor/state?limit=1", Duration::from_secs(8));
            Value::Object(["codex_email", "codex_plan", "agy_label", "agy_email"].iter()
                .map(|k| (k.to_string(), reply.as_ref().and_then(|r| r["active_accounts"][*k].as_str()).unwrap_or("").into())).collect())
        } else {
            json!({"codex_email": "", "codex_plan": "", "agy_label": "", "agy_email": ""})
        };
        *cached = Some((Instant::now(), value.clone()));
        value
    }

    fn codex(&self, limit: usize, monitor: &[Value], sources: &Sources) -> Vec<Value> {
        let mut dispatches = json_list(&self.homes.codex.join("codex-worker-dispatches.json"));
        dispatches.retain(|d| d.get("direction").is_none_or(|v| v == "ag_to_codex"));
        dispatches.extend(monitor.iter().filter(|d| d["worker"] == "codex").cloned());

        let mut threads = Vec::<Value>::new();
        if let Some(db) = &sources.state_db {
            let wanted = dispatches.iter().filter_map(|d| d["session_id"].as_str()).filter(|s| !s.is_empty()).collect::<HashSet<_>>();
            for row in codex_threads(db, limit + 5, &wanted).unwrap_or_default() {
                match threads.iter_mut().find(|t| t["session_id"] == row["session_id"]) { Some(t) => *t = row, None => threads.push(row) }
            }
        }
        let scan = if sources.state_db.is_some() { sources.recent_rollouts(3) } else { sources.rollouts.iter().collect() };
        for file in scan {
            let Some(header) = codex_header(&file.path) else { continue };
            match threads.iter_mut().find(|t| t["session_id"] == header["session_id"]) {
                Some(t) => {
                    if t["updated_at"].as_f64().unwrap_or(0.0) < file.time { t["updated_at"] = json!(file.time); }
                    if !truthy(&t["rollout_path"]) { t["rollout_path"] = file.path.to_string_lossy().into(); }
                }
                None => threads.push(json!({"session_id": header["session_id"], "rollout_path": file.path.to_string_lossy(), "cwd": header["cwd"],
                    "updated_at": file.time, "model": "", "effort": "", "tokens_used": 0})),
            }
        }
        threads.sort_by(|a, b| b["updated_at"].as_f64().unwrap_or(0.0).total_cmp(&a["updated_at"].as_f64().unwrap_or(0.0)));
        threads.truncate(limit);
        let mut sessions = Vec::<Value>::new();
        for t in threads {
            let path = text(&t["rollout_path"]);
            let Some(Value::Array(turns)) = (!path.is_empty()).then(|| self.parsed("codex", Path::new(&path), codex_rollout)).flatten() else { continue };
            let Some(last) = turns.last() else { continue };
            let known = |key: &str| if truthy(&t[key]) { text(&t[key]) } else { turns.iter().rev().map(|x| text(&x[key])).find(|s| !s.is_empty()).unwrap_or_default() };
            let (model, effort) = (known("model"), known("effort"));
            let (project, worktree, group) = project_of(&text(&t["cwd"]));
            sessions.push(json!({"session_id": t["session_id"], "dispatch_ids": [], "direction": "claude_to_codex", "worker": "codex", "dispatcher": "claude", "title": "",
                "worktree": worktree, "report_path": "", "cwd": t["cwd"], "group_cwd": group, "project": project, "model": if model.is_empty() { "unknown".into() } else { model },
                "effort": effort, "updated_fmt": local(&t["updated_at"]), "updated_ms": millis(&t["updated_at"]), "tokens_used": t["tokens_used"], "status": last["status"], "turns": turns}));
        }
        attach_dispatches(sessions, dispatches)
    }

    fn agy(&self, limit: usize, monitor: &[Value], sources: &Sources) -> Vec<Value> {
        let dispatches = monitor.iter().filter(|d| d["worker"] == "agy").collect::<Vec<_>>();
        let known = agy_summaries(&self.homes.agy.join("conversation_summaries.db"), limit * 2).unwrap_or_default();
        let (mut sessions, mut seen, none) = (Vec::new(), HashSet::new(), Value::Null);
        for file in sources.agy.iter().take(limit) {
            let cid = &file.name;
            let Some(Value::Array(mut turns)) = self.parsed("agy", &file.path, agy_transcript) else { continue };
            let meta = known.get(cid).unwrap_or(&none);
            let sent = dispatches.iter().rev().find(|d| d["session_id"] == cid.as_str()).copied().unwrap_or(&none);
            let cwd = clean_path(&either(&[&sent["target_root"], &meta["cwd"]]));
            let default_model = either(&[&sent["model"], &json!("agy-cli")]);
            for t in &mut turns {
                if !truthy(&t["cwd"]) { t["cwd"] = cwd.as_str().into(); }
                if !truthy(&t["model"]) { t["model"] = default_model.as_str().into(); }
            }
            let mut status = either(&[&meta["status"], &json!("completed")]);
            let Some(last) = turns.last_mut() else { continue };
            if !sent.is_null() {
                match sent["status"].as_str() { Some(s @ ("running" | "failed")) => status = s.into(), Some("completed") if status == "running" => status = "completed".into(), _ => {} }
                last["dispatch_id"] = text(&sent["dispatch_id"]).into();
                last["dispatcher_model"] = either(&[&sent["dispatcher_model"], &json!("Claude")]).into();
                if truthy(&sent["effort"]) { last["effort"] = sent["effort"].clone(); }
            }
            last["status"] = status.as_str().into();
            let model = text(&last["model"]);
            let mut effort = text(&last["effort"]);
            if effort.is_empty() { if let Some(m) = pattern!(r"(?i)-(low|medium|high|xhigh|max)$").captures(&model) { effort = m[1].to_lowercase(); } }
            let (project, worktree, group) = project_of(&cwd);
            let tokens = last["tokens"]["total"].as_i64().unwrap_or(0);
            sessions.push(json!({"session_id": format!("agy:{cid}"), "raw_session_id": cid, "dispatch_ids": ids(&sent["dispatch_id"]), "direction": "claude_to_agy", "worker": "agy",
                "dispatcher": either(&[&sent["dispatcher"], &json!("claude")]), "title": either(&[&sent["task_name"], &meta["title"]]), "worktree": worktree,
                "report_path": text(&sent["report_path"]), "cwd": cwd, "group_cwd": group, "project": project, "model": model,
                "dispatcher_model": either(&[&sent["dispatcher_model"], &json!("Claude")]), "effort": effort, "updated_fmt": local(&json!(file.time)),
                "updated_ms": millis(&json!(file.time)).or_else(|| millis(&meta["last_modified_time"])).unwrap_or(0), "tokens_used": tokens, "status": status, "turns": turns}));
            seen.insert(cid.as_str());
        }
        for sent in dispatches {
            if sent["session_id"].as_str().is_some_and(|c| seen.contains(c)) { continue; }
            let log = text(&sent["stream_log"]);
            let path = if log.is_empty() { self.homes.data.join("runs").join(format!("{}.jsonl", text(&sent["dispatch_id"]))) } else { log.into() };
            sessions.extend(self.parsed("agy_stream", &path, |p| agy_stream(p, sent)));
        }
        sessions
    }
}

struct Found { path: PathBuf, name: String, time: f64, signature: Signature, size: u64 }
struct Sources { state_db: Option<PathBuf>, rollouts: Vec<Found>, agy: Vec<Found>, claude: Vec<Found> }
fn signature(m: &fs::Metadata) -> Signature { (m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()), m.len()) }
fn found(path: PathBuf, name: String) -> Option<Found> {
    let m = fs::metadata(&path).ok()?;
    Some(Found { name, time: mtime(&m), signature: signature(&m), size: m.len(), path })
}
fn children(dir: &Path) -> Vec<(PathBuf, String)> { fs::read_dir(dir).into_iter().flatten().flatten().map(|e| (e.path(), e.file_name().to_string_lossy().into_owned())).collect() }
fn descend(dirs: Vec<PathBuf>) -> Vec<PathBuf> { dirs.iter().flat_map(|d| children(d)).map(|c| c.0).collect() }
fn newest_first(files: &mut [Found]) { files.sort_by(|a, b| b.time.total_cmp(&a.time)); }

impl Sources {
    fn scan(homes: &Homes) -> Self {
        let named = |dir: &Path, prefix: &str, suffix: &str| children(dir).into_iter()
            .filter(|(_, n)| { let n = n.to_ascii_lowercase(); n.starts_with(prefix) && n.ends_with(suffix) }).filter_map(|(p, n)| found(p, n)).collect::<Vec<_>>();
        let state_db = named(&homes.codex, "state_", ".sqlite").into_iter().max_by(|a, b| a.time.total_cmp(&b.time)).map(|f| f.path);
        let rollouts = descend(descend(descend(vec![homes.codex.join("sessions")]))).iter().flat_map(|d| named(d, "rollout-", ".jsonl")).collect();
        let mut agy = children(&homes.agy.join("brain")).into_iter()
            .filter_map(|(p, n)| found(p.join(".system_generated").join("logs").join("transcript.jsonl"), n)).collect::<Vec<_>>();
        let mut claude = descend(descend(vec![homes.claude.join("projects")])).iter().flat_map(|d| named(&d.join("subagents"), "agent-", ".jsonl")).collect::<Vec<_>>();
        newest_first(&mut agy);
        newest_first(&mut claude);
        Self { state_db, rollouts, agy, claude }
    }
    /// Files touched in the last `days`; all of them when nothing is that recent.
    fn recent_rollouts(&self, days: u32) -> Vec<&Found> {
        let cutoff = now() - days as f64 * 86400.0;
        let recent = self.rollouts.iter().filter(|f| f.time >= cutoff).collect::<Vec<_>>();
        if recent.is_empty() { self.rollouts.iter().collect() } else { recent }
    }
    /// Opaque to clients, so it only has to change whenever one of the watched files does.
    fn fingerprint(&self, homes: &Homes, limit: usize, worker: &str) -> String {
        let mut h = DefaultHasher::new();
        (limit, worker).hash(&mut h);
        let summaries = homes.agy.join("conversation_summaries.db");
        let single = [self.state_db.clone().unwrap_or_default(), homes.codex.join("codex-worker-dispatches.json"), homes.data.join("dispatches.json"), summaries.with_extension("db-wal"), summaries];
        for path in single { fs::metadata(&path).ok().map(|m| signature(&m)).hash(&mut h); }
        let mut rollouts = self.recent_rollouts(2);
        rollouts.sort_by_key(|f| std::cmp::Reverse(f.signature.0));
        let mut runs = children(&homes.data.join("runs")).into_iter().filter_map(|(p, n)| found(p, n)).collect::<Vec<_>>();
        newest_first(&mut runs);
        for f in rollouts.into_iter().take(10).chain(runs.iter().take(8)).chain(self.agy.iter().take(8)).chain(self.claude.iter().take(8)) { (&f.name, f.signature).hash(&mut h); }
        format!("{:016x}", h.finish())
    }
}

fn json_list(path: &Path) -> Vec<Value> {
    let Ok(raw) = fs::read(path) else { return Vec::new() };
    match serde_json::from_slice(raw.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&raw)) { Ok(Value::Array(a)) => a.into_iter().filter(Value::is_object).collect(), _ => Vec::new() }
}
/// Records end only at `\n`: a U+2028 inside a JSON string is data, not a line break.
fn records(path: &Path) -> Option<Vec<Value>> {
    let raw = fs::read(path).ok()?;
    Some(raw.split(|b| *b == b'\n').filter(|l| !l.trim_ascii().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(&String::from_utf8_lossy(l)).ok()).filter(Value::is_object).collect())
}
pub fn read_only(path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(5))?;
    Ok(db)
}
pub fn cell(row: &rusqlite::Row, i: usize) -> rusqlite::Result<Value> {
    use rusqlite::types::ValueRef::*;
    Ok(match row.get_ref(i)? { Null => Value::Null, Integer(n) => n.into(), Real(f) => json!(f), Text(t) | Blob(t) => String::from_utf8_lossy(t).into() })
}
fn clean_path(p: &str) -> String { p.strip_prefix(r"\\?\").unwrap_or(p).to_owned() }
fn file_name(p: &str) -> String { p.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|n| !n.ends_with(':')).unwrap_or("").to_owned() }
fn path_key(p: &str) -> String {
    let p = clean_path(p).replace('/', "\\").to_lowercase();
    let mut parts = Vec::new();
    for part in p.split('\\') { match part { "." => {} "" if !parts.is_empty() => {} ".." if parts.len() > 1 => { parts.pop(); } x => parts.push(x) } }
    parts.join("\\")
}
/// (project, worktree, folder used for grouping); worktrees belong to their main repository.
fn project_of(cwd: &str) -> (String, String, String) {
    let clean = clean_path(cwd);
    if clean.is_empty() { return ("unknown".into(), String::new(), String::new()); }
    let norm = clean.replace('\\', "/").trim_end_matches('/').to_owned();
    let name = |p: &str| Some(file_name(p)).filter(|n| !n.is_empty());
    if let Some(m) = pattern!(r"(?i)^(.*?)/(?:\.claude/worktrees|\.worktrees|worktrees)/([^/]+)$").captures(&norm) {
        return (name(&m[1]).or_else(|| name(&clean)).unwrap_or("unknown".into()), m[2].into(), m[1].into());
    }
    (name(&clean).unwrap_or("unknown".into()), String::new(), norm)
}
fn added_diff(content: &str, lines: usize, chars: usize) -> String {
    let raw = splitlines(content);
    let mut out = raw.iter().take(lines).map(|l| format!("+{l}")).collect::<Vec<_>>().join("\n");
    if raw.len() > lines { out.push_str(&format!("\n... (+{} more lines)", raw.len() - lines)); }
    clip(&out, chars)
}
fn without_footer(s: &str) -> String { s.split("[EXECUTION DISCIPLINE]").next().unwrap_or("").trim().to_owned() }
fn ids(id: &Value) -> Vec<String> { Some(text(id)).filter(|s| !s.is_empty()).into_iter().collect() }
fn push(turn: &mut Value, key: &str, item: Value) -> usize { let list = turn[key].as_array_mut().expect("turn list"); list.push(item); list.len() - 1 }
fn say(ts: &Value, message: &str) -> Value { json!({"kind": "commentary", "ts": local(ts), "text": message}) }
fn command(ts: &Value, cmd: String) -> Value { json!({"kind": "command", "ts": local(ts), "cmd": cmd, "exit_code": null, "duration_s": null, "output": ""}) }
fn change(turn: &mut Value, ts: &Value, path: String, kind: &str, diff: String) -> usize {
    remember_file(&mut turn["files"], &path, kind);
    push(turn, "events", json!({"kind": "file_change", "ts": local(ts), "changes": [{"path": path, "kind": kind, "diff": diff}]}))
}
fn remember_file(files: &mut Value, path: &str, kind: &str) {
    let list = files.as_array_mut().expect("file list");
    match list.iter_mut().find(|f| f["path"].as_str().is_some_and(|p| path_key(p) == path_key(path))) {
        None => list.push(json!({"path": path, "kind": kind})),
        Some(f) if kind == "delete" || f["kind"] != "add" => f["kind"] = kind.into(),
        _ => {}
    }
}
fn tokens(input: i64, cached: i64, output: i64, reasoning: i64, total: i64) -> Value { json!({"input": input, "cached": cached, "output": output, "reasoning": reasoning, "total": total}) }
fn new_turn(id: String, ts: &Value, status: &str) -> Value {
    json!({"turn_id": id, "started_at": ts, "ended_at": null, "status": status, "model": "", "dispatcher_model": "", "effort": "", "cwd": "", "prompt": "", "final_message": "",
        "events": [], "files": [], "cmd_count": 0, "tokens": null})
}
fn finish(turn: &mut Value) {
    turn["duration_s"] = seconds_between(&turn["started_at"], &turn["ended_at"]);
    turn["started_ms"] = json!(millis(&turn["started_at"]));
    turn["started_fmt"] = local(&turn["started_at"]).into();
    turn["ended_fmt"] = local(&turn["ended_at"]).into();
}

// ---- Codex ----
fn codex_threads(db: &Path, limit: usize, wanted: &HashSet<&str>) -> rusqlite::Result<Vec<Value>> {
    let db = read_only(db)?;
    let base = "SELECT id, rollout_path, cwd, updated_at, model, reasoning_effort, tokens_used FROM threads WHERE source = 'exec'";
    let read = |r: &rusqlite::Row| -> rusqlite::Result<Value> {
        let path = clean_path(&text(&cell(r, 1)?));
        let updated = fs::metadata(&path).ok().filter(|m| m.is_file()).map_or(cell(r, 3)?, |m| json!(mtime(&m)));
        Ok(json!({"session_id": cell(r, 0)?, "rollout_path": path, "cwd": clean_path(&text(&cell(r, 2)?)), "updated_at": updated,
            "model": text(&cell(r, 4)?), "effort": text(&cell(r, 5)?), "tokens_used": int(&cell(r, 6)?)}))
    };
    let mut rows = db.prepare(&format!("{base} ORDER BY updated_at DESC LIMIT ?"))?.query_map([limit as i64], read)?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut one = db.prepare(&format!("{base} AND id = ?"))?;
    for id in wanted { for row in one.query_map([id], read)? { rows.push(row?); } }
    Ok(rows)
}
fn codex_header(path: &Path) -> Option<Value> {
    let mut line = Vec::new();
    BufReader::new(fs::File::open(path).ok()?).read_until(b'\n', &mut line).ok()?;
    let v = serde_json::from_str::<Value>(&String::from_utf8_lossy(&line)).ok()?;
    let p = &v["payload"];
    let id = either(&[&p["id"], &p["session_id"]]);
    (v["type"] == "session_meta" && p["source"] == "exec" && !id.is_empty()).then(|| json!({"session_id": id, "cwd": clean_path(&text(&p["cwd"]))}))
}
fn codex_command(item: &Value) -> String {
    let parsed = item["parsed_cmd"].as_array().into_iter().flatten().map(|p| text(&p["cmd"])).filter(|c| !c.is_empty()).collect::<Vec<_>>();
    if !parsed.is_empty() { return parsed.join(" && "); }
    match &item["command"] {
        Value::Array(c) if c.len() >= 3 && (c[1] == "-Command" || c[1] == "-c") => text(&c[2]),
        Value::Array(c) => c.iter().map(text).collect::<Vec<_>>().join(" "),
        c => text(c),
    }
}
fn joined(content: &Value, keys: &[&str]) -> String {
    let parts = content.as_array().into_iter().flatten().map(|c| either(&keys.iter().map(|k| &c[*k]).collect::<Vec<_>>())).filter(|s| !s.is_empty()).collect::<Vec<_>>();
    parts.join("\n").trim().to_owned()
}
fn codex_rollout(path: &Path) -> Option<Value> {
    let (mut turns, mut model, mut effort, mut cwd) = (Vec::<Value>::new(), Value::from(""), Value::from(""), Value::from(""));
    for rec in records(path)? {
        let (ts, p) = (&rec["timestamp"], &rec["payload"]);
        let attributed = if truthy(&p["turn_attribution"]["turn_id"]) { &p["turn_attribution"]["turn_id"] } else { &p["turn_id"] };
        macro_rules! turn { ($id:expr) => {{
            let id: &Value = $id;
            if turns.last().is_none_or(|t| truthy(id) && t["turn_id"] != *id) {
                let mut t = new_turn(if truthy(id) { text(id) } else { format!("turn-{}", turns.len() + 1) }, ts, "running");
                (t["model"], t["effort"], t["cwd"]) = (model.clone(), effort.clone(), cwd.clone());
                turns.push(t);
            }
            turns.last_mut().unwrap()
        }} }
        if rec["type"] == "turn_context" {
            if truthy(&p["model"]) { model = p["model"].clone(); }
            if truthy(&p["effort"]) { effort = p["effort"].clone(); }
            if truthy(&p["cwd"]) { cwd = clean_path(&text(&p["cwd"])).into(); }
            let t = turn!(&p["turn_id"]);
            (t["model"], t["effort"], t["cwd"]) = (model.clone(), effort.clone(), cwd.clone());
        }
        if rec["type"] != "event_msg" { continue; }
        match p["type"].as_str().unwrap_or("") {
            "task_started" => turn!(attributed)["started_at"] = ts.clone(),
            "thread_settings_applied" => {
                if truthy(&p["thread_settings"]["model"]) { model = p["thread_settings"]["model"].clone(); }
                if let Some(t) = turns.last_mut() { t["model"] = model.clone(); }
            }
            "item_completed" => {
                let (t, item) = (turn!(&p["turn_id"]), &p["item"]);
                match item["type"].as_str().unwrap_or("") {
                    "UserMessage" => { let full = joined(&item["content"], &["text"]); if !full.is_empty() && !truthy(&t["prompt"]) { t["prompt"] = without_footer(&full).into(); } }
                    "AgentMessage" => {
                        let message = joined(&item["content"], &["text", "Text"]);
                        if message.is_empty() { continue; }
                        if item["phase"] == "commentary" { push(t, "events", say(ts, &message)); } else { t["final_message"] = message.into(); }
                    }
                    "CommandExecution" => {
                        let mut event = command(ts, codex_command(item));
                        let d = &item["duration"];
                        if d.get("secs").is_some() { event["duration_s"] = json!(round(d["secs"].as_f64().unwrap_or(0.0) + d["nanos"].as_f64().unwrap_or(0.0) / 1e9, 2)); }
                        event["exit_code"] = item["exit_code"].clone();
                        event["output"] = clip(&text(&item["aggregated_output"]), 4000).into();
                        t["cmd_count"] = (int(&t["cmd_count"]) + 1).into();
                        push(t, "events", event);
                    }
                    "FileChange" => {
                        let mut changes = Vec::new();
                        for (file, meta) in item["changes"].as_object().into_iter().flatten() {
                            let (file, kind) = (clean_path(file), meta["type"].as_str().unwrap_or("edit"));
                            let diff = if truthy(&meta["unified_diff"]) { clip(&text(&meta["unified_diff"]), 10000) } else if truthy(&meta["content"]) { added_diff(&text(&meta["content"]), 180, 10000) } else { String::new() };
                            remember_file(&mut t["files"], &file, kind);
                            changes.push(json!({"path": file, "kind": kind, "diff": diff}));
                        }
                        if !changes.is_empty() { push(t, "events", json!({"kind": "file_change", "ts": local(ts), "changes": changes})); }
                    }
                    _ => {}
                }
            }
            "token_count" => {
                let info = &p["info"];
                let u = if truthy(&info["last_token_usage"]) { &info["last_token_usage"] } else { &info["total_token_usage"] };
                if let Some(t) = turns.last_mut().filter(|_| truthy(u)) {
                    let (input, output) = (int(&u["input_tokens"]), int(&u["output_tokens"]));
                    t["tokens"] = tokens(input, int(&u["cached_input_tokens"]), output, int(&u["reasoning_output_tokens"]), u.get("total_tokens").map_or(input + output, int));
                }
            }
            kind @ ("task_complete" | "turn_aborted") => {
                let t = turn!(attributed);
                t["ended_at"] = ts.clone();
                if kind == "turn_aborted" || p["status"] == "aborted" { t["status"] = "aborted".into(); }
                else if t["status"] != "aborted" {
                    if truthy(&p["error"]) || p["status"] == "error" || p["status"] == "failed" { t["status"] = "failed".into(); } else if t["status"] == "running" { t["status"] = "completed".into(); }
                }
                if truthy(&p["last_agent_message"]) { t["final_message"] = p["last_agent_message"].clone(); }
            }
            _ => {}
        }
    }
    turns.iter_mut().for_each(finish);
    Some(turns.into())
}
fn attach_dispatches(mut sessions: Vec<Value>, mut dispatches: Vec<Value>) -> Vec<Value> {
    let (mut matched, mut waiting) = (HashSet::<(String, String)>::new(), Vec::new());
    dispatches.sort_by_key(|d| std::cmp::Reverse(millis(&d["started_at"]).unwrap_or(0)));
    for d in dispatches {
        let failed = match &d["exit_code"] { Value::String(s) => s.trim().parse::<i64>().is_ok_and(|n| n != 0), v => int(v) != 0 };
        let status = if failed { json!("failed") } else { d["status"].clone() };
        let (sid, id, at) = (text(&d["session_id"]), text(&d["dispatch_id"]), millis(&d["started_at"]).unwrap_or(0));
        let session = sessions.iter_mut().find(|s| s["session_id"] == sid.as_str());
        let turn = session.as_ref().and_then(|s| s["turns"].as_array()?.iter().enumerate()
            .filter(|(_, t)| (at == 0 || t["started_ms"].as_i64().is_some_and(|ms| (-5000..120_000).contains(&(ms - at)))) && !matched.contains(&(sid.clone(), text(&t["turn_id"]))))
            .min_by_key(|(_, t)| (int(&t["started_ms"]) - at).abs()).map(|(i, _)| i));
        if let (Some(s), Some(i)) = (session, turn) {
            matched.insert((sid, text(&s["turns"][i]["turn_id"])));
            s["turns"][i]["dispatch_id"] = id.as_str().into();
            s["turns"][i]["dispatcher_model"] = text(&d["dispatcher_model"]).into();
            for (from, to) in [("task_name", "title"), ("report_path", "report_path")] { if truthy(&d[from]) && !truthy(&s[to]) { s[to] = d[from].clone(); } }
            if d["direction"] == "ag_to_codex" { s["direction"] = "ag_to_codex".into(); s["dispatcher"] = "antigravity".into(); } else if truthy(&d["dispatcher"]) { s["dispatcher"] = d["dispatcher"].clone(); }
            if !id.is_empty() && !s["dispatch_ids"].as_array().is_some_and(|a| a.contains(&json!(id))) { push(s, "dispatch_ids", id.into()); }
            if status == "failed" && s["turns"][i]["status"] != "aborted" { s["turns"][i]["status"] = "failed".into(); }
            s["status"] = s["turns"].as_array().and_then(|t| t.last()).map_or(Value::Null, |t| t["status"].clone());
            continue;
        }
        if status != "running" && status != "failed" { continue; }
        let cwd = clean_path(&text(&d["target_root"]));
        let (project, worktree, group) = project_of(&cwd);
        let events = if status == "running" { vec![say(&d["started_at"], "任务已派发，等待 Codex 启动并写入事件流...")] } else { Vec::new() };
        let (model, effort, started) = (either(&[&d["model"], &json!("config default")]), either(&[&d["effort"], &json!("medium")]), local(&d["started_at"]));
        let turn = json!({"turn_id": if id.is_empty() { "pending".into() } else { format!("pending-{id}") }, "dispatch_id": id, "started_ms": at, "started_fmt": started, "ended_fmt": "-", "duration_s": null,
            "status": status, "model": model, "dispatcher_model": text(&d["dispatcher_model"]), "effort": effort, "cwd": cwd, "prompt": without_footer(&text(&d["prompt_preview"])),
            "final_message": "", "events": events, "files": [], "cmd_count": 0, "tokens": null});
        let by = if d["direction"] == "ag_to_codex" { "antigravity" } else { "claude" };
        waiting.push(json!({"session_id": either(&[&sid.into(), &id.as_str().into(), &json!("pending")]), "dispatch_ids": ids(&d["dispatch_id"]), "direction": either(&[&d["direction"], &json!("claude_to_codex")]),
            "worker": "codex", "dispatcher": either(&[&d["dispatcher"], &json!(by)]), "title": text(&d["task_name"]), "worktree": worktree, "report_path": text(&d["report_path"]), "cwd": cwd,
            "group_cwd": group, "project": project, "model": model, "effort": effort, "updated_fmt": started, "updated_ms": at, "tokens_used": 0, "status": status, "turns": [turn]}));
    }
    waiting.reverse();
    waiting.extend(sessions);
    waiting
}
fn codex_quota(rollouts: &[&Found]) -> Value {
    let mut files = rollouts.to_vec();
    files.sort_by(|a, b| b.time.total_cmp(&a.time));
    for f in files.into_iter().take(5) {
        let Ok(mut file) = fs::File::open(&f.path) else { continue };
        let size = file.metadata().map_or(0, |m| m.len());
        let mut tail = Vec::new();
        if file.seek(SeekFrom::Start(size.saturating_sub(65536))).and_then(|_| file.read_to_end(&mut tail)).is_err() { continue; }
        for line in String::from_utf8_lossy(&tail).lines().rev().filter(|l| l.contains("rate_limits")) {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            let limits = &v["payload"]["rate_limits"];
            let (week, short) = (&limits["secondary"], &limits["primary"]);
            if week.get("used_percent").is_some() || short.get("used_percent").is_some() {
                return json!({"limit_id": either(&[&limits["limit_id"], &json!("codex")]), "secondary_used_percent": week["used_percent"], "primary_used_percent": short["used_percent"], "updated_fmt": local(&v["timestamp"])});
            }
        }
    }
    Value::Null
}

// ---- Antigravity CLI ----
fn agy_summaries(path: &Path, limit: usize) -> rusqlite::Result<HashMap<String, Value>> {
    if !path.is_file() { return Ok(HashMap::new()); }
    let db = read_only(path)?;
    let mut query = db.prepare("SELECT conversation_id, title, status, workspace_uris, last_modified_time FROM conversation_summaries ORDER BY last_modified_time DESC LIMIT ?")?;
    let rows = query.query_map([limit as i64], |r| {
        let folders = serde_json::from_str::<Value>(&text(&cell(r, 3)?)).unwrap_or(Value::Null);
        let status = if text(&cell(r, 2)?).to_uppercase().contains("RUNNING") { "running" } else { "completed" };
        Ok((text(&cell(r, 0)?), json!({"title": text(&cell(r, 1)?), "status": status, "cwd": file_uri(&text(&folders[0])), "last_modified_time": cell(r, 4)?})))
    })?;
    rows.collect()
}
fn file_uri(uri: &str) -> String {
    let Some(rest) = uri.strip_prefix("file://") else { return uri.into() };
    let decoded = crate::http::percent_decode(rest.strip_prefix('/').unwrap_or(rest));
    if rest.starts_with('/') { decoded.replace('/', "\\") } else { decoded }
}
/// Tool arguments may be JSON strings encoded a second time.
fn unwrapped(v: &Value) -> String {
    v.as_str().map(str::trim).filter(|s| s.len() >= 2 && s.starts_with('"') && s.ends_with('"')).and_then(|s| serde_json::from_str::<String>(s).ok()).unwrap_or_else(|| text(v))
}
fn first<'a>(v: &'a Value, keys: &[&str]) -> &'a Value { keys.iter().map(|k| &v[*k]).find(|v| truthy(v)).unwrap_or(&Value::Null) }
fn agy_command_result(content: &str) -> (Option<i64>, String) {
    let code = pattern!(r"Command exited with code (-?\d+)\.").captures(content).and_then(|m| m[1].parse().ok());
    let marker = "Command output:\n";
    let out = match content.find(marker) {
        Some(i) => content[i + marker.len()..].to_owned(),
        None => splitlines(content).into_iter().filter(|l| !l.starts_with("Created At:") && !l.starts_with("Completed At:")).collect::<Vec<_>>().join("\n").trim().to_owned(),
    };
    (code, clip(&out, 4000))
}
fn agy_transcript(path: &Path) -> Option<Value> {
    let (mut turns, mut pending, mut last) = (Vec::<Value>::new(), VecDeque::<Option<usize>>::new(), Value::Null);
    for rec in records(path)? {
        let ts = &rec["created_at"];
        if truthy(ts) { last = ts.clone(); }
        if rec["type"] == "USER_INPUT" {
            let raw = text(&rec["content"]);
            let prompt = pattern!(r"(?s)<USER_REQUEST>\s*(.*?)\s*</USER_REQUEST>").captures(raw.trim()).map_or(raw.trim().to_owned(), |m| m[1].trim().to_owned());
            let mut t = new_turn(format!("turn-{}", turns.len() + 1), ts, "completed");
            if let Some(m) = pattern!(r"(?i)\b(gemini-[a-z0-9.\-]+|claude-[a-z0-9.\-]+|gpt-[a-z0-9.\-]+)\b").captures(&prompt) { t["model"] = m[1].into(); }
            t["prompt"] = prompt.into();
            turns.push(t);
            pending.clear();
            continue;
        }
        if turns.is_empty() { turns.push(new_turn("turn-1".into(), ts, "completed")); }
        let t = turns.last_mut().unwrap();
        match rec["type"].as_str().unwrap_or("") {
            "PLANNER_RESPONSE" => {
                let (cached, output) = (int(&rec["cache_read_tokens"]), int(&rec["output_tokens"]));
                let input = int(&rec["input_tokens"]) + cached;
                if input != 0 || output != 0 { t["tokens"] = tokens(input, cached, output, 0, input + output); }
                let (thinking, content) = (text(&rec["thinking"]), text(&rec["content"]));
                let (thinking, content) = (thinking.trim(), content.trim());
                let calls = truthy(&rec["tool_calls"]);
                if !content.is_empty() {
                    if calls { push(t, "events", say(ts, head(content, 1200))); } else { t["final_message"] = content.into(); t["ended_at"] = ts.clone(); }
                } else if !thinking.is_empty() && !calls { push(t, "events", say(ts, head(thinking, 600))); }
                pending.clear();
                for call in rec["tool_calls"].as_array().into_iter().flatten().filter(|c| c.is_object()) {
                    let args = &call["args"];
                    let target = || clean_path(&unwrapped(first(args, &["Path", "TargetFile"])));
                    match call["name"].as_str().unwrap_or("") {
                        "run_command" => {
                            let mut cmd = unwrapped(first(args, &["CommandLine", "command"]));
                            if cmd.is_empty() { cmd = unwrapped(first(args, &["toolSummary"])); }
                            if cmd.is_empty() { cmd = "run_command".into(); }
                            t["cmd_count"] = (int(&t["cmd_count"]) + 1).into();
                            pending.push_back(Some(push(t, "events", command(ts, cmd))));
                        }
                        "edit_file" | "replace_file_content" | "multi_replace_file_content" => {
                            let file = target();
                            if file.is_empty() { continue; }
                            let diff = unified_diff(&unwrapped(first(args, &["Target", "TargetContent"])), &unwrapped(first(args, &["Replacement", "ReplacementContent"])), &file_name(&file), 8000);
                            change(t, ts, file, "update", diff);
                        }
                        "write_file" | "write_to_file" => {
                            let file = target();
                            if file.is_empty() { continue; }
                            let kind = if text(&args["Overwrite"]).eq_ignore_ascii_case("true") { "update" } else { "add" };
                            change(t, ts, file, kind, added_diff(&unwrapped(first(args, &["Content", "CodeContent"])), 160, 8000));
                        }
                        _ => pending.push_back(None),
                    }
                }
            }
            "GENERIC" => if let Some(Some(i)) = pending.pop_front() {
                let (code, out) = agy_command_result(&text(&rec["content"]));
                t["events"][i]["exit_code"] = json!(code.or((rec["status"] == "DONE").then_some(0)));
                t["events"][i]["output"] = out.into();
            },
            "ERROR_MESSAGE" => {
                let error = either(&[&rec["error"], &rec["content"]]);
                if !error.trim().is_empty() { push(t, "events", say(ts, &format!("[AGY Error] {}", head(error.trim(), 600)))); }
            }
            _ => {}
        }
    }
    for t in &mut turns { if !truthy(&t["ended_at"]) && truthy(&last) { t["ended_at"] = last.clone(); } finish(t); }
    (!turns.is_empty()).then_some(turns.into())
}
fn stream_tokens(u: &Value) -> Option<Value> {
    if !truthy(&u["total_tokens"]) && !truthy(&u["input_tokens"]) { return None; }
    let (input, cached, output, total) = (int(&u["input_tokens"]), int(&u["cache_read_tokens"]), int(&u["output_tokens"]), int(&u["total_tokens"]));
    Some(tokens(input.max(cached), cached, output, int(&u["thinking_tokens"]), if total == 0 { input + output } else { total }))
}
fn agy_stream(path: &Path, sent: &Value) -> Option<Value> {
    let started = &sent["started_at"];
    let (mut cid, mut cwd) = (text(&sent["session_id"]), clean_path(&text(&sent["target_root"])));
    let (mut model, effort) = (either(&[&sent["model"], &json!("agy-cli")]), text(&sent["effort"]));
    let (mut status, mut message, mut duration, mut used) = (either(&[&sent["status"], &json!("running")]), String::new(), Value::Null, Value::Null);
    let (mut t, mut steps) = (new_turn(String::new(), started, "running"), HashMap::<String, usize>::new());
    for rec in records(path)? {
        match rec["event"].as_str().unwrap_or("") {
            "init" => {
                if truthy(&rec["conversation_id"]) { cid = text(&rec["conversation_id"]); }
                if truthy(&rec["init"]["model"]) { model = text(&rec["init"]["model"]); }
                if truthy(&rec["init"]["cwd"]) { cwd = clean_path(&text(&rec["init"]["cwd"])); }
            }
            "step_update" => {
                let step = &rec["step_update"];
                if truthy(&step["conversation_id"]) { cid = text(&step["conversation_id"]); }
                if let Some(u) = stream_tokens(&step["usage"]) { used = u; }
                if step["step_type"] != "tool" { continue; }
                let key = (!step["step_index"].is_null()).then(|| step["step_index"].to_string());
                let seen = key.as_ref().and_then(|k| steps.get(k)).copied();
                let (info, args) = (&step["tool_info"], &step["tool_info"]["parameters"]);
                let at = match (step["tool_name"].as_str().unwrap_or(""), seen) {
                    ("run_command", _) => {
                        let i = seen.unwrap_or_else(|| {
                            t["cmd_count"] = (int(&t["cmd_count"]) + 1).into();
                            push(&mut t, "events", command(started, either(&[&args["CommandLine"], &args["command"], &json!("run_command")])))
                        });
                        let e = &mut t["events"][i];
                        if let Some(d) = step["duration_seconds"].as_f64() { e["duration_s"] = json!(round(d, 2)); }
                        if step["state"] == "DONE" { e["exit_code"] = 0.into(); }
                        if step["state"] == "ERROR" {
                            e["exit_code"] = 1.into();
                            if info["error"].is_object() { e["output"] = head(&either(&[&info["error"]["message"], &info["error"]["type"], &json!("Tool error")]), 2000).into(); }
                        }
                        i
                    }
                    (name @ ("edit_file" | "write_file" | "replace_file_content" | "write_to_file"), None) => {
                        let file = clean_path(&text(first(args, &["Path", "TargetFile"])));
                        if file.is_empty() { continue; }
                        let (kind, diff) = if matches!(name, "edit_file" | "replace_file_content") {
                            ("update", unified_diff(&text(first(args, &["Target", "TargetContent"])), &text(first(args, &["Replacement", "ReplacementContent"])), &file_name(&file), 8000))
                        } else { (if truthy(&args["Overwrite"]) { "update" } else { "add" }, added_diff(&text(first(args, &["Content", "CodeContent"])), 160, 8000)) };
                        change(&mut t, started, file, kind, diff)
                    }
                    _ => continue,
                };
                if let Some(k) = key { steps.insert(k, at); }
            }
            "result" => {
                let res = &rec["result"];
                if truthy(&res["conversation_id"]) { cid = text(&res["conversation_id"]); }
                message = text(&res["response"]);
                if let Some(d) = res["duration_seconds"].as_f64() { duration = json!(round(d, 1)); }
                if let Some(u) = stream_tokens(&res["usage"]) { used = u; }
                match text(&res["status"]).to_uppercase().as_str() { "SUCCESS" => status = "completed".into(), "ERROR" | "FAILED" => status = "failed".into(), _ => {} }
                if truthy(&res["denied_actions"]) && message.is_empty() {
                    let names = res["denied_actions"].as_array().into_iter().flatten().filter(|x| x.is_object()).map(|x| either(&[&x["display_name"], &x["action"]])).collect::<Vec<_>>().join(", ");
                    push(&mut t, "events", say(started, &format!("权限拦截: {names}")));
                }
            }
            _ => {}
        }
    }
    let modified = fs::metadata(path).ok().map_or(Value::Null, |m| json!(mtime(&m)));
    let (project, worktree, group) = project_of(&cwd);
    let lead = either(&[&sent["dispatcher_model"], &json!("Claude")]);
    let ended = if truthy(&sent["ended_at"]) { &sent["ended_at"] } else if status != "running" { &modified } else { &Value::Null };
    let turn = json!({"turn_id": either(&[&sent["dispatch_id"], &json!("turn-1")]), "dispatch_id": text(&sent["dispatch_id"]), "started_ms": millis(started), "started_fmt": local(started), "ended_fmt": local(ended),
        "duration_s": duration, "status": status, "model": model, "dispatcher_model": lead, "effort": effort, "cwd": cwd, "prompt": text(&sent["prompt_preview"]), "final_message": message,
        "events": t["events"], "files": t["files"], "cmd_count": t["cmd_count"], "tokens": used});
    Some(json!({"session_id": format!("agy:{}", either(&[&cid.into(), &sent["dispatch_id"], &json!("pending")])), "dispatch_ids": ids(&sent["dispatch_id"]), "direction": "claude_to_agy", "worker": "agy",
        "dispatcher": either(&[&sent["dispatcher"], &json!("claude")]), "title": text(&sent["task_name"]), "worktree": worktree, "report_path": text(&sent["report_path"]), "cwd": cwd, "group_cwd": group,
        "project": project, "model": model, "dispatcher_model": lead, "effort": effort, "updated_fmt": local(if truthy(&modified) { &modified } else { started }),
        "updated_ms": millis(&modified).or_else(|| millis(started)).unwrap_or(0), "tokens_used": int(&used["total"]), "status": status, "turns": [turn]}))
}

// ---- Claude sub-agents ----
fn claude_result(content: &Value) -> String {
    match content {
        Value::Array(items) => items.iter().filter_map(|i| i.as_str().map(str::to_owned).or_else(|| Some(text(&i["text"])).filter(|s| !s.is_empty()))).collect::<Vec<_>>().join("\n"),
        v => text(v),
    }
}
fn claude_subagent(path: &Path) -> Option<Value> {
    let meta = fs::read(path.with_extension("meta.json")).ok().and_then(|b| serde_json::from_str::<Value>(&String::from_utf8_lossy(&b)).ok()).unwrap_or_else(|| json!({}));
    let modified = mtime(&fs::metadata(path).ok()?);
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    let id = stem.strip_prefix("agent-").unwrap_or(&stem);
    let (mut cwd, mut model, mut prompt, mut message, mut stop, mut used) = (String::new(), String::new(), String::new(), String::new(), Value::Null, Value::Null);
    let (mut started, mut ended, mut t, mut commands) = (Value::Null, Value::Null, new_turn(String::new(), &Value::Null, "running"), HashMap::<String, usize>::new());
    for rec in records(path)? {
        let ts = &rec["timestamp"];
        if truthy(ts) { if !truthy(&started) { started = ts.clone(); } ended = ts.clone(); }
        if cwd.is_empty() { cwd = clean_path(&text(&rec["cwd"])); }
        let content = &rec["message"]["content"];
        match rec["type"].as_str().unwrap_or("") {
            "attachment" => {
                let a = &rec["attachment"];
                if a["type"] == "environment" && cwd.is_empty() { cwd = clean_path(&text(&a["snapshot"]["workingDirectory"])); }
                if a["type"] == "model" && model.is_empty() { model = text(&a["identity"]["modelId"]); }
            }
            "user" => {
                if let Some(s) = content.as_str().map(str::trim) { if prompt.is_empty() { prompt = s.into(); } }
                for block in content.as_array().into_iter().flatten() {
                    if block["type"] == "text" && prompt.is_empty() { prompt = text(&block["text"]).trim().into(); }
                    if block["type"] != "tool_result" { continue; }
                    if let Some(i) = commands.get(&text(&block["tool_use_id"])) {
                        t["events"][*i]["exit_code"] = (truthy(&block["is_error"]) as i64).into();
                        t["events"][*i]["output"] = clip(&claude_result(&block["content"]), 4000).into();
                    }
                }
            }
            "assistant" => {
                let m = &rec["message"];
                if truthy(&m["model"]) { model = text(&m["model"]); }
                if truthy(&m["stop_reason"]) { stop = m["stop_reason"].clone(); }
                let u = &m["usage"];
                let (cached, output) = (int(&u["cache_read_input_tokens"]), int(&u["output_tokens"]));
                let input = int(&u["input_tokens"]) + cached + int(&u["cache_creation_input_tokens"]);
                if input != 0 || output != 0 { used = tokens(input, cached, output, int(&u["output_tokens_details"]["thinking_tokens"]), input + output); }
                let Some(blocks) = content.as_array() else { continue };
                let calls = blocks.iter().any(|b| b["type"] == "tool_use");
                for block in blocks {
                    if block["type"] == "text" {
                        let said = text(&block["text"]);
                        let said = said.trim();
                        if said.is_empty() { continue; }
                        if m["stop_reason"] == "end_turn" || !calls { message = said.into(); } else { push(&mut t, "events", say(ts, head(said, 1200))); }
                    }
                    if block["type"] != "tool_use" { continue; }
                    let (args, file) = (&block["input"], clean_path(&text(&block["input"]["file_path"])));
                    let diff = |e: &Value, max| unified_diff(&text(&e["old_string"]), &text(&e["new_string"]), &file_name(&file), max);
                    match block["name"].as_str().unwrap_or("") {
                        "Bash" => {
                            t["cmd_count"] = (int(&t["cmd_count"]) + 1).into();
                            let i = push(&mut t, "events", command(ts, text(&args["command"])));
                            if truthy(&block["id"]) { commands.insert(text(&block["id"]), i); }
                        }
                        "Edit" if !file.is_empty() => { let d = diff(args, 8000); change(&mut t, ts, file, "update", d); }
                        "MultiEdit" if !file.is_empty() && truthy(&args["edits"]) => {
                            let d = args["edits"].as_array().into_iter().flatten().take(8).filter(|e| e.is_object()).map(|e| diff(e, 2000)).filter(|d| !d.is_empty()).collect::<Vec<_>>().join("\n");
                            change(&mut t, ts, file, "update", d);
                        }
                        "Write" if !file.is_empty() => { change(&mut t, ts, file, "add", added_diff(&text(&args["content"]), 160, 8000)); }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    if prompt.is_empty() && message.is_empty() && t["events"].as_array().is_some_and(Vec::is_empty) { return None; }
    let running = match meta.get("finished") { Some(f) => !truthy(f), None => stop != "end_turn" && message.is_empty() && now() - modified < 1800.0 };
    let status = if running { "running" } else { "completed" };
    if model.is_empty() { model = either(&[&meta["model"], &json!("claude-subagent")]); }
    let (lead, title, effort) = (either(&[&meta["pickedEffortModel"], &json!("Claude Opus")]), text(&meta["description"]), text(&meta["agentType"]));
    let (project, worktree, group) = project_of(&cwd);
    let turn = json!({"turn_id": format!("subagent-{id}"), "started_ms": millis(&started), "started_fmt": local(&started), "ended_fmt": if running { "-".into() } else { local(&ended) },
        "duration_s": seconds_between(&started, &ended), "status": status, "model": model, "dispatcher_model": lead, "effort": effort, "cwd": cwd, "prompt": if prompt.is_empty() { &title } else { &prompt },
        "final_message": message, "events": t["events"], "files": t["files"], "cmd_count": t["cmd_count"], "tokens": used});
    Some(json!({"session_id": format!("claude:{id}"), "raw_session_id": id, "dispatch_ids": [], "direction": "claude_to_claude", "worker": "claude", "dispatcher": "claude", "title": title, "worktree": worktree,
        "report_path": "", "cwd": cwd, "group_cwd": group, "project": project, "model": model, "dispatcher_model": lead, "effort": effort, "updated_fmt": local(&json!(modified)),
        "updated_ms": millis(&json!(modified)).unwrap_or(0), "tokens_used": int(&used["total"]), "status": status, "turns": [turn]}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn worktrees_group_under_their_repository() {
        assert_eq!(project_of(r"D:\workspace\demo-repo"), ("demo-repo".into(), "".into(), "D:/workspace/demo-repo".into()));
        assert_eq!(project_of(r"D:\workspace\demo-repo\.claude\worktrees\sec110"), ("demo-repo".into(), "sec110".into(), "D:/workspace/demo-repo".into()));
        assert_eq!((project_of(r"D:\").0, project_of("").0), ("unknown".into(), "unknown".into()));
    }
    #[test] fn repeated_changes_keep_one_entry_per_file() {
        let mut f = json!([]);
        for (p, k) in [(r"C:\a\x.rs", "add"), ("c:/a/b/../x.rs", "update"), (r"C:\a\y.rs", "update"), (r"C:\a\y.rs", "delete")] { remember_file(&mut f, p, k); }
        assert_eq!(f, json!([{"path": r"C:\a\x.rs", "kind": "add"}, {"path": r"C:\a\y.rs", "kind": "delete"}]));
    }
    #[test] fn file_uris_are_decoded() { assert_eq!((file_uri("file:///D:/a%20b/c"), file_uri("file://srv/x"), file_uri("x")), (r"D:\a b\c".into(), "srv/x".into(), "x".into())); }
    #[test] fn native_active_accounts_work_without_upstream() {
        let tmp = std::env::temp_dir().join(format!("xy-mon-test-{}", std::process::id()));
        let user = tmp.join("user");
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(user.join(".codex")).unwrap();
        let codex = Arc::new(crate::codex::Codex::new(&tmp, &user));
        let m = Monitor::new(0, &tmp, Some(codex), None);
        let acct = m.active_accounts();
        assert_eq!(acct, json!({"codex_email": "", "codex_plan": "", "agy_label": "", "agy_email": ""}));
        let _ = fs::remove_dir_all(&tmp);
    }
}
