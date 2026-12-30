//! Global hotkeys and the size of the translation window: both live in `config.json`
//! (`selection.py`, `tray_app.py`, `/api/hotkeys`, `/api/popup/scale`).
use crate::py;
use serde_json::{json, Value};
use std::{fs, io, path::{Path, PathBuf}, sync::{atomic::{AtomicU32, Ordering::SeqCst}, Mutex, MutexGuard}};
use windows_sys::Win32::{System::Threading::GetCurrentThreadId, UI::{Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, MOD_WIN}, WindowsAndMessaging::{GetMessageW, PeekMessageW, PostThreadMessageW, MSG, PM_NOREMOVE, WM_APP, WM_HOTKEY, WM_QUIT}}};

/// (field in the file, name in the interface, module it belongs to, id of the registration)
const ACTIONS: [(&str, &str, &str, i32); 4] = [("hotkey_zh", "zh", "translate", 9001), ("hotkey_en", "en", "translate", 9002), ("hotkey_ocr", "ocr", "translate", 9003), ("hotkey_clip", "clip", "clipboard", 9004)];
const MODIFIERS: [(&str, u32); 4] = [("ctrl", MOD_CONTROL), ("alt", MOD_ALT), ("shift", MOD_SHIFT), ("win", MOD_WIN)];
const NAMED: [(&str, u32); 14] = [("up", 0x26), ("down", 0x28), ("left", 0x25), ("right", 0x27), ("home", 0x24), ("end", 0x23), ("pgup", 0x21), ("pgdn", 0x22), ("ins", 0x2D), ("del", 0x2E), ("space", 0x20), ("tab", 0x09), ("f11", 0x7A), ("f12", 0x7B)];
const RELOAD: u32 = WM_APP + 1;
/// Everything that changes `config.json` holds this from reading to writing.
static CONFIG: Mutex<()> = Mutex::new(());

pub fn config_lock() -> MutexGuard<'static, ()> { CONFIG.lock().unwrap_or_else(|e| e.into_inner()) }
fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
fn defaults() -> Value {
    json!({"model": "Qwen3.5-4B-Q4_K_M.gguf", "ngl": 99, "threads": 6, "ctx": 4096, "hotkey_zh": "ctrl+shift+t", "hotkey_en": "ctrl+shift+e", "hotkey_ocr": "ctrl+alt+s", "hotkey_clip": "ctrl+alt+v",
        "auto_start_backend": false, "max_chars": 3000, "clipboard_watch": false, "popup_scale": 1.0, "direction_key": null})
}
fn key_code(name: &str) -> Option<u32> {
    if let [c @ (b'a'..=b'z' | b'0'..=b'9')] = name.as_bytes() { return Some(c.to_ascii_uppercase().into()); }
    if let Some(n) = name.strip_prefix('f').filter(|n| !n.starts_with(['0', '+'])).and_then(|n| n.parse::<u32>().ok()).filter(|n| (1..=10).contains(n)) { return Some(0x6F + n); }
    NAMED.iter().find(|(n, _)| *n == name).map(|(_, code)| *code)
}
/// The one spelling of a combination, with its modifiers and key code.
fn parse(value: &str) -> Result<(String, u32, u32), &'static str> {
    if value.chars().count() > 64 { return Err("键位格式无效"); }
    let parts = value.split('+').map(|p| p.trim().to_lowercase()).collect::<Vec<_>>();
    let (main, wanted) = parts.split_last().expect("split gives at least one part");
    let used = MODIFIERS.iter().filter(|(n, _)| wanted.iter().any(|w| w == n)).collect::<Vec<_>>();
    if wanted.is_empty() || used.len() != wanted.len() { return Err("需要不重复的 Ctrl/Alt/Shift/Win 修饰键"); }
    let code = key_code(main).ok_or("主键不支持")?;
    Ok((used.iter().map(|(n, _)| *n).chain([main.as_str()]).collect::<Vec<_>>().join("+"), used.iter().fold(0, |all, (_, m)| all | m), code))
}
fn same(a: &Value, b: &Value) -> bool { matches!((a.as_str().map(parse), b.as_str().map(parse)), (Some(Ok(a)), Some(Ok(b))) if a == b) }

