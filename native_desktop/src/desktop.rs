//! Runs the Rust backend inside this program and connects it with tray, hotkeys, translation window and claim window.
use crate::{claim_window, ocr, popup_window, selection, tray_gate};
use std::{path::PathBuf, sync::{atomic::{AtomicBool, AtomicU32, Ordering::SeqCst}, Arc, Condvar, Mutex, OnceLock}, thread, time::{Duration, Instant}};
use xy_backend::{hotkeys::Hotkeys, App, Options};

struct Requests(Arc<OnceLock<Arc<Actions>>>);
impl xy_backend::Desktop for Requests {
    fn preview(&self, scale: f64) -> bool { popup_window::preview(scale); true }
    fn show_window(&self) -> bool { tray_gate::show_main(None); true }
    fn sync_module(&self, id: &str, installed: bool) {
        if id != "translate" { return; }
        let Some(actions) = self.0.get() else { return };
        if installed { actions.start_watch(); } else { actions.stop_watch(); }
    }
}
struct Engine(Arc<App>);
impl popup_window::Engine for Engine {
    fn label(&self) -> String { self.0.translate.label() }
    fn stream(&self, text: &str, to: &str, out: &mut dyn FnMut(&str)) -> Result<(), String> { self.0.translate.stream(text, to, out) }
}
struct WatchState { running: bool, stop: bool, gen: u64 }
/// `restored`: the clipboard's number after a selection was read and the old content put back.
struct Actions { app: Arc<App>, borrowed: AtomicBool, restored: AtomicU32, busy: AtomicBool, watch_state: Mutex<WatchState>, watch_wake: Condvar }
impl Actions {
    fn watching(&self) -> bool { self.app.hotkeys.settings()["clipboard_watch"] == true }
    /// Only the local engine needs a server; it is started when the user asks for a translation.
    fn engine_ready(&self) -> bool {
        if self.app.translate.engine() != "local" { return true; }
        let cfg = self.app.translate.config();
        let provider = xy_backend::translate::set(&cfg, "local_provider", "managed").to_lowercase();
        let Err(why) = xy_backend::translate::ready(&cfg) else { return true };
        if provider != "managed" { popup_window::toast(why); return false; }
        if xy_backend::translate::managed_listens() { popup_window::toast("模型正在加载中，请稍候…"); }
        else { popup_window::toast("后端未启动，正在拉起…"); self.app.local.act("toggle", &serde_json::json!({"action": "start"})); }
        let end = Instant::now() + Duration::from_secs(60);
        while Instant::now() < end { if xy_backend::translate::ready(&cfg).is_ok() { return true; } thread::sleep(Duration::from_millis(300)); }
        popup_window::toast("后端启动失败，检查模型/显存");
        false
    }
    fn translate(&self, text: &str, to: &'static str) {
        let limit = self.app.hotkeys.settings()["max_chars"].as_u64().unwrap_or(3000) as usize;
        if text.chars().count() > limit { popup_window::toast("文本过长"); } else { popup_window::show(text.to_owned(), to); }
    }
    fn pressed(&self, name: &str) {
        match name {
            "clip" => tray_gate::show_main(Some(tray_gate::CLIPBOARD_PAGE)),
            _ if !self.engine_ready() => {}
            "ocr" => {
                popup_window::toast("拖选要翻译的屏幕区域（ESC 取消）…");
                let Some(area) = ocr::select() else { return };
                popup_window::toast("识别中…");
                match ocr::text_in(area) { Err(e) => popup_window::toast(format!("OCR 失败: {e}")), Ok(t) if t.is_empty() => popup_window::toast("没识别出文字"), Ok(t) => self.translate(&t, "zh") }
            }
            to => {
                self.borrowed.store(true, SeqCst);
                let text = selection::selected_text();
                self.restored.store(selection::sequence(), SeqCst);
                self.borrowed.store(false, SeqCst);
                match text { None => popup_window::toast("没有选中文字"), Some(t) => self.translate(&t, if to == "en" { "en" } else { "zh" }) }
            }
        }
    }
    fn start_watch(self: &Arc<Self>) {
        if !self.app.installed("translate") { return; }
        let mut s = self.watch_state.lock().unwrap_or_else(|e| e.into_inner());
        if s.running && !s.stop { return; }
        s.gen = s.gen.wrapping_add(1);
        let gen = s.gen;
        s.running = true;
        s.stop = false;
        drop(s);
        let me = self.clone();
        thread::spawn(move || me.watch(gen));
    }
    fn stop_watch(&self) {
        let mut s = self.watch_state.lock().unwrap_or_else(|e| e.into_inner());
        s.stop = true;
        self.watch_wake.notify_all();
    }
    fn wait_watch(&self, gen: u64, dur: Duration) -> bool {
        let deadline = Instant::now() + dur;
        let mut s = self.watch_state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if s.stop || s.gen != gen { return true; }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else { return false };
            let (next, _) = self.watch_wake.wait_timeout(s, rem).unwrap_or_else(|e| e.into_inner());
            s = next;
        }
    }
    /// Copy to translate, when it is switched on; exits cleanly when the translate module is uninstalled.
    fn watch(&self, gen: u64) {
        let (mut seen, mut last) = (selection::sequence(), (String::new(), Instant::now()));
        loop {
            if !self.app.installed("translate") || self.wait_watch(gen, Duration::from_millis(600)) || !self.app.installed("translate") { break; }
            // Asked on both sides of the number, which changes several times while a selection is read.
            if self.borrowed.load(SeqCst) { continue; }
            let now = selection::sequence();
            if now == seen || self.borrowed.load(SeqCst) { continue; }
            seen = now;
            if now == self.restored.load(SeqCst) { continue; }
            if !self.watching() { continue; }
            let Some(text) = selection::read_text().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()) else { continue };
            let limit = self.app.hotkeys.settings()["max_chars"].as_u64().unwrap_or(3000) as usize;
            if text.chars().count() > limit || popup_window::is_own_copy(&text) || (text == last.0 && last.1.elapsed() < Duration::from_secs(2)) { continue; }
            last = (text.clone(), Instant::now());
            popup_window::show(text.clone(), selection::direction(&text));
        }
        let mut s = self.watch_state.lock().unwrap_or_else(|e| e.into_inner());
        if s.gen == gen { s.running = false; }
    }
}
struct Menu(Arc<Actions>);
impl tray_gate::Menu for Menu {
    fn model_state(&self) -> &'static str { if xy_backend::translate::managed_answers(300) { "running" } else if xy_backend::translate::managed_listens() { "starting" } else { "stopped" } }
    fn toggle_model(&self) { let a = self.0.clone(); let on = self.model_state() == "stopped"; thread::spawn(move || a.app.local.act("toggle", &serde_json::json!({"action": if on { "start" } else { "stop" }}))); }
    fn watching(&self) -> bool { self.0.watching() }
    fn toggle_watching(&self) {
        let on = !self.0.watching();
        popup_window::toast(match self.0.app.hotkeys.set("clipboard_watch", on.into()) { Err(_) => "配置不可写入，未修改", Ok(()) if on => "剪贴板监听已开启：复制任意文字即自动翻译", Ok(()) => "剪贴板监听已关闭" });
    }
}

