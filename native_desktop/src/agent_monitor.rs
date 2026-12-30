//! Rich view-model & state controller for Page 1 (`实时监控`, mirroring webui/agent_monitor.js).
use crate::{
    MainWindow, MonitorDiffLine, MonitorEventView, MonitorFileChip, MonitorProjectGroup,
    MonitorSessionItem, MonitorState, MonitorTurnView,
};
use serde_json::Value;
use slint::{Global, Model};
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
};

thread_local! {
    static MONITOR_CACHE: RefCell<MonitorStore> = RefCell::new(MonitorStore::default());
}

#[derive(Default)]
struct MonitorStore {
    raw: Value,
    expanded: HashSet<String>,
    toggled_traces: HashMap<String, bool>,
    collapsed_projects: HashSet<String>,
    last_turn_key: String,
    active_sid: String,
    active_worker: String,
    active_cwd: String,
    intervene_status: String,
}

pub fn on_loaded(ui: &MainWindow, raw: &Value) {
    MONITOR_CACHE.with(|cell| {
        cell.borrow_mut().raw = raw.clone();
    });
    sync_view(ui);
}

pub fn toggle_expand(ui: &MainWindow, key: &str, default_open: bool, is_trace: bool) {
    MONITOR_CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if is_trace {
            let cur = s.toggled_traces.get(key).copied().unwrap_or(default_open);
            s.toggled_traces.insert(key.to_owned(), !cur);
        } else if s.expanded.contains(key) {
            s.expanded.remove(key);
        } else {
            s.expanded.insert(key.to_owned());
        }
    });
    sync_view(ui);
}

pub fn toggle_project(ui: &MainWindow, key: &str) {
    MONITOR_CACHE.with(|cell| {
        let mut s = cell.borrow_mut();
        if !s.collapsed_projects.remove(key) {
            s.collapsed_projects.insert(key.to_owned());
        }
    });
    sync_view(ui);
}

pub fn select_session(ui: &MainWindow, sid: &str) {
    ui.set_agent_follow(false);
    ui.set_selected_key(sid.into());
    if let Some(row) = ui.get_session_rows().iter().find(|r| r.key == sid) {
        ui.set_detail_title(row.title);
        ui.set_detail(row.detail);
    }
    sync_view(ui);
}

fn sanitize_cmd_header(raw: &str) -> String {
    let mut flat = String::with_capacity(raw.len().min(160));
    let mut prev_space = true;
    for ch in raw.chars() {
        let c = if matches!(ch, '\r' | '\n' | '\t') { ' ' } else { ch };
        if c == ' ' {
            if !prev_space {
                flat.push(' ');
                prev_space = true;
            }
        } else {
            flat.push(c);
            prev_space = false;
        }
        if flat.chars().count() >= 141 {
            break;
        }
    }
    let trimmed = flat.trim_end();
    if trimmed.chars().count() > 140 {
        let head: String = trimmed.chars().take(140).collect();
        format!("{head}…")
    } else {
        trimmed.to_owned()
    }
}

