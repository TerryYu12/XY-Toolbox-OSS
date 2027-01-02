#![cfg_attr(all(not(debug_assertions), target_os = "windows"), windows_subsystem = "windows")]

use serde::Deserialize;
use slint::{ComponentHandle, Global, Model, ModelRc, Timer, TimerMode};
use std::{cell::{Cell,RefCell},collections::BTreeMap, io::Read, rc::Rc, sync::{atomic::{AtomicUsize,Ordering},mpsc,Arc}, time::{Duration, Instant}};

mod ai_epic;
mod agent_monitor;
mod agent_redesign;
mod agent_zones;
mod dash_cards;
mod dash_insight;
mod dashboard;
mod dash_prefs;
mod disk;
mod services;
mod pages;
mod tools_redesign;
mod utilities;
mod account_views;
mod settings;
mod theme;
mod totem;
mod updater;

slint::include_modules!();

const MAX_BODY: u64 = 8 * 1024 * 1024;
const DEMO_TOOLS: &str = r#"{"tools":[{"name":"Claude Code","requests":742,"total_tokens":2380000},{"name":"Codex","requests":319,"total_tokens":958000},{"name":"Antigravity","requests":84,"total_tokens":246000},{"name":"Hermes","available":false}]}"#;
const DEMO_AGENTS: &str = r#"{"changed":true,"fingerprint":"demo","counts":{"total":2,"running":1,"codex":1,"agy":0,"claude":1},"active_accounts":{"codex":{"email":"de•••@demo.local","plan":"Pro"},"claude":{"label":"主号"}},"codex_quota":{"weekly_remaining":84},"sessions":[{"session_id":"demo-1","worker":"codex","dispatcher":"claude","dispatcher_model":"claude-opus-4-6","title":"原生候选版 · 示例","model":"gpt-5.3-codex","effort":"xhigh","status":"running","project":"XY-tools","cwd":"F:\\workroom\\XY-tools","group_cwd":"F:\\workroom\\XY-tools","worktree":"feat/rust-full-rewrite","updated_fmt":"2026-12-26 21:40","turns":[{"turn_id":"1","started_fmt":"2026-12-26 21:38","duration_s":18.4,"status":"running","model":"gpt-5.3-codex","effort":"xhigh","cmd_count":2,"tokens":{"total":42800,"input":31000,"cached":21000},"prompt":"请检查 Model Compare 与 Agent Monitor 布局，补充 8 维雷达图和 diff 面板。\n检查文件：\n1. native_desktop/src/ai_epic.rs\n2. native_desktop/ui/ai_epic_views.slint\n3. native_desktop/src/agent_monitor.rs\n4. native_desktop/ui/agent_monitor_views.slint\n完成后运行单元测试验证。","events":[{"kind":"commentary","text":"已定位 compare-dim-rows 与 MonitorState 入口，准备更新增量渲染逻辑。"},{"kind":"command","cmd":"cargo check --tests --offline -j 1","exit_code":0,"duration_s":4.2,"output":"Finished `test` profile [unoptimized + debuginfo] target(s) in 4.20s"},{"kind":"file_change","changes":[{"kind":"modify","path":"F:\\workroom\\XY-tools\\native_desktop\\src\\agent_monitor.rs","diff":"@@ -120,2 +120,4 @@\n-fn stale_stub() {}\n+pub fn sync_view(ui: &MainWindow) {\n+    // build grouped project tree & diff turns\n+}"}]}],"files":[{"kind":"modify","path":"F:\\workroom\\XY-tools\\native_desktop\\src\\agent_monitor.rs"}],"final_message":"已完成项目分组树、多轮派单气泡与统一 Diff 高亮渲染，正在复核其余主题对比度。"}]},{"session_id":"demo-2","worker":"claude","dispatcher":"antigravity","title":"样式核对 · 示例","model":"claude-sonnet-4-6","status":"completed","project":"XY-qa","cwd":"F:\\workroom\\XY-qa","updated_fmt":"2026-12-26 20:15","turns":[{"turn_id":"1","started_fmt":"2026-12-26 20:10","duration_s":12.1,"status":"completed","prompt":"对比 sepia / dark / warp 主题字色，确认无白色字落在浅橙高亮上。","final_message":"已完成三套主题对比度巡检，按钮对比度达标。"}]}]}"#;

#[derive(Default, Deserialize)]
struct Tools { tools: Vec<Tool>, #[serde(default)] generated_at: serde_json::Value }
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub(crate) struct Tool {
    pub(crate) name: Option<String>,
    pub(crate) available: Option<bool>,
    pub(crate) requests: Option<u64>,
    pub(crate) total_tokens: Option<u64>,
    pub(crate) app_type: Option<String>,
    pub(crate) group: Option<String>,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) cost_anomaly: Option<bool>,
    pub(crate) tokens: Option<serde_json::Value>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct State { changed: Option<bool>, fingerprint: Option<String>, sessions: Option<Vec<Session>> }
#[derive(Default, Deserialize)]
#[serde(default)]
struct Session {
    session_id: Option<String>, worker: Option<String>, title: Option<String>, model: Option<String>,
    status: Option<String>, project: Option<String>, updated_fmt: Option<String>, turns: Option<Vec<Turn>>,
    worktree: Option<String>, cwd: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Turn { events: Option<Vec<Event>>, prompt: Option<String>, final_message: Option<String> }
#[derive(Default, Deserialize)]
#[serde(default)]
struct Event { kind: Option<String>, text: Option<String> }

fn clip(s: Option<&str>, limit: usize, fallback: &str) -> String {
    s.filter(|x| !x.trim().is_empty()).map_or_else(|| fallback.to_owned(), |x| {
        let mut y: String = x.chars().take(limit + 1).map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect();
        if y.chars().count() > limit { y.pop(); y.push('…'); }
        y
    })
}
fn compact(n: u64) -> String {
    if n >= 100_000_000 { format!("{:.2} 亿", n as f64 / 100_000_000.0) }
    else if n >= 10_000 { format!("{:.1} 万", n as f64 / 10_000.0) }
    else { n.to_string() }
}
fn total(xs: impl Iterator<Item = u64>) -> u64 { xs.fold(0, u64::saturating_add) }
fn dashboard_status(demo:bool, generated_at:&serde_json::Value)->String {
    if demo {return "示例数据".into();}
    if let Some(stamp)=generated_at.as_str().filter(|s|s.len()==19 && s.bytes().enumerate().all(|(i,b)|
        match i {4|7=>b==b'-',10=>b==b' ',13|16=>b==b':',_=>b.is_ascii_digit()})) {
        format!("本机服务已汇总 · {stamp}")
    } else {"本机服务已返回 · 未报告汇总时间".into()}
}
fn dashboard_error(err:&str,loaded:i32)->String {
    if loaded>0 {format!("{err} · 保留上次 {loaded} 天数据")}
    else {format!("{err} · 暂无成功同步的数据")}
}
fn dashboard(data: Tools) -> (Vec<Entry>, usize, String, String) {
    let known = |x: &&Tool| x.available != Some(false);
    let requests = data.tools.iter().filter(known).filter_map(|x| x.requests);
    let has_requests = requests.clone().next().is_some();
    let tokens = data.tools.iter().filter(known).filter_map(|x| x.total_tokens);
    let has_tokens = tokens.clone().next().is_some();
    let count = data.tools.iter().filter(known).filter(|x| x.requests.is_some() || x.total_tokens.is_some()).count();
    let requests = if has_requests { compact(total(requests)) } else { "—".into() };
    let tokens = if has_tokens { compact(total(tokens)) } else { "—".into() };
    let top = data.tools.iter().filter(known).filter_map(|x| x.total_tokens).max().unwrap_or(0);
    let mut all = data.tools;
    all.sort_by_key(|x| std::cmp::Reverse(x.total_tokens.filter(|_| x.available != Some(false))));
    let rows = all.into_iter().map(|x| {
        let usage = x.available != Some(false);
        let amount = if usage { x.total_tokens } else { None };
        Entry { key: Default::default(), title: clip(x.name.as_deref(), 100, "未知工具").into(),
            sub: if usage { x.requests.map(|v| format!("{} 次请求", compact(v))) } else { None }.unwrap_or_else(|| "暂无请求数据".to_owned()).into(),
            badge: amount.map(compact).unwrap_or_else(|| "无用量数据".into()).into(),
            ratio: if top == 0 { 0.0 } else { amount.unwrap_or(0) as f32 / top as f32 },
            detail: Default::default(), ..Default::default() }
    }).collect();
    (rows, count, requests, tokens)
}
fn agent_rows(state: State) -> Vec<Entry> {
    state.sessions.unwrap_or_default().into_iter().enumerate().map(|(i, s)| {
        let (source, worker) = match s.worker.as_deref().unwrap_or("codex") {
            "codex" => (1, "Codex"), "agy" => (2, "Antigravity"), "claude" => (3, "Claude"), _ => (4, "其他"),
        };
        let mut search = [s.title.as_deref(), s.worktree.as_deref(), Some(worker), s.worker.as_deref(),
            s.project.as_deref(), s.cwd.as_deref(), s.model.as_deref()].into_iter().flatten().collect::<Vec<_>>();
        for turn in s.turns.iter().flatten() {
            search.extend([turn.prompt.as_deref(), turn.final_message.as_deref()].into_iter().flatten());
        }
        let search = search.join(" ").to_lowercase();
        let status = agent_redesign::session_badge(s.status.as_deref());
        let mut details = vec![format!("{}  /  {}  /  {}", worker, clip(s.model.as_deref(), 64, "未报告模型"), status)];
        if let Some(t) = s.turns.as_deref().and_then(<[Turn]>::last) {
            if let Some(events) = &t.events {
                let start = events.len().saturating_sub(12);
                for ev in &events[start..] {
                    details.push(format!("{}  {}", clip(ev.kind.as_deref(), 32, "事件"), clip(ev.text.as_deref(), 180, "")));
                }
            }
        }
        if details.len() == 1 { details.push("暂无最近一轮的事件。".into()); }
        Entry { key: s.session_id.unwrap_or_else(|| format!("missing-{i}")).into(),
            title: clip(s.title.as_deref(), 100, "未命名会话").into(),
            sub: format!("{worker}  ·  {}  ·  {}", clip(s.project.as_deref(), 52, "未归类"), clip(s.updated_fmt.as_deref(), 32, "时间未知")).into(),
            badge: status.into(), ratio: 0.0, detail: details.join("\n\n").into(), agent_source: source, agent_search: search.into(), active: s.status.as_deref() == Some("running"),
            agent_model: clip(s.model.as_deref(), 64, "未报告模型").into(), ..Default::default() }
    }).collect()
}
fn model(rows: Vec<Entry>) -> ModelRc<Entry> { rows.as_slice().into() }
fn filter_sessions(rows: impl IntoIterator<Item = Entry>, source: i32, query: &str) -> Vec<Entry> {
    let needle = query.trim().to_lowercase();
    rows.into_iter().filter(|e| (source == 0 || e.agent_source == source)
        && (needle.is_empty() || e.agent_search.contains(&needle))).collect()
}
fn refresh_sessions(ui: &MainWindow, rows: &ModelRc<Entry>) {
    let rows = filter_sessions(rows.iter(), ui.get_agent_source(), ui.get_agent_query().as_str());
    let running = rows.iter().find(|e| e.active);
    let selected = rows.iter().find(|e| e.key == ui.get_selected_key());
    let selected = if ui.get_agent_follow() { running.or(selected) } else { selected.or(running) };
    if let Some(row) = selected.or_else(|| rows.first()) {
        ui.set_selected_key(row.key.clone()); ui.set_detail_title(row.title.clone()); ui.set_detail(row.detail.clone());
    } else {
        ui.set_selected_key(Default::default()); ui.set_detail_title("暂无会话".into()); ui.set_detail("没有符合筛选条件的会话。".into());
    }
    let workers: Vec<WorkerChip> =
        agent_redesign::worker_counts(rows.iter().map(|row| (row.agent_source, row.active)))
            .into_iter()
            .filter(|worker| worker.total != 0)
            .map(|worker| WorkerChip {
                label: worker.label.into(),
                running: worker.running as i32,
                total: worker.total as i32,
            })
            .collect();
    let mut lanes: [Vec<Entry>; 3] = Default::default();
    for row in &rows {
        lanes[agent_redesign::session_lane(row.active, row.badge.as_str())].push(row.clone());
    }
    let lanes: Vec<AgentLane> = agent_redesign::LANE_TITLES
        .into_iter()
        .zip(lanes)
        .filter(|(_, rows)| !rows.is_empty())
        .map(|(title, rows)| AgentLane { title: title.into(), rows: model(rows) })
        .collect();
    ui.set_agent_workers(workers.as_slice().into());
    ui.set_agent_lanes(lanes.as_slice().into());
    ui.set_session_rows(model(rows));
}
fn state_fingerprint(s: Option<String>) -> String {
    s.filter(|v| !v.is_empty() && v.len() <= 128 && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).unwrap_or_default()
}
fn fetch<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, port: u16, path: &str) -> Result<T, &'static str> {
    let mut resp = agent.get(&format!("http://127.0.0.1:{port}{path}")).call().map_err(|_| "本机 8790 服务未连接或请求超时")?;
    if resp.status() != 200 { return Err("本机接口返回异常"); }
    let mut data = Vec::new();
    // Appearance can include up to 11 MB of existing card images plus a background image.
    let limit = if path == "/api/appearance" {16 * 1024 * 1024} else {MAX_BODY};
    resp.body_mut().as_reader().take(limit + 1).read_to_end(&mut data).map_err(|_| "读取本机接口失败")?;
    if data.len() as u64 > limit { return Err("接口数据超出候选版上限"); }
    serde_json::from_slice(&data).map_err(|_| "本机接口格式不兼容")
}
enum Reply {
    Dashboard(i32, Tools), DashboardRange(dash_prefs::Range, Tools), Monitor(State, serde_json::Value), Listing(services::Listing), Translated(String,String),
    Section(services::Listing),
    SectionFull(services::Listing, serde_json::Value),
    Utility(utilities::View), PageHandled, Notice(String), Local(serde_json::Value,&'static str), Refresh(&'static str,bool),
    Ranking(services::Listing,serde_json::Value), Clips(services::Listing,String),
    Copied(Option<services::Listing>), EpicState(services::Listing,serde_json::Value,String), ClipboardMutation(Option<services::Listing>,String),
    AppearanceLoaded(services::Listing, settings::AppearanceView, bool, Option<String>),
    HotkeysLoaded(services::Listing),
    HotkeyError(String),
    ModulesLoaded(services::Listing, Vec<settings::ModuleItemView>),
    ModuleMutated(Result<(services::Listing, Vec<settings::ModuleItemView>, String), String>),
    QuotaLoaded(Result<settings::QuotaPaths, String>, Option<String>, bool),
    PopupScaleLoaded(Result<f32, String>, Option<String>, bool),
    SettingsSystemDone,
    AiPromptLoaded(Result<(u16, String, String), String>),
}
// Load: page, days, query, choice, ticket
enum Task {
    Section(account_views::Selection),
    Utility(utilities::Request), Load(i32,i32,String,i32,i32), LoadDashboard(dash_prefs::Range,i32), Translate(String,i32,i32), Command(pages::Command), Copy(String), Scan(String), Epic(pages::Epic), Appearance(String,String,String), ClipboardMutation(String,String,bool,bool), Hotkey(String,String,String), ModuleMutate(String,bool,bool), QuotaSave(String,String,bool), PopupScaleSave(f32) }
type QueuedTask = (i32, Task);

const PUBLIC_MODULE_PAGES: &[(usize, &str)] = &[
    (2, "ai-briefing"), (3, "ai-news"), (4, "ai-rankings"), (5, "ai-compare"),
    (6, "games"), (7, "clipboard"), (8, "cleaner"), (10, "translate"), (15, "nodes"),
    (22, "totem-glyph"),
];
const DEFAULT_INSTALLED_PUBLIC: &[&str] = &[
    "ai-briefing", "ai-news", "ai-rankings", "ai-compare", "translate", "cleaner", "totem-glyph",
];

thread_local! {
    static SETTINGS_MODULES: RefCell<Vec<settings::ModuleItemView>> = const { RefCell::new(Vec::new()) };
    static SETTINGS_AI_PROMPT: RefCell<(String, String)> = const { RefCell::new((String::new(), String::new())) };
    static FULL_NAV_LABELS: RefCell<Vec<slint::SharedString>> = const { RefCell::new(Vec::new()) };
    static NAV_LAYOUT_REF: RefCell<Option<Rc<RefCell<theme::Layout>>>> = const { RefCell::new(None) };
    static TOTEM_CTRL: RefCell<Option<Arc<totem::TotemController>>> = const { RefCell::new(None) };
}

fn page_module_id(idx: usize) -> Option<&'static str> {
    if let Some(&(_, id)) = PUBLIC_MODULE_PAGES.iter().find(|(p, _)| *p == idx) {
        return Some(id);
    }
    let extra = account_views::extra_entries();
    idx.checked_sub(16).and_then(|off| extra.get(off).map(|(id, _)| *id))
}

fn apply_module_nav(ui: &MainWindow, installed: &[String]) {
    let labels = FULL_NAV_LABELS.with(|full| {
        full.borrow().iter().enumerate().map(|(idx, lbl)| {
            if let Some(mod_id) = page_module_id(idx) {
                if installed.iter().any(|x| x == mod_id) { lbl.clone() } else { slint::SharedString::default() }
            } else {
                lbl.clone()
            }
        }).collect::<Vec<_>>()
    });
    if labels.is_empty() { return; }
    ui.set_nav_labels(labels.as_slice().into());
    ui.set_nav_visible(nav_matches(&labels, ui.get_nav_query().as_str()).as_slice().into());
    NAV_LAYOUT_REF.with(|cell| {
        if let Some(layout) = cell.borrow().as_ref() {
            show_nav(ui, &layout.borrow());
        }
    });
}
fn listing_to_entries(listing: services::Listing) -> (ModelRc<Entry>, String) {
    let rows = listing.rows.into_iter().map(|r| {
        let metrics = r.metrics.into_iter().map(|m| CompareDatum {
            key: m.key.into(), label: m.label.into(), unit: m.unit.into(),
            value: m.value.into(), preference: m.preference, order: m.order as i32,
        }).collect::<Vec<_>>();
        Entry {
            key: r.id.into(), title: r.title.into(), sub: r.subtitle.into(), badge: r.tag.into(),
            rank: r.rank, detail: r.detail.into(), availability: r.free_percent.unwrap_or(-1),
            metrics: metrics.as_slice().into(), ..Default::default()
        }
    }).collect();
    (model(rows), listing.note)
}
fn apply_appearance_view(ui: &MainWindow, view: &settings::AppearanceView, update_bg: bool) {
    ui.set_settings_font(view.font_family.as_str().into());
    ui.set_settings_scale(view.font_scale.as_str().into());
    ui.set_settings_font_editable(view.font_editable);
    ui.set_settings_scale_editable(view.scale_editable);
    ui.set_settings_appr_editable(view.editable);
    ui.set_settings_card_opacity_known(view.card_opacity.is_some());
    ui.set_settings_card_opacity_editable(view.opacity_editable);
    if let Some(op) = view.card_opacity {
        ui.set_settings_card_opacity(op as f32);
        ui.set_settings_card_opacity_str(op.to_string().into());
    } else {
        ui.set_settings_card_opacity_str(Default::default());
    }
    ui.set_settings_card_blur_known(view.card_blur.is_some());
    ui.set_settings_card_blur_editable(view.blur_editable);
    if let Some(bl) = view.card_blur {
        ui.set_settings_card_blur(bl as f32);
        ui.set_settings_card_blur_str(bl.to_string().into());
    } else {
        ui.set_settings_card_blur_str(Default::default());
    }
    if update_bg {
        let bg = view.bg.as_ref();
        ui.set_settings_bg_state(settings::bg_status_text(bg).into());
        ui.set_settings_bg_opacity(settings::fmt_opt_percent(bg.and_then(|b| b.opacity)).into());
        ui.set_settings_bg_brightness(settings::fmt_opt_percent(bg.and_then(|b| b.brightness)).into());
        ui.set_settings_bg_zoom(settings::fmt_opt_percent(bg.and_then(|b| b.zoom)).into());
    }
}
fn apply_hotkey_rows(ui: &MainWindow, rows: &ModelRc<Entry>) {
    let items: Vec<SettingsHotkeyRow> = rows.iter().map(|r| SettingsHotkeyRow {
        desc: settings::hotkey_desc(r.key.as_str()).into(),
        editable: r.badge.as_str() == "可改键",
        key: r.key,
        title: r.title,
        reg_status: r.sub,
        combo: r.detail,
    }).collect();
    ui.set_settings_hotkey_rows(items.as_slice().into());
}
fn apply_module_groups(ui: &MainWindow, items: &[settings::ModuleItemView]) {
    let groups = settings::group_modules(items, ui.get_settings_module_query().as_str());
    let shown: usize = groups.iter().map(|g| g.items.len()).sum();
    let slint_groups: Vec<SettingsModuleGroup> = groups.into_iter().map(|g| {
        let count = g.items.len() as i32;
        let mods: Vec<SettingsModuleItem> = g.items.into_iter().map(|m| SettingsModuleItem {
            id: m.id.into(), name: m.name.into(), state: m.state.into(),
            installed: m.installed, core: m.core,
            side_effect: m.side_effect.into(), data_count: m.data_files.len() as i32,
        }).collect();
        SettingsModuleGroup { key: g.key.into(), label: g.label.into(), count, items: mods.as_slice().into() }
    }).collect();
    ui.set_settings_module_total(items.len() as i32);
    ui.set_settings_module_shown(shown as i32);
    ui.set_settings_module_groups(slint_groups.as_slice().into());
}
fn to_service_items(items: Vec<settings::ServiceItemView>) -> ModelRc<SettingsServiceItem> {
    let out: Vec<SettingsServiceItem> = items.into_iter().map(|s| SettingsServiceItem {
        name: s.name.into(), detail: s.detail.into(), state: s.state.into(), level: s.level,
    }).collect();
    out.as_slice().into()
}

