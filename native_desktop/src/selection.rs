//! Text selected in any program, by way of the clipboard (`selection.py`).
use std::{ptr::null_mut, thread::sleep, time::{Duration, Instant}};
use windows_sys::Win32::{Foundation::GlobalFree, System::{DataExchange::*, Memory::*}, UI::Input::KeyboardAndMouse::*};

const TEXT: u32 = 13; // CF_UNICODETEXT
/// Handles of these formats are drawing objects, not memory. Windows makes them again from the others.
fn is_memory(format: u32) -> bool { !matches!(format, 2 | 3 | 9 | 14 | 0x80..=0x8E | 0x300..=0x3FF) }

struct Clipboard;
impl Clipboard {
    /// Another program may hold it for a moment.
    fn open() -> Option<Self> {
        (0..10).any(|i| { if i > 0 { sleep(Duration::from_millis(10)); } unsafe { OpenClipboard(null_mut()) != 0 } }).then_some(Self)
    }
    fn get(&self, format: u32) -> Option<Vec<u8>> {
        unsafe {
            let memory = GetClipboardData(format);
            if memory.is_null() { return None; }
            let size = GlobalSize(memory);
            let start = GlobalLock(memory);
            if start.is_null() { return None; }
            let data = std::slice::from_raw_parts(start.cast::<u8>(), size).to_vec();
            GlobalUnlock(memory);
            Some(data)
        }
    }
    fn put(&self, format: u32, data: &[u8]) -> bool {
        unsafe {
            let memory = GlobalAlloc(GMEM_MOVEABLE, data.len().max(1));
            if memory.is_null() { return false; }
            let start = GlobalLock(memory);
            if start.is_null() { GlobalFree(memory); return false; }
            std::ptr::copy_nonoverlapping(data.as_ptr(), start.cast(), data.len());
            GlobalUnlock(memory);
            // The clipboard owns the memory only when this worked.
            let ok = !SetClipboardData(format, memory).is_null();
            if !ok { GlobalFree(memory); }
            ok
        }
    }
    fn text(&self) -> Option<String> {
        let units = self.get(TEXT)?.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).take_while(|c| *c != 0).collect::<Vec<_>>();
        Some(String::from_utf16_lossy(&units))
    }
}
impl Drop for Clipboard { fn drop(&mut self) { unsafe { CloseClipboard(); } } }

/// Grows with every change of the clipboard by any program.
pub fn sequence() -> u32 { unsafe { GetClipboardSequenceNumber() } }
pub fn read_text() -> Option<String> { Clipboard::open()?.text() }
pub fn write_text(text: &str) -> bool {
    let data = text.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect::<Vec<_>>();
    Clipboard::open().is_some_and(|c| unsafe { EmptyClipboard() != 0 } && c.put(TEXT, &data))
}
fn backup() -> Option<Vec<(u32, Vec<u8>)>> {
    let c = Clipboard::open()?;
    let mut formats = vec![];
    let mut format = 0;
    loop { format = unsafe { EnumClipboardFormats(format) }; if format == 0 { break; } if is_memory(format) { formats.push(format); } }
    Some(formats.into_iter().filter_map(|f| Some((f, c.get(f)?))).collect())
}
fn restore(saved: &[(u32, Vec<u8>)]) {
    let Some(c) = Clipboard::open() else { return eprintln!("[selection] the clipboard could not be restored") };
    unsafe { EmptyClipboard(); }
    for (format, data) in saved { c.put(*format, data); }
}

const HELD: [VIRTUAL_KEY; 5] = [VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN];
fn key(key: VIRTUAL_KEY, up: bool) { unsafe { keybd_event(key as u8, 0, if up { KEYEVENTF_KEYUP } else { 0 }, 0); } }
/// Copies what is selected in the program in front and puts the clipboard back as it was.
pub fn selected_text() -> Option<String> {
    // Without a copy of the old content nothing is touched.
    let saved = backup()?;
    let before = sequence();
    // The keys of the hotkey are still down: Ctrl+Shift+C opens the inspector in browsers instead of copying.
    let end = Instant::now() + Duration::from_millis(1200);
    while Instant::now() < end && HELD.iter().any(|k| unsafe { GetAsyncKeyState(*k as i32) } < 0) { sleep(Duration::from_millis(30)); }
    for k in &HELD[1..] { key(*k, true); }
    key(VK_CONTROL, false);
    key(b'C' as VIRTUAL_KEY, false);
    sleep(Duration::from_millis(50));
    key(b'C' as VIRTUAL_KEY, true);
    key(VK_CONTROL, true);
    let mut text = None;
    for _ in 0..40 {
        sleep(Duration::from_millis(25));
        // The number tells a copy apart from old content that happens to be the same text.
        if sequence() == before { continue; }
        text = read_text().map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        if text.is_some() { break; }
    }
    if sequence() != before { restore(&saved); }
    text
}

/// Chinese, Japanese and Korean go to English, everything else to Chinese.
pub fn direction(text: &str) -> &'static str {
    if text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30FF}' | '\u{4E00}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}')) { "en" } else { "zh" }
}

#[cfg(test)]
#[test] fn direction_and_formats() {
    assert_eq!(["你好 world", "ひらがな", "한국어", "hello", "123"].map(direction), ["en", "en", "en", "zh", "zh"]);
    assert!(is_memory(TEXT) && is_memory(8) && is_memory(0xC001) && !is_memory(2) && !is_memory(0x301));
}
