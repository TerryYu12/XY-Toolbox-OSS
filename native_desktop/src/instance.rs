//! Acquire the process slot before Slint, the HTTP listener, hotkeys or tray start.
use crate::MainWindow;
use slint::{ComponentHandle, Timer, TimerMode, winit_030::WinitWindowAccessor};
use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{io, ptr::null, time::Duration};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, WAIT_OBJECT_0},
    System::Threading::{CreateEventW, CreateMutexW, SetEvent, WaitForSingleObject},
    UI::WindowsAndMessaging::{FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, ShowWindowAsync, SW_RESTORE, SW_SHOW},
};

struct Owned(HANDLE);
impl Drop for Owned {
    fn drop(&mut self) { unsafe { CloseHandle(self.0); } }
}

pub struct Instance {
    _slot: Owned,
    wake: Owned,
}

fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }

fn name(port: u16) -> String {
    if port == 8790 { r"Global\XiaoyuToolboxMutex".into() }
    else { format!(r"Local\XiaoyuNativePreview.{port}") }
}

impl Instance {
    pub fn acquire(port: u16) -> io::Result<Option<Self>> {
        Self::enter(&name(port), port == 8790)
    }

    fn enter(name: &str, legacy: bool) -> io::Result<Option<Self>> {
        let signal = wide(&format!("{name}.Wake"));
        let mutex = wide(name);
        // Both contenders open the auto-reset event first. A wake sent before
        // the first window is shown remains pending until the event loop runs.
        unsafe {
            let event = CreateEventW(null(), 0, 0, signal.as_ptr());
            if event.is_null() { return Err(io::Error::last_os_error()); }
            let wake = Owned(event);
            let h = CreateMutexW(null(), 0, mutex.as_ptr());
            let status = GetLastError();
            if h.is_null() { return Err(io::Error::from_raw_os_error(status as i32)); }
            let slot = Owned(h);
            if status != ERROR_ALREADY_EXISTS {
                return Ok(Some(Self { _slot: slot, wake }));
            }
            if SetEvent(wake.0) == 0 { return Err(io::Error::last_os_error()); }
            if legacy {
                let hwnd = FindWindowW(null(), wide("XY-Toolbox").as_ptr());
                if !hwnd.is_null() {
                    ShowWindowAsync(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
                    SetForegroundWindow(hwnd);
                }
            }
            Ok(None)
        }
    }

    fn signalled(&self) -> bool { unsafe { WaitForSingleObject(self.wake.0, 0) == WAIT_OBJECT_0 } }

    pub fn listen(self, ui: &MainWindow) -> Timer {
        let weak = ui.as_weak();
        let timer = Timer::default();
        timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            if !self.signalled() { return; }
            crate::tray_gate::show_main(None);
            if let Some(ui) = weak.upgrade() {
                ui.window().with_winit_window(|w| {
                    // A Win32 hide does not update winit's cached visibility.
                    if let Ok(h) = w.window_handle() {
                        if let RawWindowHandle::Win32(raw) = h.as_raw() {
                            let hwnd = raw.hwnd.get() as _;
                            unsafe {
                                ShowWindow(hwnd, if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW });
                                SetForegroundWindow(hwnd);
                            }
                        }
                    }
                });
            }
        });
        timer
    }
}

#[test]
fn duplicate_wakes_once_and_slot_is_reusable() {
    let key = format!(r"Local\XY.Test.{}", std::process::id());
    let first = Instance::enter(&key, false).unwrap().unwrap();
    assert!(!first.signalled());
    assert!(Instance::enter(&key, false).unwrap().is_none());
    assert!(first.signalled());
    assert!(!first.signalled());
    drop(first);
    assert!(Instance::enter(&key, false).unwrap().is_some());
    assert_eq!(name(8790), r"Global\XiaoyuToolboxMutex");
    assert_ne!(name(8790), name(18790));
    assert_ne!(name(18790), name(18791));
}