// The tray re-registers on its own thread shortly after the save is acknowledged.
const HOTKEY_SETTLE_READS: usize = 15;
const HOTKEY_SETTLE_PAUSE: Duration = Duration::from_millis(100);
/// Reads until the saved key has a registration result. A backend without a tray never
/// reports one, so the last snapshot is returned as is ("未报告").
fn settled_hotkeys(action:&str,reads:usize,pause:Duration,mut read:impl FnMut()->Result<serde_json::Value,&'static str>)->Result<serde_json::Value,&'static str>{
    let mut data=read()?;
    for _ in 1..reads {
        if data["status"][action].is_boolean() {break;}
        std::thread::sleep(pause);
        data=read()?;
    }
    Ok(data)
}

const MAX_READS: usize = 4;
/// Another page may overtake a slow read; the same page, and any write, still waits its turn.
fn may_load(busy:bool,loading:bool,loading_page:i32,page:i32,reads:usize)->bool {
    !busy || (loading && loading_page!=page && reads<MAX_READS)
}

const APP_VERSION: &str = include_str!("../../VERSION");

type PinnedModels = [Option<Entry>; 5];
fn comparison_rows(pins:&PinnedModels)->Vec<CompareLine> {
    let mut by_metric:BTreeMap<_,(CompareDatum,[slint::SharedString;5])>=BTreeMap::new();
    for (side, entry) in pins.iter().enumerate() {
        let Some(entry)=entry else{continue;};
        for datum in entry.metrics.iter() {
            let map_key=(datum.key.clone(),datum.unit.clone(),datum.preference);
            let row=by_metric.entry(map_key).or_insert_with(||(datum.clone(),Default::default()));
            if row.1[side].is_empty(){row.1[side]=datum.value;}
        }
    }
    let mut aligned=by_metric.into_values().collect::<Vec<_>>();
    aligned.sort_by_key(|(datum,_)|datum.order);
    aligned.into_iter().map(|(datum,values)|{
        let number=values.each_ref().map(|v|v.as_str().trim().parse::<f64>().ok().filter(|x|x.is_finite()));
        let known=number.iter().flatten().copied().collect::<Vec<_>>();
        let best=if datum.preference==0 || known.len()<2 {-1} else {
            let top=known.iter().copied().reduce(|a,b|if datum.preference>0{a.max(b)}else{a.min(b)}).unwrap();
            if known.iter().filter(|v|**v==top).count()==1 {
                number.iter().position(|v|*v==Some(top)).map(|i|i as i32).unwrap_or(-1)
            } else {-1}
        };
        let mut display=values.into_iter().enumerate().map(|(i,v)| if !v.is_empty(){v}
            else if pins[i].is_some(){"未测".into()}else{"—".into()});
        let [left,middle,right,fourth,fifth]=std::array::from_fn(|_|display.next().unwrap());
        CompareLine{label:datum.label,unit:datum.unit,left,middle,right,fourth,fifth,best}
    }).collect()
}
fn comparison_summary(pins:&PinnedModels,rows:&[CompareLine])->String {
    let selected=pins.iter().flatten().count();
    if selected==0 {return String::new();}
    if selected==1 {return "至少选两个模型才可对比。".into();}
    let mut comparable=false;
    for row in rows {
        let values=[row.left.as_str(),row.middle.as_str(),row.right.as_str(),row.fourth.as_str(),row.fifth.as_str()];
        if row.unit.is_empty() || !pins.iter().zip(values).all(|(pin,value)|
            pin.is_none() || value.trim().parse::<f64>().is_ok_and(f64::is_finite)) {continue;}
        comparable=true;
        if let Some(side)=usize::try_from(row.best).ok().filter(|&i|i<pins.len() && pins[i].is_some()) {
            return format!("当前所选模型中，{} 的{}领先（{} {}）。",["A","B","C","D","E"][side],row.label,values[side],row.unit);
        }
    }
    if comparable {"可对齐的指标没有独占领先。".into()}
    else {"所选模型没有共同可比的指标。".into()}
}
fn display_comparison(ui:&MainWindow,pins:&PinnedModels){
    let [left,middle,right,fourth,fifth]=pins.each_ref().map(|p|p.as_ref().map(|e|e.title.clone()).unwrap_or_default());
    ui.set_compare_left(left);ui.set_compare_right(middle);ui.set_compare_third(right);
    ui.set_compare_fourth(fourth);ui.set_compare_fifth(fifth);
    let rows=comparison_rows(pins);
    ui.set_compare_summary(comparison_summary(pins,&rows).into());
    let row_views:Vec<CompareRowView>=rows.iter().map(|r|CompareRowView{
        label:r.label.clone(),unit:r.unit.clone(),left:r.left.clone(),middle:r.middle.clone(),right:r.right.clone(),
        fourth:r.fourth.clone(),fifth:r.fifth.clone(),best:r.best
    }).collect();
    ui.set_compare_row_views(row_views.as_slice().into());
    ui.set_compare_lines(rows.as_slice().into());
    let focus=AiEpicState::get(ui).get_radar_focus_slot();
    ai_epic::sync_compare(ui,pins,focus);
}
fn briefing_neighbor(ui:&MainWindow, offset:isize)->Option<Entry> {
    if ui.get_page()!=2 || !matches!(offset,-1|1) {return None;}
    let key=ui.get_panel_key();
    if key.is_empty() {return None;}
    let rows=ui.get_panel_rows();
    let current=rows.iter().position(|r|r.key==key)?;
    rows.row_data(current.checked_add_signed(offset)?)
}
fn update_briefing_navigation(ui:&MainWindow) {
    ui.set_briefing_older(briefing_neighbor(ui,1).is_some());
    ui.set_briefing_newer(briefing_neighbor(ui,-1).is_some());
}
fn rank_open_weight(entry:&Entry)->bool {
    entry.metrics.iter().any(|m|m.key=="open_weights" && m.value=="是")
}
fn filter_rankings(ui:&MainWindow) {
    let cached=ui.get_rank_rows();
    let query=ui.get_query().trim().to_lowercase();
    let rows=model(cached.iter().filter(|r|(!ui.get_rank_only_open()||ui.get_choice()!=0||rank_open_weight(r))
        && (query.is_empty()||r.title.to_lowercase().contains(&query)||r.sub.to_lowercase().contains(&query))).collect());
    show_panel_rows(ui,rows);
}
fn show_panel_rows(ui:&MainWindow, rows:ModelRc<Entry>) {
    let page = ui.get_page();
    let rows = if matches!(page, 13 | 14 | 16..=20) {
        let rows: Vec<Entry> = rows.iter().map(|mut row| {
            row.pool_state = agent_redesign::pool_state(row.detail.as_str()) as i32;
            row.usage_badge = agent_redesign::usage_badge(row.detail.as_str()).into();
            row
        }).collect();
        let pool = agent_redesign::pool_counts(rows.iter().map(|row| row.pool_state));
        let (requests, tokens) = if matches!(page, 13 | 14) && !ui.get_section_mode() {
            agent_redesign::usage_totals(rows.iter().map(|row| row.detail.as_str()))
        } else {
            (None, None)
        };
        let kpi = |value: Option<u64>| value.map(|count| count.to_string()).unwrap_or_default();
        ui.set_zone_summary(ZoneSummary {
            active_account: rows.iter().find(|row| row.badge == "本机使用")
                .map(|row| row.title.clone()).unwrap_or_default(),
            requests: kpi(requests).into(),
            tokens: kpi(tokens).into(),
            in_pool: pool.in_pool as i32,
            out_of_pool: pool.out_of_pool as i32,
            pool_unknown: pool.unknown as i32,
        });
        model(rows)
    } else {
        rows
    };
    let selected=rows.iter().find(|r|r.key==ui.get_panel_key())
        .or_else(|| if matches!(ui.get_page(),2|3|6|7) { rows.row_data(0) } else { None }).unwrap_or_default();
    ui.set_claim_confirmed(false);ui.set_auto_confirmed(false);
    ui.set_panel_key(selected.key); ui.set_panel_title(selected.title);
    ui.set_panel_detail(selected.detail); ui.set_panel_subtitle(selected.sub);
    if ui.get_page()==4 {
        let filtering=ui.get_choice()==0 && ui.get_rank_only_open();
        let source=if filtering {ui.get_rank_rows()} else {rows.clone()};
        let podium=(1..=3).filter_map(|rank| {
            let mut entries=source.iter().filter(|r|r.rank==rank);
            let first=entries.next()?;
            // A tied rank stays in the source table, not an arbitrarily selected podium card.
            if entries.next().is_none() && !first.badge.is_empty() && (!filtering || rank_open_weight(&first)) {Some(first)} else {None}
        }).collect();
        ui.set_podium_rows(model(podium));
    }
    ui.set_panel_rows(rows.clone());
    let refs:Vec<SimpleEntryRef>=rows.iter().map(|r|SimpleEntryRef{
        key:r.key,title:r.title,sub:r.sub,badge:r.badge,rank:r.rank,detail:r.detail
    }).collect();
    ui.set_page_entry_refs(refs.as_slice().into());
    update_briefing_navigation(ui);
    match ui.get_page() {
        2 => ai_epic::sync_briefings(ui),
        3 => ai_epic::sync_news(ui),
        4 => ai_epic::sync_rankings(ui),
        5 => {
            let mut picker = vec![slint::SharedString::from("— 选择模型 —")];
            picker.extend(rows.iter().map(|r| r.title));
            let ae = AiEpicState::get(ui);
            ae.set_compare_picker_names(picker.as_slice().into());
            ae.set_compare_catalog_total(rows.row_count() as i32);
            ai_epic::filter_compare_catalog(ui, ae.get_compare_filter().as_str());
            if rows.row_count() >= 2
                && ui.get_compare_left().is_empty()
                && ui.get_compare_right().is_empty()
                && ui.get_compare_third().is_empty()
                && ui.get_compare_fourth().is_empty()
                && ui.get_compare_fifth().is_empty()
            {
                ae.invoke_ensure_default_compare_pins();
            }
        }
        6 => ai_epic::sync_epic(ui),
        _ => {}
    }
}
fn filter_clipboard(ui:&MainWindow) {
    let query=ui.get_query().trim().to_lowercase();
    let cached=ui.get_clipboard_rows();
    let rows=if query.is_empty(){cached}else{
        model(cached.iter().filter(|r|services::clipboard_text_matches(r.title.as_str(),r.detail.as_str(),&query)).collect())
    };
    show_panel_rows(ui,rows);
}

fn invalidate_view(ui: &MainWindow) {
    ui.set_view_revision(ui.get_view_revision().wrapping_add(1));
    ui.set_claim_confirmed(false);ui.set_section_confirm(false);
    ui.set_clipboard_delete_confirmed(false);ui.set_clipboard_clear_confirmed(false);
    if ui.get_page()==7 {ui.set_clipboard_actions_ready(false);}
}
fn view_is_current(active:(i32,i32), requested:(i32,i32)) -> bool {
    active == requested || requested.0 == 1 // Agent posts a shared snapshot; retaining it keeps the fingerprint and cache in sync.
}

fn post(agent:&ureq::Agent,port:u16,path:&str,body:&serde_json::Value)->Result<serde_json::Value,&'static str>{
    let mut response=agent.post(&format!("http://127.0.0.1:{port}{path}"))
        .header("content-type","application/json").send(body.to_string().as_bytes())
        .map_err(|_|"操作失败：请检查本机服务或本地引擎状态")?;
    let mut bytes=Vec::new();
    response.body_mut().as_reader().take(MAX_BODY+1).read_to_end(&mut bytes).map_err(|_|"响应读取失败")?;
    if bytes.len() as u64>MAX_BODY { return Err("响应超过体积限制"); }
    serde_json::from_slice(&bytes).map_err(|_|"响应格式无效")
}
/// `--theme` for synthetic previews; the settings page then reports the same theme.
static DEMO_THEME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
fn fixture(page: services::Page) -> serde_json::Value {
    use serde_json::json;
    match page {
        services::Page::Briefings=>json!({"items":[{"title":"今日要闻 · 示例","published_at":"2026-12-20","summary":"这一期包含一篇示例头条和一段正文。","sections":[{"heading":"原生桌面实验","paragraphs":["这是本地合成样例。"]}]}]}),
        services::Page::News=>json!({"items":[{"id":"sample-1","category":"dev","source_url":"https://example.org/news","hot":true,"tags":["开发工具","编辑器"],"title":"编程工具发布本地编辑预览","summary":"合成样例：从缓存展示分类、时间和来源。","source":"模拟来源","published_at":"2026-12-20 09:42","category_name":"编程工具"},{"id":"sample-2","category":"models","source_url":"https://example.org/models","tags":["模型评测"],"title":"模型库新增对比入口","summary":"合成样例：不连接外部数据。","source":"本地样例","published_at":"2026-12-19 20:15","category_name":"模型发布"}]}),
        services::Page::Rankings=>json!({"category":"aa_index","data":{"items":[{"model":"示例 A","rank":1,"score":90,"license":"闭源"},{"model":"示例 B","rank":2,"score":83,"license":"开源"},{"model":"示例 C","rank":3,"score":78},{"model":"仅供参考","score":100}]}}),
        services::Page::Compare=>json!({
            "source":"aa",
            "dimensions":[
                {"key":"coding","label":"代码能力","unit":"%"},
                {"key":"reasoning","label":"推理","unit":"%"},
                {"key":"frontiercode","label":"仓库工程代码","unit":"%"},
                {"key":"hle","label":"人类终极考试","unit":"%"},
                {"key":"lcr","label":"长上下文推理","unit":"%"},
                {"key":"omni","label":"知识准确率","unit":"%"},
                {"key":"briefcase","label":"职场交付","unit":"Elo"}
            ],
            "items":[
                {"name":"示例 A","org":"Anthropic","cap":{"coding":90,"reasoning":74,"frontiercode":72.5,"hle":41.0,"lcr":88,"omni":78,"briefcase":1520},"intelligence":82,"price_in":1.5,"price_out":4.5,"speed":50.1,"ttft":0.8,"context":200000,"cost_per_task":12.4,"time_per_task":94,"reasoning":true},
                {"name":"示例 B","org":"OpenAI","cap":{"coding":83,"reasoning":78,"frontiercode":68.0,"hle":39.5,"lcr":84,"omni":75,"briefcase":1480},"price_in":1.0,"price_out":3.0,"ttft":0.6,"context":128000,"cost_per_task":8.2,"time_per_task":62,"reasoning":true},
                {"name":"示例 C","org":"DeepSeek","cap":{"reasoning":80,"frontiercode":61.0,"hle":34.0,"lcr":79,"omni":72,"briefcase":1410},"intelligence":74,"price_in":0,"speed":68.0,"ttft":0.4,"context":128000,"open_weights":true,"reasoning":false}
            ]
        }),
        services::Page::Epic=>json!({"auto":false,"lastCheck":"2026-12-24 09:00","current":[
            {"title":"演示游戏","id":"fixture-epic","status":"unclaimed","category":"weekly","source":"weekly","start":"12 月 24 日","end":"12 月 31 日","url":"https://store.epicgames.com/"},
            {"title":"手游限免示例（Android）","id":"mobile:demo-mob","status":"claimed","category":"mobile","source":"mobile","start":"12 月 24 日","end":"12 月 31 日","url":"https://store.epicgames.com/"},
            {"title":"节日扩展包示例","id":"sale:demo-dlc","status":"skip_base","category":"dlc","source":"sale","originalPrice":"¥18","skipReason":"需要先拥有基础游戏","start":"12 月 24 日","end":"12 月 31 日","url":"https://store.epicgames.com/"},
            {"title":"折扣特惠示例","id":"sale:demo-sale","status":"unclaimed","category":"sale","source":"sale","originalPrice":"¥68","regionHint":true,"start":"12 月 24 日","end":"12 月 31 日","url":"https://store.epicgames.com/"}
        ],"upcoming":[{"id":"soon","title":"星海之旅","start":"12 月 31 日"}],"history":[{"title":"远山","offerId":"old","claimedAt":"12 月 17 日","method":"手动"}]}),
        services::Page::Clipboard=>json!({"enabled":true,"items":[{"id":1,"text":"演示剪贴板，不读取系统数据"},{"id":2,"text":"本机历史筛选样例","truncated":true}]}),
        services::Page::Drives=>json!({"drives":[{"drive":"D:","label":"演示磁盘","total":85899345920_u64,"free":42949672960_u64},{"drive":"E:","label":"容量未知样例"}]}),
        services::Page::Settings=>json!({"ok":true,"exists":false,"editable":true,"config":{"theme":"dark","fontFamily":"default","fontScale":"1","cardOpacity":100}}),
        services::Page::Hotkeys=>json!({"ok":true,"hotkeys":{"zh":"Ctrl+Alt+Q","en":"Ctrl+Alt+E"},"captured":true,"editable":true,"status":{"zh":true,"en":false}}),
        services::Page::ModuleState=>json!({"ok":true,"modules":[{"id":"fixture","name":"合成模块","core":false,"installed":false}]}),
        services::Page::Models=>json!({"sources":[{"name":"Codex","models":[{"model":"示例模型","total_tokens":48}]}]}),
        services::Page::Heatmap=>json!({"entries":[{"date":"2026-12-20","sources":{"codex":{"total":48}}}]}),
        services::Page::OpenAi | services::Page::Antigravity =>serde_json::from_str(DEMO_TOOLS).unwrap(),
        services::Page::Nodes=>json!({"items":[{"display_name":"样例节点","probe_name":"fixture","country":"JP","delay_ms":42,"classification":"合格","fraud_score":18,"is_native":true,"dual_green":true,"ip_redacted":"192.0.2.*","checked_at":"2026-12-24 09:00","source_used":"示例数据"}]}),
        services::Page::NodeHistory=>json!({"rounds":[
            {"scanned_at":"2026-12-18T18:45:00-05:00","trigger":"scan","node_count":5,"counts":{"classification":{"合格":3,"观察":1,"不合格":0,"查询失败":1}}},
            {"scanned_at":"2026-12-19T20:16:00-05:00","trigger":"scan_stopped","node_count":3,"counts":{"classification":{"合格":2,"观察":1,"不合格":0}}}
        ]}),
        services::Page::Translate=>json!({}),
    }
}
fn worker(demo: bool, port: u16, commands: mpsc::Receiver<QueuedTask>, weak: slint::Weak<MainWindow>) {
    let cfg = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(24))).max_redirects(0).proxy(None).build();
    let http: ureq::Agent = cfg.into();
    let settings_http = settings::client(8);
    let module_http = settings::client(35);
    let mut fp = String::new();
    let mut appearance_demo=fixture(services::Page::Settings);
    if let Some(t)=DEMO_THEME.get() {appearance_demo["config"]["theme"]=t.as_str().into();}
    let mut hotkey_demo=fixture(services::Page::Hotkeys);
    let mut modules_demo=fixture(services::Page::ModuleState);
    let mut quota_demo=settings::fixture_quota_config();
    let mut popup_demo=settings::fixture_popup_scale();
    let mut epic_demo=fixture(services::Page::Epic);
    let mut clipboard_demo=fixture(services::Page::Clipboard);
    clipboard_demo["ok"]=serde_json::json!(true);
    while let Ok((revision,task)) = commands.recv() {
        let page = match &task {
            Task::Section(r)=>r.page,
            Task::Utility(r)=>r.page, Task::Load(p,..)=>*p, Task::LoadDashboard(..)=>0, Task::Translate(..)=>10,Task::Command(c)=>c.page(), Task::Copy(..)=>7, Task::Scan(..)=>8,Task::Epic(..)=>6,Task::Appearance(..)=>9,Task::ClipboardMutation(..)=>7,Task::Hotkey(..)=>9,Task::ModuleMutate(..)=>9,Task::QuotaSave(..)=>9,Task::PopupScaleSave(..)=>9 };
        let expected_choice = match &task {
            Task::Load(9, _, _, c, _) => Some(*c),
            Task::Appearance(..) => Some(0),
            Task::Hotkey(..) => Some(1),
            Task::ModuleMutate(..) => Some(2),
            Task::QuotaSave(..) => Some(3),
            Task::PopupScaleSave(..) => Some(4),
            _ => None,
        };
        let clearing_appr_save = matches!(&task, Task::Appearance(..));
        let clearing_module_save = matches!(&task, Task::ModuleMutate(..));
        let clearing_quota_save = matches!(&task, Task::QuotaSave(..));
        let clearing_popup_save = matches!(&task, Task::PopupScaleSave(..));
        let ticket = match &task { Task::Load(.., ticket)|Task::LoadDashboard(_, ticket)=>Some(*ticket), _=>None };
        let read_only_scan = matches!(&task, Task::Scan(_));
        let result = match task {
            Task::LoadDashboard(range, _) => {
                if demo { Ok(Reply::DashboardRange(range, serde_json::from_str(DEMO_TOOLS).unwrap())) }
                else { fetch(&http, port, &range.tools_path()).map(|v| Reply::DashboardRange(range, v)) }
            },
            Task::Load(0,days,..) => {
                if demo { Ok(Reply::Dashboard(days, serde_json::from_str(DEMO_TOOLS).unwrap())) }
                else {
                    let path = dash_prefs::Range::from_days(days).tools_path();
                    fetch(&http, port, &path).map(|v| Reply::Dashboard(days, v))
                }
            },
            Task::Load(1,..) => {
                let path = format!("/api/agent-monitor/state?limit=45&fingerprint={fp}");
                let raw: Result<serde_json::Value, _> = if demo { Ok(serde_json::from_str(DEMO_AGENTS).unwrap()) } else { fetch(&http, port, &path) };
                raw.and_then(|val| {
                    let v: State = serde_json::from_value(val.clone()).map_err(|_| "本机接口格式不兼容")?;
                    if v.changed != Some(false) && v.sessions.is_none() { return Err("Agent response lacks sessions"); }
                    fp = state_fingerprint(v.fingerprint.clone());
                    Ok(Reply::Monitor(v, val))
                })
            },
            #[cfg(windows)]
            Task::Load(8,..) if !demo => disk::drives().map(Reply::Listing),
            Task::Load(9,_,_,0,_) => {
                let loaded = if demo {
                    Ok((appearance_demo.clone(), Some(settings::demo_bg_info())))
                } else {
                    match settings::get_json(&settings_http, port, "/api/appearance/scalars") {
                        Ok((200, v)) if v["ok"].as_bool()==Some(true)&&v["editable"].as_bool()==Some(true) => {
                            let bg = match settings::get_json(&settings_http, port, "/api/appearance") {
                                Ok((200, full)) => Some(settings::parse_bg_info(&full)),
                                _ => None,
                            };
                            Ok((v, bg))
                        }
                        _ => settings::get_json(&settings_http, port, "/api/appearance").and_then(|(code, mut v)| {
                            if code != 200 { return Err("本机接口返回异常".to_owned()); }
                            let bg = Some(settings::parse_bg_info(&v));
                            if let Some(obj) = v.as_object_mut() { obj.remove("editable"); }
                            Ok((v, bg))
                        }),
                    }
                };
                loaded.map_err(|_| "本机 8790 服务未连接或请求超时").and_then(|(v, bg)| {
                    let listing = services::Page::Settings.decode(&v)?;
                    let view = settings::parse_appearance_view(&v, bg);
                    Ok(Reply::AppearanceLoaded(listing, view, true, None))
                })
            },
            Task::Appearance(key,expected,replacement) => services::appearance_patch_request(&key,&expected,&replacement).and_then(|body|{
                if demo {
                    if appearance_demo["config"].get(key.as_str())!=body["expected"].get(key.as_str()){
                        let listing = services::Page::Settings.decode(&appearance_demo)?;
                        let view = settings::parse_appearance_view(&appearance_demo, Some(settings::demo_bg_info()));
                        return Ok(Reply::AppearanceLoaded(listing, view, false, Some(settings::appearance_save_error(409, &serde_json::Value::Null))));
                    }
                    appearance_demo["config"][key.as_str()]=body["patch"][key.as_str()].clone();
                    appearance_demo["exists"]=serde_json::json!(true);
                    let listing=services::appearance_patch_result(&appearance_demo,&key,&body)?;
                    let view=settings::parse_appearance_view(&appearance_demo, Some(settings::demo_bg_info()));
                    Ok(Reply::AppearanceLoaded(listing, view, false, None))
                } else {
                    let (status, v) = settings::post_json(&settings_http, port, "/api/appearance/scalars", &body)
                        .map_err(|_| "保存未确认：本机服务未连接或请求超时")?;
                    if status == 409 {
                        let notice = settings::appearance_save_error(status, &v);
                        if let Ok((200, fresh)) = settings::get_json(&settings_http, port, "/api/appearance/scalars") {
                            if let Ok(listing) = services::Page::Settings.decode(&fresh) {
                                let view = settings::parse_appearance_view(&fresh, None);
                                return Ok(Reply::AppearanceLoaded(listing, view, false, Some(notice)));
                            }
                        }
                        return Err("保存未确认：配置已被别处修改（409），重新读取失败");
                    }
                    if status != 200 {
                        return Err("保存未确认：配置可能已变化，请刷新重试");
                    }
                    let listing=services::appearance_patch_result(&v,&key,&body)?;
                    let view=settings::parse_appearance_view(&v, None);
                    Ok(Reply::AppearanceLoaded(listing, view, false, None))
                }
            }),
            Task::Load(9,_,_,1,_) => {
                let data = if demo { Ok(hotkey_demo.clone()) } else { fetch::<serde_json::Value>(&http, port, "/api/hotkeys") };
                data.and_then(|v| services::Page::Hotkeys.decode(&v)).map(Reply::HotkeysLoaded)
            },
            Task::Hotkey(action,expected,value)=> match services::hotkey_patch_request(&action,&expected,&value) {
                Err(e) => Ok(Reply::HotkeyError(e.to_owned())),
                // Closure: an early return must end this save, not the worker thread.
                Ok(body) => (|| {
                    if demo{
                        if hotkey_demo["hotkeys"][&action]!=body["expected"]{return Ok(Reply::HotkeyError("模拟键位已变化；请刷新".into()));}
                        if hotkey_demo["hotkeys"].as_object().unwrap().iter().any(|(k,v)|k!=&action&&v.as_str().and_then(|s|services::hotkey_normalize(s).ok()).as_deref()==body["value"].as_str()){return Ok(Reply::HotkeyError("键位冲突：该组合键已被其他功能占用".into()));}
                        hotkey_demo["hotkeys"][&action]=body["value"].clone();
                        if let Some(status)=hotkey_demo["status"].as_object_mut(){status.remove(&action);}
                    }else{
                        let (status, ack) = match settings::post_json(&settings_http, port, "/api/hotkeys", &body) {
                            Ok(pair) => pair,
                            Err(e) => return Ok(Reply::HotkeyError(format!("保存未确认：{e}"))),
                        };
                        if status != 200 || ack["ok"].as_bool()!=Some(true){
                            return Ok(Reply::HotkeyError(settings::hotkey_save_error(status, &ack)));
                        }
                    }
                    let data=if demo{Ok(hotkey_demo.clone())}else{
                        settled_hotkeys(&action,HOTKEY_SETTLE_READS,HOTKEY_SETTLE_PAUSE,||fetch::<serde_json::Value>(&http,port,"/api/hotkeys"))
                    };
                    data.and_then(|v|services::hotkey_patch_result(&v,&action,&body)).map(Reply::HotkeysLoaded)
                })(),
            },
            Task::Load(9,_,_,2,_) => {
                let data = if demo { Ok(modules_demo.clone()) } else { fetch::<serde_json::Value>(&http, port, "/api/modules/state") };
                data.and_then(|v| {
                    let listing = services::Page::ModuleState.decode(&v)?;
                    let items = settings::parse_modules(&v)?;
                    Ok(Reply::ModulesLoaded(listing, items))
                })
            },
            Task::ModuleMutate(id, install, delete_data) => {
                let res = (|| -> Result<(services::Listing, Vec<settings::ModuleItemView>, String), String> {
                    let note = if demo {
                        if let Some(arr) = modules_demo["modules"].as_array_mut() {
                            if let Some(m) = arr.iter_mut().find(|m| m["id"].as_str() == Some(id.as_str())) {
                                m["installed"] = serde_json::json!(install);
                            }
                        }
                        if install { format!("模拟 · 已安装 {id}") } else { format!("模拟 · 已卸载 {id}") }
                    } else {
                        let (path, body, fallback) = if install {
                            ("/api/modules/install", serde_json::json!({"id": id}), "安装模块失败")
                        } else {
                            ("/api/modules/uninstall", serde_json::json!({"id": id, "deleteData": delete_data}), "卸载模块失败")
                        };
                        let (status, ack) = settings::post_json(&module_http, port, path, &body)?;
                        if status != 200 || ack["ok"].as_bool() != Some(true) {
                            return Err(settings::api_error_message(status, &ack, fallback));
                        }
                        let steps: Vec<&str> = ack["steps"].as_array().into_iter().flatten().filter_map(serde_json::Value::as_str).collect();
                        if steps.is_empty() {
                            if install { format!("已安装 {id}") } else { format!("已卸载 {id}") }
                        } else {
                            steps.join("；")
                        }
                    };
                    let data = if demo { modules_demo.clone() } else { fetch::<serde_json::Value>(&http, port, "/api/modules/state").map_err(str::to_owned)? };
                    let listing = services::Page::ModuleState.decode(&data).map_err(str::to_owned)?;
                    let items = settings::parse_modules(&data).map_err(str::to_owned)?;
                    Ok((listing, items, note))
                })();
                Ok(Reply::ModuleMutated(res))
            },
            Task::Load(9,_,_,3,_) => {
                let res = if demo {
                    settings::parse_quota_config(&quota_demo)
                } else {
                    settings::get_json(&settings_http, port, "/api/quota/config").and_then(|(status, v)| {
                        if status != 200 { Err(settings::api_error_message(status, &v, "读取额度路径失败")) }
                        else { settings::parse_quota_config(&v) }
                    })
                };
                Ok(Reply::QuotaLoaded(res, None, false))
            },
            Task::QuotaSave(codex, claude, clear) => {
                let res = settings::quota_save_request(&codex, &claude, clear)
                    .map_err(str::to_owned)
                    .and_then(|body| {
                        if demo {
                            let parsed = settings::parse_quota_config(&serde_json::json!({"ok": true, "paths": body["paths"].clone()}))?;
                            quota_demo = serde_json::json!({"ok": true, "paths": {"codex": parsed.codex, "claude": parsed.claude}});
                            Ok(parsed)
                        } else {
                            let (status, v) = settings::post_json(&settings_http, port, "/api/quota/config", &body)?;
                            if status != 200 { return Err(settings::api_error_message(status, &v, "保存凭据路径失败")); }
                            settings::parse_quota_config(&v)
                        }
                    });
                let note = res.is_ok().then(|| {
                    if demo {
                        if clear { "模拟 · 已清空并恢复自动探测".to_owned() } else { "模拟 · 凭据路径已保存".to_owned() }
                    } else if clear { "已清空，恢复自动探测".to_owned() } else { "凭据路径已保存".to_owned() }
                });
                Ok(Reply::QuotaLoaded(res, note, true))
            },
            Task::Load(9,_,_,4,_) => {
                let popup_snap = popup_demo.clone();
                std::thread::scope(|s| {
                    let (w1, w2, w3) = (weak.clone(), weak.clone(), weak.clone());
                    let (h1, h2, h3) = (&settings_http, &settings_http, &settings_http);
                    s.spawn(move || {
                        let res = if demo { settings::parse_popup_scale(&popup_snap) }
                            else { settings::get_json(h1, port, "/api/popup/scale").and_then(|(st, v)| if st != 200 { Err(settings::api_error_message(st, &v, "浮窗缩放不可用")) } else { settings::parse_popup_scale(&v) }) };
                        let _ = w1.upgrade_in_event_loop(move |ui| {
                            if !view_is_current((ui.get_page(), ui.get_view_revision()), (9, revision)) || ui.get_choice() != 4 { return; }
                            match res {
                                Ok(scale) => { ui.set_settings_popup_scale(scale); ui.set_settings_popup_ready(true); ui.set_settings_popup_status(Default::default()); }
                                Err(err) => { ui.set_settings_popup_ready(false); ui.set_settings_popup_status(format!("浮窗缩放不可用：{err}").into()); }
                            }
                        });
                    });
                    s.spawn(move || {
                        let res = if demo { settings::parse_toolbox_status(&settings::fixture_toolbox_status()) }
                            else { settings::get_json(h2, port, "/api/toolbox/status").and_then(|(st, v)| if st != 200 { Err(settings::api_error_message(st, &v, "服务状态不可用")) } else { settings::parse_toolbox_status(&v) }) };
                        let _ = w2.upgrade_in_event_loop(move |ui| {
                            if !view_is_current((ui.get_page(), ui.get_view_revision()), (9, revision)) || ui.get_choice() != 4 { return; }
                            match res {
                                Ok(tb) => { ui.set_settings_app_version(tb.version.into()); ui.set_settings_service_items(to_service_items(tb.services)); ui.set_settings_toolbox_status(Default::default()); }
                                Err(err) => { ui.set_settings_app_version("暂无数据".into()); ui.set_settings_service_items(ModelRc::default()); ui.set_settings_toolbox_status(format!("服务状态不可用：{err}").into()); }
                            }
                        });
                    });
                    s.spawn(move || {
                        let res = if demo { settings::parse_stats_health(&settings::fixture_stats_health()) }
                            else { settings::get_json(h3, port, "/api/stats/health").and_then(|(st, v)| if st != 200 { Err(settings::api_error_message(st, &v, "数据源健康不可用")) } else { settings::parse_stats_health(&v) }) };
                        let _ = w3.upgrade_in_event_loop(move |ui| {
                            if !view_is_current((ui.get_page(), ui.get_view_revision()), (9, revision)) || ui.get_choice() != 4 { return; }
                            match res {
                                Ok(h) => { ui.set_settings_health_summary(h.summary.into()); ui.set_settings_health_summary_level(h.summary_level); ui.set_settings_source_items(to_service_items(h.items)); ui.set_settings_health_status(Default::default()); }
                                Err(err) => { ui.set_settings_health_summary("不可用".into()); ui.set_settings_health_summary_level(0); ui.set_settings_source_items(ModelRc::default()); ui.set_settings_health_status(format!("数据源健康不可用：{err}").into()); }
                            }
                        });
                    });
                });
                Ok(Reply::SettingsSystemDone)
            },
            Task::Load(9, _, _, 5, _) => {
                let res = if demo {
                    let c = format!(
                        "你可以直接调用本机小宇工具箱 HTTP API（http://127.0.0.1:{port}，勿走代理）：\n- Codex：`GET /api/codex/status` | `POST /api/codex/switch` `{{\"target\":\"big\"}}`\n- 图片转矢量：`POST /api/totem/convert` `{{\"input_path\":\"C:/in.png\",\"style\":\"shards\",\"format\":\"svg\"}}`"
                    );
                    let f = format!(
                        "演示提示词（实际将根据本机已安装模块与端口 {port} 动态生成）。\n\n{c}"
                    );
                    Ok((port, c, f))
                } else {
                    settings::get_json(&settings_http, port, &format!("/api/toolbox/ai_prompt?port={port}")).and_then(|(st, v)| {
                        if st != 200 {
                            Err(settings::api_error_message(st, &v, "读取 AI 调用提示词失败"))
                        } else {
                            let p = v["port"].as_u64().unwrap_or(port as u64) as u16;
                            let compact = v["compact"].as_str().unwrap_or("").to_owned();
                            let full = v["full"].as_str().unwrap_or("").to_owned();
                            if compact.is_empty() && full.is_empty() {
                                Err("提示词返回为空".into())
                            } else {
                                Ok((p, compact, full))
                            }
                        }
                    })
                };
                Ok(Reply::AiPromptLoaded(res))
            },
            Task::PopupScaleSave(scale) => {
                let res = settings::popup_scale_request(scale).map_err(str::to_owned).and_then(|body| {
                    if demo {
                        let parsed = settings::parse_popup_scale(&serde_json::json!({"ok": true, "scale": body["scale"].clone()}))?;
                        popup_demo["scale"] = serde_json::json!(parsed);
                        Ok(parsed)
                    } else {
                        let (status, v) = settings::post_json(&settings_http, port, "/api/popup/scale", &body)?;
                        if status != 200 { return Err(settings::api_error_message(status, &v, "保存浮窗缩放失败")); }
                        settings::parse_popup_scale(&v)
                    }
                });
                let note = res.is_ok().then(|| if demo { "模拟 · 浮窗缩放已保存".to_owned() } else { "浮窗缩放已保存".to_owned() });
                Ok(Reply::PopupScaleLoaded(res, note, true))
            },
            Task::Load(7,..) => (|| {
                let data=if demo {clipboard_demo.clone()}else{fetch(&http,port,"/api/clipboard/history")?};
                let list=services::Page::Clipboard.decode(&data)?;
                let key=if demo {"Ctrl+Alt+V · 演示".into()}else{
                    fetch(&settings_http,port,"/api/hotkeys").map(|d|pages::clip_key(&d)).unwrap_or_else(|_|"快捷键不可用".into())
                };
                Ok(Reply::Clips(list,key))
            })(),
            Task::Load(6,..)=>(|| {
                let data=if demo {epic_demo.clone()}else{fetch(&http,port,"/api/games/epic")?};
                Ok(Reply::EpicState(services::Page::Epic.decode(&data)?,data,String::new()))
            })(),
            Task::Load(4,_,key,k,_)=>(|| {
                let data=if demo {
                    let mut v=fixture(services::Page::Rankings);
                    v["category"]=serde_json::json!(if k==2 {"livebench__overall"}else{&key});v
                }else{fetch(&http,port,&format!("/api/ai/rankings?category={}",services::enc(&key)))?};
                Ok(Reply::Ranking(pages::rankings(&data,&key,k)?,data))
            })(),
            Task::Load(3,_,q,k,_) if demo=>{
                let mut data=fixture(services::Page::News);
                let cat=services::news_category(k);
                data["items"].as_array_mut().unwrap().retain(|v|(k==0||v["category"]==cat)&&v.to_string().to_lowercase().contains(&q.trim().to_lowercase()));
                services::Page::News.decode(&data).map(Reply::Listing)
            },
            Task::ClipboardMutation(action,id,enabled,confirmed)=>services::clipboard_mutation_request(&action,&id,enabled,confirmed).and_then(|body|{
                let reply=if demo {
                    let ack=match action.as_str(){
                        "toggle"=>{clipboard_demo["enabled"]=serde_json::json!(enabled);serde_json::json!({"ok":true,"enabled":enabled})},
                        "delete"=>{let items=clipboard_demo["items"].as_array_mut().expect("demo list");let count=items.len();items.retain(|item|item["id"].as_u64()!=body["id"].as_u64());serde_json::json!({"ok":true,"deleted":count!=items.len()})},
                        "clear"=>{clipboard_demo["items"]=serde_json::json!([]);serde_json::json!({"ok":true})},
                        _=>unreachable!(),
                    };
                    Ok(ack)
                }else{post(&http,port,"/api/clipboard/action",&body)}?;
                services::clipboard_mutation_ack(&body,&reply)?;
                let data=if demo{Ok(clipboard_demo.clone())}else{fetch::<serde_json::Value>(&http,port,"/api/clipboard/history")};
                match data.and_then(|v|services::clipboard_mutation_readback(&body,&reply,&v)){
                    Ok((listing,note))=>Ok(Reply::ClipboardMutation(Some(listing),if demo{format!("模拟 · {note}")}else{note})),
                    Err(_)=>Ok(Reply::ClipboardMutation(None,"已收到操作应答；状态未确认，请刷新".into())),
                }
            }),
            Task::Load(p,_,_,k,_) if (matches!(p,13|14)||(16..=20).contains(&p))&&k>=100 => account_views::Selection::read(p,k-100).run(demo,port),
            Task::Load(p,_,q,k,_) => services::Page::from_id(p,k).and_then(|v| v.path(&q,k).map(|path|(v,path)))
                .ok_or("当前页面不需要读取接口").and_then(|(p,path)| {
                    if demo {p.decode(&fixture(p)).map(Reply::Listing)}
                    else {fetch(&http,port,&path).and_then(|data|p.decode_selection(&data,k)).map(Reply::Listing)}
                }),
            Task::Translate(text,to,engine) => pages::result_for_engine(engine,&text,to,&http,port,demo),
            Task::Epic(action) => action.run(&http,port,demo,&mut epic_demo),
            Task::Command(cmd) => cmd.run(&http,port,demo),
            Task::Section(req) => req.run(demo,port),
            Task::Utility(req) => req.run(port,demo),
            Task::Scan(path) => if demo {
                Ok(Reply::Listing(services::Listing{rows:vec![services::Row{
                    id:"demo-scan".into(),title:"演示目录".into(),subtitle:"3 个文件".into(),
                    tag:"12.00 MiB".into(),detail:"12582912 字节 · 3 个文件（逻辑大小）".into(),
                    rank:0,metrics:Vec::new(),free_percent:None,
                }],note:"演示扫描 · 未读取磁盘".into()}))
            } else { disk::scan(&path).map(Reply::Listing) },
            Task::Copy(id) => services::copy_request(&id).and_then(|body|{
                if demo {return Ok(Reply::Copied(None))}
                let data=post(&http,port,"/api/clipboard/action",&body)?;
                if data["ok"].as_bool()!=Some(true){return Err("复制未成功，条目可能已经移除");}
                Ok(Reply::Copied(services::Page::Clipboard.decode(&data).ok()))
            }),
        };
        if weak.upgrade_in_event_loop(move |ui| {
            // Release mutation locks even if the user switched away while a save was in flight.
            if clearing_appr_save { ui.set_settings_appr_saving(false); }
            if clearing_module_save { ui.set_settings_module_saving(false); }
            if clearing_quota_save { ui.set_settings_quota_saving(false); }
            if clearing_popup_save { ui.set_settings_popup_saving(false); }
            // A superseded read must not release the page that replaced it.
            if ticket.is_none_or(|t| t == ui.get_load_ticket()) { ui.set_busy(false); ui.set_loading(false); }
            if !view_is_current((ui.get_page(),ui.get_view_revision()),(page,revision)) { return; }
            if let Some(c) = expected_choice { if ui.get_page() == 9 && ui.get_choice() != c { return; } }
            if result.is_err() && matches!(page,3|4) {ui.set_feed_pending(false);ui.set_feed_status(Default::default());}
            if result.is_err() && page==6 {ui.set_epic_auto(-1);ui.set_epic_count(0);ui.set_epic_running(false);}
            if result.is_err() && matches!(page,8|15) {ui.set_tool_pending(Default::default());ui.set_tool_confirm(false);ui.set_tool_preview(false);}
            let result=result.map(|reply|pages::apply(&ui,reply,port));
            let copied=matches!(&result,Ok(Reply::Copied(_)));
            let mutation_note=match &result{Ok(Reply::ClipboardMutation(_,note))=>Some(note.clone()),_=>None};
            match result {
                Ok(Reply::Section(listing))=>{
                    let (rows,note)=listing_to_entries(listing);
                    ui.set_section_confirm(false);show_panel_rows(&ui,rows);ui.set_panel_status(note.into());
                }
                Ok(Reply::SectionFull(listing, snapshot))=>{
                    let (rows,note)=listing_to_entries(listing);
                    ui.set_section_confirm(false);show_panel_rows(&ui,rows);ui.set_panel_status(note.into());
                    agent_zones::sync_zone(&ui, &snapshot);
                }
                Ok(Reply::Utility(v))=>utilities::apply(&ui,v),
                Ok(Reply::AppearanceLoaded(l, view, update_bg, notice)) if ui.get_page() == 9 && ui.get_choice() == 0 => {
                    let (rows, note) = listing_to_entries(l);
                    let config=rows.iter().map(|r|(r.key.to_string(),serde_json::Value::from(r.detail.as_str()))).collect::<serde_json::Map<_,_>>();
                    theme::apply_config(&ui,&config.into());
                    apply_appearance_view(&ui, &view, update_bg);
                    show_panel_rows(&ui, rows);
                    if let Some(msg) = notice {
                        ui.set_settings_appr_notice(msg.clone().into());
                        ui.set_panel_status(msg.into());
                    } else {
                        ui.set_settings_appr_notice(Default::default());
                        ui.set_panel_status(if demo { "示例数据".into() } else { format!("已同步 · {note}").into() });
                    }
                },
                Ok(Reply::HotkeysLoaded(l)) if ui.get_page() == 9 && ui.get_choice() == 1 => {
                    let (rows, note) = listing_to_entries(l);
                    apply_hotkey_rows(&ui, &rows);
                    show_panel_rows(&ui, rows);
                    ui.set_settings_hotkey_error(Default::default());
                    ui.set_panel_status(if demo { "示例数据".into() } else { format!("已同步 · {note}").into() });
                },
                Ok(Reply::HotkeyError(msg)) if ui.get_page() == 9 && ui.get_choice() == 1 => {
                    ui.set_settings_hotkey_error(msg.clone().into());
                    ui.set_panel_status(msg.into());
                },
                Ok(Reply::ModulesLoaded(l, items)) if ui.get_page() == 9 && ui.get_choice() == 2 => {
                    let (rows, note) = listing_to_entries(l);
                    if !demo {
                        let installed: Vec<String> = items.iter().filter(|m| m.installed).map(|m| m.id.clone()).collect();
                        apply_module_nav(&ui, &installed);
                    }
                    SETTINGS_MODULES.with(|store| *store.borrow_mut() = items.clone());
                    apply_module_groups(&ui, &items);
                    show_panel_rows(&ui, rows);
                    ui.set_panel_status(if demo { "示例数据".into() } else { format!("已同步 · {note}").into() });
                },
                Ok(Reply::ModuleMutated(res)) if ui.get_page() == 9 && ui.get_choice() == 2 => {
                    ui.set_module_dialog_open(false);
                    ui.set_module_dialog_delete_data(false);
                    match res {
                        Ok((l, items, note)) => {
                            let (rows, _) = listing_to_entries(l);
                            if !demo {
                                let installed: Vec<String> = items.iter().filter(|m| m.installed).map(|m| m.id.clone()).collect();
                                apply_module_nav(&ui, &installed);
                                if !installed.iter().any(|x| x == "totem-glyph") {
                                    TOTEM_CTRL.with(|cell| {
                                        if let Some(ctrl) = cell.borrow().as_ref() {
                                            ctrl.clear(&ui);
                                        }
                                    });
                                    if ui.get_page() == 22 {
                                        ui.invoke_navigate(0);
                                    }
                                }
                            }
                            SETTINGS_MODULES.with(|store| *store.borrow_mut() = items.clone());
                            apply_module_groups(&ui, &items);
                            show_panel_rows(&ui, rows);
                            ui.set_settings_module_status_warn(false);
                            ui.set_settings_module_status(note.clone().into());
                            ui.set_panel_status(note.into());
                        }
                        Err(err) => {
                            ui.set_settings_module_status_warn(true);
                            ui.set_settings_module_status(err.clone().into());
                            ui.set_panel_status(err.into());
                        }
                    }
                },
                Ok(Reply::QuotaLoaded(res, note, is_save)) if ui.get_page() == 9 && ui.get_choice() == 3 => {
                    match res {
                        Ok(paths) => {
                            ui.set_settings_quota_codex(paths.codex.into());
                            ui.set_settings_quota_claude(paths.claude.into());
                            ui.set_settings_quota_found_codex(paths.found_codex.into());
                            ui.set_settings_quota_found_claude(paths.found_claude.into());
                            ui.set_settings_quota_ready(true);
                            let msg = note.unwrap_or_else(|| if demo { "示例数据 · 仅保存路径".to_owned() } else { "已读取；留空表示自动探测".to_owned() });
                            ui.set_settings_quota_status(msg.clone().into());
                            ui.set_panel_status(msg.into());
                        }
                        Err(err) => {
                            if !is_save { ui.set_settings_quota_ready(false); }
                            ui.set_settings_quota_status(err.clone().into());
                            ui.set_panel_status(err.into());
                        }
                    }
                },
                Ok(Reply::PopupScaleLoaded(res, note, is_save)) if ui.get_page() == 9 && ui.get_choice() == 4 => {
                    match res {
                        Ok(scale) => {
                            ui.set_settings_popup_scale(scale);
                            ui.set_settings_popup_ready(true);
                            let msg = note.unwrap_or_default();
                            ui.set_settings_popup_status(msg.clone().into());
                            if !msg.is_empty() { ui.set_panel_status(msg.into()); }
                        }
                        Err(err) => {
                            if !is_save { ui.set_settings_popup_ready(false); }
                            ui.set_settings_popup_status(err.clone().into());
                            ui.set_panel_status(err.into());
                        }
                    }
                },
                Ok(Reply::SettingsSystemDone) if ui.get_page() == 9 && ui.get_choice() == 4 => {
                    ui.set_panel_status(if demo { "示例数据".into() } else { "已同步 · 浮窗与本机状态".into() });
                },
                Ok(Reply::AiPromptLoaded(res)) if ui.get_page() == 9 && ui.get_choice() == 5 => {
                    match res {
                        Ok((p, compact, full)) => {
                            let shown = if ui.get_settings_ai_prompt_compact() { compact.clone() } else { full.clone() };
                            SETTINGS_AI_PROMPT.with(|slot| *slot.borrow_mut() = (compact, full));
                            ui.set_settings_ai_prompt_port(p as i32);
                            ui.set_settings_ai_prompt_text(shown.into());
                            ui.set_settings_ai_prompt_ready(true);
                            ui.set_settings_ai_prompt_status(Default::default());
                            ui.set_panel_status(if demo { "示例数据 · AI 接入提示词".into() } else { "已按当前安装模块生成提示词".into() });
                        }
                        Err(err) => {
                            ui.set_settings_ai_prompt_ready(false);
                            ui.set_settings_ai_prompt_text(Default::default());
                            ui.set_settings_ai_prompt_status(err.clone().into());
                            ui.set_panel_status(err.into());
                        }
                    }
                },
                Ok(Reply::Listing(l) | Reply::Copied(Some(l)) | Reply::ClipboardMutation(Some(l),_)) if ui.get_page() == page => {
                    let rows=l.rows.into_iter().map(|r| {
                        let metrics=r.metrics.into_iter().map(|m| CompareDatum {
                            key:m.key.into(),label:m.label.into(),unit:m.unit.into(),
                            value:m.value.into(),preference:m.preference,order:m.order as i32,
                        }).collect::<Vec<_>>();
                        Entry {key:r.id.into(),title:r.title.into(),sub:r.subtitle.into(),badge:r.tag.into(),
                            rank:r.rank,detail:r.detail.into(),availability:r.free_percent.unwrap_or(-1),metrics:metrics.as_slice().into(),..Default::default()}
                    }).collect();
                    let rows = model(rows);
                    if page==9 && ui.get_choice()==0 {
                        let config=rows.iter().map(|r|(r.key.to_string(),serde_json::Value::from(r.detail.as_str()))).collect::<serde_json::Map<_,_>>();
                        theme::apply_config(&ui,&config.into());
                    }
                    if matches!(page,8|15) {
                        utilities::reset(&ui);
                        if read_only_scan { ui.set_tool_kind("readonly".into()); }
                    }
                    if page==7 {
                        if !copied || l.note!="监听状态未知" {ui.set_clipboard_state(l.note.clone().into());}
                        ui.set_clipboard_rows(rows);filter_clipboard(&ui);ui.set_clipboard_actions_ready(true);
                    }
                    else if page==4 {ui.set_rank_rows(rows);filter_rankings(&ui);}
                    else {show_panel_rows(&ui,rows);if page==3 {pages::selected(&ui,port);}}
                    ui.set_panel_status(if let Some(note)=mutation_note{note.into()}else if copied {"已复制到本机剪贴板".into()} else if demo {"示例数据".into()} else {format!("已同步 · {}",l.note).into()});
                },
                Ok(Reply::ClipboardMutation(None,note)) if ui.get_page()==page=>{ui.set_clipboard_actions_ready(false);ui.set_panel_status(note.into());},
                Ok(Reply::Copied(None)) if ui.get_page() == page => {ui.set_clipboard_actions_ready(demo);ui.set_panel_status(if demo {"已模拟复制".into()} else {"已复制到本机剪贴板 · 历史未刷新".into()});},
                Ok(Reply::Dashboard(d, data)) => {
                    dashboard::on_tools_loaded(&ui, dash_prefs::Range::from_days(d), &data.tools);
                    let status=dashboard_status(demo,&data.generated_at);
                    let (rows, n, requests, tokens) = dashboard(data);
                    ui.set_tool_rows(model(rows)); ui.set_source_count(n.to_string().into());
                    ui.set_requests(requests.into()); ui.set_tokens(tokens.into()); ui.set_loaded_days(d);
                    ui.set_dash_status(status.into());
                }
                Ok(Reply::DashboardRange(range, data)) => {
                    dashboard::on_tools_loaded(&ui, range, &data.tools);
                    let status=dashboard_status(demo,&data.generated_at);
                    let (rows, n, requests, tokens) = dashboard(data);
                    ui.set_tool_rows(model(rows)); ui.set_source_count(n.to_string().into());
                    ui.set_requests(requests.into()); ui.set_tokens(tokens.into()); ui.set_loaded_days(range.legacy_days());
                    ui.set_dash_status(status.into());
                }
                Ok(Reply::Monitor(mut data, raw)) => {
                    if data.changed != Some(false) {
                        let running = data.sessions.as_deref().unwrap_or_default().iter().filter(|x| x.status.as_deref() == Some("running")).count();
                        let rows = agent_rows(std::mem::take(&mut data));
                        ui.set_running(running.to_string().into());
                        let rows = model(rows);
                        ui.set_all_session_rows(rows.clone());
                        refresh_sessions(&ui, &rows);
                        agent_monitor::on_loaded(&ui, &raw);
                    }
                    ui.set_agent_status(if demo { "示例数据".into() } else { "实时同步".into() });
                }
                Err(e) if page == 0 => ui.set_dash_status(dashboard_error(e,ui.get_loaded_days()).into()),
                Err(e) if page == 1 => ui.set_agent_status(format!("{e} · 保留已有数据").into()),
                Err(e) if ui.get_page() == page => ui.set_panel_status(e.into()),
                _ => {}
            }
        }).is_err() { break; }
    }
}
// A private in-process loopback fixture for the packaged window, never the installed service.
fn smoke_fixture() -> u16 {
    use std::{io::{BufRead, BufReader, Write}, net::TcpListener};
    use serde_json::json;
    let listener=TcpListener::bind("127.0.0.1:0").expect("fixture listen");
    let port=listener.local_addr().unwrap().port();
    let mut clipboard_reads=0;
    let mut clipboard_fixture=json!({"ok":true,"enabled":true,"items":[{"id":1,"text":"Match first"},{"id":2,"text":"Match second"},{"id":3,"text":"Outside"}]});
    let mut appearance_fixture=fixture(services::Page::Settings);
    let mut hotkey_reads:Option<u32>=None;
    let mut hotkey_fixture=fixture(services::Page::Hotkeys);
    let mut quota_fixture=settings::fixture_quota_config();
    let mut popup_fixture=settings::fixture_popup_scale();
    let mut dashboard_30_reads=0;
    let (mut briefing_reads, mut models_30_reads,mut ranking_reads)=(0,0,0);
    std::thread::spawn(move || for stream in listener.incoming().flatten() {
        let mut sock=stream;
        let _=sock.set_read_timeout(Some(Duration::from_secs(2)));
        let mut request=String::new();
        let mut reader=BufReader::new((&mut sock).take(4096));
        if reader.read_line(&mut request).is_err(){continue;}
        let mut body=Vec::new();
        if request.starts_with("POST ") {
            let mut size=0;
            loop {
                let mut header=String::new();
                if reader.read_line(&mut header).unwrap_or(0)==0 || header=="\r\n"{break;}
                if let Some((name,value))=header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length"){size=value.trim().parse::<usize>().unwrap_or(0);}
                }
            }
            if size>512 {continue;}
            body.resize(size,0);
            if reader.read_exact(&mut body).is_err(){continue;}
        }
        let path=request.split_ascii_whitespace().nth(1).unwrap_or_default();
        let (code,body)=match path {
            "/api/stats/tools?days=7"=>{
                let mut data:serde_json::Value=serde_json::from_str(DEMO_TOOLS).unwrap();
                data["generated_at"]=json!("2026-12-20 09:17:05");
                ("200 OK",data)
            },
            "/api/stats/tools?days=30"=>{
                dashboard_30_reads+=1;
                match dashboard_30_reads {
                    1=>("503 Unavailable",json!({})),
                    2=>("200 OK",json!({"tools":[{"name":"Zero fixture","available":true,"requests":0,"total_tokens":0}]})),
                    _=>("200 OK",json!({"tools":[],"generated_at":false})),
                }
            },
            "/api/ai/briefings?limit=30"=>{
                briefing_reads+=1;
                match briefing_reads {
                    1=>("200 OK",json!({"status":"ok","source":"live","items":[
                        {"id":"issue-old","title":"Oldest issue","published_at":"2026-12-12"},
                        {"id":"issue-new","title":"Newest issue","published_at":"2026-12-20","sections":[{"heading":"Fixture heading","paragraphs":["Fixture body"]}]},
                        {"id":"issue-mid","title":"Middle issue","published_at":"2026-12-18"}
                    ]})),
                    2=>("200 OK",json!({"status":"ok","source":"live","items":[
                        {"id":"issue-mid","title":"Middle issue","published_at":"2026-12-18"},
                        {"id":"issue-new","title":"Newest issue","published_at":"2026-12-20"}
                    ]})),
                    _=>("200 OK",json!({"status":"ok","source":"empty","total":0,"items":[]})),
                }
            },
            "/api/stats/model-sources?days=7"=>("200 OK",json!({"since":100,"until":null,"sources":[
                {"name":"Fixture source","available":true,"has_data":true,"requests":1,"sessions":1,"total_tokens":0,"models":[{"model":"Only in seven","total_tokens":0}]},
                {"name":"Unavailable fixture","available":false,"has_data":false,"reason":"Fixture unavailable"},
                {"name":"No usage fixture","available":true,"has_data":false}
            ]})),
            "/api/stats/model-sources?days=30"=>{
                models_30_reads+=1;
                match models_30_reads {
                    1=>("503 Unavailable",json!({})),
                    2=>("200 OK",json!({"since":50,"until":null,"sources":[
                        {"name":"Fixture source","available":true,"has_data":true,"requests":3,"sessions":2,"total_tokens":84,"models":[{"model":"Only in thirty","total_tokens":84}]}
                    ]})),
                    _=>("200 OK",json!({"since":50,"until":null,"sources":[]})),
                }
            },
            "/api/ai/news?category=all&search="=>{
                std::thread::sleep(Duration::from_millis(450));
                ("200 OK",json!({"items":[{"id":"old","title":"obsolete response"}]}))
            },
            "/api/ai/news?category=all&search=fresh"=>("200 OK",json!({"items":(0..320).map(|i|json!({"id":i,"title":format!("candidate {i}")})).collect::<Vec<_>>()})),
            "/api/ai/news?category=all&search=down"=>("503 Unavailable",json!({})),
            "/api/ai/news?category=all&search=empty"=>("200 OK",json!({"items":[]})),
            "/api/ai/news?category=models&search="=>("200 OK",json!({"category":"models","items":[{"id":"old","title":"older model","published_at":"2026-01-01"},{"id":"new","title":"newer model","published_at":"2026-02-01"}]})),
            "/api/clipboard/history"=>{
                clipboard_reads+=1;
                if clipboard_reads==2 {("503 Unavailable",json!({}))}
                else {("200 OK",clipboard_fixture.clone())}
            },
            "/api/translate" if request.starts_with("POST ")=>{
                let value=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if value==json!({"text":"translation fixture","to":"en","engine":"local"}) {
                    ("200 OK",json!({"engine":"local","to":"en","translation":"first valid result"}))
                } else if value==json!({"text":"wrong language","to":"zh","engine":"local"}) {
                    ("200 OK",json!({"engine":"local","to":"en","translation":"wrong target result"}))
                } else if value==json!({"text":"wrong engine","to":"en","engine":"local"}) {
                    ("200 OK",json!({"engine":"cloud","to":"en","translation":"wrong engine result"}))
                } else if value==json!({"text":"offline fixture","to":"en","engine":"local"}) {
                    ("503 Unavailable",json!({}))
                } else {("400 Bad Request",json!({}))}
            },
            "/api/clipboard/action" if request.starts_with("POST ")=>{
                let action=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if action==json!({"action":"copy","id":2}){
                    clipboard_fixture["items"]=json!([{"id":2,"text":"Match second"},{"id":1,"text":"Match first"},{"id":3,"text":"Outside"}]);
                    ("200 OK",json!({"ok":true,"items":clipboard_fixture["items"].clone()}))
                }else if action==json!({"action":"toggle","enabled":false}){
                    clipboard_fixture["enabled"]=json!(false);
                    ("200 OK",json!({"ok":true,"enabled":false}))
                }else if action==json!({"action":"delete","id":3}){
                    let items=clipboard_fixture["items"].as_array_mut().unwrap();items.retain(|item|item["id"].as_u64()!=Some(3));
                    ("200 OK",json!({"ok":true,"deleted":true}))
                }else if action==json!({"action":"clear"}){
                    clipboard_fixture["items"]=json!([]);
                    ("200 OK",json!({"ok":true}))
                }else{("200 OK",json!({"ok":false}))}
            },
            "/api/ai/rankings?category=aa_index"=>{
                ranking_reads+=1;
                let items=match ranking_reads {
                    1=>json!([{"model":"AA fixture","rank":1,"score":95,"license":"闭源"},
                        {"model":"Positive with tie","rank":2,"score":80,"license":"开源"},
                        {"model":"Unknown with tie","rank":2,"score":80},
                        {"model":"Explicit open","rank":3,"score":55,"open_weights":true}]),
                    2=>json!([{"model":"Unknown only","rank":1,"score":76}]),
                    _=>json!([]),
                };
                ("200 OK",json!({"category":"aa_index","data":{"items":items,"source":"snapshot","updated_at":"2026-01-20"}}))
            },
            "/api/ai/rankings?category=arena__text__coding"=>("200 OK",json!({"category":"overall","data":{"items":[{"model":"wrong fallback"}]}})),
            "/api/ai/rankings?category=arena__text__math"=>("200 OK",json!({"category":"arena__text__math","data":null})),
            "/api/ai/models?source=aa&board=text&limit=160&q="=>("200 OK",json!({"source":"aa","board":null,"items":[{"name":"AA fixture"}]})),
            "/api/ai/models?source=arena&board=vision&limit=160&q="=>("200 OK",json!({"source":"arena","board":"text","items":[{"name":"wrong fallback"}]})),
            "/api/ai/models?source=arena&board=document&limit=160&q="=>("200 OK",json!({"source":"arena","board":"document","items":[{"name":"Document fixture"}]})),
            "/api/stats/daily-heatmap?days=7"=>("200 OK",json!({"days":7,"entries":[{"date":"2026-12-20","sources":{"codex":{"total":0}}}]})),
            "/api/stats/daily-heatmap?days=365"=>{
                let mut days=Vec::new();
                for (m,n) in [31,28,31,30,31,30,31,31,30,31,30,31].into_iter().enumerate() {
                    for d in 1..=n {days.push(json!({"date":format!("2026-{:02}-{d:02}",m+1),"sources":{"codex":{"total":0}}}));}
                }
                ("200 OK",json!({"days":365,"start_date":"2026-01-01","end_date":"2026-12-31","entries":days}))
            },
            "/api/appearance/scalars" if request.starts_with("POST ")=>{
                let value=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if value==json!({"expected":{"fontScale":"1"},"patch":{"fontScale":"1.1"}}) {
                    appearance_fixture["config"]["fontScale"]=json!("1.1");appearance_fixture["exists"]=json!(true);
                    ("200 OK",appearance_fixture.clone())
                } else {("409 Conflict",json!({"ok":false}))}
            },
            "/api/appearance/scalars"=>("200 OK",appearance_fixture.clone()),
            "/api/appearance"=>("200 OK",fixture(services::Page::Settings)),
            "/api/hotkeys" if request.starts_with("POST ")=>{
                let action=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if action==json!({"key":"hotkey_zh","expected":"Ctrl+Alt+Q","value":"ctrl+shift+q"}){
                    hotkey_fixture["hotkeys"]["zh"]=json!("ctrl+shift+q");
                    hotkey_fixture["status"].as_object_mut().unwrap().remove("zh");
                    hotkey_reads=Some(0);
                    ("200 OK",json!({"ok":true}))
                }else{("409 Conflict",json!({"ok":false}))}
            },
            "/api/hotkeys"=>{
                if let Some(n)=hotkey_reads.as_mut(){*n+=1;if *n==3{hotkey_fixture["status"]["zh"]=json!(true);}}
                ("200 OK",hotkey_fixture.clone())
            },
            "/api/modules/state"=>("200 OK",fixture(services::Page::ModuleState)),
            "/api/quota/config" if request.starts_with("POST ")=>{
                let v=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if !v["paths"].is_object() {("400 Bad Request",json!({"ok":false,"error":"paths 需为对象"}))}
                else {
                    for k in ["codex","claude"] { quota_fixture["paths"][k]=json!(v["paths"][k].as_str().unwrap_or("").trim()); }
                    ("200 OK",quota_fixture.clone())
                }
            },
            "/api/quota/config"=>("200 OK",quota_fixture.clone()),
            "/api/popup/scale" if request.starts_with("POST ")=>{
                let v=serde_json::from_slice::<serde_json::Value>(&body).unwrap_or_default();
                if let Some(s)=v["scale"].as_f64().and_then(settings::normalize_popup_scale) {
                    popup_fixture["scale"]=json!((s as f64 * 100.0).round() / 100.0);
                    ("200 OK",popup_fixture.clone())
                } else {("400 Bad Request",json!({"ok":false,"error":"缩放值无效"}))}
            },
            "/api/popup/scale"=>("200 OK",popup_fixture.clone()),
            "/api/toolbox/status"=>("200 OK",settings::fixture_toolbox_status()),
            "/api/stats/health"=>("200 OK",settings::fixture_stats_health()),
            "/api/clashnodes/results?filter=all&q="=>("200 OK",fixture(services::Page::Nodes)),
            "/api/clashnodes/results?filter=ok&q="=>("200 OK",json!({"items":[]})),
            "/api/clashnodes/history?limit=30"=>("200 OK",fixture(services::Page::NodeHistory)),
            other=>dashboard::smoke_fixture_response(other).unwrap_or(("404 Not Found",json!({}))),
        };
        let data=body.to_string();
        let _=write!(sock,"HTTP/1.1 {code}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}",data.len());
    });
    port
}
fn run_loopback_smoke(timer: &Timer, ui: &MainWindow) {
    let w=ui.as_weak(); let step=Cell::new(0); let start=Instant::now();
    timer.start(TimerMode::Repeated,Duration::from_millis(30),move || {
        assert!(start.elapsed()<Duration::from_secs(20),"loopback window timed out at {}",step.get());
        let u=w.upgrade().expect("native window"); let rs=u.get_panel_rows();
        match step.get() {
            0 if !u.get_busy() => {
                assert_eq!(u.get_requests().as_str(),"1145");
                assert_eq!(u.get_source_count().as_str(),"3");
                assert_eq!(u.get_dash_status().as_str(),"本机服务已汇总 · 2026-12-20 09:17:05");
                u.invoke_choose_days(30); step.set(90);
            },
            90 if !u.get_busy() => {
                assert_eq!(u.get_loaded_days(),7);
                assert!(u.get_dash_status().ends_with("保留上次 7 天数据"));
                assert_eq!(u.get_requests().as_str(),"1145");
                u.invoke_refresh(); step.set(91);
            },
            91 if !u.get_busy() => {
                assert_eq!(u.get_loaded_days(),30);
                assert_eq!(u.get_source_count().as_str(),"1");
                assert_eq!(u.get_requests().as_str(),"0");
                assert!(u.get_dash_status().contains("未报告汇总时间"));
                u.invoke_refresh(); step.set(92);
            },
            92 if !u.get_busy() => {
                assert_eq!(u.get_tool_rows().row_count(),0);
                assert_eq!(u.get_source_count().as_str(),"0");
                assert_eq!(u.get_requests().as_str(),"—");
                assert!(!u.get_dash_status().contains("2026"));
                u.invoke_choose_days(7); step.set(93);
            },
            93 if !u.get_busy() => {
                assert_eq!(u.get_loaded_days(),7);
                u.invoke_navigate(3); step.set(1);
            },
            1 if u.get_busy() => { u.set_query("fresh".into()); u.invoke_refresh(); step.set(2); }
            2 => {
                assert_ne!(rs.row_data(0).map(|r|r.title).as_deref(),Some("obsolete response"));
                if rs.row_count()==240 {
                    let row=rs.row_data(0).unwrap();
                    assert_eq!(row.title.as_str(),"candidate 0");
                    u.invoke_select_row(row.key,row.title,row.sub,row.detail);
                    u.set_query("down".into()); u.invoke_refresh(); step.set(3);
                }
            },
            3 if !u.get_busy() => {
                assert!(u.get_panel_status().contains("未连接"));
                assert_eq!(rs.row_count(),240);
                assert_eq!(u.get_panel_title().as_str(),"candidate 0");
                u.set_query("empty".into()); u.invoke_refresh(); step.set(4);
            },
            4 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_key().is_empty() && u.get_panel_title().is_empty());
                u.set_query(Default::default());u.set_choice(1);u.invoke_model_source_changed();step.set(25);
            },
            25 if !u.get_busy() => {
                assert_eq!(rs.row_count(),2);
                assert_eq!(rs.row_data(0).unwrap().key.as_str(),"new");
                u.invoke_navigate(4); step.set(17);
            },
            17 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().title.as_str(),"AA fixture");
                assert!(u.get_panel_status().contains("内置快照"));
                let row=rs.row_data(0).unwrap();u.invoke_select_row(row.key,row.title,row.sub,row.detail);
                assert_eq!(rs.row_count(),4);
                u.set_rank_only_open(true);u.invoke_rank_filter();
                assert_eq!(u.get_panel_rows().iter().map(|e|e.rank).collect::<Vec<_>>(),[2,3]);
                assert_eq!(u.get_podium_rows().iter().map(|e|e.rank).collect::<Vec<_>>(),[3]);
                assert!(u.get_panel_key().is_empty() && !u.get_busy());
                u.set_rank_only_open(false);u.invoke_rank_filter();
                assert_eq!(u.get_panel_rows().row_count(),4);
                u.invoke_refresh();step.set(45);
            },
            45 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().title.as_str(),"Unknown only");
                u.set_rank_only_open(true);u.invoke_rank_filter();assert_eq!(u.get_panel_rows().row_count(),0);
                assert_eq!(u.get_rank_rows().row_count(),1);
                u.invoke_refresh();step.set(46);
            },
            46 if !u.get_busy() => {
                assert!(u.get_rank_only_open());
                assert_eq!(u.get_rank_rows().row_count(),0);
                assert_eq!(rs.row_count(),0);
                u.set_choice(4);u.invoke_model_source_changed();assert!(!u.get_rank_only_open());step.set(18);
            },
            18 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_status().contains("未显示替代榜"));
                u.set_choice(5);u.invoke_model_source_changed();step.set(19);
            },
            19 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_status().contains("暂无缓存"));
                u.invoke_navigate(5);step.set(20);
            },
            20 if !u.get_busy() => {
                let r=rs.row_data(0).unwrap();
                u.invoke_select_row(r.key,r.title,r.sub,r.detail);
                u.invoke_pin_model(0);
                assert!(!u.get_compare_left().is_empty());
                u.set_choice(4);u.invoke_model_source_changed();step.set(21);
            },
            21 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_compare_left().is_empty());
                assert!(u.get_compare_summary().is_empty());
                assert!(u.get_panel_status().contains("未显示替代目录"));
                u.set_choice(5);u.invoke_model_source_changed();step.set(22);
            },
            22 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().title.as_str(),"Document fixture");
                u.invoke_navigate(9); step.set(5);
            },
            5 if !u.get_busy() => {
                assert_eq!(rs.row_count(),4);
                assert_eq!(rs.row_data(0).unwrap().detail.as_str(),"dark");
                assert!(u.get_panel_status().contains("默认外观"));
                assert_eq!(u.global::<Theme>().get_key().as_str(),"dark");
                assert!(rs.iter().any(|row|row.key=="fontScale"&&row.badge=="可编辑"));
                u.invoke_save_appearance("fontScale".into(),"1".into(),"1.1".into());step.set(50);
            },
            50 if !u.get_busy() => {
                assert!(u.get_panel_status().contains("局部外观配置已确认"));
                assert!(rs.iter().any(|row|row.key=="fontScale"&&row.detail=="1.1"));
                u.invoke_save_appearance("fontScale".into(),"1".into(),"1.25".into());
                assert!(!u.get_busy());
                u.invoke_save_appearance("fontScale".into(),"1.1".into(),"1.25".into());step.set(51);
            },
            51 if !u.get_busy() => {
                assert!(u.get_panel_status().contains("保存未确认"));
                assert!(rs.iter().any(|row|row.key=="fontScale"&&row.detail=="1.1"));
                u.set_choice(1); u.invoke_refresh(); step.set(10);
            },
            10 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().detail.as_str(),"Ctrl+Alt+Q");
                assert_eq!(rs.row_data(0).unwrap().badge.as_str(),"可改键");
                assert_eq!(rs.row_data(0).unwrap().sub.as_str(),"已注册");
                assert_eq!(rs.row_data(1).unwrap().sub.as_str(),"未注册");
                assert_eq!(rs.row_data(2).unwrap().sub.as_str(),"未报告");
                u.invoke_save_hotkey("zh".into(),"Ctrl+Alt+Q".into(),"Ctrl+Shift+Q".into());step.set(52);
            },
            52 if !u.get_busy() =>{
                assert_eq!(rs.row_data(0).unwrap().detail.as_str(),"ctrl+shift+q");
                assert_eq!(rs.row_data(0).unwrap().sub.as_str(),"已注册");
                assert!(u.get_panel_status().contains("键位已保存"));
                u.invoke_save_hotkey("zh".into(),"Ctrl+Alt+Q".into(),"Ctrl+Alt+W".into());
                assert!(!u.get_busy());
                u.set_choice(2);u.invoke_refresh();step.set(11);
            },
            11 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().badge.as_str(),"未安装");
                u.invoke_navigate(15); step.set(6);
            },
            6 if !u.get_busy() => {
                assert_eq!(rs.row_count(),1);
                u.set_choice(1); u.invoke_refresh(); step.set(7);
            },
            7 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                u.set_choice(8); u.invoke_refresh(); step.set(8);
            },
            8 if !u.get_busy() => {
                assert_eq!(rs.row_count(),4);
                assert_eq!(rs.row_data(0).unwrap().title.as_str(),"2026-12-19");
                assert_eq!(rs.row_data(1).unwrap().sub.as_str(),"本轮中止");
                assert!(u.get_panel_status().contains("只读本机历史"));
                u.invoke_navigate(7); step.set(12);
            },
            12 if !u.get_busy() => {
                assert_eq!(rs.row_count(),3);
                assert!(u.get_panel_status().contains("监听开启"));
                u.set_query(" MATCH ".into()); u.invoke_clipboard_filter();
                assert!(!u.get_busy()); step.set(13);
            },
            13 if !u.get_busy() => {
                assert_eq!(rs.row_count(),2);
                let row=rs.row_data(1).unwrap();
                assert_eq!(row.key.as_str(),"2");
                u.invoke_select_row(row.key.clone(),row.title,row.sub,row.detail);
                u.invoke_copy_selected("3".into());
                assert!(!u.get_busy());
                u.invoke_copy_selected(row.key); step.set(14);
            },
            14 if !u.get_busy() => {
                assert_eq!(u.get_panel_status().as_str(),"已复制到本机剪贴板");
                assert_eq!(rs.row_count(),2);
                assert_eq!(rs.row_data(0).unwrap().key.as_str(),"2");
                assert_eq!(u.get_panel_key().as_str(),"2");
                let row=rs.row_data(1).unwrap();
                u.invoke_select_row(row.key.clone(),row.title,row.sub,row.detail);
                u.invoke_copy_selected(row.key); step.set(15);
            },
            15 if !u.get_busy() => {
                assert!(u.get_panel_status().contains("复制未成功"));
                assert_eq!(rs.row_count(),2);
                assert_eq!(rs.row_data(0).unwrap().key.as_str(),"2");
                u.invoke_refresh(); step.set(16);
            },
            16 if !u.get_busy() => {
                assert!(u.get_panel_status().contains("未连接"));
                assert_eq!(rs.row_count(),2);
                u.set_query("not present".into()); u.invoke_clipboard_filter();
                assert_eq!(u.get_panel_rows().row_count(),0);
                assert!(u.get_panel_key().is_empty());
                u.set_query("outside".into()); u.invoke_clipboard_filter();
                assert_eq!(u.get_panel_rows().row_data(0).unwrap().key.as_str(),"3");
                assert!(!u.get_busy());
                assert!(!u.get_clipboard_actions_ready());
                u.invoke_mutate_clipboard("toggle".into(),"".into(),false);
                assert!(!u.get_busy());
                u.invoke_refresh();step.set(60);
            },
            60 if !u.get_busy()=>{
                assert!(u.get_clipboard_actions_ready());
                u.invoke_mutate_clipboard("toggle".into(),"".into(),false);step.set(61);
            },
            61 if !u.get_busy()=>{
                assert_eq!(u.get_clipboard_state().as_str(),"监听暂停");
                assert_eq!(u.get_clipboard_rows().row_count(),3);
                let row=rs.row_data(0).unwrap();
                assert_eq!(row.key.as_str(),"3");
                u.invoke_select_row(row.key.clone(),row.title,row.sub,row.detail);
                u.invoke_mutate_clipboard("delete".into(),row.key.clone(),false);
                assert!(!u.get_busy());
                u.set_clipboard_delete_confirmed(true);
                u.invoke_mutate_clipboard("delete".into(),row.key,false);step.set(62);
            },
            62 if !u.get_busy()=>{
                assert_eq!(u.get_panel_status().as_str(),"所选历史已删除");
                assert_eq!(u.get_clipboard_rows().row_count(),2);
                assert_eq!(rs.row_count(),0); // current filter no longer matches
                u.invoke_mutate_clipboard("clear".into(),"".into(),false);
                assert!(!u.get_busy());
                u.set_clipboard_clear_confirmed(true);
                u.invoke_mutate_clipboard("clear".into(),"".into(),false);step.set(63);
            },
            63 if !u.get_busy()=>{
                assert_eq!(u.get_panel_status().as_str(),"全部剪贴板历史已清空");
                assert_eq!(u.get_clipboard_rows().row_count(),0);
                assert_eq!(u.get_clipboard_state().as_str(),"监听暂停");
                assert!(!u.get_clipboard_clear_confirmed());
                u.invoke_navigate(12);step.set(23);
            },
            23 if !u.get_busy() => {
                assert_eq!(rs.row_data(0).unwrap().badge.as_str(),"0");
                u.set_choice(4);u.invoke_model_source_changed();step.set(24);
            },
            24 if !u.get_busy() => {
                assert_eq!(rs.row_count(),365);
                assert_eq!(rs.row_data(0).unwrap().key.as_str(),"2026-12-31");
                assert_eq!(rs.row_data(364).unwrap().key.as_str(),"2026-01-01");
                #[cfg(windows)] { u.invoke_navigate(8); step.set(9); }
                #[cfg(not(windows))] { let _=slint::quit_event_loop(); }
            },
            #[cfg(windows)]
            9 if !u.get_busy() => {
                assert!(rs.row_count()>0);
                assert!(u.get_panel_status().contains("Windows 原生磁盘信息"));
                u.invoke_navigate(3);
                step.set(26);
            },
            #[cfg(windows)]
            26 if u.get_busy() => { u.invoke_navigate(9); step.set(27); },
            #[cfg(windows)]
            27 => {
                assert_eq!(u.get_page(),9);
                assert_ne!(rs.row_data(0).map(|r|r.title).as_deref(),Some("obsolete response"));
                if !u.get_busy() && rs.row_count()==4 {
                    assert_eq!(rs.row_data(0).unwrap().detail.as_str(),"dark");
                    assert!(u.get_panel_key().is_empty());
                    u.invoke_navigate(2); step.set(28);
                }
            },
            28 if !u.get_busy() => {
                assert_eq!(rs.row_count(),3);
                assert_eq!(rs.row_data(0).unwrap().title.as_str(),"Newest issue");
                assert_eq!(u.get_panel_title().as_str(),"Newest issue");
                assert!(u.get_panel_detail().contains("Fixture body"));
                assert_eq!((u.get_briefing_older(),u.get_briefing_newer()),(true,false));
                u.invoke_step_briefing(-1);
                assert_eq!(u.get_panel_title().as_str(),"Newest issue");
                u.invoke_step_briefing(1);
                assert_eq!(u.get_panel_title().as_str(),"Middle issue");
                assert_eq!(u.get_panel_subtitle().as_str(),"2026-12-18");
                assert_eq!((u.get_briefing_older(),u.get_briefing_newer()),(true,true));
                u.invoke_step_briefing(1);u.invoke_step_briefing(1);
                assert_eq!(u.get_panel_title().as_str(),"Oldest issue");
                assert_eq!((u.get_briefing_older(),u.get_briefing_newer()),(false,true));
                u.invoke_step_briefing(-1);
                assert_eq!(u.get_panel_title().as_str(),"Middle issue");
                u.invoke_step_briefing(1);
                u.invoke_refresh(); step.set(34);
            },
            34 if !u.get_busy() => {
                assert_eq!(rs.row_count(),2);
                assert_eq!(u.get_panel_key().as_str(),"issue-new");
                assert_eq!((u.get_briefing_older(),u.get_briefing_newer()),(true,false));
                u.invoke_refresh();step.set(29);
            },
            29 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_title().is_empty());
                assert!(u.get_panel_status().contains("暂无每日要闻缓存"));
                assert_eq!((u.get_briefing_older(),u.get_briefing_newer()),(false,false));
                u.invoke_step_briefing(1);
                assert!(u.get_panel_key().is_empty());
                u.invoke_navigate(11); step.set(30);
            },
            30 if !u.get_busy() => {
                assert_eq!(rs.row_count(),4);
                assert_eq!(rs.row_data(1).unwrap().badge.as_str(),"不可用");
                assert_eq!(rs.row_data(2).unwrap().badge.as_str(),"没有用量");
                let row=rs.row_data(3).unwrap();
                assert_eq!((row.title.as_str(),row.badge.as_str()),("Only in seven","0"));
                u.invoke_select_row(row.key,row.title,row.sub,row.detail);
                u.set_choice(1);
                u.invoke_model_source_changed();
                assert_eq!(u.get_panel_rows().row_count(),0,"seven-day rows leaked into thirty-day selection");
                assert!(u.get_panel_key().is_empty());
                step.set(31);
            },
            31 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_key().is_empty());
                assert!(u.get_panel_status().contains("未连接"));
                u.invoke_refresh(); step.set(32);
            },
            32 if !u.get_busy() => {
                assert_eq!(rs.row_count(),2);
                let row=rs.row_data(1).unwrap();
                assert_eq!((row.title.as_str(),row.badge.as_str()),("Only in thirty","84"));
                u.invoke_select_row(row.key,row.title,row.sub,row.detail);
                u.invoke_refresh();step.set(33);
            },
            33 if !u.get_busy() => {
                assert_eq!(rs.row_count(),0);
                assert!(u.get_panel_key().is_empty() && u.get_panel_title().is_empty());
                u.invoke_navigate(10);u.invoke_translate("   ".into(),1);step.set(40);
            },
            40 if !u.get_busy() => {
                assert_eq!(u.get_panel_status().as_str(),"先输入待翻译的文字");
                assert!(u.get_translation().is_empty());
                u.invoke_translate(" translation fixture ".into(),1);step.set(41);
            },
            41 if !u.get_busy() => {
                assert_eq!(u.get_translation().as_str(),"first valid result");
                assert!(u.get_panel_status().contains("翻译完成"));
                u.invoke_translate("wrong language".into(),0);step.set(42);
            },
            42 if !u.get_busy() => {
                assert!(u.get_translation().is_empty());
                assert_eq!(u.get_panel_status().as_str(),"服务返回的目标语言不匹配");
                u.invoke_translate("wrong engine".into(),1);step.set(43);
            },
            43 if !u.get_busy() => {
                assert_eq!(u.get_panel_status().as_str(),"服务没有确认使用本地引擎");
                assert!(u.get_translation().is_empty());
                u.invoke_translate("offline fixture".into(),1);step.set(44);
            },
            44 if !u.get_busy() => {
                assert!(u.get_translation().is_empty());
                assert!(u.get_panel_status().contains("请检查本机服务或本地引擎状态"));
                let _=slint::quit_event_loop();
            },
            _=>{}
        }
    });
}
fn save_preview(ui:&MainWindow,path:&std::path::Path) {
    let shell=ui.global::<Theme>().get_bg();let palette=[shell.red(),shell.green(),shell.blue()];
    let shot=ui.window().take_snapshot().expect("native renderer snapshot");
    let (w,h)=(shot.width(),shot.height());
    assert!(w>=860 && h>=510 && w<=3840 && h<=6000, "unexpected preview size {w}x{h}");
    let pixels=shot.as_slice();
    assert!(pixels.iter().filter(|p|[p.r,p.g,p.b]==palette).count()>1000,"expected shell palette");
    let stride=(w as usize*3).next_multiple_of(4);
    let image_size=stride*h as usize;
    let mut bmp=Vec::with_capacity(54+image_size);
    bmp.extend(b"BM");bmp.extend(((54+image_size) as u32).to_le_bytes());
    bmp.extend(0u32.to_le_bytes());bmp.extend(54u32.to_le_bytes());bmp.extend(40u32.to_le_bytes());
    bmp.extend((w as i32).to_le_bytes());bmp.extend((-(h as i32)).to_le_bytes());
    bmp.extend(1u16.to_le_bytes());bmp.extend(24u16.to_le_bytes());
    bmp.extend(0u32.to_le_bytes());bmp.extend((image_size as u32).to_le_bytes());
    bmp.extend([0u8;16]);
    for row in pixels.chunks_exact(w as usize){
        for pixel in row {bmp.extend([pixel.b,pixel.g,pixel.r]);}
        bmp.extend([0u8;3].iter().take(stride-w as usize*3));
    }
    std::fs::write(path,bmp).expect("write synthetic preview");
}