pub fn send_intervention(ui: &MainWindow, mode: i32, raw_text: &str) {
    let trimmed = raw_text.trim();
    if trimmed.is_empty() {
        MONITOR_CACHE.with(|cell| {
            cell.borrow_mut().intervene_status = "请先输入干预指令".to_owned();
        });
        MonitorState::get(ui).set_intervene_status("请先输入干预指令".into());
        return;
    }

    let prompt = if mode == 1 {
        format!("[纠正方向] {trimmed}")
    } else {
        trimmed.to_owned()
    };

    if ui.get_demo() {
        let updated = MONITOR_CACHE.with(|cell| {
            let mut store = cell.borrow_mut();
            let sid = store.active_sid.clone();
            let Some(arr) = store.raw["sessions"].as_array_mut() else {
                return false;
            };
            let target = if sid.is_empty() {
                arr.first_mut()
            } else {
                arr.iter_mut()
                    .find(|s| s["session_id"].as_str() == Some(sid.as_str()))
            };
            let Some(sess) = target else { return false };
            let next_idx = sess["turns"].as_array().map_or(1, |v| v.len() + 1);
            let turn = serde_json::json!({
                "turn_id": format!("intervene-{next_idx}"),
                "started_fmt": "刚刚",
                "duration_s": 0.4,
                "status": "completed",
                "prompt": prompt,
                "events": [{"kind": "commentary", "text": "已接收人工干预指令并记录在本会话时间轴。"}],
                "final_message": "演示模式：人工干预指令已追加到当前会话。",
            });
            if let Some(turns) = sess["turns"].as_array_mut() {
                turns.push(turn);
            } else {
                sess["turns"] = serde_json::json!([turn]);
            }
            store.intervene_status = "演示模式：已记录人工干预指令".to_owned();
            true
        });
        if updated {
            MonitorState::get(ui).set_intervene_text(Default::default());
            sync_view(ui);
        }
        return;
    }

    let (sid, worker, cwd) = MONITOR_CACHE.with(|cell| {
        let s = cell.borrow();
        (
            s.active_sid.clone(),
            s.active_worker.clone(),
            s.active_cwd.clone(),
        )
    });
    if sid.is_empty() {
        MonitorState::get(ui).set_intervene_status("请先在左侧选择一个会话".into());
        return;
    }

    let mut cmd = match worker.as_str() {
        "codex" => {
            let mut c = std::process::Command::new("codex");
            c.args(["exec", "resume", &sid, &prompt]);
            c
        }
        "claude" => {
            let mut c = std::process::Command::new("claude");
            c.args(["--resume", &sid, "-p", &prompt]);
            c
        }
        _ => {
            let msg = "当前 Worker 暂不支持 CLI 远程续接，请在对应窗口操作".to_owned();
            MONITOR_CACHE.with(|cell| cell.borrow_mut().intervene_status = msg.clone());
            MonitorState::get(ui).set_intervene_status(msg.into());
            return;
        }
    };
    if !cwd.is_empty() && std::path::Path::new(&cwd).is_dir() {
        cmd.current_dir(&cwd);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    match cmd.spawn() {
        Ok(child) => {
            let status = format!("已派发干预指令至 {worker} (PID {})", child.id());
            MONITOR_CACHE.with(|cell| cell.borrow_mut().intervene_status = status.clone());
            let ms = MonitorState::get(ui);
            ms.set_intervene_text(Default::default());
            ms.set_intervene_status(status.into());
            ui.invoke_refresh();
        }
        Err(e) => {
            let status = format!("派发失败：{e}");
            MONITOR_CACHE.with(|cell| cell.borrow_mut().intervene_status = status.clone());
            MonitorState::get(ui).set_intervene_status(status.into());
        }
    }
}

pub fn abort_session(ui: &MainWindow) {
    if ui.get_demo() {
        MONITOR_CACHE.with(|cell| {
            let mut store = cell.borrow_mut();
            let sid = store.active_sid.clone();
            if let Some(arr) = store.raw["sessions"].as_array_mut() {
                if let Some(sess) = arr
                    .iter_mut()
                    .find(|s| s["session_id"].as_str() == Some(sid.as_str()))
                {
                    if let Some(last) = sess["turns"].as_array_mut().and_then(|v| v.last_mut()) {
                        last["status"] = serde_json::json!("aborted");
                    }
                    sess["status"] = serde_json::json!("aborted");
                }
            }
            store.intervene_status = "演示模式：已标记中止".to_owned();
        });
        sync_view(ui);
        return;
    }
    let msg = "请在原终端窗口或进程管理中止运行中的会话".to_owned();
    MONITOR_CACHE.with(|cell| cell.borrow_mut().intervene_status = msg.clone());
    MonitorState::get(ui).set_intervene_status(msg.into());
}

fn str_val<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}

fn rel_path(full: &str, cwd: &str) -> String {
    if cwd.is_empty() || full.is_empty() {
        return full.to_owned();
    }
    let nf = full.replace('\\', "/");
    let nc = cwd.replace('\\', "/");
    let nc = nc.trim_end_matches('/');
    let prefix = format!("{}/", nc.to_lowercase());
    if nf.to_lowercase().starts_with(&prefix) {
        nf[nc.len() + 1..].to_owned()
    } else {
        full.to_owned()
    }
}

fn fmt_dur(secs: f64) -> String {
    if !secs.is_finite() {
        return String::new();
    }
    let s = secs.max(0.0).floor() as u64;
    let m = s / 60;
    let r = s % 60;
    if m > 0 {
        format!("{m}分{r:02}秒")
    } else {
        format!("{r}秒")
    }
}