/// Everything is given by the caller; nothing falls back to the production port or data.
pub fn start(listen: u16, upstream: u16, data: PathBuf, fetch: bool, native_tools: bool, theme: &str) -> Result<Arc<App>, Box<dyn std::error::Error>> {
    let slot = Arc::new(OnceLock::new());
    let app = xy_backend::start(Options { native_tools, listen, upstream, data: data.clone(), clipboard: true, fetch, replay: None, model_port: None, desktop: Some(Arc::new(Requests(slot.clone()))) })?;
    let settings = app.hotkeys.settings();
    popup_window::install(Arc::new(Engine(app.clone())), app.hotkeys.scale(), settings["popup_seconds"].as_f64().unwrap_or(8.0), theme)?;
    let actions = Arc::new(Actions { app: app.clone(), borrowed: AtomicBool::new(false), restored: AtomicU32::new(0), busy: AtomicBool::new(false), watch_state: Mutex::new(WatchState { running: false, stop: false, gen: 0 }), watch_wake: Condvar::new() });
    let _ = slot.set(actions.clone());
    tray_gate::set_menu(Box::new(Menu(actions.clone())));
    if let Some(epic) = app.epic.clone() {
        let progress = epic.clone();
        epic.set_window(Box::new(move |games, done| {
            let games = games.iter().map(|g| claim_window::Game {
                title: g["title"].as_str().unwrap_or("").into(),
                url: g["url"].as_str().unwrap_or("").into(),
                official: g["official"].as_bool().unwrap_or(true),
            }).collect();
            let progress = progress.clone();
            claim_window::claim(data.clone(), games, move |i, s| progress.progress(i, s), done)
        }));
    }
    actions.start_watch();
    let owner = app.clone();
    thread::spawn(move || {
        let modules = owner.clone();
        // One action at a time: a second press while the first still works is ignored.
        owner.hotkeys.run(|id| modules.installed(id), move |name| {
            if actions.busy.swap(true, SeqCst) { return; }
            let a = actions.clone();
            thread::spawn(move || { let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| a.pressed(name))); a.busy.store(false, SeqCst); });
        });
    });
    Ok(app)
}
pub fn stop(app: &App) { Hotkeys::stop(&app.hotkeys); app.local.shutdown(); }
