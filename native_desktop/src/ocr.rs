//! Text in a part of the screen: choosing the part (`tray_app.RegionSelector`) and reading it (`ocr.py`).
use std::{cell::Cell, ptr::{null, null_mut}};
use windows::{core::HSTRING, Globalization::Language, Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap}, Media::Ocr::OcrEngine, Storage::Streams::DataWriter};
use windows_sys::Win32::{Foundation::*, Graphics::Gdi::*, System::LibraryLoader::GetModuleHandleW, UI::{Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, VK_ESCAPE}, WindowsAndMessaging::*}};

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Area { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }
/// Points of one drag; `None` for a mere click.
fn area(a: (i32, i32), b: (i32, i32)) -> Option<Area> {
    let (w, h) = ((a.0 - b.0).abs(), (a.1 - b.1).abs());
    (w > 8 && h > 8).then_some(Area { x: a.0.min(b.0), y: a.1.min(b.1), w, h })
}

#[derive(Default)]
struct Drag { start: Cell<Option<(i32, i32)>>, end: Cell<(i32, i32)>, result: Cell<Option<Area>> }
unsafe extern "system" fn selector(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(drag) = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const Drag).as_ref() else { return DefWindowProcW(hwnd, msg, wp, lp) };
    let point = (lp as u16 as i16 as i32, (lp >> 16) as u16 as i16 as i32);
    match msg {
        WM_LBUTTONDOWN => { SetCapture(hwnd); drag.start.set(Some(point)); drag.end.set(point); }
        WM_MOUSEMOVE if drag.start.get().is_some() => { drag.end.set(point); InvalidateRect(hwnd, null(), 1); }
        WM_LBUTTONUP => if let Some(start) = drag.start.take() { ReleaseCapture(); drag.result.set(area(start, point)); DestroyWindow(hwnd); },
        WM_KEYDOWN if wp == VK_ESCAPE as usize => { DestroyWindow(hwnd); }
        // A minute without a choice, or another window took over the mouse.
        WM_TIMER => { DestroyWindow(hwnd); }
        WM_PAINT => {
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if let Some(a) = drag.start.get() {
                let b = drag.end.get();
                let pen = CreatePen(PS_SOLID, 2, 0x0000_00FF);
                let (old_pen, old_brush) = (SelectObject(dc, pen), SelectObject(dc, GetStockObject(NULL_BRUSH)));
                Rectangle(dc, a.0.min(b.0), a.1.min(b.1), a.0.max(b.0), a.1.max(b.1));
                SelectObject(dc, old_pen); SelectObject(dc, old_brush); DeleteObject(pen);
            }
            EndPaint(hwnd, &paint);
        }
        WM_NCDESTROY => { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); PostQuitMessage(0); }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}
/// Dims all screens and lets the user drag a rectangle; Escape gives `None`. Blocks its thread, which needs no other window.
pub fn select() -> Option<Area> {
    let drag = Drag::default();
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let class = wide("XiaoyuRegion");
    unsafe {
        let instance = GetModuleHandleW(null());
        RegisterClassW(&WNDCLASSW { lpfnWndProc: Some(selector), hInstance: instance, lpszClassName: class.as_ptr(), hbrBackground: GetStockObject(BLACK_BRUSH), hCursor: LoadCursorW(null_mut(), IDC_CROSS), ..Default::default() });
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        let hwnd = CreateWindowExW(WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED, class.as_ptr(), wide("框选翻译区域").as_ptr(), WS_POPUP, x, y, GetSystemMetrics(SM_CXVIRTUALSCREEN), GetSystemMetrics(SM_CYVIRTUALSCREEN), null_mut(), null_mut(), instance, null());
        if hwnd.is_null() { return None; }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &raw const drag as isize);
        SetLayeredWindowAttributes(hwnd, 0, 89, LWA_ALPHA);
        SetTimer(hwnd, 1, 60_000, None);
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 { TranslateMessage(&msg); DispatchMessageW(&msg); }
        drag.result.get().map(|a| Area { x: a.x + x, y: a.y + y, ..a })
    }
}

