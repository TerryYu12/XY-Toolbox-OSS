//! The translation window on the screen: created once on the interface thread, shown without taking the focus.
use crate::{popup::{place, Popup, Request, Tone}, selection, theme, TransPopup};
use slint::{winit_030::{winit, WinitWindowAccessor}, ComponentHandle, Timer, TimerMode};
use std::{cell::{Cell, RefCell}, ptr::null_mut, rc::Rc, sync::{atomic::{AtomicBool, Ordering::SeqCst}, Arc, Mutex}, time::{Duration, Instant}};
use windows::{core::HSTRING, Win32::{Media::Speech::{ISpVoice, SpVoice, SPF_IS_XML}, System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED}}};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::{GetMonitorInfoW, GetUpdateRect, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST}, UI::{Shell::{DefSubclassProc, SetWindowSubclass}, WindowsAndMessaging::*}};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

/// Translates for the window; called on a thread of its own.
pub trait Engine: Send + Sync {
    fn label(&self) -> String;
    fn stream(&self, text: &str, to: &str, out: &mut dyn FnMut(&str)) -> Result<(), String>;
}
struct Window { ui: TransPopup, state: RefCell<Popup>, engine: Arc<dyn Engine>, size: Cell<f64>, shown: Cell<bool>, at: Cell<(i32, i32)>, grab: Cell<(i32, i32)>, timer: Timer }
thread_local! { static WINDOW: RefCell<Option<Rc<Window>>> = const { RefCell::new(None) }; }
/// What the window put on the clipboard last, for whoever watches the clipboard.
static OWN_COPY: Mutex<Option<String>> = Mutex::new(None);
pub fn is_own_copy(text: &str) -> bool { OWN_COPY.lock().is_ok_and(|c| c.as_deref() == Some(text)) }

fn mouse() -> (i32, i32) { let mut p = POINT::default(); unsafe { GetCursorPos(&mut p); } (p.x, p.y) }
fn on_window(work: impl FnOnce(&Rc<Window>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || { if let Some(w) = WINDOW.with_borrow(Clone::clone) { work(&w); } });
}
/// Slint paints only what it changed; after hiding, Windows wants everything (see `tray_gate::proc`).
unsafe extern "system" fn repaint(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_PAINT && GetUpdateRect(hwnd, null_mut(), 0) != 0 { DefSubclassProc(hwnd, WM_SIZE, SIZE_RESTORED as WPARAM, 0); }
    DefSubclassProc(hwnd, msg, wp, lp)
}

impl Window {
    fn hwnd(&self) -> HWND {
        self.ui.window().with_winit_window(|w| match w.window_handle().ok()?.as_raw() { RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND), _ => None }).flatten().unwrap_or(null_mut())
    }
    fn pixels(&self) -> (i32, i32) { let f = self.ui.window().scale_factor(); ((self.ui.get_wanted_width() * f).round() as i32, (self.ui.get_wanted_height() * f).round() as i32) }
    /// Brings the state to the screen. `fresh` places the window beside the mouse.
    fn refresh(&self, fresh: bool) {
        let s = self.state.borrow();
        let ui = &self.ui;
        ui.set_size((self.size.get() as f32) / ui.window().scale_factor());
        ui.set_badge(s.badge.as_str().into()); ui.set_source(s.source.as_str().into()); ui.set_body(s.body.as_str().into()); ui.set_failure(s.failure.as_str().into());
        ui.set_hint(s.hint.as_str().into()); ui.set_hint_kind(match s.tone { Tone::Quiet => 0, Tone::Good => 1, Tone::Bad => 2, Tone::Accent => 3 }); ui.set_pinned(s.pinned);
        let visible = s.visible;
        drop(s);
        let hwnd = self.hwnd();
        if hwnd.is_null() { return; }
        if !visible { if self.shown.replace(false) { unsafe { ShowWindow(hwnd, SW_HIDE); } self.timer.stop(); } return; }
        if fresh { ui.set_expanded(false); self.at.set(mouse()); }
        self.fit(fresh);
        if !self.shown.replace(true) {
            unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
            self.timer.start(TimerMode::Repeated, Duration::from_millis(100), || on_window(|w| {
                let (m, mut r) = (mouse(), RECT::default());
                unsafe { GetWindowRect(w.hwnd(), &mut r); }
                w.state.borrow_mut().tick(m.0 >= r.left && m.0 < r.right && m.1 >= r.top && m.1 < r.bottom, Instant::now());
                w.refresh(false);
            }));
        }
    }
    /// Size from the content; a window that is already placed only moves when it would leave the screen.
    fn fit(&self, fresh: bool) {
        let (size, hwnd) = (self.pixels(), self.hwnd());
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let mut now = RECT::default();
        unsafe { GetWindowRect(hwnd, &mut now); GetMonitorInfoW(MonitorFromPoint(POINT { x: self.at.get().0, y: self.at.get().1 }, MONITOR_DEFAULTTONEAREST), &mut info); }
        let w = info.rcWork;
        let (x, y) = if fresh { place(self.at.get(), size, (w.left, w.top, w.right, w.bottom)) } else { (now.left, now.top.min(w.bottom - size.1 - 8).max(w.top + 8)) };
        if (now.left, now.top, now.right - now.left, now.bottom - now.top) != (x, y, size.0, size.1) { unsafe { SetWindowPos(hwnd, HWND_TOPMOST, x, y, size.0, size.1, SWP_NOACTIVATE); } }
    }
    fn translate(&self, round: u64, request: Request) {
        let engine = self.engine.clone();
        let run = move || {
            let result = engine.stream(&request.text, request.to, &mut |s| { let s = s.to_owned(); on_window(move |w| { w.state.borrow_mut().piece(round, &s); w.refresh(false); }); });
            on_window(move |w| { w.state.borrow_mut().end(round, result.err(), Instant::now()); w.refresh(false); });
        };
        if std::thread::Builder::new().spawn(run).is_err() { self.state.borrow_mut().end(round, Some("无法启动翻译线程".into()), Instant::now()); }
    }
}
/// Reads aloud with the voice of the language; one text at a time.
fn speak(text: String, to: &str) {
    static BUSY: AtomicBool = AtomicBool::new(false);
    let hint = |text: &'static str, tone| on_window(move |w| { w.state.borrow_mut().say(text, tone); w.refresh(false); });
    if BUSY.swap(true, SeqCst) { return hint("正在朗读中…", Tone::Quiet); }
    let safe = text.chars().take(600).collect::<String>().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let xml = format!("<lang langid=\"{}\">{safe}</lang>", if to == "en" { "409" } else { "804" });
    let run = move || {
        let said = unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let said = CoCreateInstance::<_, ISpVoice>(&SpVoice, None, CLSCTX_ALL).and_then(|v| v.Speak(&HSTRING::from(xml), SPF_IS_XML.0 as u32, None));
            CoUninitialize();
            said
        };
        BUSY.store(false, SeqCst);
        if said.is_err() { hint("朗读不可用（缺 SAPI 声源）", Tone::Bad); }
    };
    if std::thread::Builder::new().spawn(run).is_err() { BUSY.store(false, SeqCst); }
}

