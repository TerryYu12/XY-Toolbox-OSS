//! The browser window for claiming, on a thread of its own (`tray_app._open_claim_window`).
//! The Epic login stays in the profile folder the Python version uses.
use crate::claim::{self, Page};
use serde_json::{json, Value};
use std::{cell::{Cell, RefCell}, ffi::c_void, fs, io, path::{Path, PathBuf}, ptr::null, rc::Rc, sync::OnceLock, time::{Duration, Instant}};
use webview2_com::{Microsoft::Web::WebView2::Win32::{ICoreWebView2, ICoreWebView2Controller, ICoreWebView2Environment}, *};
use windows::core::{Interface, HSTRING};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::{CreateSolidBrush, DeleteObject}, System::{Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED}, LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW}}, UI::{HiDpi::GetDpiForSystem, Shell::ShellExecuteW, WindowsAndMessaging::*}};

const BROWSER_ARGS_ENV: &str = "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS";
static CACHED_BROWSER_ARGS: OnceLock<Option<String>> = OnceLock::new();

fn capture_browser_args_from<F>(read_env: F) -> Option<String>
where
    F: FnOnce(&str) -> Option<String>,
{
    read_env(BROWSER_ARGS_ENV).filter(|v| !v.trim().is_empty())
}

/// Captures `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` before any WebView2 loader initializes and can wipe it.
pub fn preserve_browser_args() -> Option<&'static str> {
    CACHED_BROWSER_ARGS
        .get_or_init(|| capture_browser_args_from(|k| std::env::var(k).ok()))
        .as_deref()
}

fn ensure_browser_args_restored() {
    if let Some(saved) = preserve_browser_args() {
        let missing = std::env::var(BROWSER_ARGS_ENV)
            .map(|v| v.trim().is_empty())
            .unwrap_or(true);
        if missing {
            std::env::set_var(BROWSER_ARGS_ENV, saved);
        }
    }
}

/// Microsoft's own loader (signed, version 1.0.3800.47). The GNU toolchain cannot link it statically,
/// so it travels inside this program and is written next to the profile.
const LOADER: &[u8] = include_bytes!("../vendor/WebView2Loader.dll");
const TITLE: &str = "Epic 周免领取";
const STORE: &str = "https://store.epicgames.com/";

pub struct Game { pub title: String, pub url: String, pub official: bool }
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
fn wide_path(p: &Path) -> Vec<u16> { use std::os::windows::ffi::OsStrExt; p.as_os_str().encode_wide().chain([0]).collect() }
fn fail<E: std::fmt::Debug>(what: &str) -> impl FnOnce(E) -> io::Error + '_ { move |e| io::Error::other(format!("{what}: {e:?}")) }

#[derive(Default)]
struct Shared { closed: Cell<bool>, loaded: Cell<bool>, controller: RefCell<Option<ICoreWebView2Controller>> }

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shared = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Shared).as_ref();
    if let Some(shared) = shared {
        match msg {
            WM_SIZE => fit(hwnd, shared),
            WM_DESTROY => { shared.closed.set(true); if let Some(c) = shared.controller.take() { let _ = c.Close(); } }
            WM_NCDESTROY => { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}
fn fit(hwnd: HWND, shared: &Shared) {
    let mut r = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut r);
        if let Some(c) = shared.controller.borrow().as_ref() { let _ = c.SetBounds(windows::Win32::Foundation::RECT { left: 0, top: 0, right: r.right, bottom: r.bottom }); }
    }
}
/// Handles this thread's messages until `done` or the time is over; true when done.
fn pump(time: Duration, done: impl Fn() -> bool) -> bool {
    let end = Instant::now() + time;
    let mut msg = MSG::default();
    loop {
        unsafe { while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 { TranslateMessage(&msg); DispatchMessageW(&msg); } }
        if done() { return true; }
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() { return false; }
        unsafe { MsgWaitForMultipleObjectsEx(0, null(), left.as_millis().clamp(1, 200) as u32, QS_ALLINPUT, MWMO_INPUTAVAILABLE); }
    }
}