/// Pixels of the screen, four bytes each: blue, green, red, unused.
fn capture(a: Area) -> Option<Vec<u8>> {
    if a.w <= 0 || a.h <= 0 { return None; }
    let mut pixels = vec![0u8; a.w as usize * a.h as usize * 4];
    let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: a.w, biHeight: -a.h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, ..Default::default() }, ..Default::default() };
    unsafe {
        let screen = GetDC(null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, a.w, a.h);
        let old = SelectObject(memory, bitmap);
        let copied = BitBlt(memory, 0, 0, a.w, a.h, screen, a.x, a.y, SRCCOPY) != 0;
        // GetDIBits wants the bitmap free of any device context.
        SelectObject(memory, old);
        let read = GetDIBits(screen, bitmap, 0, a.h as u32, pixels.as_mut_ptr().cast(), &raw const info as *mut _, DIB_RGB_COLORS);
        DeleteObject(bitmap); DeleteDC(memory); ReleaseDC(null_mut(), screen);
        (copied && read == a.h).then_some(pixels)
    }
}
/// Small text is read much better when it is enlarged three times; the engine has a largest size.
fn enlarge(w: u32, h: u32, largest: u32) -> (u32, u32) {
    let by = (largest as f64 / w.max(h) as f64).min(3.0);
    (((w as f64 * by) as u32).max(1), ((h as f64 * by) as u32).max(1))
}
/// Reads with the Chinese and the English engine; the longer text wins, as the wrong engine finds less.
fn read(pixels: Vec<u8>, w: u32, h: u32) -> Result<String, String> {
    let error = |e: windows::core::Error| e.message();
    let picture = image::RgbaImage::from_raw(w, h, pixels).ok_or("no picture")?;
    let (w, h) = enlarge(w, h, OcrEngine::MaxImageDimension().map_err(error)?);
    let mut large = image::imageops::resize(&picture, w, h, image::imageops::FilterType::Lanczos3);
    for p in large.pixels_mut() { p.0[3] = 255; }
    let writer = DataWriter::new().map_err(error)?;
    writer.WriteBytes(large.as_raw()).map_err(error)?;
    let bitmap = SoftwareBitmap::CreateCopyFromBuffer(&writer.DetachBuffer().map_err(error)?, BitmapPixelFormat::Bgra8, w as i32, h as i32).map_err(error)?;
    let (mut best, mut engines, mut problem) = (String::new(), 0, None);
    for tag in ["en-US", "zh-Hans-CN"] {
        // Without the language pack there is no engine.
        let Ok(engine) = Language::CreateLanguage(&HSTRING::from(tag)).and_then(|l| OcrEngine::TryCreateFromLanguage(&l)) else { continue };
        engines += 1;
        match engine.RecognizeAsync(&bitmap).and_then(|r| r.join()).and_then(|r| r.Text()) {
            Ok(text) => { let text = text.to_string(); if text.trim().chars().count() > best.chars().count() { best = text.trim().to_owned(); } }
            Err(e) => problem = Some(e.message()),
        }
    }
    if engines == 0 { return Err("系统没有安装中文或英文的 OCR 语言包".into()); }
    match problem { Some(e) if best.is_empty() => Err(e), _ => Ok(best) }
}
pub fn text_in(a: Area) -> Result<String, String> { read(capture(a).ok_or("无法截取屏幕")?, a.w as u32, a.h as u32) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn drags_and_sizes() {
        assert_eq!(area((50, 60), (10, 20)), Some(Area { x: 10, y: 20, w: 40, h: 40 }));
        assert_eq!(area((50, 60), (58, 90)), None);
        assert_eq!((enlarge(100, 50, 10000), enlarge(5000, 100, 10000), enlarge(20000, 1, 10000)), ((300, 150), (10000, 200), (10000, 1)));
    }
    /// Text drawn in memory, so nothing appears on the screen.
    #[test] #[ignore = "needs the OCR language packs of Windows; run with --ignored"]
    fn drawn_text_is_read() {
        let draw = |text: &str| unsafe {
            let (w, h) = (420, 40);
            let dc = CreateCompatibleDC(null_mut());
            let info = BITMAPINFO { bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() }, ..Default::default() };
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            SelectObject(dc, bitmap);
            PatBlt(dc, 0, 0, w, h, WHITENESS);
            let face = "Microsoft YaHei UI\0".encode_utf16().collect::<Vec<_>>();
            SelectObject(dc, CreateFontW(-20, 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, face.as_ptr()));
            let units = text.encode_utf16().collect::<Vec<_>>();
            TextOutW(dc, 8, 6, units.as_ptr(), units.len() as i32);
            GdiFlush();
            let out = std::slice::from_raw_parts(bits.cast::<u8>(), (w * h * 4) as usize).to_vec();
            DeleteDC(dc); DeleteObject(bitmap);
            read(out, w as u32, h as u32).unwrap()
        };
        assert_eq!(draw("Hello world, this is a test"), "Hello world, this is a test");
        assert_eq!(draw("今天天气很好").replace(' ', ""), "今天天气很好");
    }
}
