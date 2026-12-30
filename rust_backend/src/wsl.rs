//! Agents inside WSL distributions. Opening a stopped distribution's files would start it, so only running ones are read;
//! what was found last stays on disk and keeps counting. Reading through `\\wsl.localhost` is slow and runs in the background.
use crate::{agents::{Agents, Rec}, py, sources::{parse_claude, parse_codex, walk, Call, Sources}};
use serde_json::{json, Value};
use std::{collections::{BTreeMap, HashSet}, fs, os::windows::process::CommandExt, path::{Path, PathBuf}, process::Command, sync::{Arc, Mutex}, time::{Duration, Instant}};

const RESCAN: Duration = Duration::from_secs(300);
type Found = BTreeMap<String, Vec<Rec>>;

#[derive(Default)]
struct State { loaded: bool, scanning: bool, at: Option<Instant>, calls: Arc<Vec<Rec>> }
/// `file` is `None` in tests: nothing is looked for then.
pub struct Wsl { file: Option<PathBuf>, state: Arc<Mutex<State>> }

impl Wsl {
    pub fn new(data: Option<&Path>) -> Self { Self { file: data.map(|d| d.join("wsl_usage_cache.json")), state: Arc::default() } }
    /// What is known now; a newer look starts behind it when the last one is old.
    pub fn calls(&self) -> Option<Arc<Vec<Rec>>> {
        let file = self.file.clone()?;
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !s.loaded { s.loaded = true; s.calls = Arc::new(flat(&load(&file))); }
        if !s.scanning && s.at.is_none_or(|t| t.elapsed() >= RESCAN) {
            s.scanning = true;
            let state = self.state.clone();
            std::thread::spawn(move || {
                let found = std::panic::catch_unwind(|| look(&file)).ok().flatten();
                let mut s = state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(v) = found { s.calls = Arc::new(v); }
                (s.scanning, s.at) = (false, Some(Instant::now()));
            });
        }
        (!s.calls.is_empty()).then(|| s.calls.clone())
    }
}

fn output(program: &str, args: &[&str]) -> Vec<u8> { Command::new(program).args(args).creation_flags(0x0800_0000).output().map(|o| o.stdout).unwrap_or_default() }
/// `wsl.exe` answers in UTF-16, newer versions in UTF-8 when asked to.
fn names(raw: &[u8]) -> Vec<String> {
    let text = if raw.contains(&0) { String::from_utf16_lossy(&raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()) } else { String::from_utf8_lossy(raw).into_owned() };
    text.lines().map(|l| l.trim_matches(['\u{feff}', '\0', ' ', '\r'])).filter(|l| usable(l)).map(str::to_owned).collect()
}
fn usable(name: &str) -> bool { !name.is_empty() && name.len() < 65 && !name.starts_with('.') && name.chars().all(|c| c.is_alphanumeric() || "-_. ".contains(c)) && !name.starts_with("docker-desktop") }
/// Names in the registry; asking there starts nothing and works without the WSL program.
fn registered(raw: &str) -> Vec<String> { raw.lines().filter(|l| l.contains("DistributionName")).filter_map(|l| l.split_once("REG_SZ")).map(|l| l.1.trim().to_owned()).filter(|n| usable(n)).collect() }

