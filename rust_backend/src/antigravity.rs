//! Antigravity usage, read only: the per-conversation cache that the Python service fills from the running
//! language server, completed with local transcripts that are newer than the cache.
//! Talking to the language server needs its session token and moves with the accounts in phase 5.
use crate::{monitor::read_only, py::{self, int, mtime, text, truthy}, sources::{refresh, Cache, Call}, stats::{alias, each, local, model_name, Window}};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{collections::{BTreeMap, HashMap}, fs::{self, Metadata}, path::{Path, PathBuf}, sync::{Mutex, OnceLock}};

/// Internal model ids without their `MODEL_` prefix. Ids the server reported later are in the cache file.
const IDS: [(&str, &str); 53] = [
    ("PLACEHOLDER_M417", "Gemini 4 Argon"), ("PLACEHOLDER_M418", "Gemini 4 Argon"), ("PLACEHOLDER_M419", "Gemini 4 Argon"), ("PLACEHOLDER_M421", "Gemini 4 Argon"),
    ("PLACEHOLDER_M525", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M526", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M527", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M528", "Gemini 4 Hydrogen"),
    ("PLACEHOLDER_M529", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M530", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M531", "Gemini 4 Hydrogen"), ("PLACEHOLDER_M532", "Gemini 4 Neon"),
    ("PLACEHOLDER_M533", "Gemini 4 Neon"), ("PLACEHOLDER_M534", "Gemini 4 Neon"), ("PLACEHOLDER_M535", "Gemini 4 Neon"), ("PLACEHOLDER_M537", "Gemini 4 Neon"),
    ("PLACEHOLDER_M668", "Gemini 4 Argon"), ("PLACEHOLDER_M669", "Orchestrator (Executor)"), ("PLACEHOLDER_M670", "Gemini 4 Carbon"), ("PLACEHOLDER_M400", "Claude Opus 5.5"),
    ("PLACEHOLDER_M401", "Claude Opus 5.5"), ("PLACEHOLDER_M402", "Claude Opus 5.5"), ("PLACEHOLDER_M403", "Claude Sonnet 5.5"), ("PLACEHOLDER_M404", "Claude Sonnet 5.5"),
    ("PLACEHOLDER_M405", "Claude Sonnet 5.5"), ("PLACEHOLDER_M318", "Gemini 3.8 Flash"), ("PLACEHOLDER_M319", "Gemini 3.8 Flash"), ("PLACEHOLDER_M320", "Gemini 3.8 Flash"),
    ("PLACEHOLDER_M322", "gemini-3.8-flash-tiered"), ("PLACEHOLDER_M298", "Gemini 3.7 Flash"), ("PLACEHOLDER_M299", "Gemini 3.7 Flash"), ("PLACEHOLDER_M300", "Gemini 3.7 Flash"),
    ("PLACEHOLDER_M301", "gemini-3.7-flash-tiered"), ("PLACEHOLDER_M71", "Gemini 3.6 Flash"), ("PLACEHOLDER_M72", "Gemini 3.6 Flash"), ("PLACEHOLDER_M73", "Gemini 3.6 Flash"),
    ("PLACEHOLDER_M196", "gemini-3.6-flash-tiered"), ("PLACEHOLDER_M84", "Gemini 3.5 Flash"), ("PLACEHOLDER_M20", "Gemini 3.5 Flash"), ("PLACEHOLDER_M187", "Gemini 3.5 Flash"),
    ("PLACEHOLDER_M198", "Gemini 3.5 Flash Lite"), ("PLACEHOLDER_M18", "Gemini 3 Flash"), ("PLACEHOLDER_M37", "Gemini 3.1 Pro"), ("PLACEHOLDER_M36", "Gemini 3.1 Pro"),
    ("PLACEHOLDER_M16", "Gemini 3.1 Pro"), ("PLACEHOLDER_M50", "Gemini 3.1 Flash Lite"), ("PLACEHOLDER_M21", "Gemini 3.1 Flash Image"), ("PLACEHOLDER_M26", "Claude Opus 4.6"),
    ("PLACEHOLDER_M35", "Claude Sonnet 4.6"), ("GOOGLE_GEMINI_2_5_PRO", "Gemini 2.5 Pro"), ("GOOGLE_GEMINI_2_5_FLASH", "Gemini 3.5 Flash Lite"), ("GOOGLE_GEMINI_2_5_FLASH_LITE", "Gemini 3.5 Flash Lite"),
    ("OPENAI_GPT_OSS_120B_MEDIUM", "GPT-OSS 120B"),
];
const SLUGS: [(&str, &str); 27] = [
    ("gemini-4-neon", "Gemini 4 Neon"), ("gemini-4-argon", "Gemini 4 Argon"), ("gemini-4-hydrogen", "Gemini 4 Hydrogen"), ("gemini-4-hydrogen-tiered", "Gemini 4 Hydrogen"),
    ("gemini-4-carbon", "Gemini 4 Carbon"), ("gemini-helium", "Gemini 4 Helium"), ("gemini-4-helium", "Gemini 4 Helium"), ("gemini-helium-tiered", "Gemini 4 Helium"),
    ("gemini-4-helium-tiered", "Gemini 4 Helium"), ("gemini-3-8-flash", "Gemini 3.8 Flash"), ("gemini-3.8-flash", "Gemini 3.8 Flash"), ("gemini-3-7-flash", "Gemini 3.7 Flash"),
    ("gemini-3.7-flash", "Gemini 3.7 Flash"), ("claude-opus-5-6", "Claude Opus 5.6"), ("claude-opus-5.6", "Claude Opus 5.6"), ("claude-sonnet-5-6", "Claude Sonnet 5.6"),
    ("claude-sonnet-5.6", "Claude Sonnet 5.6"), ("claude-opus-5-5", "Claude Opus 5.5"), ("claude-opus-5.5", "Claude Opus 5.5"), ("claude-sonnet-5-5", "Claude Sonnet 5.5"),
    ("claude-sonnet-5.5", "Claude Sonnet 5.5"), ("claude-haiku-5-5", "Claude Haiku 5.5"), ("claude-haiku-5.5", "Claude Haiku 5.5"), ("claude-opus-4-6", "Claude Opus 4.6"),
    ("claude-opus-4.6", "Claude Opus 4.6"), ("claude-sonnet-4-6", "Claude Sonnet 4.6"), ("claude-sonnet-4.6", "Claude Sonnet 4.6"),
];
type Row = [i64; 4]; // calls, input, output, cache read
pub struct Names(HashMap<String, String>);

impl Names {
    fn new(cache: &Value) -> Self {
        let mut map: HashMap<_, _> = IDS.iter().map(|(k, v)| (format!("MODEL_{k}"), v.to_string())).collect();
        for (k, v) in cache["_model_map"].as_object().into_iter().flatten() {
            let name = model_name(v.as_str().unwrap_or(""));
            if name.is_empty() || (k == "MODEL_PLACEHOLDER_M669" && name != "Orchestrator (Executor)") { continue; }
            map.insert(k.clone(), name);
        }
        Self(map)
    }
    pub fn resolve(&self, id: &str) -> String {
        if id.is_empty() { return "Gemini (Antigravity)".into(); }
        if let Some(name) = self.0.get(id) { return model_name(name); }
        if id.starts_with("MODEL_") { return format!("Gemini ({})", id.rsplit('_').next().unwrap_or("")); }
        static EFFORT: OnceLock<Regex> = OnceLock::new();
        let effort = EFFORT.get_or_init(|| Regex::new(r"(?i)-(?:minimal|min|low|medium|med|high|xhigh|max|maximum|thinking|reasoning)$").unwrap());
        let full = id.trim();
        let mut slug = full;
        for _ in 0..3 {
            let shorter = effort.find(slug).map_or(slug, |m| slug[..m.start()].trim());
            if shorter.is_empty() || shorter == slug { break; }
            slug = shorter;
        }
        let known = alias(&full.to_lowercase()).or_else(|| SLUGS.iter().find(|s| s.0 == slug.to_lowercase()).map(|s| s.1.into()));
        model_name(known.as_deref().unwrap_or(full))
    }
}
fn seconds(v: &str) -> f64 { if v.starts_with("0001-") { 0.0 } else { py::time(&v.into()).map_or(0.0, |d| d.timestamp_micros() as f64 / 1e6) } }
fn row(v: &Value) -> Option<Row> { v.as_array().filter(|a| a.len() >= 4).map(|a| std::array::from_fn(|i| int(&a[i]))) }
fn sum(into: &mut Row, part: Row) { for (a, b) in into.iter_mut().zip(part) { *a += b } }
/// Transcripts of the desktop app come before those of the CLI.
fn transcript(roots: &[PathBuf; 2], id: &str) -> Option<(PathBuf, Metadata, bool)> {
    roots.iter().zip([false, true]).find_map(|(root, cli)| { let p = root.join(id).join(".system_generated").join("logs").join("transcript.jsonl"); fs::metadata(&p).ok().map(|m| (p, m, cli)) })
}
/// Model per conversation from the CLI logs, later logs win.
fn cli_models(root: &Path) -> HashMap<String, String> {
    static RE: OnceLock<[Regex; 4]> = OnceLock::new();
    let [model, started, resumed, unknown] = RE.get_or_init(|| [r#"model="([^"]+)""#, r#"conversationID="([0-9a-f-]{36})""#, r"conversation=([0-9a-f-]{36})", r"Model ID (\S+) not in local config"].map(|r| Regex::new(r).unwrap()));
    let mut files: Vec<_> = fs::read_dir(root.join("log")).into_iter().flatten().flatten().filter(|e| { let n = e.file_name().to_string_lossy().into_owned(); n.starts_with("cli-") && n.ends_with(".log") }).map(|e| e.path()).chain([root.join("cli.log")])
        .filter_map(|p| Some((mtime(&fs::metadata(&p).ok()?), p))).collect();
    files.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut out = HashMap::new();
    for (_, path) in files {
        let mut current = None;
        for line in String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).lines() {
            let get = |r: &Regex| r.captures(line).map(|c| c[1].to_owned());
            let conversation = if line.contains("Print mode: starting") { current = get(model).or(current); get(started) }
                else if line.contains("Print mode: conversation=") { get(resumed) }
                else { if line.contains("Model ID ") { current = get(unknown).or(current); } None };
            if let (Some(id), Some(m)) = (conversation, &current) { out.insert(id, m.clone()); }
        }
    }
    out
}

/// Usage record of a transcript with the size and time it was read at; `None` when it holds no usage.
type Records = Mutex<HashMap<PathBuf, ((u64, i64), Option<Value>)>>;
pub struct Antigravity { root: PathBuf, cache: PathBuf, parsed: Cache<Vec<Call>>, records: Records }
impl Antigravity {
    pub fn new(user: &Path, data: &Path) -> Self { Self { root: user.join(".gemini"), cache: data.join("antigravity_agg.json"), parsed: Cache::default(), records: Records::default() } }
    /// Conversation id to usage record, in the format of the cache file.
    fn conversations(&self) -> (Map<String, Value>, Names) {
        let mut cache = self.stored();
        let names = Names::new(&cache);
        let homes = ["antigravity", "antigravity-cli"].map(|n| self.root.join(n));
        let brains = [homes[0].join("brain"), homes[1].join("brain")];
        let mut known = BTreeMap::<String, String>::new(); // id to last change
        for home in &homes {
            let path = home.join("conversation_summaries.db");
            if !path.exists() { continue; }
            let _ = read_only(&path).and_then(|db| each(&db, "SELECT conversation_id, last_modified_time FROM conversation_summaries", &[0i64; 0], |r| {
                let get = |i| r.get::<_, Option<String>>(i).ok().flatten().unwrap_or_default();
                let (id, changed) = (get(0), Some(get(1)).filter(|t| !t.starts_with("0001-")).unwrap_or_default());
                if id.is_empty() { return; }
                let old = known.entry(id).or_insert_with(|| changed.clone());
                if seconds(&changed) > seconds(old) { *old = changed; }
            }));
        }
        for brain in &brains { for e in fs::read_dir(brain).into_iter().flatten().flatten() {
            let id = e.file_name().to_string_lossy().into_owned();
            let Ok(m) = fs::metadata(e.path().join(".system_generated").join("logs").join("transcript.jsonl")) else { continue };
            let iso = chrono::DateTime::from_timestamp(mtime(&m) as i64, 0).map_or(String::new(), |d| d.format("%Y-%m-%d %H:%M:%S+00:00").to_string());
            let old = known.entry(id).or_insert_with(|| iso.clone());
            if old.is_empty() || mtime(&m) > seconds(old) + 5.0 { *old = iso; }
        } }
        let mut cli = None;
        // Conversations missing from the cache file would otherwise be read in full on every request.
        let mut read = self.records.lock().unwrap_or_else(|e| e.into_inner());
        let records = cache.as_object_mut().expect("checked above");
        for (id, changed) in known {
            let old = records.get(&id).cloned().unwrap_or_default();
            let file = transcript(&brains, &id);
            let key = file.as_ref().map(|f| json!([f.1.len(), mtime(&f.1) as i64]));
            let current = if !truthy(&old) { false } else if old["source"] == "transcript" {
                let complete = old["byday"].as_object().is_none_or(|d| d.len() <= 1) || old.get("byday_models").is_some();
                complete && key.as_ref().map_or(old["mtime"] == changed.as_str(), |k| *k == old["tr_key"])
            } else { !changed.is_empty() && old["mtime"] == changed.as_str() && file.as_ref().is_none_or(|f| mtime(&f.1) <= seconds(&changed) + 60.0) };
            let (false, Some((path, meta, is_cli))) = (current, file) else { continue };
            let fallback = || heaviest(&old["models"]).unwrap_or_else(|| if is_cli {
                cli.get_or_insert_with(|| cli_models(&homes[1])).get(&id).cloned().unwrap_or_else(|| "Gemini (Antigravity)".into())
            } else { Some(self.selected()).filter(|m| !m.is_empty()).unwrap_or_else(|| "(unknown)".into()) });
            let stamp = (meta.len(), mtime(&meta) as i64);
            let record = match read.get(&path) {
                Some((seen, record)) if *seen == stamp => record.clone(),
                _ => { let record = read_transcript(&path, fallback); read.insert(path, (stamp, record.clone())); record }
            };
            if let Some(record) = record { records.insert(id, record); }
        }
        (std::mem::take(records), names)
    }
    fn stored(&self) -> Value { fs::read(&self.cache).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({})) }
    /// Single calls from the transcripts written since then.
    pub fn calls(&self, since: f64) -> Vec<Call> {
        let homes = ["antigravity", "antigravity-cli"].map(|n| self.root.join(n));
        let files: Vec<_> = homes.iter().flat_map(|h| fs::read_dir(h.join("brain")).into_iter().flatten().flatten())
            .filter_map(|e| { let p = e.path().join(".system_generated").join("logs").join("transcript.jsonl"); let m = fs::metadata(&p).ok()?; Some((p, m)) }).collect();
        let shared = OnceLock::new();
        let parse = |path: &Path| {
            let (stored, names, cli) = shared.get_or_init(|| { let v = self.stored(); let names = Names::new(&v); (v, names, cli_models(&homes[1])) });
            let id = path.ancestors().nth(3).and_then(Path::file_name).map_or(String::new(), |n| n.to_string_lossy().into_owned());
            let model = heaviest(&stored[&id]["models"]).filter(|m| !m.is_empty()).unwrap_or_else(|| if path.starts_with(&homes[1]) { cli.get(&id).cloned().unwrap_or_else(|| "Gemini (Antigravity)".into()) } else { self.selected() });
            let model = names.resolve(&model);
            String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).lines().filter(|l| l.contains("PLANNER_RESPONSE")).filter_map(|l| serde_json::from_str::<Value>(l).ok()).filter(|d| d["type"] == "PLANNER_RESPONSE").filter_map(|d| {
                let own = d["model"].as_str().filter(|m| !m.trim().is_empty());
                Some(Call { ts: py::time(&d["created_at"])?.timestamp() as f64, model: own.map_or_else(|| model.clone(), |m| names.resolve(m)), input: int(&d["input_tokens"]), output: int(&d["output_tokens"]), read: int(&d["cache_read_tokens"]),
                    session: id.clone(), failed: d["status"] == "ERROR", ..Default::default() })
            }).collect()
        };
        refresh(&self.parsed, &files, Some(since), parse).iter().flat_map(|f| f.2.iter()).filter(|c| c.ts >= since).cloned().collect()
    }
    /// Calls, input, output and cache reads per local day, from `first` on.
    pub fn days(&self, first: &str) -> Vec<(String, Row)> {
        let mut out = Vec::<(String, Row)>::new();
        for (_, c) in self.conversations().0.iter().filter(|(id, c)| !id.starts_with('_') && c.is_object()) {
            for (day, r) in c["byday"].as_object().into_iter().flatten().filter(|d| d.0.as_str() >= first).filter_map(|d| Some((d.0, row(d.1)?))) {
                match out.iter_mut().find(|o| o.0 == *day) { Some(o) => sum(&mut o.1, r), None => out.push((day.clone(), r)) }
            }
        }
        out
    }
    /// The model currently chosen in the desktop app.
    fn selected(&self) -> String {
        let state = fs::read(self.root.join("antigravity").join("antigravity_state.pbtxt")).unwrap_or_default();
        String::from_utf8_lossy(&state).lines().filter(|l| l.contains("last_selected_agent_model:")).filter_map(|l| l.split_once(':')).map(|l| l.1.trim().to_owned()).find(|m| !m.is_empty()).unwrap_or_default()
    }
    /// Calls, input, output and cache reads per model; `None` without any conversation. Windows count whole local days.
    pub fn models(&self, window: Window) -> Option<Vec<(String, Row)>> {
        let (records, names) = self.conversations();
        if records.is_empty() { return None; }
        let [first, last] = [window.since, window.until].map(|t| t.map(|t| local(t, "%Y-%m-%d")));
        let inside = |day: &str| first.as_deref().is_none_or(|f| day >= f) && last.as_deref().is_none_or(|l| day <= l);
        let limited = first.is_some() || last.is_some();
        let mut out = Vec::<(String, Row)>::new();
        let mut put = |id: &str, part: Row| { let name = names.resolve(id); match out.iter_mut().find(|m| m.0 == name) { Some(m) => sum(&mut m.1, part), None => out.push((name, part)) } };
        for (_, c) in records.iter().filter(|(id, c)| !id.starts_with('_') && c.is_object()) {
            let calls = match int(&c["calls"]) { 0 => 1, n => n };
            let mut ratio = 1.0;
            if limited {
                let asked: i64 = c["byday"].as_object().into_iter().flatten().filter(|d| inside(d.0)).filter_map(|d| row(d.1)).map(|r| r[0]).sum();
                if asked == 0 { continue; }
                ratio = asked as f64 / calls as f64;
                if let Some(days) = c["byday_models"].as_object() {
                    for (id, v) in days.iter().filter(|d| inside(d.0)).filter_map(|d| d.1.as_object()).flatten() { if let Some(r) = row(v) { put(id, r); } }
                    continue;
                }
            }
            // Older records only have totals per conversation; split them by share of calls.
            for (id, v) in c["models"].as_object().into_iter().flatten() {
                let part = match row(v) { Some(r) => r, None => {
                    let Some(n) = v.as_f64() else { continue };
                    let share = |k: &str| (int(&c[k]) as f64 * (n / calls as f64)) as i64;
                    [n as i64, share("input"), share("output"), share("cache_read")]
                } };
                put(id, part.map(|x| (x as f64 * ratio) as i64));
            }
        }
        Some(out)
    }
}
/// The model with the most calls; the first one wins a tie.
fn heaviest(models: &Value) -> Option<String> {
    let weight = |v: &Value| int(v.get(0).unwrap_or(v));
    models.as_object()?.iter().fold(None::<(&String, i64)>, |best, (k, v)| match best { Some(b) if b.1 >= weight(v) => Some(b), _ => Some((k, weight(v))) }).map(|b| b.0.clone())
}
fn read_transcript(path: &Path, fallback: impl FnOnce() -> String) -> Option<Value> {
    let raw = fs::read(path).ok()?;
    let (mut calls, mut total) = (0, [0i64; 4]);
    let (mut days, mut models, mut both) = (Vec::<(String, Row)>::new(), Vec::<(String, Row)>::new(), Vec::<(String, Vec<(String, Row)>)>::new());
    let (mut fallback, mut default) = (Some(fallback), String::new());
    fn put(list: &mut Vec<(String, Row)>, key: &str, part: Row) { match list.iter_mut().find(|r| r.0 == key) { Some(r) => sum(&mut r.1, part), None => list.push((key.into(), part)) } }
    for line in String::from_utf8_lossy(&raw).lines().filter(|l| l.contains("PLANNER_RESPONSE")) {
        let Ok(d) = serde_json::from_str::<Value>(line) else { continue };
        let part = [1, int(&d["input_tokens"]), int(&d["output_tokens"]), int(&d["cache_read_tokens"])];
        if d["type"] != "PLANNER_RESPONSE" || part[1..] == [0; 3] { continue; }
        calls += 1;
        sum(&mut total, part);
        let mut model = d["model"].as_str().unwrap_or("").trim().to_owned();
        if model.is_empty() { if let Some(f) = fallback.take() { default = f(); } model = default.clone(); }
        put(&mut models, &model, part);
        let created = text(&d["created_at"]);
        let day = py::time(&d["created_at"]).map_or_else(|| py::head(&created, 10).to_owned(), |t| local(t.timestamp() as f64, "%Y-%m-%d"));
        if day.is_empty() { continue; }
        put(&mut days, &day, part);
        match both.iter_mut().find(|b| b.0 == day) { Some(b) => put(&mut b.1, &model, part), None => both.push((day, vec![(model, part)])) }
    }
    let object = |rows: Vec<(String, Row)>| rows.into_iter().map(|(k, r)| (k, json!(r))).collect::<Map<_, _>>();
    (calls > 0).then(|| json!({"calls": calls, "input": total[1], "output": total[2], "cache_read": total[3], "byday": object(days), "models": object(models),
        "byday_models": both.into_iter().map(|(d, m)| (d, Value::Object(object(m)))).collect::<Map<_, _>>()}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn resolves_helium_and_claude_variants() {
        let names = Names::new(&json!({}));
        for raw in ["gemini-helium-high", "gemini-helium-xhigh", "gemini-helium-low", "gemini-helium-medium", "gemini-4-helium", "Orchestrator (Helium)", "Gemini Helium (High)"] {
            assert_eq!(names.resolve(raw), "Gemini 4 Helium", "{raw}");
        }
        assert_eq!(names.resolve("claude-opus-5-6"), "Claude Opus 5.6");
        assert_eq!(names.resolve("claude-sonnet-5-6"), "Claude Sonnet 5.6");
    }
}
