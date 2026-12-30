
use slint::{ComponentHandle, Timer, TimerMode};
use slint::winit_030::{winit, WinitWindowAccessor};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::{GetMonitorInfoW, GetUpdateRect, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST}, System::{LibraryLoader::{GetModuleHandleW, GetProcAddress}, Threading::{GetCurrentProcess, GetCurrentProcessId}}, UI::{Shell::*, WindowsAndMessaging::*}};
use std::{cell::Cell, mem::size_of, ptr::null_mut, rc::Rc, sync::{Mutex, OnceLock}, time::Duration};
use crate::MainWindow;

const ID: u32 = 23964;
const SUBCLASS: usize = 19341;
const CALLBACK: u32 = WM_APP + 173;
const QUIT: u32 = WM_APP + 174;
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

const SHOW: u32 = WM_APP + 175;
const WM_POWERBROADCAST_MSG: u32 = 0x0218;
const PBT_APMPOWERSTATUSCHANGE_EVT: usize = 0x000A;

#[repr(C)]
#[derive(Default)]
struct SysPowerStatus {
    ac_line_status: u8,
    battery_flag: u8,
    battery_life_percent: u8,
    system_status_flag: u8,
    battery_life_time: u32,
    battery_full_life_time: u32,
}

#[repr(C)]
struct PowerThrottlingState {
    version: u32,
    control_mask: u32,
    state_mask: u32,
}

fn should_enable_eco_qos(requested: bool, ac_line: u8, saver_flag: u8) -> bool {
    requested && (ac_line == 0 || saver_flag == 1)
}