fn fmt_clock(ts: &str) -> String {
    if ts.is_empty() || ts == "-" {
        return String::new();
    }
    let chars: Vec<char> = ts.chars().collect();
    if chars.len() >= 16 {
        chars[5..16].iter().collect()
    } else {
        ts.to_owned()
    }
}

fn fmt_compact_tok(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1000 {
        format!("{:.1}k", n as f64 / 1000.0)
    } else {
        n.to_string()
    }
}

fn mask_email(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let Some((local, dom)) = trimmed.split_once('@') else {
        let head: String = trimmed.chars().take(2).collect();
        return format!("{head}•••");
    };
    let head: String = local.chars().take(2).collect();
    format!("{head}•••@{dom}")
}

fn worker_meta(w: &str) -> (i32, &'static str, &'static str) {
    match w {
        "agy" => (2, "AGY", "AGY"),
        "claude" => (3, "Sonnet", "Sonnet 子代理"),
        "codex" => (1, "Codex", "Codex"),
        _ => (4, "Agent", "外部 Agent"),
    }
}

fn dispatcher_name(sess: &Value) -> &'static str {
    let disp = str_val(sess, "dispatcher");
    let dir = str_val(sess, "direction");
    if disp == "antigravity" || dir == "ag_to_codex" {
        "Antigravity"
    } else {
        "Claude"
    }
}

fn project_group_info(sess: &Value) -> (String, String) {
    let raw = ["group_cwd", "cwd", "project"]
        .iter()
        .map(|k| str_val(sess, k).trim())
        .find(|s| !s.is_empty())
        .unwrap_or("未归类工程");
    let clean = raw.replace('\\', "/");
    let clean_trim = clean.trim_end_matches('/');
    let label = clean_trim
        .rsplit('/')
        .find(|p| !p.is_empty())
        .unwrap_or(raw)
        .to_owned();
    (raw.to_owned(), label)
}

fn session_matches(sess: &Value, source: i32, query: &str) -> bool {
    let wk = if str_val(sess, "worker").is_empty() {
        "codex"
    } else {
        str_val(sess, "worker")
    };
    let (w_code, ..) = worker_meta(wk);
    if source != 0 && w_code != source {
        return false;
    }
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    let mut parts: Vec<&str> = vec![
        str_val(sess, "title"),
        str_val(sess, "worktree"),
        wk,
        str_val(sess, "project"),
        str_val(sess, "cwd"),
        str_val(sess, "model"),
    ];
    for t in sess["turns"].as_array().into_iter().flatten() {
        parts.push(str_val(t, "prompt"));
        parts.push(str_val(t, "final_message"));
    }
    parts.join(" ").to_lowercase().contains(&needle)
}

fn parse_diff_lines(diff: &str) -> Vec<MonitorDiffLine> {
    if diff.trim().is_empty() {
        return vec![MonitorDiffLine {
            text: "(无 diff)".into(),
            kind: 0,
        }];
    }
    diff.lines()
        .take(180)
        .map(|ln| {
            let kind = if ln.starts_with("@@") {
                3
            } else if ln.starts_with('+') && !ln.starts_with("+++") {
                1
            } else if ln.starts_with('-') && !ln.starts_with("---") {
                2
            } else {
                0
            };
            MonitorDiffLine {
                text: ln.into(),
                kind,
            }
        })
        .collect()
}