fn nav_matches(labels:&[slint::SharedString],query:&str)->Vec<i32> {
    let words=query.split_whitespace().map(str::to_lowercase).collect::<Vec<_>>();
    labels.iter().enumerate().filter(|(i,label)| {
        if label.is_empty(){return false;}
        let alias=match i{1=>"agent 会话 进程",6=>"游戏",8=>"硬盘 空间 磁盘概览",9=>"外观 热键 快捷键",10=>"划词",14=>"agy",15=>"代理",_=>""};
        let searchable=format!("{} {alias}",label.to_lowercase());
        words.iter().all(|x|searchable.contains(x))
    }).map(|(i,_)|i as i32).collect()
}

const NAV_GROUPS:[(&str,&str,&[i32]);6]=[("overview","总览",&[0]),("ai","AI 专区",&[2,3,4,5]),("agent","Agent 专区",&[16,13,14,1,17,18,19,20]),
    ("games","游戏专区",&[6]),("tools","实用工具",&[8,21,15,10,7,22]),("system","系统",&[9])];
/// Searching and the narrow rail ignore collapsed groups, as in the web UI.
fn nav_groups(visible:&[i32],collapsed:&std::collections::BTreeSet<String>,show_all:bool)->Vec<NavGroup> {
    NAV_GROUPS.iter().filter_map(|(key,label,items)| {
        let shown=items.iter().copied().filter(|i|visible.contains(i)).collect::<Vec<_>>();
        if shown.is_empty() {return None;}
        let closed=!show_all && collapsed.contains(*key);
        Some(NavGroup{key:(*key).into(),label:(*label).into(),count:shown.len() as i32,collapsed:closed,
            items:if closed {ModelRc::default()} else {shown.as_slice().into()}})
    }).collect()
}
fn show_nav(ui:&MainWindow,layout:&theme::Layout) {
    let visible=ui.get_nav_visible().iter().collect::<Vec<_>>();
    let show_all=layout.rail_collapsed || !ui.get_nav_query().trim().is_empty();
    ui.set_rail_collapsed(layout.rail_collapsed);
    ui.set_nav_settings(visible.contains(&9));
    ui.set_nav_groups(nav_groups(&visible,&layout.groups,show_all).as_slice().into());
}