/// Applies or clears Windows EcoQoS (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) purely on tray hide/show or power events.
fn set_eco_qos(enable_when_hidden: bool) {
    let k32_name = wide("kernel32.dll");
    let k32 = unsafe { GetModuleHandleW(k32_name.as_ptr()) };
    if k32.is_null() {
        return;
    }
    let throttle = if enable_when_hidden {
        let Some(p_power) = (unsafe { GetProcAddress(k32, c"GetSystemPowerStatus".as_ptr().cast()) }) else {
            return;
        };
        type GetPowerFn = unsafe extern "system" fn(*mut SysPowerStatus) -> i32;
        let get_power: GetPowerFn = unsafe { std::mem::transmute(p_power) };
        let mut st = SysPowerStatus::default();
        if unsafe { get_power(&mut st) } == 0 {
            return;
        }
        should_enable_eco_qos(true, st.ac_line_status, st.system_status_flag)
    } else {
        false
    };
    let Some(p_set) = (unsafe { GetProcAddress(k32, c"SetProcessInformation".as_ptr().cast()) }) else {
        return;
    };
    type SetProcInfoFn = unsafe extern "system" fn(HANDLE, u32, *const core::ffi::c_void, u32) -> i32;
    let set_info: SetProcInfoFn = unsafe { std::mem::transmute(p_set) };
    const PROCESS_POWER_THROTTLING: u32 = 4;
    const PROCESS_POWER_THROTTLING_EXECUTION_SPEED: u32 = 1;
    let state = PowerThrottlingState {
        version: 1,
        control_mask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        state_mask: if throttle { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    unsafe {
        let _ = set_info(
            GetCurrentProcess(),
            PROCESS_POWER_THROTTLING,
            (&state as *const PowerThrottlingState).cast(),
            size_of::<PowerThrottlingState>() as u32,
        );
    }
}

pub const CLIPBOARD_PAGE: i32 = 7;
/// What the menu offers beyond the window itself; without it the menu has only "open" and "quit".
pub trait Menu: Send + Sync {
    /// `running`, `starting` or `stopped`
    fn model_state(&self) -> &'static str;
    fn toggle_model(&self);
    fn watching(&self) -> bool;
    fn toggle_watching(&self);
}
static MENU: OnceLock<Box<dyn Menu>> = OnceLock::new();
static MAIN: Mutex<Option<(isize, slint::Weak<MainWindow>)>> = Mutex::new(None);
pub fn set_menu(menu: Box<dyn Menu>) { let _ = MENU.set(menu); }
/// Brings the main window to the front, from any thread, and opens a page.
pub fn show_main(page: Option<i32>) {
    let Some((hwnd, ui)) = MAIN.lock().ok().and_then(|m| m.clone()) else { return };
    if let Some(page) = page { let _ = ui.upgrade_in_event_loop(move |ui| if ui.get_page() != page { ui.invoke_navigate(page) }); }
    unsafe { PostMessageW(hwnd as HWND, SHOW, 0, 0); }
}

struct Tray {
    hwnd: HWND,
    icon: HICON,
    rebuild: u32,
    ready: Cell<bool>,
    hidden: Cell<bool>,
    fail_register: Cell<bool>,
    restores: Cell<u32>,
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

/// The toolbox icon at tray size, taken from the shared .ico; falls back to the Windows default.
fn app_icon() -> HICON {
    static ICO: &[u8] = include_bytes!("../../qwen_toolbox.ico");
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let icon = ico_image(ICO, size).map_or(null_mut(), |image| unsafe {
        CreateIconFromResourceEx(image.as_ptr(), image.len() as u32, 1, 0x0003_0000, size, size, LR_DEFAULTCOLOR)
    });
    if icon.is_null() { unsafe { LoadIconW(null_mut(), IDI_APPLICATION) } } else { icon }
}
/// Smallest image that is at least `want` pixels wide, else the largest one.
fn ico_image(ico: &[u8], want: i32) -> Option<&[u8]> {
    let count = u16::from_le_bytes(ico.get(4..6)?.try_into().ok()?) as usize;
    let number = |at: usize| Some(u32::from_le_bytes(ico.get(at..at + 4)?.try_into().ok()?) as usize);
    let images = (0..count).filter_map(|i| {
        let entry = 6 + i * 16;
        let width = match *ico.get(entry)? { 0 => 256, w => w as i32 };
        let (len, start) = (number(entry + 8)?, number(entry + 12)?);
        Some((width, ico.get(start..start.checked_add(len)?)?))
    }).collect::<Vec<_>>();
    images.iter().filter(|(w, _)| *w >= want).min_by_key(|(w, _)| *w).or_else(|| images.iter().max_by_key(|(w, _)| *w)).map(|(_, b)| *b)
}
#[cfg(test)]
#[test] fn tray_icon_picks_a_real_image_for_each_size() {
    let ico = include_bytes!("../../qwen_toolbox.ico");
    for want in [16, 24, 32, 999] { assert!(ico_image(ico, want).is_some_and(|b| b.len() > 100), "{want}"); }
    assert!(!app_icon().is_null());
    assert!(ico_image(b"bad", 16).is_none());
}

impl Tray {
    fn attach(hwnd: HWND, force_failure: bool) -> Option<*mut Self> {
        let mut pid=0;
        let rebuild=unsafe { RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()) };
        if rebuild==0 || unsafe { GetWindowThreadProcessId(hwnd, &mut pid); GetCurrentProcessId() != pid } { return None }
        let raw=Box::into_raw(Box::new(Self { hwnd, icon: app_icon(), rebuild, ready: Cell::new(false), hidden: Cell::new(false),
            fail_register: Cell::new(force_failure), restores: Cell::new(0) }));
        if unsafe { SetWindowSubclass(hwnd,Some(proc),SUBCLASS,raw as usize) }==0 {
            unsafe { drop(Box::from_raw(raw)); }
            return None
        }
        unsafe { &*raw }.add();
        Some(raw)
    }
    fn detach(raw: *mut Self) {
        if raw.is_null() { return }
        let tray=unsafe { Box::from_raw(raw) };
        tray.remove();
        let detached=unsafe { IsWindow(tray.hwnd)==0 || RemoveWindowSubclass(tray.hwnd,Some(proc),SUBCLASS)!=0 };
        if !detached { std::mem::forget(tray); }
    }
    fn data(&self) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd, uID: ID, ..Default::default() };
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = CALLBACK;
        data.hIcon = self.icon;
        for (slot, ch) in data.szTip.iter_mut().zip(wide("XY-Toolbox · 原生候选")) { *slot = ch; }
        data
    }
    fn add(&self) -> bool {
        if self.fail_register.get() { return false; }
        let mut d = self.data();
        if unsafe { Shell_NotifyIconW(NIM_ADD, &d) } == 0 { return false; }
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        if unsafe { Shell_NotifyIconW(NIM_SETVERSION, &d) } == 0 {
            unsafe { Shell_NotifyIconW(NIM_DELETE, &d) };
            return false;
        }
        self.ready.set(true);
        true
    }
    fn remove(&self) {
        if self.ready.replace(false) { unsafe { Shell_NotifyIconW(NIM_DELETE, &self.data()) }; }
    }
    fn restore(&self) {
        self.hidden.set(false);
        set_eco_qos(false);
        unsafe { ShowWindow(self.hwnd, SW_SHOWNA) };
        self.restores.set(self.restores.get() + 1);
    }
    fn icon_present(&self) -> bool {
        let i = NOTIFYICONIDENTIFIER { cbSize: size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd, uID: ID, ..Default::default() };
        let mut rect = RECT::default();
        (unsafe { Shell_NotifyIconGetRect(&i, &mut rect) }) >= 0 && rect.right > rect.left && rect.bottom > rect.top
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, reference: usize) -> LRESULT {
    let tray = &*(reference as *const Tray);
    if msg == CALLBACK {
        let packed = lp as u32;
        if tray.ready.get() && packed >> 16 == ID {
            match packed & 0xffff {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONDBLCLK => tray.restore(),
                WM_CONTEXTMENU => {
                    let menu = CreatePopupMenu();
                    if !menu.is_null() {
                        let restore = wide("打开小宇工具箱");
                        let quit = wide("退出");
                        AppendMenuW(menu, MF_STRING, 1, restore.as_ptr());
                        let more = MENU.get();
                        if let Some(more) = more {
                            let state = more.model_state();
                            AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
                            AppendMenuW(menu, MF_STRING, 3, wide(match state { "running" => "关闭本地翻译模型（运行中）", "starting" => "关闭本地翻译模型（启动中…）", _ => "启动本地翻译模型" }).as_ptr());
                            AppendMenuW(menu, MF_STRING | if more.watching() { MF_CHECKED } else { 0 }, 4, wide("剪贴板监听翻译（复制即翻）").as_ptr());
                            AppendMenuW(menu, MF_SEPARATOR, 0, null_mut());
                        }
                        AppendMenuW(menu, MF_STRING, 2, quit.as_ptr());
                        SetForegroundWindow(hwnd);
                        let x = (wp as u16 as i16) as i32;
                        let y = ((wp >> 16) as u16 as i16) as i32;
                        let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, 0, hwnd, null_mut());
                        DestroyMenu(menu);
                        if choice == 1 { tray.restore(); }
                        if let (3, Some(more)) = (choice, more) { more.toggle_model(); }
                        if let (4, Some(more)) = (choice, more) { more.toggle_watching(); }
                        if choice == 2 { PostMessageW(hwnd, QUIT, 0, 0); }
                    }
                }
                _ => {}
            }
        }
        return 0;
    }
    // Slint repaints only what it changed, so areas Windows itself invalidated (dragged back on
    // screen, restored from the tray) would stay blank. Its own redraw requests have no update rect.
    // A zero-sized WM_SIZE takes Slint's "was minimized" path, which makes this frame a full one.
    if msg == WM_PAINT && IsIconic(hwnd) == 0 && GetUpdateRect(hwnd, null_mut(), 0) != 0 {
        let state = if IsZoomed(hwnd) != 0 { SIZE_MAXIMIZED } else { SIZE_RESTORED };
        DefSubclassProc(hwnd, WM_SIZE, state as WPARAM, 0);
    }
    if msg == tray.rebuild {
        tray.remove();
        if !tray.add() && tray.hidden.get() { tray.restore(); }
        return 0;
    }
    if msg == WM_CLOSE && tray.ready.get() && tray.icon_present() {
        tray.hidden.set(true);
        ShowWindow(hwnd, SW_HIDE);
        set_eco_qos(true);
        return 0;
    }
    if msg == WM_POWERBROADCAST_MSG && wp == PBT_APMPOWERSTATUSCHANGE_EVT {
        set_eco_qos(tray.hidden.get());
        return 0;
    }
    if msg == SHOW {
        tray.restore();
        if IsIconic(hwnd) != 0 { ShowWindow(hwnd, SW_RESTORE); }
        SetForegroundWindow(hwnd);
        return 0;
    }
    // The hidden translation window would keep the program running without its tray icon.
    if msg == WM_CLOSE && MENU.get().is_some() { let _ = slint::quit_event_loop(); }
    if msg == QUIT {
        set_eco_qos(false);
        tray.remove();
        let _ = slint::quit_event_loop();
        return 0;
    }
    if msg == WM_NCDESTROY {
        set_eco_qos(false);
        tray.remove();
        RemoveWindowSubclass(hwnd, Some(proc), SUBCLASS);
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

/// Windows cascades new windows without checking their height, which hid the bottom of the side bar.
unsafe fn keep_on_screen(hwnd: HWND) {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    let mut rect = RECT::default();
    if IsZoomed(hwnd) != 0 || GetWindowRect(hwnd, &mut rect) == 0 || GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info) == 0 { return; }
    let work = info.rcWork;
    let x = rect.left.min(work.right - (rect.right - rect.left)).max(work.left);
    let y = rect.top.min(work.bottom - (rect.bottom - rect.top)).max(work.top);
    if (x, y) != (rect.left, rect.top) { SetWindowPos(hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
}

pub fn run_with_tray(ui: &MainWindow, force_initial_failure: bool) -> Result<(), slint::PlatformError> {
    ui.show()?;
    let handles=Rc::new(Cell::new(null_mut::<Tray>()));
    let attach=handles.clone();
    let weak=ui.as_weak();
    let timer=Rc::new(Timer::default());
    let timer_ref=Rc::downgrade(&timer);
    let mut attempts=0;
    timer.start(TimerMode::Repeated,Duration::from_millis(75),move || {
        attempts+=1;
        let hwnd=weak.upgrade().and_then(|ui| ui.window().with_winit_window(|w| {
            let handle=w.window_handle().ok()?;
            if let RawWindowHandle::Win32(h)=handle.as_raw() { Some(h.hwnd.get() as HWND) } else { None }
        }).flatten());
        if let Some(hwnd)=hwnd {
            unsafe { keep_on_screen(hwnd); }
            // If Explorer is unavailable, close still goes through the normal window path.
            if let Some(raw)=Tray::attach(hwnd,force_initial_failure) { attach.set(raw); if let Ok(mut main) = MAIN.lock() { *main = Some((hwnd as isize, weak.clone())); } }
        }
        if hwnd.is_some() || attempts>=12 { if let Some(timer)=timer_ref.upgrade() { timer.stop(); } }
    });
    let result=slint::run_event_loop();
    timer.stop();
    Tray::detach(handles.get());
    result
}

pub fn isolated_gate(ui: &MainWindow, force_initial_failure: bool) -> Result<(), slint::PlatformError> {
    let offscreen = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) + GetSystemMetrics(SM_CXVIRTUALSCREEN) + 200 };
    ui.window().set_position(slint::PhysicalPosition::new(offscreen, 0));
    ui.show()?;
    let timer=Timer::default();
    let own=Rc::new(Cell::new(null_mut::<Tray>()));
    let step=Rc::new(Cell::new(0));
    let attempts=Rc::new(Cell::new(0));
    let mark=Rc::new(Cell::new(false));
    let weak=ui.as_weak();
    let o=own.clone();
    let test_ok=mark.clone();
    timer.start(TimerMode::Repeated, Duration::from_millis(120), move || {
        let Some(ui)=weak.upgrade() else { let _=slint::quit_event_loop(); return; };
        if step.get()==0 {
            let hwnd=ui.window().with_winit_window(|w| {
                let handle = w.window_handle().ok()?;
                if let RawWindowHandle::Win32(h)=handle.as_raw() {
                    let mut rect = RECT::default();
                    let hwnd=h.hwnd.get() as HWND;
                    unsafe { GetWindowRect(hwnd, &mut rect) };
                    w.set_outer_position(winit::dpi::PhysicalPosition::new(unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN)+GetSystemMetrics(SM_CXVIRTUALSCREEN)+200 }, rect.top));
                    return Some(hwnd)
                }
                None
            }).flatten();
            let Some(hwnd)=hwnd else {
                attempts.set(attempts.get()+1);
                if attempts.get()>12 { let _=slint::quit_event_loop(); }
                return;
            };
            let Some(raw)=Tray::attach(hwnd,force_initial_failure) else { let _=slint::quit_event_loop(); return; };
            o.set(raw);
            let tray=unsafe { &*raw };
            let added=tray.ready.get();
            println!("actual_slint_hwnd=1 owner_pid_match=1 add={added} explorer_icon={}",tray.icon_present());
            if force_initial_failure {
                if !added && !tray.hidden.get() && !tray.icon_present() {
                    step.set(4);
                    let result=unsafe{PostMessageW(hwnd, WM_CLOSE,0,0)};
                    test_ok.set(result!=0);
                }
                if !test_ok.get() { let _=slint::quit_event_loop(); }
                return;
            }
            if !added || !tray.icon_present() { let _=slint::quit_event_loop(); return; }
            step.set(1); return;
        }
        let tray=unsafe { &*o.get() }; let hwnd=tray.hwnd;
        match step.get() {
            1=>{
                unsafe { SendMessageW(hwnd,WM_CLOSE,0,0); }
                let hidden=tray.hidden.get() && unsafe { IsWindow(hwnd)!=0 && IsWindowVisible(hwnd)==0 };
                unsafe { SendMessageW(hwnd,CALLBACK,0,(((ID+1)<<16)|NIN_KEYSELECT) as LPARAM); }
                let ignored=hidden && tray.restores.get()==0 && unsafe { IsWindowVisible(hwnd)==0 };
                unsafe { SendMessageW(hwnd,CALLBACK,0,((ID<<16)|NIN_KEYSELECT) as LPARAM); }
                let visible=tray.restores.get()==1 && unsafe { IsWindowVisible(hwnd)!=0 };
                ui.invoke_navigate(1);
                let navigation=ui.get_page()==1;
                println!("close_hidden={hidden} wrong_id_ignored={ignored} same_hwnd_restored={visible} restored_navigation={navigation}");
                if !(hidden && ignored && visible && navigation) { let _=slint::quit_event_loop(); return; }
                step.set(2);
            },
            2=>{
                unsafe { SendMessageW(hwnd,WM_CLOSE,0,0); SendMessageW(hwnd,tray.rebuild,0,0); }
                let rebuilt=tray.ready.get() && tray.icon_present() && unsafe { IsWindowVisible(hwnd)==0 };
                tray.fail_register.set(true);
                unsafe { SendMessageW(hwnd,tray.rebuild,0,0); }
                let failure_visible=!tray.ready.get() && !tray.icon_present() && !tray.hidden.get() && unsafe { IsWindowVisible(hwnd)!=0 };
                println!("synthetic_rebuild_reregistered={rebuilt} forced_rebuild_failure_restored={failure_visible}");
                if !(rebuilt && failure_visible) { let _=slint::quit_event_loop(); return; }
                step.set(3);
            },
            3=>{
                tray.fail_register.set(false);
                let added=tray.add() && tray.icon_present();
                unsafe { SendMessageW(hwnd,QUIT,0,0); }
                let removed=!tray.icon_present() && !tray.ready.get();
                println!("explicit_exit_icon_removed={removed}");
                test_ok.set(added && removed);
            },
            4=>{test_ok.set(!ui.window().is_visible()); let _=slint::quit_event_loop();}
            _=>{let _=slint::quit_event_loop();}
        }
    });
    let result=slint::run_event_loop();
    timer.stop();
    Tray::detach(own.get());
    assert!(mark.get(),"isolated tray acceptance failed");
    if force_initial_failure { println!("forced_initial_failure_normal_close_exited=1"); }
    result
}

#[cfg(test)]
#[test]
fn eco_qos_activates_only_when_hidden_on_battery_or_saver() {
    assert!(!should_enable_eco_qos(false, 0, 1));
    assert!(!should_enable_eco_qos(true, 1, 0));
    assert!(should_enable_eco_qos(true, 0, 0));
    assert!(should_enable_eco_qos(true, 1, 1));
}