/// Windows, or a stand-in in tests. Registrations belong to the thread that makes them.
pub trait System { fn register(&self, id: i32, modifiers: u32, key: u32) -> bool; fn unregister(&self, id: i32); }
struct Windows;
impl System for Windows {
    fn register(&self, id: i32, modifiers: u32, key: u32) -> bool { unsafe { RegisterHotKey(std::ptr::null_mut(), id, modifiers | MOD_NOREPEAT, key) != 0 } }
    fn unregister(&self, id: i32) { unsafe { UnregisterHotKey(std::ptr::null_mut(), id); } }
}

/// `registered`: name, combination that was tried and whether it worked.
pub struct Hotkeys { file: PathBuf, registered: Mutex<Vec<(&'static str, Value, bool)>>, thread: AtomicU32 }
impl Hotkeys {
    pub fn new(data: &Path) -> Self { Self { file: data.join("config.json"), registered: Mutex::default(), thread: AtomicU32::new(0) } }
    /// The settings with defaults for what is missing; an error when the file exists but cannot be used.
    pub fn read(&self) -> io::Result<Value> {
        let mut out = defaults();
        let raw = match fs::read(&self.file) { Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out), other => other? };
        let Value::Object(stored) = serde_json::from_slice(&raw)? else { return Err(io::Error::other("not an object")) };
        for (k, v) in stored { out[k] = v; }
        Ok(out)
    }
    pub fn settings(&self) -> Value { self.read().unwrap_or_else(|_| defaults()) }
    /// Changes one setting, unless the file is damaged.
    pub fn set(&self, key: &str, value: Value) -> io::Result<()> { let _one = config_lock(); let mut all = self.read()?; all[key] = value; py::write_json(&self.file, &all) }

    /// `GET /api/hotkeys`: a status is only given for the combination that is configured now.
    pub fn state(&self) -> Value {
        let read = self.read();
        let editable = read.is_ok();
        let cfg = read.unwrap_or_else(|_| defaults());
        let (mut keys, mut status) = (json!({}), json!({}));
        for (field, name, ..) in ACTIONS { keys[name] = cfg[field].clone(); }
        if editable { for (name, tried, ok) in guard(&self.registered).iter() { if same(&keys[*name], tried) { status[*name] = (*ok).into(); } } }
        json!({"ok": true, "hotkeys": keys, "captured": status != json!({}), "status": status, "editable": editable})
    }
    /// `POST /api/hotkeys`
    pub fn save(&self, body: &Value) -> (u16, Value) {
        let no = |code, error: &str| (code, json!({"ok": false, "error": error}));
        let field = py::text(&body["key"]);
        if !ACTIONS.iter().any(|(f, ..)| *f == field) { return no(400, "未知热键"); }
        {
            let _one = config_lock();
            let Ok(mut cfg) = self.read() else { return no(409, "现有配置不可读取，未修改") };
            let expected = &body["expected"];
            if !expected.is_null() && (!expected.is_string() || cfg[&field] != *expected) { return no(409, "键位已变化，请刷新"); }
            let value = if py::truthy(&body["value"]) { body["value"].clone() } else { json!("") };
            let canonical = match value.as_str().ok_or("键位格式无效").and_then(parse) { Ok(k) => k.0, Err(e) => return no(400, e) };
            if ACTIONS.iter().any(|(f, ..)| *f != field && same(&cfg[*f], &json!(canonical))) { return no(400, "与另一个热键冲突，请换一个组合"); }
            cfg[&field] = canonical.into();
            if py::write_json(&self.file, &cfg).is_err() { return no(500, "键位保存失败"); }
        }
        (200, json!({"ok": true, "hint": if self.reload() { "已保存，已请求重新注册；以实际回读状态为准" } else { "已保存（独立服务模式，重启托盘后生效）" }}))
    }
    /// `GET /api/popup/scale`
    pub fn scale(&self) -> f64 { self.settings()["popup_scale"].as_f64().filter(|s| *s != 0.0).unwrap_or(1.0) }
    /// `POST /api/popup/scale`: the size that was stored.
    pub fn set_scale(&self, value: &Value) -> Result<f64, (u16, Value)> {
        let number = match value { Value::String(s) => s.trim().parse().ok(), v => v.as_f64() };
        let Some(number) = number.filter(|n: &f64| !n.is_nan()) else { return Err((400, json!({"ok": false, "error": "scale 需为数字"}))) };
        let scale = py::round(number.clamp(0.7, 1.8), 2);
        self.set("popup_scale", scale.into()).map_err(|e| (500, json!({"ok": false, "error": format!("保存失败: {e}")})))?;
        Ok(scale)
    }

    fn register(&self, system: &dyn System, installed: &dyn Fn(&str) -> bool, cfg: &Value) {
        *guard(&self.registered) = ACTIONS.iter().map(|(field, name, module, id)| {
            let ok = installed(module) && cfg[*field].as_str().and_then(|k| parse(k).ok()).is_some_and(|(_, modifiers, key)| system.register(*id, modifiers, key));
            (*name, cfg[*field].clone(), ok)
        }).collect();
    }
    fn unregister(&self, system: &dyn System) { guard(&self.registered).clear(); for (.., id) in ACTIONS { system.unregister(id); } }
    /// Takes over the stored combinations; damaged, invalid or equal ones leave everything as it is.
    fn renew(&self, system: &dyn System, installed: &dyn Fn(&str) -> bool) -> bool {
        let Ok(cfg) = self.read() else { return false };
        let keys = ACTIONS.iter().filter_map(|(f, ..)| parse(cfg[*f].as_str()?).ok()).collect::<Vec<_>>();
        if keys.len() < ACTIONS.len() || keys.iter().enumerate().any(|(i, k)| keys[..i].contains(k)) { return false; }
        self.unregister(system);
        self.register(system, installed, &cfg);
        true
    }
    /// Asks the hotkey thread to read the settings again, also after a module was installed or removed; false without one.
    pub fn reload(&self) -> bool { self.post(RELOAD) }
    pub fn stop(&self) { self.post(WM_QUIT); }
    fn post(&self, message: u32) -> bool { let id = self.thread.load(SeqCst); id != 0 && unsafe { PostThreadMessageW(id, message, 0, 0) != 0 } }
    /// Registers and waits on the calling thread until `stop`; `pressed` gets the name and must return quickly.
    pub fn run(&self, installed: impl Fn(&str) -> bool, pressed: impl Fn(&'static str)) {
        let mut msg = MSG::default();
        // The first call creates the message queue that `post` needs.
        unsafe { PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE); }
        self.thread.store(unsafe { GetCurrentThreadId() }, SeqCst);
        self.register(&Windows, &installed, &self.settings());
        while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
            match msg.message {
                RELOAD => if !self.renew(&Windows, &installed) { eprintln!("[hotkey] the settings are not valid, the old keys stay"); },
                WM_HOTKEY => if let Some((_, name, ..)) = ACTIONS.iter().find(|(.., id)| *id as usize == msg.wParam) { pressed(name); },
                _ => {}
            }
        }
        self.thread.store(0, SeqCst);
        self.unregister(&Windows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, collections::HashSet, sync::{mpsc, Arc}, time::Duration};
    #[derive(Default)]
    struct Fake { calls: RefCell<Vec<i32>>, fail: RefCell<HashSet<i32>> }
    impl System for Fake {
        fn register(&self, id: i32, _: u32, _: u32) -> bool { self.calls.borrow_mut().push(id); !self.fail.borrow().contains(&id) }
        fn unregister(&self, id: i32) { self.calls.borrow_mut().push(-id); }
    }
    fn keys(name: &str, raw: &str) -> Hotkeys {
        let dir = std::env::temp_dir().join(format!("xy-keys-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("config.json"), raw).unwrap();
        Hotkeys::new(&dir)
    }
    const RAW: &str = r#"{"hotkey_zh": "ctrl+shift+t", "hotkey_en": "ctrl+shift+e", "future": {"k": 1}}"#;
    fn save(k: &Hotkeys, field: &str, value: &str, expected: Value) -> u16 { k.save(&json!({"key": field, "value": value, "expected": expected})).0 }

    #[test] fn one_spelling() {
        assert_eq!(parse(" Alt + Ctrl + F1 ").unwrap(), ("ctrl+alt+f1".into(), MOD_CONTROL | MOD_ALT, 0x70));
        assert_eq!((key_code("f10"), key_code("f12"), key_code("9"), key_code("z")), (Some(0x79), Some(0x7B), Some(0x39), Some(0x5A)));
        for bad in ["", "a", "ctrl", "ctrl+ctrl+a", "ctrl+", "ctrl+f13", "ctrl+f01", "ctrl+f+1", "control+a", "ctrl+a+b", "ctrl+é"] { assert!(parse(bad).is_err(), "{bad}"); }
        assert!(parse(&format!("ctrl+{}", "a".repeat(64))).is_err());
    }
    #[test] fn saving_checks_and_keeps_the_rest() {
        let k = keys("save", RAW);
        assert_eq!(save(&k, "other", "ctrl+alt+q", Value::Null), 400);
        assert_eq!(save(&k, "hotkey_zh", "shift+ctrl+e", json!("ctrl+shift+t")), 400);
        // The default of a key that is not stored counts too.
        assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+v", Value::Null), 400);
        assert_eq!(save(&k, "hotkey_zh", "alt+ctrl+q", json!("ctrl+shift+t")), 200);
        assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+w", json!("ctrl+shift+t")), 409);
        assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+w", json!(5)), 409);
        assert_eq!((k.settings()["hotkey_zh"].as_str(), k.settings()["future"]["k"].as_i64()), (Some("ctrl+alt+q"), Some(1)));
        for broken in ["{", "[1]"] {
            fs::write(&k.file, broken).unwrap();
            assert_eq!(k.state()["editable"], false);
            assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+q", Value::Null), 409);
            assert!(k.set_scale(&json!(1)).is_err());
            assert_eq!(fs::read_to_string(&k.file).unwrap(), broken);
        }
        fs::remove_file(&k.file).unwrap();
        assert_eq!(k.state()["editable"], true);
        assert_eq!((k.set_scale(&json!("1.234")).unwrap(), k.scale()), (1.23, 1.23));
        assert_eq!((k.set_scale(&json!(9)).unwrap(), k.set_scale(&json!(0.1)).unwrap()), (1.8, 0.7));
        assert!(k.set_scale(&json!("x")).is_err() && k.set_scale(&Value::Null).is_err());
        let _ = fs::remove_dir_all(k.file.parent().unwrap());
    }
    #[test] fn status_belongs_to_the_configured_keys() {
        let (k, f) = (keys("status", RAW), Fake::default());
        assert_eq!(k.state()["captured"], false);
        k.register(&f, &|_| true, &k.settings());
        assert_eq!(k.state()["status"], json!({"zh": true, "en": true, "ocr": true, "clip": true}));
        assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+q", Value::Null), 200);
        assert_eq!(k.state()["status"], json!({"en": true, "ocr": true, "clip": true}));
        f.fail.borrow_mut().insert(9001);
        assert!(k.renew(&f, &|_| true));
        assert_eq!(k.state()["status"]["zh"], false);
        assert!(k.renew(&f, &|id| id == "clipboard"));
        assert_eq!(k.state()["status"], json!({"zh": false, "en": false, "ocr": false, "clip": true}));
        f.calls.borrow_mut().clear();
        for bad in ["{", r#"{"hotkey_zh": "ctrl+shift+e"}"#, r#"{"hotkey_zh": "x"}"#] { fs::write(&k.file, bad).unwrap(); assert!(!k.renew(&f, &|_| true)); }
        assert!(f.calls.borrow().is_empty());
        k.unregister(&f);
        assert_eq!(k.state()["status"], json!({}));
        let _ = fs::remove_dir_all(k.file.parent().unwrap());
    }
    /// The real registration, with combinations hardly any program uses.
    #[test] fn windows_registers_and_reports() {
        let k = Arc::new(keys("real", r#"{"hotkey_zh": "ctrl+alt+shift+win+f7", "hotkey_en": "ctrl+alt+shift+win+f8", "hotkey_ocr": "ctrl+alt+shift+win+f9", "hotkey_clip": "ctrl+alt+shift+win+f10"}"#));
        let (tell, told) = mpsc::channel();
        let me = k.clone();
        let worker = std::thread::spawn(move || me.run(|_| true, move |name| { let _ = tell.send(name); }));
        let wait = |done: &dyn Fn() -> bool| { for _ in 0..200 { if done() { return true; } std::thread::sleep(Duration::from_millis(10)); } false };
        assert!(wait(&|| k.state()["status"] == json!({"zh": true, "en": true, "ocr": true, "clip": true})), "{}", k.state());
        assert_eq!(save(&k, "hotkey_zh", "ctrl+alt+shift+win+f6", Value::Null), 200);
        assert!(wait(&|| k.state()["status"]["zh"] == true));
        unsafe { PostThreadMessageW(k.thread.load(SeqCst), WM_HOTKEY, 9003, 0); }
        assert_eq!(told.recv_timeout(Duration::from_secs(2)), Ok("ocr"));
        k.stop();
        worker.join().unwrap();
        assert_eq!((k.state()["captured"].as_bool(), k.reload()), (Some(false), false));
        let _ = fs::remove_dir_all(k.file.parent().unwrap());
    }
}