#[cfg(windows)]
mod tray_gate;
#[cfg(windows)]
mod instance;
// Used through `desktop`, which the open-source version does not have.
#[allow(dead_code)]
mod claim;
#[cfg(windows)]
#[allow(dead_code)]
mod claim_window;
#[cfg(windows)]
#[allow(dead_code)]
mod ocr;
#[allow(dead_code)]
mod popup;
#[cfg(windows)]
#[allow(dead_code)]
mod popup_window;
#[cfg(windows)]
#[allow(dead_code)]
mod selection;
#[cfg(windows)]
mod desktop;

#[cfg(windows)]
pub fn harden_dll_search_path() -> bool {
    const LOAD_LIBRARY_SEARCH_USER_DIRS: u32 = 0x0000_0400;
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    let name: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
    let k32 = unsafe { GetModuleHandleW(name.as_ptr()) };
    if k32.is_null() {
        return false;
    }
    let Some(proc_addr) = (unsafe { GetProcAddress(k32, c"SetDefaultDllDirectories".as_ptr().cast()) }) else {
        return false;
    };
    type SetDirs = unsafe extern "system" fn(u32) -> i32;
    let func: SetDirs = unsafe { std::mem::transmute(proc_addr) };
    unsafe { func(LOAD_LIBRARY_SEARCH_SYSTEM32 | LOAD_LIBRARY_SEARCH_USER_DIRS) != 0 }
}