/// Keeps WebRTC from telling pages the real address behind a proxy; read when the browser starts.
fn guard_webrtc(profile: &Path) -> io::Result<()> {
    let file = profile.join("EBWebView").join("Default").join("Preferences");
    let mut all: Value = match fs::read(&file) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({}),
        Err(e) => return Err(e),
        Ok(b) if b.trim_ascii().is_empty() => json!({}),
        Ok(b) => serde_json::from_slice(&b)?,
    };
    if !all.is_object() { return Err(io::Error::other("Preferences is not an object")); }
    let wanted = json!({"ip_handling_policy": "disable_non_proxied_udp", "multiple_routes_enabled": false, "nonproxied_udp_enabled": false});
    let wanted = wanted.as_object().expect("literal");
    if wanted.iter().all(|(k, v)| all["webrtc"][k] == *v) { return Ok(()); }
    if !all["webrtc"].is_object() { all["webrtc"] = json!({}); }
    for (k, v) in wanted { all["webrtc"][k] = v.clone(); }
    fs::create_dir_all(file.parent().expect("has a folder"))?;
    let new = file.with_extension("xy-new");
    fs::write(&new, all.to_string())?;
    fs::rename(new, file)
}

struct Browser { hwnd: HWND, shared: Rc<Shared>, view: ICoreWebView2, start: Instant }
impl Browser {
    fn open(data: &Path, hidden: bool) -> io::Result<Self> {
        let runtime = data.join("runtime");
        let profile = runtime.join("webview_profile");
        fs::create_dir_all(&profile)?;
        if let Err(e) = guard_webrtc(&profile) { eprintln!("[webrtc] not set: {e}"); }
        let loader = runtime.join("WebView2Loader.dll");
        if fs::read(&loader).ok().as_deref() != Some(LOADER) { fs::write(&loader, LOADER)?; }
        ensure_browser_args_restored();
        type Create = unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32;
        let create: Create = unsafe {
            let module = LoadLibraryW(wide_path(&loader).as_ptr());
            if module.is_null() { return Err(io::Error::last_os_error()); }
            std::mem::transmute(GetProcAddress(module, c"CreateCoreWebView2EnvironmentWithOptions".as_ptr().cast()).ok_or_else(io::Error::last_os_error)?)
        };
        // The window is there first, so that a failure further down can close it in one place.
        let shared = Rc::new(Shared::default());
        let hwnd = unsafe {
            let instance = GetModuleHandleW(null());
            let class = wide("XiaoyuEpicClaim");
            let brush = CreateSolidBrush(0x0014_1010);
            // Registering again fails, which is fine: the class is already there.
            if RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(window_proc), hInstance: instance, lpszClassName: class.as_ptr(), hbrBackground: brush, hCursor: LoadCursorW(std::ptr::null_mut(), IDC_ARROW), ..Default::default() }) == 0 { DeleteObject(brush); }
            let size = |n: i32| n * GetDpiForSystem() as i32 / 96;
            let (x, extra) = if hidden { (GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) + 200, WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW) } else { (CW_USEDEFAULT, 0) };
            CreateWindowExW(extra, class.as_ptr(), wide(TITLE).as_ptr(), WS_OVERLAPPEDWINDOW, x, if hidden { 0 } else { CW_USEDEFAULT }, size(1100), size(760), std::ptr::null_mut(), std::ptr::null_mut(), instance, null())
        };
        if hwnd.is_null() { return Err(io::Error::last_os_error()); }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::as_ptr(&shared) as isize); ShowWindow(hwnd, if hidden { SW_SHOWNOACTIVATE } else { SW_SHOWNORMAL }); }
        let view = Self::attach(hwnd, &shared, &profile, create);
        match view { Ok(view) => Ok(Self { hwnd, shared, view, start: Instant::now() }), Err(e) => { unsafe { DestroyWindow(hwnd); } Err(e) } }
    }
    fn attach(hwnd: HWND, shared: &Rc<Shared>, profile: &Path, create: unsafe extern "system" fn(*const u16, *const u16, *mut c_void, *mut c_void) -> i32) -> io::Result<ICoreWebView2> {
        let environment: Rc<RefCell<Option<windows::core::Result<Option<ICoreWebView2Environment>>>>> = Rc::default();
        let put = environment.clone();
        let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(move |r, e| { *put.borrow_mut() = Some(r.map(|_| e)); Ok(()) }));
        let code = unsafe { create(null(), wide_path(profile).as_ptr(), std::ptr::null_mut(), handler.as_raw()) };
        if code < 0 { return Err(io::Error::other(format!("no WebView2 runtime ({code:#x})"))); }
        let ready = || shared.closed.get();
        pump(Duration::from_secs(30), || ready() || environment.borrow().is_some());
        let environment = environment.take().ok_or_else(|| io::Error::other("the browser did not start"))?.map_err(fail("environment"))?.ok_or_else(|| io::Error::other("no environment"))?;
        let controller: Rc<RefCell<Option<windows::core::Result<Option<ICoreWebView2Controller>>>>> = Rc::default();
        let put = controller.clone();
        let handler = CreateCoreWebView2ControllerCompletedHandler::create(Box::new(move |r, c| { *put.borrow_mut() = Some(r.map(|_| c)); Ok(()) }));
        unsafe { environment.CreateCoreWebView2Controller(windows::Win32::Foundation::HWND(hwnd), &handler) }.map_err(fail("controller"))?;
        pump(Duration::from_secs(30), || ready() || controller.borrow().is_some());
        let controller = controller.take().ok_or_else(|| io::Error::other("the browser window did not open"))?.map_err(fail("controller"))?.ok_or_else(|| io::Error::other("no controller"))?;
        if shared.closed.get() { let _ = unsafe { controller.Close() }; return Err(io::Error::other("closed by the user")); }
        let view = unsafe { controller.CoreWebView2() }.map_err(fail("view"))?;
        *shared.controller.borrow_mut() = Some(controller);
        fit(hwnd, shared);
        let seen = shared.clone();
        let mut token = 0;
        unsafe { view.add_NavigationCompleted(&NavigationCompletedEventHandler::create(Box::new(move |_, _| { seen.loaded.set(true); Ok(()) })), &mut token) }.map_err(fail("events"))?;
        Self::preset_cookies(&view, shared);
        Ok(view)
    }
    fn preset_cookies(view: &ICoreWebView2, shared: &Rc<Shared>) {
        let cookies = [
            json!({"name": "OptanonAlertBoxClosed", "value": "2020-01-01T00:00:00.000Z", "domain": ".epicgames.com", "path": "/", "secure": true, "sameSite": "Lax"}),
            json!({"name": "HasAcceptedAgeGates", "value": "USK:9007199254740991,general:18,EPIC SUGGESTED RATING:18", "domain": "store.epicgames.com", "path": "/", "secure": true}),
        ];
        for params in cookies {
            if shared.closed.get() { break; }
            let got: Rc<RefCell<Option<()>>> = Rc::default();
            let put = got.clone();
            let ok = unsafe {
                view.CallDevToolsProtocolMethod(
                    &HSTRING::from("Network.setCookie"),
                    &HSTRING::from(params.to_string()),
                    &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |_, _| {
                        *put.borrow_mut() = Some(());
                        Ok(())
                    })),
                )
            }.is_ok();
            if ok {
                pump(Duration::from_secs(2), || got.borrow().is_some() || shared.closed.get());
            }
        }
    }
    fn go(&self, url: &str, limit: Duration) {
        self.shared.loaded.set(false);
        if unsafe { self.view.Navigate(&HSTRING::from(url)) }.is_ok() { pump(limit, || self.shared.loaded.get() || self.shared.closed.get()); }
    }
    /// Starts something that answers through a callback and waits for the text.
    fn answer(&self, limit: Duration, start: impl FnOnce(Rc<RefCell<Option<Option<String>>>>) -> windows::core::Result<()>) -> Option<String> {
        if self.shared.closed.get() { return None; }
        let got: Rc<RefCell<Option<Option<String>>>> = Rc::default();
        start(got.clone()).ok()?;
        pump(limit, || got.borrow().is_some() || self.shared.closed.get());
        got.take()?
    }
    fn mouse(&self, kind: &str, x: f64, y: f64, pressed: bool) -> bool {
        let mut event = json!({"type": kind, "x": x, "y": y});
        if kind != "mouseMoved" { event["button"] = "left".into(); event["buttons"] = i32::from(pressed).into(); event["clickCount"] = 1.into(); }
        self.answer(Duration::from_secs(4), |got| unsafe {
            self.view.CallDevToolsProtocolMethod(&HSTRING::from("Input.dispatchMouseEvent"), &HSTRING::from(event.to_string()),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(move |r, text| { *got.borrow_mut() = Some(r.ok().map(|_| text)); Ok(()) })))
        }).is_some()
    }
}
impl Page for Browser {
    fn is_open(&self) -> bool { !self.shared.closed.get() }
    fn eval(&self, script: &str) -> Option<Value> {
        let text = self.answer(Duration::from_secs(10), |got| unsafe {
            self.view.ExecuteScript(&HSTRING::from(script), &ExecuteScriptCompletedHandler::create(Box::new(move |r, text| { *got.borrow_mut() = Some(r.ok().map(|_| text)); Ok(()) })))
        })?;
        serde_json::from_str(&text).ok()
    }
    fn click(&self, x: f64, y: f64) -> bool {
        let step = |kind, pressed, pause| { let ok = self.mouse(kind, x, y, pressed); self.wait(Duration::from_millis(pause)); ok };
        step("mouseMoved", false, 50) && step("mousePressed", true, 60) && step("mouseReleased", false, 100)
    }
    fn wait(&self, time: Duration) { pump(time, || self.shared.closed.get()); }
    fn clock(&self) -> Duration { self.start.elapsed() }
    fn to_front(&self) { unsafe { ShowWindow(self.hwnd, SW_RESTORE); SetForegroundWindow(self.hwnd); } }
    fn navigate(&self, url: &str) { self.go(url, Duration::from_secs(15)); }
}
impl Drop for Browser { fn drop(&mut self) { if !self.shared.closed.get() { unsafe { DestroyWindow(self.hwnd); } } } }