fn look(file: &Path) -> Option<Vec<Rec>> {
    let known = registered(&String::from_utf8_lossy(&output("reg", &["query", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss", "/s", "/v", "DistributionName"])));
    let mut all = load(file);
    if known.is_empty() && all.is_empty() { return None; }
    let running = if known.is_empty() { Vec::new() } else { names(&output("wsl.exe", &["--list", "--running", "--quiet"])) };
    let mut changed = false;
    // One that was removed stops counting, one that is only switched off does not.
    all.retain(|d, _| { let keep = known.contains(d); changed |= !keep; keep });
    for distro in running.iter().filter(|d| known.contains(d)) {
        let root = PathBuf::from(format!(r"\\wsl.localhost\{distro}"));
        let homes = fs::read_dir(root.join("home")).into_iter().flatten().flatten().map(|e| e.path()).chain([root.join("root")]);
        let calls: Vec<_> = homes.flat_map(|h| scan(&h)).collect();
        if !calls.is_empty() || root.join("etc").is_dir() { all.insert(distro.clone(), calls); changed = true; }
    }
    if changed { let _ = py::write_json(file, &store(&all)); }
    Some(flat(&all))
}

/// Every call of the agents that keep their files below one home folder.
fn scan(home: &Path) -> Vec<Rec> {
    let files = |dirs: &[&str]| { let mut out = Vec::new(); for d in dirs { walk(&d.split('/').fold(home.to_path_buf(), |p, x| p.join(x)), true, &|n| n.ends_with(".jsonl"), &mut out); } out };
    let mut out: Vec<Rec> = files(&[".claude/projects"]).iter().flat_map(|f| parse_claude(&f.0)).map(|c| (c.key, c.call)).collect();
    for (path, _) in files(&[".codex/sessions", ".codex/archived_sessions"]) {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        out.extend(parse_codex(&path).events.into_iter().enumerate().map(|(i, c)| (format!("{name}:{i}"), c)));
    }
    out.extend(Sources::pi_calls_of(&files(&[".pi/agent/sessions", ".omp/agent/sessions"])).into_iter().map(|c| (String::new(), c)));
    out.extend(Agents::new(home, None).all(0.0).into_iter().flat_map(|a| a.1).map(|c| (String::new(), c)));
    let mut seen = HashSet::new();
    out.retain(|r| r.0.is_empty() || seen.insert(r.0.clone()));
    out
}

fn flat(all: &Found) -> Vec<Rec> { all.values().flatten().cloned().collect() }
fn store(all: &Found) -> Value { all.iter().map(|(d, calls)| (d.clone(), calls.iter().map(|(_, c)| json!([c.ts, c.model, c.input, c.output, c.read, c.write])).collect::<Vec<_>>().into())).collect::<serde_json::Map<_, _>>().into() }
fn load(file: &Path) -> Found {
    let v: Value = fs::read(file).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let call = |r: &Value| Some((String::new(), Call { ts: r[0].as_f64()?, model: r[1].as_str()?.into(), input: r[2].as_i64()?, output: r[3].as_i64()?, read: r[4].as_i64()?, write: r[5].as_i64()?, ..Default::default() }));
    v.as_object().into_iter().flatten().map(|(d, calls)| (d.clone(), calls.as_array().into_iter().flatten().filter_map(call).collect())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn distribution_names() {
        let wide: Vec<u8> = "Ubuntu-24.04\r\ndocker-desktop\r\nMy Linux\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(names(&wide), ["Ubuntu-24.04", "My Linux"]);
        assert_eq!(names(b"Debian\n..\\evil\n"), ["Debian"]);
        assert_eq!(registered("HKEY_CURRENT_USER\\X\n    DistributionName    REG_SZ    Ubuntu\n    Other    REG_SZ    a"), ["Ubuntu"]);
    }
    #[test] fn one_home_is_read_and_survives_a_restart() {
        let home = std::env::temp_dir().join(format!("xy-wsl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let put = |f: &str, body: &str| { let p = home.join(f); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, body).unwrap(); };
        let line = r#"{"type":"assistant","timestamp":"2026-12-01T00:00:00Z","sessionId":"s","message":{"id":"m","model":"claude-opus-5-6","usage":{"input_tokens":3,"output_tokens":4}}}"#;
        put(".claude/projects/p/a.jsonl", line); put(".claude/projects/p/b.jsonl", line); // a resumed session repeats its calls
        put(".codex/sessions/2026/12/01/rollout-1.jsonl", concat!(r#"{"type":"turn_context","payload":{"model":"gpt-6"}}"#, "\n",
            r#"{"timestamp":"2026-12-01T00:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":10,"output_tokens":1},"last_token_usage":{"input_tokens":10,"output_tokens":1}}}}"#));
        put(".grok/sessions/w/s/updates.jsonl", r#"{"timestamp":1793540091,"params":{"update":{"sessionUpdate":"turn_completed","usage":{"inputTokens":7,"outputTokens":2}}}}"#);
        let sum = |c: &[Rec]| c.iter().map(|c| c.1.input + c.1.output).sum::<i64>();
        let calls = scan(&home);
        assert_eq!((calls.len(), sum(&calls)), (3, 27));
        let file = home.join("wsl_usage_cache.json");
        fs::write(&file, store(&Found::from([("Ubuntu".into(), calls)])).to_string()).unwrap();
        assert_eq!(sum(&flat(&load(&file))), 27);
        assert!(Wsl::new(None).calls().is_none());
        let _ = fs::remove_dir_all(&home);
    }
}