fn main() -> Result<(), slint::PlatformError> {
    #[cfg(windows)]
    {
        let _ = harden_dll_search_path();
        claim_window::preserve_browser_args();
    }
    let args: Vec<String> = std::env::args().collect();
    let demo = args.iter().any(|a| a == "--demo");
    let loopback_smoke = args.iter().any(|a| a == "--smoke-loopback");
    assert!(!loopback_smoke || !demo,"--smoke-loopback provides its own fixture");
    let port = args.windows(2).find_map(|w| if w[0] == "--port" { w[1].parse::<u16>().ok().filter(|n| *n > 0) } else { None }).unwrap_or(8790);
    let port = if loopback_smoke { smoke_fixture() } else { port };
    let explicit_port = args.iter().any(|a| a == "--port");
    let has_upstream = args.iter().any(|a| a == "--upstream");
    #[cfg(windows)]
    let instance = if (demo || loopback_smoke) && !has_upstream && !args.iter().any(|s| s == "--standalone") {
        None
    } else {
        match instance::Instance::acquire(port) {
            Ok(Some(first)) => Some(first),
            Ok(None) => return Ok(()),
            Err(e) => return Err(format!("无法建立单实例保护：{e}").into()),
        }
    };
    let ui = MainWindow::new()?;
    ui.set_app_version(format!("v{}", APP_VERSION.trim()).into());
    ui.on_open_repo_url(move || {
        if !demo {
            let _ = pages::open("https://github.com/TerryYu12/XY-Toolbox-OSS");
        }
    });
    #[cfg(windows)]
    let _instance_timer = instance.map(|first| first.listen(&ui));
    let snapshot_dir=args.windows(2).find(|a|a[0]=="--snapshot-dir").map(|a|std::path::PathBuf::from(&a[1]));
    if snapshot_dir.is_some() {
        assert!(demo && args.iter().any(|a|a=="--smoke-window"),"snapshots are synthetic-only");
        let (width,height)=if args.iter().any(|a|a=="--compact") {(880.,600.)}else{(1280.,880.)};
        // Screenshots of long pages need a window taller than the default.
        let height=args.windows(2).find(|a|a[0]=="--snapshot-height").and_then(|a|a[1].parse().ok()).unwrap_or(height);
        ui.window().set_size(slint::LogicalSize::new(width,height));
    }
    ui.set_demo(demo);
    let smoke=args.iter().any(|a|a.starts_with("--smoke-")||a.starts_with("--isolated-"));
    let persist=!demo && !smoke;
    let mut layout=if persist {theme::Layout::load()} else {theme::Layout::default()};
    if let Some(v)=args.windows(2).find(|a|a[0]=="--theme") {
        assert!(demo && theme::palette(&v[1]).is_some(),"--theme previews a known theme in --demo");layout.theme=v[1].clone();let _=DEMO_THEME.set(v[1].clone());
    }
    theme::install(&ui);theme::set_theme(&ui,&layout.theme);ui.global::<Theme>().set_density(layout.density);
    if persist {
        let scale_w = ui.as_weak();
        let initial_scale = layout.font_scale.clone();
        Timer::single_shot(Duration::from_millis(80), move || {
            if let Some(u) = scale_w.upgrade() { theme::set_scale(&u, &initial_scale); }
        });
    }
    let standalone = args.iter().any(|a| a == "--standalone") || (!demo && !loopback_smoke && !smoke && !explicit_port && !has_upstream);
    // `--upstream <python port> --port <own port> --data <folder> [--fetch]` or `--standalone`: the Rust backend runs in this program.
    #[cfg(windows)]
    let backend = if let Some(u) = args.windows(2).find(|w| w[0] == "--upstream").map(|w| w[1].clone()) {
        let value = |name: &str| args.windows(2).find(|w| w[0] == name).map(|w| w[1].clone()).unwrap_or_else(|| panic!("{name} is needed with --upstream"));
        let own = value("--port").parse().expect("--port is a number");
        Some(desktop::start(own, u.parse().expect("--upstream is a number"), value("--data").into(), args.iter().any(|a| a == "--fetch"), !args.iter().any(|a| a == "--legacy-tools"), &layout.theme).expect("the backend did not start"))
    } else if standalone {
        let data = args.windows(2).find(|w| w[0] == "--data").map(|w| std::path::PathBuf::from(&w[1]))
            .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(std::path::PathBuf::from)))
            .expect("no data directory");
        let fetch_on = !args.iter().any(|a| a == "--no-fetch");
        Some(desktop::start(port, 0, data, fetch_on, !args.iter().any(|a| a == "--legacy-tools"), &layout.theme).expect("the backend did not start"))
    } else {
        None
    };
    let layout=Rc::new(RefCell::new(layout));
    let _updater = updater::install(
        &ui,
        port,
        demo,
        smoke,
        persist,
        layout.clone(),
        args.iter().any(|a| a == "--demo-update"),
    );
    let nav_layout=layout.clone();
    account_views::register(&ui,demo);
    let totem_ctrl = totem::install(&ui, port, demo);
    TOTEM_CTRL.with(|cell| *cell.borrow_mut() = Some(totem_ctrl.clone()));
    let mut full_labels = ui.get_nav_labels().iter().collect::<Vec<_>>();
    for (i, (_, name)) in account_views::extra_entries().into_iter().enumerate() {
        if let Some(slot) = full_labels.get_mut(16 + i) {
            *slot = name.into();
        }
    }
    while full_labels.len() <= 22 {
        full_labels.push(Default::default());
    }
    full_labels[22] = "图片转矢量".into();
    FULL_NAV_LABELS.with(|f| *f.borrow_mut() = full_labels);
    NAV_LAYOUT_REF.with(|cell| *cell.borrow_mut() = Some(layout.clone()));
    if !demo {
        let initial = account_views::installed_ids().unwrap_or_else(|| DEFAULT_INSTALLED_PUBLIC.iter().map(|s| (*s).to_owned()).collect());
        apply_module_nav(&ui, &initial);
    } else {
        let labels = ui.get_nav_labels().iter().collect::<Vec<_>>();
        ui.set_nav_visible(nav_matches(&labels,"").as_slice().into());
        show_nav(&ui,&layout.borrow());
    }
    let nav_weak=ui.as_weak();ui.on_filter_nav(move||{if let Some(u)=nav_weak.upgrade(){
        let cur=u.get_nav_labels().iter().collect::<Vec<_>>();
        u.set_nav_visible(nav_matches(&cur,u.get_nav_query().as_str()).as_slice().into());
        show_nav(&u,&nav_layout.borrow());
    }});
    let w=ui.as_weak();let state=layout.clone();ui.on_toggle_group(move|key|{if let Some(u)=w.upgrade(){
        let mut l=state.borrow_mut();
        if !l.groups.remove(key.as_str()) {l.groups.insert(key.to_string());}
        show_nav(&u,&l);if persist {l.save();}
    }});
    let w=ui.as_weak();let state=layout.clone();ui.on_toggle_rail(move||{if let Some(u)=w.upgrade(){
        let mut l=state.borrow_mut();l.rail_collapsed=!l.rail_collapsed;
        show_nav(&u,&l);if persist {l.save();}
    }});
    let w=ui.as_weak();let state=layout.clone();ui.on_set_density(move|value|{if let Some(u)=w.upgrade(){
        if !theme::DENSITIES.contains(&value) {return;}
        let mut l=state.borrow_mut();l.density=value;u.global::<Theme>().set_density(value);if persist {l.save();}
    }});
    let nav_weak=ui.as_weak();ui.on_open_first_nav(move||{if let Some(u)=nav_weak.upgrade(){
        if let Some(index)=u.get_nav_visible().row_data(0){u.invoke_navigate(index);}
    }});
    let (tx, rx) = mpsc::channel::<QueuedTask>();
    pages::install(&ui,&tx,port);
    utilities::install(&ui,&tx);
    account_views::install(&ui,&tx);
    let weak = ui.as_weak();
    std::thread::spawn(move || worker(demo, port, rx, weak));
    // Agent polling keeps its own lane because its fingerprint must stay ordered.
    let (agent_tx, agent_rx) = mpsc::channel::<QueuedTask>();
    let weak = ui.as_weak();
    std::thread::spawn(move || worker(demo, port, agent_rx, weak));
    let reads = Arc::new(AtomicUsize::new(0));
    let last = Rc::new(Cell::new(Instant::now() - Duration::from_secs(60)));
    let active_range = Rc::new(Cell::new(dash_prefs::Range::from_days(ui.get_days())));
    let last_target = Rc::new(Cell::new((-1, active_range.get())));
    let pending = Rc::new(Cell::new(false));
    let kick = {
        let wr = ui.as_weak(); let last = last.clone(); let target = last_target.clone(); let tx = tx.clone(); let pending = pending.clone(); let ar = active_range.clone();
        Rc::new(move || {
            if let Some(ui) = wr.upgrade() {
                let page=ui.get_page();
                if page==10 {
                    if ui.get_loading() {ui.set_load_ticket(ui.get_load_ticket().wrapping_add(1));ui.set_loading(false);ui.set_busy(false);}
                    return;
                }
                if page == 22 {
                    let range = ar.get();
                    last.set(Instant::now());
                    target.set((page, range));
                    pending.set(false);
                    if ui.get_loading() {
                        ui.set_load_ticket(ui.get_load_ticket().wrapping_add(1));
                        ui.set_loading(false);
                        ui.set_busy(false);
                    }
                    ui.set_panel_status(Default::default());
                    TotemState::get(&ui).invoke_refresh_models();
                    return;
                }
                if !may_load(ui.get_busy(),ui.get_loading(),target.get().0,page,reads.load(Ordering::Relaxed)) {pending.set(true);return;}
                let ticket=ui.get_load_ticket().wrapping_add(1);
                let range=ar.get();
                let inner = if page==0 { Task::LoadDashboard(range, ticket) } else { Task::Load(page,ui.get_days(),if page==4 {pages::board_id(&ui)}else{ui.get_query().to_string()},ui.get_choice(),ticket) };
                let inner=if (16..=20).contains(&page) || (matches!(page,13|14)&&ui.get_section_mode()){
                    Task::Load(page,ui.get_days(),String::new(),ui.get_choice()+100,ticket)
                }else{inner};
                let task=(ui.get_view_revision(), inner);
                let sent=if demo {tx.send(task).is_ok()} else if page==1 {agent_tx.send(task).is_ok()} else {
                    let (once,rx)=mpsc::channel::<QueuedTask>();
                    let (weak,reads)=(ui.as_weak(),reads.clone());
                    reads.fetch_add(1,Ordering::Relaxed);
                    std::thread::spawn(move||{worker(demo,port,rx,weak);reads.fetch_sub(1,Ordering::Relaxed);});
                    once.send(task).is_ok()
                };
                if sent {
                    last.set(Instant::now()); target.set((page, range)); pending.set(false);
                    ui.set_load_ticket(ticket); ui.set_loading(true); ui.set_busy(true);
                }
            }
        })
    };
    let dash_slot: Rc<RefCell<Option<Rc<dashboard::Controller>>>> = Rc::new(RefCell::new(None));
    let on_range_selected: Rc<dyn Fn(&MainWindow, dash_prefs::Range)> = {
        let ar = active_range.clone(); let k = kick.clone(); let slot = dash_slot.clone();
        Rc::new(move |u, range| {
            ar.set(range);
            invalidate_view(u);
            u.set_days(range.legacy_days());
            k();
            if let Some(d) = slot.borrow().as_ref() { d.on_range_changed(u, range); }
        })
    };
    let dash = dashboard::install(&ui, port, demo, persist, layout.clone(), on_range_selected);
    *dash_slot.borrow_mut() = Some(dash.clone());
    let w = ui.as_weak(); let k = kick.clone(); let dash_ref = dash.clone(); ui.on_refresh(move || { if let Some(u) = w.upgrade() { invalidate_view(&u); if u.get_page()==9 { u.set_settings_hotkey_error(Default::default()); u.set_settings_appr_notice(Default::default()); } k(); dash_ref.refresh(&u); } });
    let w=ui.as_weak();ui.on_rank_filter(move || {if let Some(u)=w.upgrade(){
        if u.get_page()==4 {filter_rankings(&u);}
    }});
    let pins=Rc::new(RefCell::new(PinnedModels::default()));
    let w=ui.as_weak(); let k=kick.clone(); let source_pins=pins.clone(); ui.on_model_source_changed(move || {if let Some(u)=w.upgrade(){
        if matches!(u.get_page(),3|4|5|11|12|15) {
            invalidate_view(&u);
            if u.get_page()==4 {u.set_rank_only_open(false);u.set_rank_rows(ModelRc::default());}
            show_panel_rows(&u,ModelRc::default());
            *source_pins.borrow_mut()=PinnedModels::default();
            display_comparison(&u,&source_pins.borrow());u.set_podium_rows(ModelRc::default());
            u.set_panel_status("读取所选来源的缓存".into());k();
        }
    }});
    let w=ui.as_weak(); ui.on_node_mode_changed(move || {
        let Some(u)=w.upgrade() else { return };
        if u.get_page()!=15 || u.get_busy() || !u.get_tool_pending().is_empty() { return; }
        utilities::reset(&u);
        show_panel_rows(&u, ModelRc::default());
        u.set_panel_status("请选择检测操作".into());
    });
    let w = ui.as_weak(); let k = kick.clone(); let nav_pins=pins.clone(); let dash_nav = dash.clone(); ui.on_navigate(move |p| { if let Some(u) = w.upgrade() { invalidate_view(&u); u.set_page(p); u.set_query(Default::default()); u.set_choice(0); u.set_rank_only_open(false);u.set_rank_rows(ModelRc::default());u.set_panel_rows(ModelRc::default()); u.set_zone_summary(ZoneSummary::default()); u.set_podium_rows(ModelRc::default()); u.set_clipboard_rows(ModelRc::default());u.set_clipboard_state(Default::default());u.set_clipboard_actions_ready(false);
        u.set_section_mode(matches!(p, 13 | 14));u.set_section_confirm(false);u.set_section_name(Default::default());
        utilities::reset(&u);u.set_tool_arg(Default::default());u.set_tool_tab(0);
        u.set_feed_pending(false);u.set_feed_status(Default::default());u.set_has_picture(false);u.set_item_link(Default::default());
        u.set_epic_auto(-1);u.set_epic_count(0);u.set_epic_running(false);u.set_epic_tab(0);u.set_epic_rows(Default::default());
        u.set_auto_confirmed(false);u.set_epic_progress(Default::default());u.set_clip_key(Default::default());
        u.set_api_secret(Default::default());u.set_baidu_secret(Default::default());
        if p==10 {u.set_translation(Default::default());u.set_engine(0);u.set_trans_tab(0);}
        if p==22 { totem_ctrl.on_enter(&u); }
        if p==9 {
            u.set_settings_appr_notice(Default::default()); u.set_settings_hotkey_error(Default::default());
            u.set_settings_hotkey_rows(ModelRc::default()); u.set_settings_module_query(Default::default());
            u.set_settings_module_groups(ModelRc::default()); u.set_settings_module_total(0); u.set_settings_module_shown(0);
            u.set_settings_module_status(Default::default()); u.set_settings_module_status_warn(false);
            u.set_settings_module_saving(false); u.set_module_dialog_open(false); u.set_module_dialog_delete_data(false);
            SETTINGS_MODULES.with(|store| store.borrow_mut().clear());
            u.set_settings_card_opacity_known(false); u.set_settings_card_blur_known(false);
            u.set_settings_bg_state("不可用".into()); u.set_settings_bg_opacity("暂无数据".into());
            u.set_settings_bg_brightness("暂无数据".into()); u.set_settings_bg_zoom("暂无数据".into());
            u.set_settings_quota_codex(Default::default()); u.set_settings_quota_claude(Default::default());
            u.set_settings_quota_ready(false); u.set_settings_quota_status(Default::default());
            u.set_settings_popup_ready(false); u.set_settings_popup_status(Default::default());
            u.set_settings_app_version("暂无数据".into()); u.set_settings_toolbox_status(Default::default());
            u.set_settings_service_items(ModelRc::default()); u.set_settings_health_summary("暂无数据".into());
            u.set_settings_health_summary_level(0); u.set_settings_health_status(Default::default());
            u.set_settings_source_items(ModelRc::default());
            u.set_settings_ai_prompt_compact(true); u.set_settings_ai_prompt_text(Default::default());
            u.set_settings_ai_prompt_status(Default::default()); u.set_settings_ai_prompt_port(port as i32);
            u.set_settings_ai_prompt_ready(false);
            SETTINGS_AI_PROMPT.with(|slot| *slot.borrow_mut() = (String::new(), String::new()));
        }
        u.set_panel_status(if p==10 {"默认使用本地引擎，切换后按所选引擎发送".into()}else{"等待本机数据".into()});
        u.set_panel_detail(Default::default()); u.set_panel_key(Default::default()); u.set_panel_subtitle(Default::default()); u.set_panel_title(Default::default()); update_briefing_navigation(&u); u.set_claim_confirmed(false); AiEpicState::get(&u).set_compare_filter(Default::default()); *nav_pins.borrow_mut()=PinnedModels::default();display_comparison(&u,&nav_pins.borrow()); k(); dash_nav.on_page_changed(&u, p); } });
    let w = ui.as_weak(); let k = kick.clone(); let dash_days = dash.clone(); let days_range = active_range.clone(); ui.on_choose_days(move |d| { if let Some(u) = w.upgrade() { let range = dash_prefs::Range::from_days(d); days_range.set(range); invalidate_view(&u); u.set_days(d); k(); dash_days.on_range_changed(&u, range); } });
    let w = ui.as_weak(); ui.on_select_session(move |key, title, details| { if let Some(u) = w.upgrade() {
        u.set_selected_key(key); u.set_detail_title(title); u.set_detail(details);
        agent_monitor::sync_view(&u);
    } });
    let w=ui.as_weak(); ui.on_agent_filter(move || { if let Some(u)=w.upgrade() { refresh_sessions(&u, &u.get_all_session_rows()); agent_monitor::sync_view(&u); } });
    let ms = MonitorState::get(&ui);
    let w = ui.as_weak(); ms.on_select_monitor_session(move |sid| { if let Some(u) = w.upgrade() { agent_monitor::select_session(&u, sid.as_str()); } });
    let w = ui.as_weak(); ms.on_toggle_project(move |key| { if let Some(u) = w.upgrade() { agent_monitor::toggle_project(&u, key.as_str()); } });
    let w = ui.as_weak(); ms.on_toggle_expand(move |key, def_open, is_trace| { if let Some(u) = w.upgrade() { agent_monitor::toggle_expand(&u, key.as_str(), def_open, is_trace); } });
    let w = ui.as_weak(); ms.on_send_intervention(move |mode, text| { if let Some(u) = w.upgrade() { agent_monitor::send_intervention(&u, mode, text.as_str()); } });
    let w = ui.as_weak(); ms.on_abort_session(move || { if let Some(u) = w.upgrade() { agent_monitor::abort_session(&u); } });
    let zs = ZoneState::get(&ui);
    let w = ui.as_weak(); let ztx = tx.clone(); zs.on_zone_action(move |action, id, sub, enabled| {
        let Some(u) = w.upgrade() else { return; };
        let page = u.get_page();
        if u.get_busy() || !(matches!(page, 13 | 14) && u.get_section_mode() || (16..=20).contains(&page)) { return; }
        if let Some((act, target, s, en, arg)) = agent_zones::request_action(&u, action.as_str(), id.as_str(), sub.as_str(), enabled) {
            let op = account_views::Selection::for_action(page, u.get_choice(), act, target, s, en, arg);
            if ztx.send((u.get_view_revision(), Task::Section(op))).is_ok() {
                u.set_busy(true);
                u.set_panel_status("正在提交并核对状态".into());
            }
        }
    });
    let w = ui.as_weak(); let stx = tx.clone(); zs.on_save_profile(move |name| {
        let Some(u) = w.upgrade() else { return; };
        let page = u.get_page();
        if u.get_busy() || !matches!(page, 13 | 14) { return; }
        let trimmed = name.trim().to_owned();
        if trimmed.is_empty() || trimmed.chars().count() > 64 {
            u.set_panel_status("请填写 1–64 字的预设名".into());
            return;
        }
        let op = account_views::Selection::for_action(page, u.get_choice(), "save".into(), String::new(), String::new(), None, trimmed);
        if stx.send((u.get_view_revision(), Task::Section(op))).is_ok() {
            u.set_section_name(Default::default());
            u.set_busy(true);
            u.set_panel_status("正在保存当前登录".into());
        }
    });
    let w = ui.as_weak(); zs.on_copy_handoff(move |idx| {
        if let Some(u) = w.upgrade() { agent_zones::copy_handoff(&u, idx); }
    });
    let w = ui.as_weak(); zs.on_select_pool_row(move |id, title, sub| {
        let Some(u) = w.upgrade() else { return; };
        if let Some(row) = u.get_panel_rows().iter().find(|r| r.key == id) {
            u.invoke_select_row(row.key, row.title, row.sub, row.detail);
        } else {
            u.invoke_select_row(id, title, sub, Default::default());
        }
    });
    let w = ui.as_weak(); zs.on_cancel_confirm(move || {
        if let Some(u) = w.upgrade() { agent_zones::cancel_confirm(&u); }
    });
    let w = ui.as_weak(); zs.on_toggle_deck_card(move |id| {
        if let Some(u) = w.upgrade() { agent_zones::toggle_deck_card(&u, id.as_str()); }
    });
    let w = ui.as_weak(); zs.on_toggle_deck_all(move || {
        if let Some(u) = w.upgrade() { agent_zones::toggle_deck_all(&u); }
    });
    let w=ui.as_weak(); let tr=tx.clone(); ui.on_translate(move |text,to| { if let Some(u)=w.upgrade(){
        if !u.get_busy() && u.get_page()==10 && tr.send((u.get_view_revision(),Task::Translate(text.to_string(),to,u.get_engine()))).is_ok(){
            u.set_translation(Default::default());u.set_panel_status("正在翻译".into());u.set_busy(true)
        }
    } });
    let w=ui.as_weak(); let scan_tx=tx.clone(); ui.on_scan_directory(move |path|{ if let Some(u)=w.upgrade(){
        if !u.get_busy() && u.get_page()==8 && u.get_tool_pending().is_empty() && scan_tx.send((u.get_view_revision(),Task::Scan(path.to_string()))).is_ok(){
            u.set_tool_confirm(false);u.set_tool_preview(false);u.set_busy(true);u.set_panel_status("只读扫描中".into());
        }
    } });
    let w=ui.as_weak(); let epic_tx=tx.clone(); let epic_opt_tx=tx.clone(); let epic_batch_tx=tx.clone(); ui.on_epic_action(move |id| { if let Some(u)=w.upgrade(){
        if u.get_page()!=6 || u.get_busy() || u.get_epic_running(){return;}
        let ae=AiEpicState::get(&u);
        let action=match id.as_str(){
            ""=>pages::Epic::Refresh,
            "@auto" if u.get_epic_auto()==1 || (u.get_epic_auto()==0 && u.get_auto_confirmed())=>pages::Epic::Auto(u.get_epic_auto()==0),
            "@all" if u.get_epic_tab()==0 && u.get_claim_confirmed() && (u.get_epic_count()>0 || ae.get_epic_filtered_claimable()>0)=>{
                let mut ids:Vec<String>=ae.get_epic_list().iter().filter(|c|c.claimable).map(|c|c.key.to_string()).collect();
                if ids.is_empty() {
                    ids=u.get_panel_rows().iter().filter(|r|r.sub=="当前免费").map(|r|r.key.to_string()).collect();
                }
                pages::Epic::Claim(ids)
            }
            _ if u.get_claim_confirmed() && id==u.get_panel_key() && u.get_panel_subtitle().starts_with("当前免费") && (
                (u.get_panel_subtitle()=="当前免费" && u.get_epic_count()>0)
                || ae.get_epic_list().iter().any(|c|c.key==id && (c.claimable || c.retryable))
            )=>pages::Epic::Claim(vec![id.to_string()]),
            _=>return
        };
        if epic_tx.send((u.get_view_revision(),Task::Epic(action))).is_ok(){
            u.set_busy(true);u.set_claim_confirmed(false);u.set_auto_confirmed(false);
        }
    }});
    let w=ui.as_weak(); let appearance_tx=tx.clone(); ui.on_save_appearance(move |key,expected,replacement| {if let Some(u)=w.upgrade(){
        if u.get_page()!=9 || u.get_choice()!=0 || u.get_busy() || u.get_settings_appr_saving(){return;}
        if !u.get_panel_rows().iter().any(|r|r.key==key && r.badge=="可编辑" && r.detail==expected){
            u.set_panel_status("请选择当前可编辑值；请刷新".into());return;
        }
        if appearance_tx.send((u.get_view_revision(),Task::Appearance(key.to_string(),expected.to_string(),replacement.to_string()))).is_ok(){u.set_settings_appr_saving(true);u.set_busy(true)}
    }});
    let w=ui.as_weak();ui.on_pick_theme(move|key|{if let Some(u)=w.upgrade(){
        if let Some(row)=u.get_panel_rows().iter().find(|r|r.key=="theme") {
            if row.detail!=key {u.invoke_save_appearance("theme".into(),row.detail,key);}
        }
    }});
    // Follow appearance changes made in the web UI. Older backends lack /scalars; their full
    // configuration can carry megabytes of images, so it is read once only.
    if persist {
        let weak=ui.as_weak();
        std::thread::spawn(move||{
            let http=ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(8))).build().new_agent();
            loop {
                let live=fetch::<serde_json::Value>(&http,port,"/api/appearance/scalars");
                let once=live.is_err();
                let read=live.or_else(|_|fetch(&http,port,"/api/appearance"));
                let found=read.is_ok();
                if let Ok(v)=read {
                    if weak.upgrade_in_event_loop(move|ui|theme::apply_config(&ui,&v["config"])).is_err() {return;}
                }
                if found && once {return;}
                std::thread::sleep(Duration::from_secs(if found {30}else{5}));
            }
        });
    }
    let w=ui.as_weak();let hotkeys=tx.clone();ui.on_save_hotkey(move|key,expected,value|{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=1||u.get_busy(){return;}
        if !u.get_panel_rows().iter().any(|r|r.key==key&&r.badge=="可改键"&&r.detail==expected){
            u.set_panel_status("请选择当前键位；请刷新".into());return;
        }
        if hotkeys.send((u.get_view_revision(),Task::Hotkey(key.to_string(),expected.to_string(),value.to_string()))).is_ok(){u.set_busy(true);}
    }});
    let w=ui.as_weak(); ui.on_settings_select_tab(move|idx|{if let Some(u)=w.upgrade(){
        if u.get_page()==9 && u.get_choice()!=idx {
            u.set_choice(idx);
            u.set_settings_appr_notice(Default::default());
            u.set_settings_hotkey_error(Default::default());
            u.set_settings_module_status(Default::default());
            u.set_settings_module_status_warn(false);
            u.set_module_dialog_open(false);
            u.set_module_dialog_delete_data(false);
            u.set_settings_ai_prompt_status(Default::default());
            u.invoke_refresh();
        }
    }});
    let w=ui.as_weak(); ui.on_filter_settings_modules(move||{if let Some(u)=w.upgrade(){
        SETTINGS_MODULES.with(|store| apply_module_groups(&u, &store.borrow()));
    }});
    let w=ui.as_weak(); let mod_tx=tx.clone(); ui.on_install_module(move|id|{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=2||u.get_busy()||u.get_settings_module_saving(){return;}
        let id = id.to_string();
        if mod_tx.send((u.get_view_revision(),Task::ModuleMutate(id,true,false))).is_ok(){
            u.set_settings_module_saving(true);u.set_busy(true);
            u.set_settings_module_status_warn(false);
            u.set_settings_module_status("正在安装并恢复模块…".into());
        }
    }});
    let w=ui.as_weak(); ui.on_request_uninstall_module(move|id|{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=2||u.get_busy()||u.get_settings_module_saving(){return;}
        let target = SETTINGS_MODULES.with(|store| store.borrow().iter().find(|m| m.id == id.as_str()).cloned());
        let Some(m) = target.filter(|m| !m.core && m.installed) else {return;};
        let files: Vec<slint::SharedString> = m.data_files.into_iter().map(Into::into).collect();
        u.set_module_dialog_id(m.id.into());
        u.set_module_dialog_name(m.name.into());
        u.set_module_dialog_side_effect(m.side_effect.into());
        u.set_module_dialog_files(files.as_slice().into());
        u.set_module_dialog_delete_data(false);
        u.set_module_dialog_open(true);
    }});
    let w=ui.as_weak(); ui.on_cancel_uninstall_module(move||{if let Some(u)=w.upgrade(){
        if !u.get_settings_module_saving(){
            u.set_module_dialog_open(false);
            u.set_module_dialog_delete_data(false);
        }
    }});
    let w=ui.as_weak(); let mod_tx=tx.clone(); ui.on_confirm_uninstall_module(move||{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=2||u.get_busy()||u.get_settings_module_saving()||!u.get_module_dialog_open(){return;}
        let id = u.get_module_dialog_id().to_string();
        let del = u.get_module_dialog_delete_data();
        if mod_tx.send((u.get_view_revision(),Task::ModuleMutate(id,false,del))).is_ok(){
            u.set_settings_module_saving(true);u.set_busy(true);
            u.set_settings_module_status_warn(false);
            u.set_settings_module_status("正在卸载并停止相关后台实体…".into());
        }
    }});
    let w=ui.as_weak(); let quota_tx=tx.clone(); ui.on_save_quota_config(move|codex,claude,clear|{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=3||u.get_busy()||u.get_settings_quota_saving()||!u.get_settings_quota_ready(){return;}
        if quota_tx.send((u.get_view_revision(),Task::QuotaSave(codex.to_string(),claude.to_string(),clear))).is_ok(){
            u.set_settings_quota_saving(true);u.set_busy(true);
        }
    }});
    let w=ui.as_weak(); let popup_tx=tx.clone(); ui.on_save_popup_scale(move|scale|{if let Some(u)=w.upgrade(){
        if u.get_page()!=9||u.get_choice()!=4||u.get_busy()||u.get_settings_popup_saving()||!u.get_settings_popup_ready(){return;}
        let Some(snapped)=settings::normalize_popup_scale(scale as f64) else {return;};
        if (snapped - u.get_settings_popup_scale()).abs() < 0.001 {return;}
        if popup_tx.send((u.get_view_revision(),Task::PopupScaleSave(snapped))).is_ok(){
            u.set_settings_popup_saving(true);u.set_busy(true);
        }
    }});
    let w=ui.as_weak(); ui.on_set_ai_prompt_compact(move|compact|{if let Some(u)=w.upgrade(){
        u.set_settings_ai_prompt_compact(compact);
        SETTINGS_AI_PROMPT.with(|slot| {
            let (c, f) = &*slot.borrow();
            let text = if compact { c } else { f };
            if !text.is_empty() {
                u.set_settings_ai_prompt_text(text.as_str().into());
            }
        });
        u.set_settings_ai_prompt_status(Default::default());
    }});
    let w=ui.as_weak(); ui.on_copy_ai_prompt(move||{if let Some(u)=w.upgrade(){
        let text = u.get_settings_ai_prompt_text().to_string();
        if text.is_empty() { return; }
        let chars = text.chars().count();
        if crate::selection::write_text(&text) {
            u.set_settings_ai_prompt_status(format!("已复制到剪贴板（{chars} 字），可直接发给 AI 对话").into());
        } else {
            u.set_settings_ai_prompt_status("写入剪贴板失败，请重试".into());
        }
    }});
    let w=ui.as_weak(); ui.on_clipboard_filter(move || {if let Some(u)=w.upgrade(){if u.get_page()==7{u.set_clipboard_delete_confirmed(false);u.set_clipboard_clear_confirmed(false);filter_clipboard(&u);}}});
    let w=ui.as_weak();let clips=tx.clone();ui.on_mutate_clipboard(move|action,id,enabled|{if let Some(u)=w.upgrade(){
        if u.get_page()!=7||u.get_busy()||!u.get_clipboard_actions_ready(){return;}
        let confirmed=match action.as_str(){
            "toggle" if id.is_empty()&&((u.get_clipboard_state()=="监听开启"&&!enabled)||(u.get_clipboard_state()=="监听暂停"&&enabled))=>true,
            "delete" if !id.is_empty()&&id==u.get_panel_key()&&u.get_clipboard_delete_confirmed()=>true,
            "clear" if id.is_empty()&&u.get_clipboard_rows().row_count()>0&&u.get_clipboard_clear_confirmed()=>true,
            _=>false,
        };
        if !confirmed{return;}
        u.set_clipboard_delete_confirmed(false);u.set_clipboard_clear_confirmed(false);
        if clips.send((u.get_view_revision(),Task::ClipboardMutation(action.to_string(),id.to_string(),enabled,confirmed))).is_ok(){
            u.set_busy(true);u.set_clipboard_actions_ready(false);
        }
    }});
    let w=ui.as_weak(); ui.on_copy_selected(move |id| { if let Some(u)=w.upgrade(){
        if !u.get_busy() && u.get_page()==7 && !id.is_empty() && id==u.get_panel_key()
            && tx.send((u.get_view_revision(),Task::Copy(id.to_string()))).is_ok(){u.set_busy(true);u.set_clipboard_actions_ready(false);u.set_clipboard_delete_confirmed(false);u.set_clipboard_clear_confirmed(false)}
    } });
    let w=ui.as_weak(); ui.on_select_row(move |id,title,subtitle,detail|{if let Some(u)=w.upgrade(){
        if u.get_page()==8 && u.get_tool_kind().is_empty() && id.ends_with(":\\") {u.set_tool_arg(id.clone());}
        if u.get_page()==15 && u.get_tool_kind()=="subscriptions"{u.set_tool_arg(title.clone());}
        u.set_section_confirm(false);u.set_tool_confirm(false);
        u.set_panel_key(id); u.set_panel_subtitle(subtitle); u.set_claim_confirmed(false);u.set_clipboard_delete_confirmed(false);u.set_clipboard_clear_confirmed(false); u.set_panel_detail(detail); u.set_panel_title(title);
        update_briefing_navigation(&u);pages::selected(&u,port);
        match u.get_page() {
            2 => ai_epic::sync_briefings(&u),
            3 => ai_epic::sync_news(&u),
            6 => ai_epic::sync_epic(&u),
            _ => {}
        }
    }});
    let w=ui.as_weak(); ui.on_step_briefing(move |offset|{if let Some(u)=w.upgrade(){
        if let Some(row)=briefing_neighbor(&u,offset as isize) {
            u.invoke_select_row(row.key,row.title,row.sub,row.detail);
        }
    }});
    let w=ui.as_weak(); let pick_pins=pins.clone(); ui.on_pin_model(move |side|{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 || !(0..5).contains(&side) {return;}
        let active=u.get_panel_key();
        if active.is_empty(){return;}
        let Some(model)=u.get_panel_rows().iter().find(|r|r.key==active) else{return;};
        let mut slots=pick_pins.borrow_mut();
        if let Some(previous)=slots.iter().position(|m|m.as_ref().is_some_and(|e|e.key==model.key)) {
            if previous!=side as usize {slots[previous]=None;}
        }
        slots[side as usize]=Some(model);
        display_comparison(&u,&slots);
    }});
    let w=ui.as_weak(); let swap_pins=pins.clone(); ui.on_swap_models(move || { if let Some(u)=w.upgrade(){
        if u.get_page()!=5 {return;}
        let mut slots=swap_pins.borrow_mut();
        let used=(0..5).filter(|&i|slots[i].is_some()).collect::<Vec<_>>();
        if used.len()>=2 {
            let last_val=slots[*used.last().unwrap()].take();
            for win in used.windows(2).rev() {
                slots[win[1]]=slots[win[0]].take();
            }
            slots[used[0]]=last_val;
        }
        display_comparison(&u,&slots);
    }});
    let ae=AiEpicState::get(&ui);
    let w=ui.as_weak(); ae.on_select_news_item(move |key|{if let Some(u)=w.upgrade(){
        if let Some(row)=u.get_panel_rows().iter().find(|r|r.key==key){
            u.invoke_select_row(row.key,row.title,row.sub,row.detail);
        }
    }});
    let w=ui.as_weak(); ae.on_select_rank_board(move |idx|{if let Some(u)=w.upgrade(){
        if u.get_page()==4 && idx>=0 && idx!=u.get_choice(){
            u.set_choice(idx);
            u.invoke_model_source_changed();
        }
    }});
    let w=ui.as_weak(); ae.on_select_rank_item(move |k,t,s,d|{if let Some(u)=w.upgrade(){
        u.invoke_select_row(k,t,s,d);
    }});
    let w=ui.as_weak(); let ae_pins=pins.clone(); ae.on_pick_compare_slot(move |slot,picker_idx|{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 || !(0..5).contains(&slot) {return;}
        let mut slots=ae_pins.borrow_mut();
        if picker_idx<=0 {
            slots[slot as usize]=None;
            display_comparison(&u,&slots);
            return;
        }
        let Some(model)=u.get_panel_rows().row_data((picker_idx-1) as usize) else {return;};
        if let Some(prev)=slots.iter().position(|m|m.as_ref().is_some_and(|e|e.key==model.key)) {
            if prev!=slot as usize {slots[prev]=None;}
        }
        slots[slot as usize]=Some(model.clone());
        AiEpicState::get(&u).set_radar_focus_slot(slot);
        display_comparison(&u,&slots);
    }});
    let w=ui.as_weak(); let ae_pins=pins.clone(); ae.on_clear_compare_slot(move |slot|{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 || !(0..5).contains(&slot) {return;}
        let mut slots=ae_pins.borrow_mut();
        slots[slot as usize]=None;
        display_comparison(&u,&slots);
    }});
    let w=ui.as_weak(); let ae_pins=pins.clone(); ae.on_set_radar_focus(move |slot|{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 || !(0..5).contains(&slot) {return;}
        AiEpicState::get(&u).set_radar_focus_slot(slot);
        display_comparison(&u,&ae_pins.borrow());
    }});
    let w=ui.as_weak(); ae.on_select_compare_catalog(move |k,t,s,d,slot|{if let Some(u)=w.upgrade(){
        u.invoke_select_row(k,t,s,d);
        u.invoke_pin_model(slot);
    }});
    let w=ui.as_weak(); let ae_pins=pins.clone(); ae.on_quick_add_compare(move |k,t,s,d|{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 {return;}
        u.invoke_select_row(k.clone(),t,s,d);
        let side = {
            let slots=ae_pins.borrow();
            if let Some(existing)=slots.iter().position(|m|m.as_ref().is_some_and(|e|e.key==k.as_str())){existing as i32}
            else if let Some(empty)=slots.iter().position(Option::is_none){empty as i32}
            else {4}
        };
        u.invoke_pin_model(side);
    }});
    let w=ui.as_weak(); ae.on_filter_compare_catalog(move |q|{if let Some(u)=w.upgrade(){
        if u.get_page()==5 {ai_epic::filter_compare_catalog(&u,q.as_str());}
    }});
    let w=ui.as_weak(); let ae_pins=pins.clone(); ae.on_ensure_default_compare_pins(move ||{if let Some(u)=w.upgrade(){
        if u.get_page()!=5 {return;}
        let mut slots=ae_pins.borrow_mut();
        if slots.iter().all(Option::is_none) {
            let rows=u.get_panel_rows();
            if rows.row_count()>=2 {
                slots[0]=rows.row_data(0);
                slots[1]=rows.row_data(1);
                display_comparison(&u,&slots);
            }
        }
    }});
    let w=ui.as_weak(); ae.on_select_epic_game(move |key|{if let Some(u)=w.upgrade(){
        if let Some(row)=u.get_epic_rows().iter().chain(u.get_panel_rows().iter()).find(|r|r.key==key){
            u.invoke_select_row(row.key,row.title,row.sub,row.detail);
        }
    }});
    let w=ui.as_weak(); ae.on_select_epic_category(move |cat|{if let Some(u)=w.upgrade(){
        if u.get_page()==6 {
            AiEpicState::get(&u).set_epic_category(cat);
            ai_epic::sync_epic(&u);
        }
    }});
    let w=ui.as_weak(); ae.on_toggle_epic_optout(move |key,opt_out|{if let Some(u)=w.upgrade(){
        if u.get_page()!=6 || u.get_busy() || u.get_epic_running(){return;}
        if epic_opt_tx.send((u.get_view_revision(),Task::Epic(pages::Epic::OptOut(vec![key.to_string()],opt_out)))).is_ok(){
            u.set_busy(true);
        }
    }});
    let w=ui.as_weak(); ae.on_batch_epic_optout(move |opt_out|{if let Some(u)=w.upgrade(){
        if u.get_page()!=6 || u.get_busy() || u.get_epic_running(){return;}
        let ids:Vec<String>=AiEpicState::get(&u).get_epic_list().iter()
            .filter(|c|!c.claimed && c.opt_out!=opt_out)
            .map(|c|c.key.to_string())
            .collect();
        if ids.is_empty(){return;}
        if epic_batch_tx.send((u.get_view_revision(),Task::Epic(pages::Epic::OptOut(ids,opt_out)))).is_ok(){
            u.set_busy(true);
        }
    }});
    // Remember the last theme so the next start does not flash the default one.
    let timer = Timer::default();
    let w = ui.as_weak(); let k = kick.clone(); let remembered=layout.clone();
    timer.start(TimerMode::Repeated, Duration::from_secs(2), move || {
        if let Some(u) = w.upgrade() {
            let dt = last.get().elapsed();
            if !u.get_busy() && !u.get_tool_pending().is_empty() {u.invoke_utility(u.get_tool_pending(),Default::default());}
            if !u.get_busy() && u.get_feed_pending() {
                if u.get_page()==4 {u.invoke_page_action("poll".into(),0);}
                if u.get_page()==3 {
                    u.set_feed_pending(false);u.set_feed_status("已重读缓存，可再次刷新查看抓取结果".into());
                    u.invoke_refresh();
                }
            }
            let current=u.global::<Theme>().get_key();
            let cur_scale=theme::last_scale_key();
            if persist && (current!=remembered.borrow().theme.as_str() || (!cur_scale.is_empty() && cur_scale!=remembered.borrow().font_scale.as_str())) {
                let mut l=remembered.borrow_mut();
                l.theme=current.to_string();
                if !cur_scale.is_empty() { l.font_scale=cur_scale; }
                l.save();
            }
            if (!u.get_busy() && pending.get()) || last_target.get() != (u.get_page(), active_range.get())
                || (!u.get_busy() && u.get_page()==6 && u.get_epic_running() && dt>=Duration::from_secs(2))
                || (!demo && !smoke && !u.get_busy() && u.get_page()==7 && u.get_clipboard_actions_ready()
                    && !u.get_clipboard_clear_confirmed() && !u.get_clipboard_delete_confirmed() && dt>=Duration::from_secs(4))
                || (u.get_page() == 1 && dt >= Duration::from_secs(2))
                || (u.get_page() == 0 && (dt >= Duration::from_secs(60))) { k(); }
        }
    });
    kick();
    if args.iter().any(|a| a == "--smoke-window") {
        assert!(demo, "--smoke-window requires --demo");
        let first = ui.as_weak();
        let first_dir=snapshot_dir.clone();
        Timer::single_shot(Duration::from_millis(900), move || {
            let u = first.upgrade().expect("native window");
            assert_eq!(u.get_requests().as_str(), "1145");
            assert_eq!(u.get_source_count().as_str(), "3");
            if let Some(dir)=first_dir.as_ref(){save_preview(&u,&dir.join("dashboard.bmp"));}
            u.invoke_choose_days(30);
        });
        let second = ui.as_weak();
        Timer::single_shot(Duration::from_millis(1600), move || {
            let u = second.upgrade().expect("native window");
            assert_eq!(u.get_loaded_days(), 30);
            let count=u.get_nav_labels().iter().filter(|s|!s.is_empty()).count();
            assert_eq!(u.get_nav_visible().row_count(),count);
            u.set_nav_query("不存在模块".into());u.invoke_filter_nav();u.invoke_open_first_nav();
            assert_eq!(u.get_nav_visible().row_count(),0);assert_eq!(u.get_page(),0);
            u.set_nav_query(Default::default());u.invoke_filter_nav();
            use slint::platform::{Key,WindowEvent};
            let key=|text:slint::SharedString,down| u.window().dispatch_event(
                if down {WindowEvent::KeyPressed{text}} else {WindowEvent::KeyReleased{text}}
            );
            let tap=|text:slint::SharedString| {key(text.clone(),true);key(text,false);};
            tap("x".into());
            assert!(u.get_nav_query().is_empty(),"plain text unexpectedly focused module search");
            key(Key::Control.into(),true);key(Key::Alt.into(),true);
            tap("k".into());
            key(Key::Alt.into(),false);key(Key::Control.into(),false);
            tap("x".into());
            assert!(u.get_nav_query().is_empty(),"Ctrl+Alt+K unexpectedly focused module search");
            key(Key::Control.into(),true);tap("k".into());key(Key::Control.into(),false);
            for ch in ["a","g","e","n","t"] {tap(ch.into());}
            assert_eq!(u.get_nav_query().as_str(),"agent");
            assert_eq!(u.get_nav_visible().row_count(),1);assert_eq!(u.get_nav_visible().row_data(0),Some(1));
            assert_eq!(u.get_nav_groups().row_count(),1);
            tap(Key::Return.into());assert_eq!(u.get_page(),1);
            u.set_nav_query(Default::default());u.invoke_filter_nav();
            assert_eq!(u.get_nav_visible().row_count(),count);
            let shown=|u:&MainWindow|u.get_nav_groups().iter().map(|g|g.items.row_count()).sum::<usize>();
            assert_eq!((u.get_nav_groups().row_count(),shown(&u),u.get_nav_settings()),(6,count,true));
            u.invoke_toggle_group("ai".into());assert_eq!(shown(&u),count-4);
            u.invoke_toggle_rail();assert!(u.get_rail_collapsed());assert_eq!(shown(&u),count);
            u.invoke_toggle_rail();u.invoke_toggle_group("ai".into());assert_eq!(shown(&u),count);
            u.set_nav_query("外观".into());u.invoke_filter_nav();assert!(u.get_nav_settings() && u.get_nav_groups().row_count()==1);
            u.set_nav_query(Default::default());u.invoke_filter_nav();
        });
        let third = ui.as_weak();
        Timer::single_shot(Duration::from_millis(2400), move || {
            use slint::Model;
            let u = third.upgrade().expect("native window");
            assert_eq!(u.get_running().as_str(), "1");
            let row = u.get_session_rows().row_data(1).expect("second session");
            u.invoke_select_session(row.key, row.title.clone(), row.detail);
            assert_eq!(u.get_detail_title(), row.title);
            assert!(u.get_detail().contains("Claude"));
            u.set_agent_source(1); u.invoke_agent_filter();
            assert_eq!(u.get_session_rows().row_count(), 1);
            assert_eq!(u.get_selected_key().as_str(), "demo-1");
            u.set_agent_query("不存在".into()); u.invoke_agent_filter();
            assert_eq!(u.get_session_rows().row_count(), 0);
            assert!(u.get_selected_key().is_empty());
            u.set_agent_query("  XY-TOOLS ".into()); u.invoke_agent_filter();
            assert_eq!(u.get_session_rows().row_count(), 1);
            u.set_agent_source(0); u.set_agent_query(Default::default()); u.set_agent_follow(true);
            u.invoke_select_session("demo-2".into(), "fixture".into(), "".into());
            u.invoke_agent_filter();
            assert_eq!(u.get_selected_key().as_str(), "demo-1");
            if let Some(dir)=snapshot_dir.as_ref(){
                save_preview(&u,&dir.join("agent.bmp"));
                let destination=dir.join("news.bmp");
                let rank_path=dir.join("rankings.bmp");
                let compare_path=dir.join("compare.bmp");
                        let clipboard_path=dir.join("clipboard.bmp");
                        let drives_path=dir.join("drives.bmp");
                        let settings_dir=dir.clone();
                let brief_path=dir.join("briefings.bmp");
                u.invoke_navigate(2);
                let w=u.as_weak();
                Timer::single_shot(Duration::from_millis(500),move||{
                    let brief=w.upgrade().expect("native briefings window");
                    assert_eq!(brief.get_panel_subtitle().as_str(),"2026-12-20");
                    save_preview(&brief,&brief_path);
                    brief.invoke_navigate(3);
                    let w=brief.as_weak();
                    Timer::single_shot(Duration::from_millis(500),move||{
                        let next=w.upgrade().expect("native news window");
                        let item=next.get_panel_rows().row_data(0).expect("news sample");
                        next.invoke_select_row(item.key,item.title,item.sub,item.detail);
                        save_preview(&next,&destination);
                        next.invoke_navigate(4);
                        let w=next.as_weak();
                        Timer::single_shot(Duration::from_millis(500),move||{
                            let ranking=w.upgrade().expect("native ranking window");
                            let first=ranking.get_podium_rows().row_data(0).expect("rank sample");
                            ranking.invoke_select_row(first.key,first.title,first.sub,first.detail);
                            save_preview(&ranking,&rank_path);
                            ranking.set_rank_only_open(true);ranking.invoke_rank_filter();
                            assert_eq!(ranking.get_panel_rows().row_data(0).unwrap().rank,2);
                            assert_eq!(ranking.get_panel_rows().row_count(),1);
                            save_preview(&ranking,&rank_path.with_file_name("rankings-open.bmp"));
                            ranking.invoke_navigate(5);
                            let w=ranking.as_weak();
                            Timer::single_shot(Duration::from_millis(500),move||{
                                let compare=w.upgrade().expect("native compare window");
                                for side in 0..=2 {
                                    let item=compare.get_panel_rows().row_data(side as usize).expect("compare sample");
                                    compare.invoke_select_row(item.key,item.title,item.sub,item.detail);
                                    compare.invoke_pin_model(side);
                                }
                                save_preview(&compare,&compare_path);
                                    compare.invoke_navigate(7);
                                    let w=compare.as_weak();
                                    Timer::single_shot(Duration::from_millis(500),move||{
                                        let clipboard=w.upgrade().expect("native clipboard preview");
                                        assert_eq!(clipboard.get_clipboard_state().as_str(),"监听开启");
                                        clipboard.set_query("筛选".into());clipboard.invoke_clipboard_filter();
                                        assert_eq!(clipboard.get_panel_rows().row_count(),1);
                                        save_preview(&clipboard,&clipboard_path);
                                        clipboard.invoke_navigate(8);
                                        let w=clipboard.as_weak();
                                        Timer::single_shot(Duration::from_millis(500),move||{
                                            let drives=w.upgrade().expect("native disk preview");
                                            assert_eq!(drives.get_panel_rows().row_data(0).unwrap().availability,50);
                                            assert_eq!(drives.get_panel_rows().row_data(1).unwrap().availability,-1);
                                            save_preview(&drives,&drives_path);
                                            drives.invoke_navigate(9);
                                            let settings=drives.as_weak();
                                            Timer::single_shot(Duration::from_millis(350),move||{
                                                let u=settings.upgrade().expect("settings preview");
                                                assert_eq!(u.get_panel_rows().row_count(),4);
                                                save_preview(&u,&settings_dir.join("settings.bmp"));
                                                u.set_choice(1);u.invoke_refresh();
                                                let hot=u.as_weak();
                                                Timer::single_shot(Duration::from_millis(350),move||{
                                                    let u=hot.upgrade().expect("hotkeys preview");
                                                    assert_eq!(u.get_panel_rows().row_data(0).unwrap().sub.as_str(),"已注册");
                                                    assert_eq!(u.get_panel_rows().row_data(2).unwrap().sub.as_str(),"未报告");
                                                    save_preview(&u,&settings_dir.join("hotkeys.bmp"));
                                                    u.set_choice(2);u.invoke_refresh();
                                                    let modules=u.as_weak();
                                                    Timer::single_shot(Duration::from_millis(350),move||{
                                                        let u=modules.upgrade().expect("modules preview");
                                                        assert_eq!(u.get_panel_rows().row_data(0).unwrap().badge.as_str(),"未安装");
                                                        save_preview(&u,&settings_dir.join("modules.bmp"));
                                                        u.set_choice(3);u.invoke_refresh();
                                                        let (quota,quota_dir)=(u.as_weak(),settings_dir.clone());
                                                        Timer::single_shot(Duration::from_millis(350),move||{
                                                            let u=quota.upgrade().expect("quota paths preview");
                                                            assert!(u.get_settings_quota_ready());
                                                            save_preview(&u,&quota_dir.join("quota-paths.bmp"));
                                                            u.set_choice(4);u.invoke_refresh();
                                                        });
                                                        let (system,system_dir)=(u.as_weak(),settings_dir.clone());
                                                        Timer::single_shot(Duration::from_millis(800),move||{
                                                            let u=system.upgrade().expect("system preview");
                                                            assert!(u.get_settings_popup_ready());
                                                            assert_eq!(u.get_settings_service_items().row_count(),3);
                                                            save_preview(&u,&system_dir.join("system.bmp"));
                                                            u.invoke_navigate(15);
                                                        });
                                                        let nodes=u.as_weak();
                                                        Timer::single_shot(Duration::from_millis(1400),move||{
                                                            let n=nodes.upgrade().expect("nodes preview");
                                                            assert!(!n.get_busy(),"fixture node cache should be ready");
                                                            n.set_choice(8);n.invoke_model_source_changed();
                                                            let history=n.as_weak();
                                                            Timer::single_shot(Duration::from_millis(500),move||{
                                                            let u=history.upgrade().expect("history preview");
                                                            let rows=u.get_panel_rows();
                                                            assert_eq!(rows.row_count(),4);
                                                            let r=rows.row_data(1).expect("history record");
                                                            assert_eq!(r.title.as_str(),"20:16:00-05:00");
                                                            u.invoke_select_row(r.key,r.title,r.sub,r.detail);
                                                            save_preview(&u,&settings_dir.join("node-history.bmp"));
                                                            let _=slint::quit_event_loop();
                                                            });
                                                        });
                                                    });
                                                });
                                            });
                                        });
                                    });
                            });
                        });
                    });
                });
            }else{let _=slint::quit_event_loop();}
        });
    }
    let all = Timer::default();
    if args.iter().any(|a| a == "--smoke-all") {
        assert!(demo,"--smoke-all requires --demo");
        let w=ui.as_weak(); let step=Cell::new(0);
        let begun=Instant::now();
        all.start(TimerMode::Repeated,Duration::from_millis(180),move||{
            use slint::Model;
            assert!(begun.elapsed()<Duration::from_secs(30),"native suites timed out");
            let u=w.upgrade().expect("native window");
            if u.get_busy(){return;}
            let i=step.get();
            match i {
                0=>{assert_eq!(u.get_requests().as_str(),"1145");u.invoke_navigate(1);},
                1=>{assert_eq!(u.get_running().as_str(),"1");u.invoke_navigate(2);},
                2..=9=>{
                    let rs=u.get_panel_rows();
                    assert!(rs.row_count()>0,"empty page {}",u.get_page());
                    let row=rs.row_data(0).unwrap();
                    if i==2 {
                        assert_eq!(u.get_panel_key(),row.key);
                        assert_eq!(u.get_panel_subtitle().as_str(),"2026-12-20");
                    }
                    u.invoke_select_row(row.key,row.title.clone(),row.sub,row.detail);
                    assert_eq!(u.get_panel_title(),row.title);
                    if i==4 {
                        let podium=u.get_podium_rows();
                        assert_eq!(rs.row_count(),4); assert_eq!(podium.row_count(),3);
                        assert_eq!(podium.row_data(0).unwrap().badge.as_str(),"90");
                        assert_eq!(podium.row_data(2).unwrap().rank,3);
                    }
                    if i==5 {
                        u.invoke_pin_model(0);
                        assert_eq!(u.get_compare_left().as_str(),"示例 A");
                        let rhs=rs.row_data(1).unwrap();u.invoke_select_row(rhs.key,rhs.title,rhs.sub,rhs.detail);
                        u.invoke_pin_model(1);
                        assert_ne!(u.get_compare_left(),u.get_compare_right());
                        assert!(u.get_compare_summary().contains("B 的输入价格领先"));
                        let third=rs.row_data(2).unwrap();u.invoke_select_row(third.key,third.title,third.sub,third.detail);
                        u.invoke_pin_model(2);
                        assert_eq!(u.get_compare_third().as_str(),"示例 C");
                        assert!(u.get_compare_summary().contains("C 的输入价格领先（0 USD / 1M）"));
                        let table=u.get_compare_lines();
                        let price=table.iter().find(|r|r.label=="输入价格").unwrap();
                        assert_eq!((price.right.as_str(),price.best),("0",2));
                        let code=table.iter().find(|r|r.label=="代码能力").unwrap();
                        assert_eq!((code.right.as_str(),code.best),("未测",0));
                        let before=(u.get_compare_left(),u.get_compare_right(),u.get_compare_third());
                        u.invoke_swap_models();
                        assert_eq!((u.get_compare_left(),u.get_compare_right(),u.get_compare_third()),(before.2,before.0,before.1));
                        assert_eq!(u.get_compare_lines().iter().find(|r|r.label=="输入价格").unwrap().best,0);
                        assert!(u.get_compare_summary().contains("A 的输入价格领先"));
                    }
                    if i==7 {
                        assert_eq!(u.get_clipboard_rows().row_count(),2);
                        assert_eq!(u.get_clipboard_state().as_str(),"监听开启");
                        u.invoke_copy_selected("1".into());
                    }
                    else if i==8 {
                        assert_eq!(rs.row_data(0).unwrap().availability,50);
                        assert_eq!(rs.row_data(1).unwrap().availability,-1);
                        u.invoke_scan_directory("synthetic path".into());
                    }
                    else {u.invoke_navigate(i+1);step.set(if i==9{12}else{i+1});return;}
                },
                10=>{assert!(u.get_panel_status().contains("模拟复制"));u.invoke_navigate(8);step.set(8);return;},
                11=>{assert!(u.get_panel_rows().row_count()>0);u.invoke_navigate(9);step.set(9);return;},
                12=>{u.invoke_translate("fixture".into(),1);},
                13=>{assert!(u.get_translation().contains("演示译文"));u.invoke_navigate(13);step.set(16);return;},
                14..=18=>{
                    assert!(u.get_panel_rows().row_count()>0,"empty page {}",u.get_page());
                    if i==18{u.invoke_navigate(6);}else{u.invoke_navigate(u.get_page()+1);}
                },
                19=>{
                    let offer=u.get_panel_rows().row_data(0).expect("fixture offer");
                    u.invoke_select_row(offer.key.clone(),offer.title,offer.sub,offer.detail);
                    u.set_claim_confirmed(true);u.invoke_epic_action(offer.key);
                },
                20=>{assert!(u.get_panel_status().contains("已模拟操作"));let _=slint::quit_event_loop();},
                _=>unreachable!()
            }
            step.set(match i{7=>10,8=>11,_=>i+1});
        });
    }
    let loopback_timer=Timer::default();
    if loopback_smoke { run_loopback_smoke(&loopback_timer,&ui); }
    #[cfg(windows)]
    if args.iter().any(|a| a == "--isolated-tray-gate") {
        assert!(demo, "tray gate requires synthetic demo");
        return tray_gate::isolated_gate(&ui,args.iter().any(|a| a == "--force-initial-tray-failure"));
    }
    #[cfg(windows)]
    if !args.iter().any(|a| matches!(a.as_str(),"--no-tray"|"--smoke-window"|"--smoke-all"|"--smoke-loopback")) {
        let failure_probe = demo && args.iter().any(|a| a == "--force-initial-tray-failure");
        let ended = tray_gate::run_with_tray(&ui, failure_probe);
        if let Some(app) = &backend { desktop::stop(app); }
        return ended;
    }
    ui.run()
}