/// Works through the games, reports the results and leaves the window open for `linger`.
fn work(data: &Path, games: &[Game], hidden: bool, linger: Duration, status: &dyn Fn(usize, &str), done: Box<dyn FnOnce(Vec<String>)>) {
    let failed = || vec!["failed".to_owned(); games.len()];
    unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32); }
    match Browser::open(data, hidden) {
        Err(e) => {
            eprintln!("[epic] claim window: {e}");
            // Without the browser part the user can still claim by hand; only store pages are opened.
            for g in games.iter().filter(|g| !hidden && g.url.starts_with(STORE)) { unsafe { ShellExecuteW(std::ptr::null_mut(), wide("open").as_ptr(), wide(&g.url).as_ptr(), null(), null(), SW_SHOWNORMAL); } }
            done(failed());
        }
        Ok(page) => {
            let mut rate_limited = false;
            let results = games.iter().enumerate().map(|(i, g)| {
                if !page.is_open() || rate_limited { return "failed".to_owned(); }
                if i > 0 { page.wait(Duration::from_millis(1500)); }
                status(i, "页面加载中");
                page.go(&g.url, Duration::from_secs(15));
                page.wait(Duration::from_secs(2)); // the page builds itself after loading
                let res = claim::drive(&page, &g.title, &g.url, g.official, &|s| status(i, s)).to_owned();
                if res == "rate_limited" { rate_limited = true; }
                res
            }).collect::<Vec<_>>();
            let good = results.iter().filter(|r| matches!(r.as_str(), "claimed" | "owned")).count();
            if rate_limited {
                claim::banner(&page, "检测到 Epic 24 小时领取限制，已中止后续领取", claim::RED);
            } else {
                claim::banner(&page, &format!("领取流程结束：成功 {good}/{}，窗口稍后自动关闭", games.len()), if good > 0 { claim::GREEN } else { claim::RED });
            }
            done(results);
            page.wait(linger);
        }
    }
    unsafe { CoUninitialize(); }
}
/// False when no thread could be started; otherwise `done` is called exactly once.
pub fn claim(data: PathBuf, games: Vec<Game>, status: impl Fn(usize, &str) + Send + 'static, done: impl FnOnce(Vec<String>) + Send + 'static) -> bool {
    std::thread::Builder::new().name("epic-claim".into()).spawn(move || work(&data, &games, false, Duration::from_secs(60), &status, Box::new(done))).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{io::{Read, Write}, net::TcpListener};

    #[test] fn webrtc_setting_keeps_the_rest() {
        let dir = std::env::temp_dir().join(format!("xy-webrtc-{}", std::process::id()));
        let file = dir.join("EBWebView/Default/Preferences");
        guard_webrtc(&dir).unwrap();
        fs::write(&file, r#"{"a": {"b": 1}, "webrtc": {"c": 2}}"#).unwrap();
        guard_webrtc(&dir).unwrap();
        let v: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        assert_eq!((&v["a"]["b"], &v["webrtc"]["c"], &v["webrtc"]["ip_handling_policy"]), (&json!(1), &json!(2), &json!("disable_non_proxied_udp")));
        fs::write(&file, "{broken").unwrap();
        assert!(guard_webrtc(&dir).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{broken");
        let _ = fs::remove_dir_all(dir);
    }
    /// A real browser window beside the screen, with made-up pages from this computer.
    #[test] #[ignore = "opens a WebView2 window; run with --ignored"]
    fn real_window_claims_from_made_up_pages() {
        const FREE: &str = "<body><h1>Free game</h1><div style='height:1500px'></div><button id=g>获取</button><script>
            var synthetic=0; g.onclick=function(e){ if(!e.isTrusted){synthetic++;return;}
              document.body.innerHTML='<iframe id=f style=\"width:600px;height:300px;margin:80px\"></iframe>';
              f.srcdoc='<button onclick=\"if(event.isTrusted){parent.document.cookie=\\'xy=1;max-age=9999\\';parent.document.body.innerHTML=\\'Thanks for your order\\'}\">添加到库</button>'; }</script>";
        const OWNED: &str = "<body><button>在库中</button><button>获取</button>";
        const AGE: &str = "<body><p id=p>请输入出生日期</p><script>
            var need={Year:1990,Month:1,Day:1},ok=0; for(let n in need){ let c=document.createElement('div'); c.setAttribute('role','combobox'); c.setAttribute('aria-label',n); c.textContent='-'; c.style='width:90px;height:30px;margin:9px';
              c.onclick=e=>{ if(!e.isTrusted)return; let o=document.createElement('div'); o.setAttribute('role','option'); o.textContent=need[n]; o.style='width:90px;height:30px'; o.onclick=e=>{ if(!e.isTrusted)return; o.remove(); if(++ok==3) document.body.innerHTML='<button>已在库中</button>'; }; document.body.append(o); }; document.body.append(c); }</script>";
        const REFUSED: &str = "<body>Unavailable in your region<button>获取</button>";
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", server.local_addr().unwrap());
        std::thread::spawn(move || for s in server.incoming() {
            let Ok(mut s) = s else { continue };
            let mut b = [0; 4096];
            let n = s.read(&mut b).unwrap_or(0);
            let ask = String::from_utf8_lossy(&b[..n]).into_owned();
            let page = match ask.split(' ').nth(1).unwrap_or("") { "/free" => FREE, "/owned" => OWNED, "/age" => AGE, _ => REFUSED };
            let page = format!("<!doctype html><meta charset=utf-8>{page}");
            let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}", page.len()).as_bytes());
        });
        let dir = std::env::temp_dir().join(format!("xy-claim-{}", std::process::id()));
        let games = ["free", "owned", "age", "refused"].map(|n| Game { title: n.into(), url: format!("{base}/{n}"), official: true });
        let (results, seen) = (Rc::new(RefCell::new(vec![])), RefCell::new(vec![]));
        let put = results.clone();
        work(&dir, &games, true, Duration::from_millis(100), &|i, s| seen.borrow_mut().push((i, s.to_owned())), Box::new(move |r| *put.borrow_mut() = r));
        println!("{seen:?}");
        assert_eq!(*results.borrow(), ["claimed", "owned", "owned", "skip_region"]);
        assert!(seen.borrow().contains(&(0, "订单确认中".to_owned())));
        // The browser lets go of its files a moment after the window is gone. The loader next to them stays loaded in this process.
        let profile = dir.join("runtime").join("webview_profile");
        assert!(profile.exists());
        for _ in 0..50 { if fs::remove_dir_all(&profile).is_ok() { break; } std::thread::sleep(Duration::from_millis(200)); }
        assert!(!profile.exists(), "the browser is still running");
    }

    #[test]
    fn preserves_browser_args_cache() {
        assert_eq!(
            capture_browser_args_from(|_| Some("--disable-features=RendererCodeIntegrity".into())),
            Some("--disable-features=RendererCodeIntegrity".into())
        );
        assert_eq!(capture_browser_args_from(|_| Some("   ".into())), None);
        assert_eq!(capture_browser_args_from(|_| None), None);
    }
}