pub fn sync_view(ui: &MainWindow) {
    let source = ui.get_agent_source();
    let query = ui.get_agent_query().to_string();
    let selected_key = ui.get_selected_key().to_string();

    MONITOR_CACHE.with(|cell| {
        let mut store = cell.borrow_mut();
        let raw = &store.raw;
        let all_sessions = raw["sessions"].as_array().cloned().unwrap_or_default();

        let ms = MonitorState::get(ui);

        // Header KPI & Quota / Account chips
        let total = raw["counts"]["total"]
            .as_u64()
            .unwrap_or(all_sessions.len() as u64);
        let running = raw["counts"]["running"]
            .as_u64()
            .unwrap_or_else(|| {
                all_sessions
                    .iter()
                    .filter(|s| s["status"].as_str() == Some("running"))
                    .count() as u64
            });
        let codex_cnt = raw["counts"]["codex"]
            .as_u64()
            .unwrap_or_else(|| {
                all_sessions
                    .iter()
                    .filter(|s| s["worker"].as_str().unwrap_or("codex") == "codex")
                    .count() as u64
            });
        let agy_cnt = raw["counts"]["agy"]
            .as_u64()
            .unwrap_or_else(|| {
                all_sessions
                    .iter()
                    .filter(|s| s["worker"].as_str() == Some("agy"))
                    .count() as u64
            });
        let claude_cnt = raw["counts"]["claude"]
            .as_u64()
            .unwrap_or_else(|| {
                all_sessions
                    .iter()
                    .filter(|s| s["worker"].as_str() == Some("claude"))
                    .count() as u64
            });
        ms.set_total_count(total as i32);
        ms.set_running_count(running as i32);
        ms.set_codex_count(codex_cnt as i32);
        ms.set_agy_count(agy_cnt as i32);
        ms.set_claude_count(claude_cnt as i32);

        // Active account chips (masked email/label only — never raw private identifiers)
        let mut acc_chips = Vec::new();
        for (src_key, prefix) in [("codex", "Codex"), ("claude", "Claude"), ("agy", "AGY")] {
            let acc = &raw["active_accounts"][src_key];
            let label = acc["email"]
                .as_str()
                .map(mask_email)
                .filter(|s| !s.is_empty())
                .or_else(|| acc["label"].as_str().filter(|s| !s.is_empty()).map(str::to_owned));
            if let Some(l) = label {
                let plan = acc["plan"].as_str().filter(|s| !s.is_empty());
                if let Some(p) = plan {
                    acc_chips.push(format!("{prefix}: {l} ({p})"));
                } else {
                    acc_chips.push(format!("{prefix}: {l}"));
                }
            }
        }
        ms.set_active_account_summary(acc_chips.join("  ·  ").into());

        // Codex weekly quota chip
        let q = &raw["codex_quota"];
        let q_text = q["weekly_remaining"]
            .as_f64()
            .or_else(|| q["secondary"]["remaining_percent"].as_f64())
            .or_else(|| q["five_hour_remaining"].as_f64())
            .map(|pct| format!("Codex 余量 {:.0}%", pct.clamp(0.0, 100.0)))
            .or_else(|| q["text"].as_str().map(str::to_owned))
            .unwrap_or_default();
        ms.set_quota_summary(q_text.into());

        let filtered: Vec<&Value> = all_sessions
            .iter()
            .filter(|s| session_matches(s, source, &query))
            .collect();

        // Pick active session id consistent with selected_key / follow
        let active_sid = filtered
            .iter()
            .find(|s| str_val(s, "session_id") == selected_key)
            .or_else(|| filtered.iter().find(|s| str_val(s, "status") == "running"))
            .or_else(|| filtered.first())
            .map(|s| str_val(s, "session_id").to_owned())
            .unwrap_or_default();

        // Build collapsible project groups (preserving appearance order)
        let mut group_order: Vec<String> = Vec::new();
        let mut group_labels: HashMap<String, String> = HashMap::new();
        let mut grouped: BTreeMap<String, Vec<MonitorSessionItem>> = BTreeMap::new();

        for s in &filtered {
            let sid = str_val(s, "session_id");
            let (g_key, g_lbl) = project_group_info(s);
            if !grouped.contains_key(&g_key) {
                group_order.push(g_key.clone());
                group_labels.insert(g_key.clone(), g_lbl);
            }
            let wk = if str_val(s, "worker").is_empty() { "codex" } else { str_val(s, "worker") };
            let (w_code, w_lbl, _) = worker_meta(wk);
            let title = {
                let t = str_val(s, "title").trim();
                if t.is_empty() {
                    let p = str_val(s, "project");
                    if p.is_empty() { "未命名会话" } else { p }
                } else {
                    t
                }
            };
            let turns_len = s["turns"].as_array().map_or(0, Vec::len);
            let model = str_val(s, "model");
            let effort = str_val(s, "effort");
            let meta = if effort.is_empty() {
                format!("{model} · {turns_len} 轮")
            } else {
                format!("{model} · {effort} · {turns_len} 轮")
            };
            grouped.entry(g_key).or_default().push(MonitorSessionItem {
                sid: sid.into(),
                worker_label: w_lbl.into(),
                worker_kind: w_code,
                title: title.into(),
                meta: meta.into(),
                updated: fmt_clock(str_val(s, "updated_fmt")).into(),
                running: str_val(s, "status") == "running",
                selected: sid == active_sid,
                worktree: str_val(s, "worktree").into(),
            });
        }

        let proj_groups: Vec<MonitorProjectGroup> = group_order
            .into_iter()
            .map(|gk| {
                let items = grouped.remove(&gk).unwrap_or_default();
                let count = items.len() as i32;
                let collapsed = store.collapsed_projects.contains(&gk);
                MonitorProjectGroup {
                    label: group_labels.remove(&gk).unwrap_or_else(|| gk.clone()).into(),
                    count,
                    collapsed,
                    sessions: items.as_slice().into(),
                    key: gk.into(),
                }
            })
            .collect();
        ms.set_project_groups(proj_groups.as_slice().into());

        // Detailed Thread Feed
        let Some(sess) = filtered
            .iter()
            .copied()
            .find(|s| str_val(s, "session_id") == active_sid)
        else {
            store.active_sid.clear();
            store.active_worker.clear();
            store.active_cwd.clear();
            ms.set_has_selected(false);
            ms.set_turns(Default::default());
            ms.set_intervene_status(store.intervene_status.clone().into());
            return;
        };

        let wk = if str_val(sess, "worker").is_empty() { "codex" } else { str_val(sess, "worker") };
        store.active_sid = active_sid.clone();
        store.active_worker = wk.to_owned();
        store.active_cwd = str_val(sess, "cwd").to_owned();
        ms.set_intervene_status(store.intervene_status.clone().into());
        ms.set_has_selected(true);
        let (w_code, w_lbl, w_full) = worker_meta(wk);
        let d_name = dispatcher_name(sess);
        let turns_arr = sess["turns"].as_array().cloned().unwrap_or_default();
        let cwd = str_val(sess, "cwd");
        let title = {
            let t = str_val(sess, "title").trim();
            if t.is_empty() { str_val(sess, "project") } else { t }
        };
        let model = str_val(sess, "model");
        let effort = str_val(sess, "effort");
        let wt = str_val(sess, "worktree");

        let mut meta_bits = vec![
            format!("{d_name} → {w_full}"),
            if effort.is_empty() { model.to_owned() } else { format!("{model} · {effort}") },
            format!("{} 轮", turns_arr.len()),
        ];
        if !wt.is_empty() {
            meta_bits.push(format!("wt: {wt}"));
        }
        if let Some(latest) = turns_arr.last() {
            if let Some(tot) = latest["tokens"]["total"].as_u64().filter(|n| *n > 0) {
                let inp = latest["tokens"]["input"].as_u64().unwrap_or(0);
                let cached = latest["tokens"]["cached"].as_u64().unwrap_or(0);
                let pct = if inp > 0 { ((cached * 100) / inp).min(100) } else { 0 };
                meta_bits.push(format!("{} tokens · {pct}% 缓存", fmt_compact_tok(tot)));
            }
        }

        ms.set_thread_sid(active_sid.clone().into());
        ms.set_thread_worker_label(w_lbl.into());
        ms.set_thread_worker_kind(w_code);
        ms.set_thread_title(title.into());
        ms.set_thread_running(str_val(sess, "status") == "running");
        ms.set_thread_sub(meta_bits.join("  ·  ").into());
        ms.set_thread_cwd(cwd.into());

        let turn_views: Vec<MonitorTurnView> = turns_arr
            .iter()
            .enumerate()
            .map(|(idx, t)| {
                let tid = t["turn_id"]
                    .as_str()
                    .map(str::to_owned)
                    .or_else(|| t["turn_id"].as_i64().map(|n| n.to_string()))
                    .unwrap_or_else(|| idx.to_string());
                let t_key = format!("{active_sid}:{tid}");
                let status = str_val(t, "status");
                let is_run = status == "running";

                let full_prompt = str_val(t, "prompt").trim();
                let prompt_lines: Vec<&str> = full_prompt.lines().collect();
                let prompt_long = prompt_lines.len() > 6 || full_prompt.chars().count() > 360;
                let p_key = format!("{t_key}:prompt");
                let p_open = store.expanded.contains(&p_key);
                let prompt_preview = if full_prompt.is_empty() {
                    "(等待指令)".to_owned()
                } else if prompt_long && !p_open {
                    let head: String = prompt_lines.iter().take(5).copied().collect::<Vec<_>>().join("\n");
                    if head.chars().count() > 360 {
                        head.chars().take(360).collect::<String>() + "…"
                    } else {
                        head
                    }
                } else {
                    full_prompt.to_owned()
                };

                let trace_key = format!("{t_key}:trace");
                let trace_open = store
                    .toggled_traces
                    .get(&trace_key)
                    .copied()
                    .unwrap_or(is_run);

                let dur_txt = if is_run {
                    "执行中"
                } else if status == "failed" {
                    "执行失败"
                } else if status == "aborted" {
                    "已中止"
                } else {
                    "已完成执行"
                };
                let mut sum_bits = vec![dur_txt.to_owned()];
                let cmd_count = t["cmd_count"].as_u64().unwrap_or(0);
                let files_arr = t["files"].as_array().cloned().unwrap_or_default();
                if cmd_count > 0 {
                    sum_bits.push(format!("{cmd_count} 条命令"));
                }
                if !files_arr.is_empty() {
                    sum_bits.push(format!("{} 个文件", files_arr.len()));
                }
                if let Some(ds) = t["duration_s"].as_f64() {
                    sum_bits.push(fmt_dur(ds));
                }

                let mut event_views: Vec<MonitorEventView> = Vec::new();
                for (e_idx, ev) in t["events"].as_array().into_iter().flatten().enumerate() {
                    let e_key = format!("{t_key}:ev:{e_idx}");
                    let kind = str_val(ev, "kind");
                    if kind == "commentary" {
                        event_views.push(MonitorEventView {
                            event_key: e_key.into(),
                            kind: 0,
                            title: str_val(ev, "text").into(),
                            pill: Default::default(),
                            pill_level: 0,
                            output: Default::default(),
                            expanded: false,
                            diff_lines: Default::default(),
                        });
                    } else if kind == "command" {
                        let cmd = str_val(ev, "cmd");
                        let raw_cmd = if cmd.is_empty() { str_val(ev, "text") } else { cmd };
                        let header = sanitize_cmd_header(raw_cmd);
                        let exit = ev["exit_code"].as_i64();
                        let (pill_txt, pill_lvl) = match exit {
                            None => ("运行中".to_owned(), 2),
                            Some(0) => ("通过".to_owned(), 1),
                            Some(c) => (format!("退出 {c}"), 3),
                        };
                        let pill_full = if let Some(ds) = ev["duration_s"].as_f64() {
                            format!("{pill_txt} · {ds:.1}s")
                        } else {
                            pill_txt
                        };
                        let out = str_val(ev, "output");
                        let full_output = if raw_cmd.contains('\n') || raw_cmd.contains('\r') {
                            if out.is_empty() {
                                format!("$ {raw_cmd}\n\n(无终端输出)")
                            } else {
                                format!("$ {raw_cmd}\n\n{out}")
                            }
                        } else if out.is_empty() {
                            "(无终端输出)".to_owned()
                        } else {
                            out.to_owned()
                        };
                        event_views.push(MonitorEventView {
                            event_key: e_key.clone().into(),
                            kind: 1,
                            title: header.into(),
                            pill: pill_full.into(),
                            pill_level: pill_lvl,
                            output: full_output.into(),
                            expanded: store.expanded.contains(&e_key),
                            diff_lines: Default::default(),
                        });
                    } else if kind == "file_change" {
                        let changes = ev["changes"].as_array().cloned().unwrap_or_default();
                        if changes.is_empty() {
                            let txt = str_val(ev, "text");
                            if !txt.is_empty() {
                                event_views.push(MonitorEventView {
                                    event_key: e_key.into(),
                                    kind: 2,
                                    title: txt.into(),
                                    pill: "修改".into(),
                                    pill_level: 2,
                                    output: Default::default(),
                                    expanded: false,
                                    diff_lines: Default::default(),
                                });
                            }
                        } else {
                            for (c_idx, ch) in changes.iter().enumerate() {
                                let c_key = format!("{e_key}:f:{c_idx}");
                                let ck = str_val(ch, "kind");
                                let (lbl, lvl) = match ck {
                                    "add" => ("新建", 1),
                                    "delete" => ("删除", 3),
                                    _ => ("修改", 2),
                                };
                                let diff_lines = parse_diff_lines(str_val(ch, "diff"));
                                event_views.push(MonitorEventView {
                                    event_key: c_key.clone().into(),
                                    kind: 2,
                                    title: rel_path(str_val(ch, "path"), cwd).into(),
                                    pill: lbl.into(),
                                    pill_level: lvl,
                                    output: Default::default(),
                                    expanded: store.expanded.contains(&c_key),
                                    diff_lines: diff_lines.as_slice().into(),
                                });
                            }
                        }
                    }
                }

                let total_files = files_arr.len();
                let mut file_chips: Vec<MonitorFileChip> = files_arr
                    .iter()
                    .take(8)
                    .map(|f| {
                        let k = str_val(f, "kind");
                        let mark = match k {
                            "add" => "+",
                            "delete" => "-",
                            _ => "~",
                        };
                        MonitorFileChip {
                            mark: mark.into(),
                            path: rel_path(str_val(f, "path"), cwd).into(),
                        }
                    })
                    .collect();
                if total_files > 8 {
                    file_chips.push(MonitorFileChip {
                        mark: "+".into(),
                        path: format!("{} 个文件", total_files - 8).into(),
                    });
                }

                let turn_model = {
                    let tm = str_val(t, "model");
                    let base = if tm.is_empty() { model } else { tm };
                    let te = str_val(t, "effort");
                    let eff = if te.is_empty() { effort } else { te };
                    if eff.is_empty() { base.to_owned() } else { format!("{base} · {eff}") }
                };

                MonitorTurnView {
                    turn_index: (idx + 1) as i32,
                    clock: fmt_clock(str_val(t, "started_fmt")).into(),
                    dispatcher: d_name.into(),
                    dispatcher_model: str_val(t, "dispatcher_model").into(),
                    worker_full: w_full.into(),
                    worker_model: turn_model.into(),
                    prompt_key: p_key.into(),
                    prompt_preview: prompt_preview.into(),
                    prompt_long,
                    prompt_expanded: p_open,
                    prompt_line_count: prompt_lines.len() as i32,
                    trace_key: trace_key.into(),
                    trace_summary: sum_bits.join(" · ").into(),
                    trace_running: is_run,
                    trace_expanded: trace_open,
                    has_trace: !event_views.is_empty() || is_run,
                    events: event_views.as_slice().into(),
                    final_message: str_val(t, "final_message").into(),
                    files: file_chips.as_slice().into(),
                }
            })
            .collect();

        if let Some(last_t) = turns_arr.last() {
            let t_key = format!(
                "{active_sid}:{}:{}:{}",
                last_t["turn_id"],
                last_t["events"].as_array().map_or(0, Vec::len),
                str_val(last_t, "status")
            );
            if t_key != store.last_turn_key {
                store.last_turn_key = t_key;
            }
        }
        ms.set_turns(turn_views.as_slice().into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn groups_sessions_and_parses_diff_hunks() {
        let s = json!({
            "cwd": "D:\\work\\XY-tools",
            "group_cwd": "D:\\work\\XY-tools"
        });
        let (k, lbl) = project_group_info(&s);
        assert_eq!(lbl, "XY-tools");
        assert!(k.ends_with("XY-tools"));

        assert_eq!(
            rel_path("D:/work/XY-tools/src/main.rs", "D:\\work\\XY-tools"),
            "src/main.rs"
        );

        let lines = parse_diff_lines("@@ -1,3 +1,4 @@\n context\n+added line\n-removed line");
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0].kind, 3);
        assert_eq!(lines[1].kind, 0);
        assert_eq!(lines[2].kind, 1);
        assert_eq!(lines[3].kind, 2);

        assert_eq!(mask_email("alice@example.com"), "al•••@example.com");
    }

    #[test]
    fn sanitize_cmd_header_handles_tabs_newlines_and_long_lines() {
        assert_eq!(
            sanitize_cmd_header("node -e \"\n\tconst d = 1;\r\n  console.log(d);\""),
            "node -e \" const d = 1; console.log(d);\""
        );
        let long = "x".repeat(200);
        let clipped = sanitize_cmd_header(&long);
        assert_eq!(clipped.chars().count(), 141);
        assert!(clipped.ends_with('…'));
    }

    #[test]
    fn multiline_command_collapses_to_single_line_and_preserves_full_cmd() {
        let raw_cmd = "node -e \"\nconst d = require('./data');\nconsole.log(d.length);\n\"";
        let header = sanitize_cmd_header(raw_cmd);
        assert!(!header.contains('\n'));
        assert!(!header.contains('\r'));
        let full = if raw_cmd.contains('\n') || raw_cmd.contains('\r') {
            format!("$ {raw_cmd}\n\nok")
        } else {
            "ok".to_owned()
        };
        assert!(full.contains("const d = require"));
    }
}