#[test]
fn comparison_summary_requires_coverage_and_names_only_one_metric() {
    let e=Some(Entry::default());
    let row=|label:&str,a:&str,b:&str,c:&str,d:&str,f:&str,best|CompareLine{
        label:label.into(),unit:"分".into(),left:a.into(),middle:b.into(),right:c.into(),
        fourth:d.into(),fifth:f.into(),best,
    };
    let two=[e.clone(),None,e.clone(),None,None];
    let three=[e.clone(),e.clone(),e.clone(),None,None];
    let five=[e.clone(),e.clone(),e.clone(),e.clone(),e.clone()];
    assert_eq!(comparison_summary(&[None,None,None,None,None],&[]),"");
    assert_eq!(comparison_summary(&[e,None,None,None,None],&[]),"至少选两个模型才可对比。");
    assert_eq!(comparison_summary(&three,&[row("推理","80","未测","70","—","—",0)]),"所选模型没有共同可比的指标。");
    assert_eq!(comparison_summary(&two,&[row("推理","0","—","0.0","—","—",-1)]),"可对齐的指标没有独占领先。");
    assert_eq!(comparison_summary(&three,&[row("推理","80","未测","70","—","—",0),row("编程","70","60","90","—","—",2)]),
        "当前所选模型中，C 的编程领先（90 分）。");
    assert_eq!(comparison_summary(&five,&[row("速度","70","60","80","85","99",4)]),
        "当前所选模型中，E 的速度领先（99 分）。");
}

