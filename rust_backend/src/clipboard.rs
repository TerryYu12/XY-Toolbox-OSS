//! Clipboard history (`clipboard_history.py`): polls the system clipboard and keeps the latest copied texts.
//! Only one process may own the clipboard and `clipboard_cache.json`, so this runs only with `--clipboard`;
//! without it the routes are relayed to the Python service.
use crate::py;
use serde_json::{json, Value};
use std::{fs, path::PathBuf, sync::{Mutex, MutexGuard}, time::{Duration, SystemTime, UNIX_EPOCH}};

const MAX_ITEMS: usize = 100;
const MAX_CHARS: usize = 20_000;
pub const POLL: Duration = Duration::from_millis(600);

pub trait Board: Send + Sync {
    /// `None` when another program holds the clipboard or it has no text.
    fn read(&self) -> Option<String>;
    fn write(&self, text: &str) -> Result<(), &'static str>;
}

#[derive(Default)]
struct State {
    /// Follows the module switch; the file is read again each time the module is installed.
    active: bool,
    enabled: bool,
    items: Vec<Value>,
    next_id: i64,
    /// Deleted text that is still on the clipboard; ignored until something else is copied.
    skip: Option<String>,
}
pub struct History { store: PathBuf, board: Box<dyn Board>, state: Mutex<State> }

fn now() -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64()) }
fn id_of(item: &Value) -> i64 { py::int(&item["id"]) }
/// `str.strip()`; unlike `trim` it also removes the ASCII separators U+001C..U+001F.
fn strip(s: &str) -> &str { s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)) }

impl State {
    fn load(store: &PathBuf) -> Self {
        let mut s = State { active: true, enabled: true, next_id: 1, ..Default::default() };
        let Ok(raw) = fs::read(store) else { return s };
        let Ok(data) = serde_json::from_slice::<Value>(&raw) else { eprintln!("[clipboard] cache is unreadable"); return s };
        s.items = data["items"].as_array().into_iter().flatten().filter(|i| i.is_object() && py::truthy(&i["text"])).cloned().collect();
        s.items.sort_by(|a, b| b["ts"].as_f64().unwrap_or(0.0).total_cmp(&a["ts"].as_f64().unwrap_or(0.0)));
        s.items.truncate(MAX_ITEMS);
        s.enabled = data.get("enabled").is_none_or(py::truthy);
        s.next_id = s.items.iter().map(id_of).max().unwrap_or(0).max(0) + 1;
        s
    }
    fn promote(&mut self, at: usize) {
        let mut item = self.items.remove(at);
        item["ts"] = json!(now());
        self.items.insert(0, item);
    }
    /// Returns whether the history changed.
    fn add(&mut self, text: &str) -> bool {
        if strip(text).is_empty() { return false; }
        let kept = py::head(text, MAX_CHARS);
        if self.skip.as_deref() == Some(kept) { return false; }
        self.skip = None;
        match self.items.iter().position(|i| i["text"] == kept) {
            Some(0) => return false,
            Some(at) => self.promote(at),
            None => {
                self.items.insert(0, json!({"id": self.next_id, "text": kept, "ts": now(), "chars": kept.chars().count(), "truncated": kept.len() < text.len()}));
                self.next_id += 1;
                self.items.truncate(MAX_ITEMS);
            }
        }
        true
    }
}