/// Call on the interface thread before the main window opens: the first showing takes the focus, later ones do not.
pub fn install(engine: Arc<dyn Engine>, size: f64, seconds: f64, theme_key: &str) -> Result<(), slint::PlatformError> {
    let ui = TransPopup::new()?;
    theme::set_theme(&ui, theme_key);
    ui.window().set_position(slint::PhysicalPosition::new(-32000, -32000));
    ui.show()?;
    let w = Rc::new(Window { ui, state: RefCell::new(Popup::new(seconds)), engine, size: Cell::new(size), shown: Cell::new(false), at: Cell::default(), grab: Cell::default(), timer: Timer::default() });
    let act = |f: fn(&Rc<Window>)| { let weak = Rc::downgrade(&w); move || if let Some(w) = weak.upgrade() { f(&w); w.refresh(false); } };
    w.ui.on_close(act(|w| w.state.borrow_mut().close()));
    w.ui.on_pin(act(|w| w.state.borrow_mut().pin(Instant::now())));
    w.ui.on_speak(act(|w| { let s = w.state.borrow(); let t = s.body.trim().to_owned(); let to = s.to; drop(s); if !t.is_empty() { speak(t, to); } }));
    w.ui.on_copy(act(|w| {
        let Some(text) = w.state.borrow_mut().copy() else { return };
        // Known before it is written, as a watcher may see the change at once.
        if let Ok(mut own) = OWN_COPY.lock() { *own = Some(text.clone()); }
        let ok = selection::write_text(&text);
        w.state.borrow_mut().say(if ok { "√ 已复制到剪贴板" } else { "复制失败" }, if ok { Tone::Good } else { Tone::Bad });
    }));
    w.ui.on_retry(act(|w| { let again = w.state.borrow_mut().retry(Instant::now()); if let Some((round, request)) = again { w.translate(round, request); } }));
    w.ui.on_resized(act(|_| {}));
    w.ui.on_drag_start(act(|w| { let (m, mut r) = (mouse(), RECT::default()); unsafe { GetWindowRect(w.hwnd(), &mut r); } w.grab.set((m.0 - r.left, m.1 - r.top)); }));
    w.ui.on_drag(act(|w| { let (m, g) = (mouse(), w.grab.get()); w.at.set(m); unsafe { SetWindowPos(w.hwnd(), null_mut(), m.0 - g.0, m.1 - g.1, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); } }));
    WINDOW.set(Some(w));
    // The system window exists only once the event loop runs.
    fn settle(tries: u32) {
        Timer::single_shot(Duration::from_millis(50), move || {
            let Some(w) = WINDOW.with_borrow(Clone::clone) else { return };
            let hwnd = w.hwnd();
            if hwnd.is_null() { if tries > 0 { settle(tries - 1); } return; }
            unsafe {
                SetWindowSubclass(hwnd, Some(repaint), 7731, 0);
                if !w.shown.get() { ShowWindow(hwnd, SW_HIDE); }
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, GetWindowLongPtrW(hwnd, GWL_EXSTYLE) & !(WS_EX_APPWINDOW as isize) | WS_EX_TOOLWINDOW as isize);
            }
        });
    }
    settle(100);
    Ok(())
}
pub fn show(text: String, to: &'static str) {
    on_window(move |w| {
        let request = Request { text, to };
        let round = w.state.borrow_mut().show(request.clone(), &w.engine.label(), Instant::now());
        w.refresh(true);
        w.translate(round, request);
    });
}
pub fn toast(text: impl Into<String>) { let text = text.into(); on_window(move |w| { w.state.borrow_mut().toast(&text, 3, Instant::now()); w.refresh(true); }); }
/// Shows an example in the new size where the window is, or beside the mouse when it is hidden.
pub fn preview(size: f64) { on_window(move |w| { w.size.set(size.clamp(0.5, 2.5)); w.state.borrow_mut().preview(Instant::now()); let fresh = !w.shown.get(); w.refresh(fresh); }); }
pub fn set_theme(key: &str) { let key = key.to_owned(); on_window(move |w| theme::set_theme(&w.ui, &key)); }