#[test]
fn comparison_does_not_guess_with_ties_missing_or_mixed_units() {
    let make=|raw:&[(&str,&str,&str,i32,i32)]| {
        let metrics=raw.iter().map(|(key,unit,value,preference,order)|CompareDatum {
            key:(*key).into(),label:(*key).into(),unit:(*unit).into(),value:(*value).into(),
            preference:*preference,order:*order,
        }).collect::<Vec<_>>();
        Some(Entry{metrics:metrics.as_slice().into(),..Default::default()})
    };
    let a=make(&[("cost","USD / 1M","0",-1,1),("latency","s","2",-1,2),("score","%","72",1,3)]);
    let b=make(&[("cost","USD / 1M","0.0",-1,1),("latency","ms","3000",-1,2),("score","%","81",1,12)]);
    let rows=comparison_rows(&[a,b,None,None,None]);
    assert_eq!(rows.len(),4);
    assert_eq!(rows[0].best,-1);
    assert_eq!(rows.iter().filter(|v|v.label=="latency" && v.best==-1).count(),2);
    let score=rows.iter().find(|v|v.label=="score").unwrap();
    assert_eq!((score.best,score.right.as_str(),score.fourth.as_str(),score.fifth.as_str()),(1,"—","—","—"));
}

#[cfg(test)]
mod tests {
    #[test] fn delayed_results_cannot_restore_an_obsolete_page_or_query() {
        use super::view_is_current;
        assert!(view_is_current((9,3),(9,3)));
        assert!(!view_is_current((9,4),(9,3)));
        assert!(!view_is_current((8,3),(9,3)));
        assert!(!view_is_current((0,4),(0,3)));
        assert!(view_is_current((7,8),(1,3)));
    }
    use super::*;
    #[test] fn dashboard_status_is_aggregate_time_not_source_freshness() {
        use serde_json::json;
        let stamp=json!("2026-12-20 09:17:05");
        assert_eq!(dashboard_status(true,&stamp),"示例数据");
        assert_eq!(dashboard_status(false,&stamp),"本机服务已汇总 · 2026-12-20 09:17:05");
        for absent in [json!(false),json!(null),json!("today"),json!("abc!12-20 09:17:05")] {
            assert_eq!(dashboard_status(false,&absent),"本机服务已返回 · 未报告汇总时间");
        }
        assert_eq!(dashboard_error("本机服务不可用",0),"本机服务不可用 · 暂无成功同步的数据");
        assert_eq!(dashboard_error("本机服务不可用",7),"本机服务不可用 · 保留上次 7 天数据");
    }
    #[test] fn unknown_usage_is_not_zero() {
        let (rows,n,r,t) = dashboard(serde_json::from_str(r#"{"tools":[{"name":"A","available":false,"requests":9,"total_tokens":12},{"name":"B","available":true}]}"#).unwrap());
        assert_eq!((n,r.as_str(),t.as_str()),(0,"—","—"));
        assert_eq!(rows[0].badge.as_str(),"无用量数据");
    }
    #[test] fn summary_sorts_and_keeps_zero() {
        let (rows,n,r,t) = dashboard(serde_json::from_str(r#"{"tools":[{"name":"A","requests":0,"total_tokens":0},{"name":"B","requests":9,"total_tokens":12}]}"#).unwrap());
        assert_eq!((n,r.as_str(),t.as_str()),(2,"9","12"));
        assert_eq!(rows[0].title.as_str(),"B");
        assert_eq!(rows[1].badge.as_str(),"0");
    }
    #[test] fn loopback_http_receives_the_expected_data() {
        use std::{io::{BufRead, BufReader, Write}, net::TcpListener};
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("GET /api/stats/tools?days=7 "));
            loop { line.clear(); if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" { break; } }
            write!(stream,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", DEMO_TOOLS.len(), DEMO_TOOLS).unwrap();
        });
        let agent = ureq::Agent::config_builder().proxy(None).timeout_global(Some(Duration::from_secs(2))).build().into();
        let data: Tools = fetch(&agent, port, "/api/stats/tools?days=7").unwrap();
        assert_eq!(dashboard(data).1, 3);
        h.join().unwrap();
    }
    #[test] fn fingerprints_are_limited_and_events_bounded() {
        assert!(state_fingerprint(Some("abc&limit=99".into())).is_empty());
        assert_eq!(state_fingerprint(Some("a1-c_0".into())),"a1-c_0");
        let x: State = serde_json::from_str(DEMO_AGENTS).unwrap();
        assert_eq!(agent_rows(x)[0].badge.as_str(),"运行中");
    }
}

#[test]
fn saved_hotkey_waits_for_registration_but_not_forever() {
    use serde_json::json;
    let mut n=0;
    let done=settled_hotkeys("zh",5,Duration::ZERO,||{n+=1;Ok(if n<3{json!({"status":{}})}else{json!({"status":{"zh":false}})})}).unwrap();
    assert_eq!((n,done["status"]["zh"].as_bool()),(3,Some(false)));
    let mut n=0;
    assert!(settled_hotkeys("zh",5,Duration::ZERO,||{n+=1;Ok(json!({"status":{"en":true}}))}).unwrap()["status"]["zh"].is_null());
    assert_eq!(n,5);
    assert!(settled_hotkeys("zh",5,Duration::ZERO,||Err("offline")).is_err());
}

#[test]
fn slow_page_yields_only_to_other_pages_within_the_limit() {
    assert!(may_load(false,false,-1,0,0));
    assert!(may_load(true,true,0,7,1));
    assert!(!may_load(true,true,0,0,1));
    assert!(!may_load(true,false,7,0,0));
    assert!(!may_load(true,true,0,7,MAX_READS));
}

#[cfg(windows)]
#[test]
fn dll_search_path_hardening_succeeds_on_windows() {
    assert!(harden_dll_search_path());
}