impl History {
    pub fn new(store: PathBuf, board: Box<dyn Board>) -> Self { Self { store, board, state: Mutex::default() } }
    fn state(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    fn save(&self, s: &State) {
        let data = json!({"version": 1, "enabled": s.enabled, "updated_at": chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string(), "items": s.items});
        if let Err(e) = py::replace_file(&self.store, data.to_string().as_bytes()) { eprintln!("[clipboard] save failed: {e}"); }
    }
    pub fn follow_module(&self, installed: bool) {
        let mut s = self.state();
        if installed && !s.active {
            *s = State::load(&self.store);
        } else if !installed {
            s.active = false;
            s.items.clear();
            s.items.shrink_to_fit();
            s.skip = None;
        }
    }
    pub fn poll(&self) {
        { let s = self.state(); if !s.active || !s.enabled { return; } }
        let Some(text) = self.board.read() else { return };
        let mut s = self.state();
        if s.active && s.enabled && s.add(&text) { self.save(&s); }
    }
    pub fn view(&self) -> Value {
        let s = self.state();
        json!({"ok": true, "enabled": s.enabled, "total": s.items.len(), "max_items": MAX_ITEMS, "items": s.items})
    }
    pub fn act(&self, body: &Value) -> (u16, Value) {
        match body["action"].as_str().unwrap_or("") {
            "copy" => (200, self.copy(py::int(&body["id"]))),
            "delete" => (200, self.delete(py::int(&body["id"]))),
            "clear" => (200, self.clear()),
            "toggle" => {
                let mut s = self.state();
                s.enabled = py::truthy(&body["enabled"]);
                self.save(&s);
                (200, json!({"ok": true, "enabled": s.enabled, "hint": if s.enabled { "监听已开启" } else { "监听已暂停（历史保留）" }}))
            }
            other => (400, json!({"error": format!("未知 action: {other}")})),
        }
    }
    fn copy(&self, id: i64) -> Value {
        let Some(text) = self.state().items.iter().find(|i| id_of(i) == id).map(|i| py::text(&i["text"])) else {
            return json!({"ok": false, "error": "条目不存在或已被清理"});
        };
        let text = strip(&text);
        if text.is_empty() { return json!({"ok": false, "error": "内容为空"}); }
        if let Err(e) = self.board.write(text) { return json!({"ok": false, "error": e}); }
        let mut s = self.state();
        if let Some(at) = s.items.iter().position(|i| id_of(i) == id) { s.promote(at); }
        self.save(&s);
        json!({"ok": true, "hint": "已复制到系统剪贴板", "items": s.items})
    }
    fn delete(&self, id: i64) -> Value {
        let mut s = self.state();
        let Some(at) = s.items.iter().position(|i| id_of(i) == id) else { return json!({"ok": true, "deleted": false}) };
        let gone = py::text(&s.items.remove(at)["text"]);
        // Compare what would be stored: a truncated entry never equals the full clipboard text.
        if self.board.read().is_some_and(|t| py::head(&t, MAX_CHARS) == gone) { s.skip = Some(gone); }
        self.save(&s);
        json!({"ok": true, "deleted": true})
    }
    fn clear(&self) -> Value {
        let mut s = self.state();
        if let Some(t) = self.board.read().filter(|t| !strip(t).is_empty()) { s.skip = Some(py::head(&t, MAX_CHARS).into()); }
        s.items.clear();
        self.save(&s);
        json!({"ok": true, "hint": "已清空剪贴板历史"})
    }
}

#[cfg(windows)]
pub struct System;
#[cfg(windows)]
pub(crate) fn write_system_clipboard(text: &str) -> Result<(), &'static str> {
    System.write(text)
}
#[cfg(windows)]
mod win {
    use super::{Board, System};
    use std::{ptr::null_mut, slice};
    use windows_sys::Win32::{Foundation::GlobalFree, System::{DataExchange::*, Memory::*}};
    const UNICODE: u32 = 13;
    struct Open;
    impl Open { fn new() -> Option<Self> { (unsafe { OpenClipboard(null_mut()) } != 0).then_some(Open) } }
    impl Drop for Open { fn drop(&mut self) { unsafe { CloseClipboard(); } } }

    impl Board for System {
        fn read(&self) -> Option<String> {
            unsafe {
                if IsClipboardFormatAvailable(UNICODE) == 0 { return None; }
                let _open = Open::new()?;
                let handle = GetClipboardData(UNICODE);
                if handle.is_null() { return None; }
                let p = GlobalLock(handle) as *const u16;
                if p.is_null() { return None; }
                // The size bounds the scan even if the owner forgot the terminator.
                let all = slice::from_raw_parts(p, GlobalSize(handle) / 2);
                let text = String::from_utf16_lossy(&all[..all.iter().position(|c| *c == 0).unwrap_or(all.len())]);
                GlobalUnlock(handle);
                Some(text)
            }
        }
        fn write(&self, text: &str) -> Result<(), &'static str> {
            let data = text.encode_utf16().chain([0]).collect::<Vec<_>>();
            unsafe {
                let _open = Open::new().ok_or("剪贴板被其他程序占用")?;
                let handle = GlobalAlloc(GMEM_MOVEABLE, data.len() * 2);
                if handle.is_null() { return Err("内存分配失败"); }
                let p = GlobalLock(handle) as *mut u16;
                if p.is_null() { GlobalFree(handle); return Err("剪贴板内存锁定失败"); }
                p.copy_from_nonoverlapping(data.as_ptr(), data.len());
                GlobalUnlock(handle);
                EmptyClipboard();
                if SetClipboardData(UNICODE, handle).is_null() { GlobalFree(handle); return Err("写入剪贴板失败"); }
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Option<String>>>);
    impl Fake { fn set(&self, t: &str) { *self.0.lock().unwrap() = Some(t.into()); } }
    impl Board for Fake {
        fn read(&self) -> Option<String> { self.0.lock().unwrap().clone() }
        fn write(&self, t: &str) -> Result<(), &'static str> { self.set(t); Ok(()) }
    }
    fn setup(name: &str) -> (History, Fake, PathBuf) {
        let store = std::env::temp_dir().join(format!("xy-clip-{}-{name}.json", std::process::id()));
        let _ = fs::remove_file(&store);
        let fake = Fake::default();
        let h = History::new(store.clone(), Box::new(fake.clone()));
        h.follow_module(true);
        (h, fake, store)
    }
    fn texts(h: &History) -> Vec<String> { h.view()["items"].as_array().unwrap().iter().map(|i| i["text"].as_str().unwrap().into()).collect() }
    fn copy(h: &History, f: &Fake, t: &str) { f.set(t); h.poll(); }

    #[test]
    fn order_limits_and_reload() {
        let (h, f, store) = setup("order");
        for t in ["alpha", "alpha", "beta", "gamma", "alpha", " \n"] { copy(&h, &f, t); }
        assert_eq!(texts(&h), ["alpha", "gamma", "beta"]);
        assert_eq!(h.view()["items"][0]["id"], 1);
        copy(&h, &f, &"长".repeat(25_000));
        let v = h.view();
        assert_eq!((v["items"][0]["chars"].as_u64(), v["items"][0]["truncated"].as_bool()), (Some(20_000), Some(true)));
        h.poll();
        assert_eq!(h.view()["total"], 4, "a long text is recorded once");
        for i in 0..105 { copy(&h, &f, &format!("item-{i:03}")); }
        assert_eq!(h.view()["total"], 100);
        h.act(&json!({"action": "toggle", "enabled": false}));
        copy(&h, &f, "paused");
        let again = History::new(store.clone(), Box::new(f.clone()));
        again.follow_module(true);
        assert_eq!((again.view()["enabled"].as_bool(), texts(&again)), (Some(false), texts(&h)));
        again.act(&json!({"action": "toggle", "enabled": true}));
        again.poll();
        assert_eq!((texts(&again)[0].as_str(), again.view()["items"][0]["id"].as_i64()), ("paused", Some(110)));
        fs::remove_file(&store).unwrap();
        again.follow_module(false); again.poll(); again.follow_module(true);
        assert_eq!(again.view()["total"], 0, "removing the module with its data does not bring the history back");
        let _ = fs::remove_file(store);
    }
    #[test]
    fn deleted_text_stays_away_until_something_else_is_copied() {
        let (h, f, store) = setup("skip");
        for long in ["x".to_owned(), "y".repeat(25_000)] {
            copy(&h, &f, &long);
            let id = h.view()["items"][0]["id"].clone();
            assert_eq!(h.act(&json!({"action": "delete", "id": id})).1["deleted"], true);
            h.poll();
            assert_eq!(h.view()["total"], 0);
        }
        copy(&h, &f, "other"); copy(&h, &f, "x");
        assert_eq!(texts(&h), ["x", "other"]);
        h.act(&json!({"action": "clear"})); h.poll();
        assert_eq!(h.view()["total"], 0);
        copy(&h, &f, "A "); copy(&h, &f, "B");
        let id = h.view()["items"][1]["id"].clone();
        assert_eq!(h.act(&json!({"action": "copy", "id": id})).1["ok"], true);
        assert_eq!((f.read().as_deref(), texts(&h)), (Some("A"), vec!["A ".to_owned(), "B".into()]));
        assert_eq!(h.act(&json!({"action": "copy", "id": 999})).1["ok"], false);
        assert_eq!(h.act(&json!({"action": "nope"})).0, 400);
        let _ = fs::remove_file(store);
    }
}
