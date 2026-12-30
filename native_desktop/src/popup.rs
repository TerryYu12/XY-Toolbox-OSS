//! State of the translation window, without the window (`popup.py`): what is shown, which answer
//! still counts, and when it hides. `popup_window.rs` puts it on the screen.
use std::time::{Duration, Instant};

pub const HINT: &str = "悬停暂停自动隐藏 · 滚轮滚动长文";
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone { Quiet, Good, Bad, Accent }
#[derive(Clone, PartialEq, Debug)]
pub struct Request { pub text: String, pub to: &'static str }

/// `round` counts the requests; pieces of an older one are dropped.
pub struct Popup {
    pub badge: String, pub source: String, pub body: String, pub failure: String, pub hint: String, pub tone: Tone,
    pub pinned: bool, pub visible: bool, pub to: &'static str,
    round: u64, request: Option<Request>, running: Option<Instant>, hide_at: Option<Instant>, paused: Option<Duration>,
    stay: Duration, copied: Option<String>,
}
impl Popup {
    pub fn new(seconds: f64) -> Self {
        Self { badge: String::new(), source: String::new(), body: String::new(), failure: String::new(), hint: HINT.into(), tone: Tone::Quiet, pinned: false, visible: false, to: "zh",
            round: 0, request: None, running: None, hide_at: None, paused: None, stay: Duration::from_secs_f64(seconds.clamp(1.0, 3600.0)), copied: None }
    }
    fn open(&mut self, badge: String, source: String) {
        (self.badge, self.source, self.visible, self.pinned) = (badge, source, true, false);
        self.body.clear(); self.failure.clear();
        (self.running, self.hide_at, self.paused, self.copied) = (None, None, None, None);
        self.say(HINT, Tone::Quiet);
    }
    pub fn say(&mut self, hint: &str, tone: Tone) { (self.hint, self.tone) = (hint.into(), tone); }
    /// Starts a translation; its pieces carry the number that is returned.
    pub fn show(&mut self, request: Request, engine: &str, now: Instant) -> u64 {
        self.open(format!("{engine}  →  {}", if request.to == "en" { "English" } else { "中文" }), request.text.clone());
        self.to = request.to;
        self.request = Some(request);
        self.running = Some(now);
        self.round += 1;
        self.round
    }
    /// A short message without a translation.
    pub fn toast(&mut self, text: &str, seconds: u64, now: Instant) {
        self.round += 1;
        self.open(String::new(), String::new());
        self.body = text.into();
        self.arm(Duration::from_secs(seconds), now);
    }
    pub fn preview(&mut self, now: Instant) {
        self.round += 1;
        self.open("预览  →  中文".into(), "预览：拖动设置页里的滑杆，浮窗会按比例实时变化。".into());
        self.body = "这是预览译文。字号与窗口宽度随缩放比例变化，顶栏可拖动挪位置，几秒后自动消失。".into();
        self.arm(Duration::from_secs(6), now);
    }
    pub fn piece(&mut self, round: u64, text: &str) { if round == self.round && self.running.is_some() { self.body.push_str(text); } }
    pub fn end(&mut self, round: u64, failure: Option<String>, now: Instant) {
        if round != self.round || self.running.take().is_none() { return; }
        match failure {
            None => { self.say(HINT, Tone::Quiet); self.arm(self.stay, now); }
            Some(why) => {
                let brief = if why.chars().count() <= 60 { why.clone() } else { why.chars().take(57).chain(['…']).collect() };
                self.say(&format!("翻译失败：{brief} —— 点此重试"), Tone::Bad);
                self.failure = why;
                self.arm(self.stay, now);
            }
        }
    }
    /// The failed request again, with its new number.
    pub fn retry(&mut self, now: Instant) -> Option<(u64, Request)> {
        if self.failure.is_empty() { return None; }
        let request = self.request.clone()?;
        self.failure.clear(); self.body.clear();
        (self.running, self.hide_at, self.paused) = (Some(now), None, None);
        self.round += 1;
        Some((self.round, request))
    }
    fn arm(&mut self, time: Duration, now: Instant) { self.paused = None; self.hide_at = (!self.pinned).then(|| now + time); }
    pub fn pin(&mut self, now: Instant) {
        self.pinned = !self.pinned;
        if self.pinned { (self.hide_at, self.paused) = (None, None); self.say("已置顶：不再自动隐藏，× 或 ESC 关闭", Tone::Accent); }
        else { self.say(HINT, Tone::Quiet); if self.running.is_none() { self.arm(self.stay, now); } }
    }
    pub fn close(&mut self) { self.visible = false; self.round += 1; (self.running, self.hide_at, self.paused) = (None, None, None); }
    /// What the copy button puts on the clipboard; remembered so that watching the clipboard does not translate it.
    pub fn copy(&mut self) -> Option<String> { let t = self.body.trim(); if t.is_empty() { return None; } self.copied = Some(t.into()); self.copied.clone() }
    pub fn is_own_copy(&self, text: &str) -> bool { self.copied.as_deref() == Some(text) }
    /// Several times a second while visible: the moving dots, and hiding unless the mouse is over the window.
    pub fn tick(&mut self, hover: bool, now: Instant) {
        if let Some(start) = self.running { self.say(&format!("翻译中{}", "·".repeat((now - start).as_millis() as usize / 350 % 4)), Tone::Quiet); }
        match (hover, self.hide_at, self.paused) {
            (true, Some(at), _) => { self.paused = Some(at.saturating_duration_since(now).max(Duration::from_secs(3))); self.hide_at = None; }
            (false, None, Some(left)) => self.arm(left, now),
            (false, Some(at), _) if now >= at => self.close(),
            _ => {}
        }
    }
}
/// Upper left corner beside the mouse, inside `screen` (left, top, right, bottom).
pub fn place(mouse: (i32, i32), size: (i32, i32), screen: (i32, i32, i32, i32)) -> (i32, i32) {
    ((mouse.0 + 14).min(screen.2 - size.0 - 8).max(screen.0 + 8), (mouse.1 + 14).min(screen.3 - size.1 - 8).max(screen.1 + 8))
}

#[cfg(test)]
mod tests {
    use super::*;
    const S: fn(u64) -> Duration = Duration::from_secs;
    fn ask(t: &str) -> Request { Request { text: t.into(), to: "zh" } }

    #[test] fn a_translation_arrives_and_hides() {
        let (mut p, t) = (Popup::new(8.0), Instant::now());
        let old = p.show(ask("a"), "云端极速", t);
        let new = p.show(ask("b"), "云端极速", t);
        p.piece(old, "旧"); p.piece(new, "新"); p.end(old, None, t);
        p.tick(false, t + Duration::from_millis(800));
        assert_eq!((p.badge.as_str(), p.body.as_str(), p.hint.as_str()), ("云端极速  →  中文", "新", "翻译中··"));
        p.piece(new, "的");
        p.end(new, None, t + S(1));
        assert_eq!((p.body.as_str(), p.hint.as_str(), p.visible), ("新的", HINT, true));
        p.tick(false, t + S(8)); assert!(p.visible);
        p.tick(false, t + S(9)); assert!(!p.visible);
        p.piece(new, "x"); assert_eq!(p.body, "新的");
    }
    #[test] fn the_mouse_and_the_pin_keep_it() {
        let (mut p, t) = (Popup::new(8.0), Instant::now());
        p.toast("没有选中文字", 3, t);
        p.tick(true, t + S(2)); p.tick(true, t + S(60)); assert!(p.visible);
        p.tick(false, t + S(60)); p.tick(false, t + S(62)); assert!(p.visible);
        p.tick(false, t + S(63)); assert!(!p.visible);
        p.preview(t); p.pin(t); p.tick(false, t + S(99)); assert!(p.visible && p.tone == Tone::Accent);
        p.pin(t + S(99)); p.tick(false, t + S(107)); assert!(!p.visible);
    }
    #[test] fn failure_and_retry() {
        let (mut p, t) = (Popup::new(8.0), Instant::now());
        let n = p.show(ask("a"), "", t);
        p.piece(n, "半");
        p.end(n, Some("错".repeat(80)), t);
        assert!(p.hint.starts_with("翻译失败：错") && p.hint.contains("… —— 点此重试") && p.tone == Tone::Bad);
        let (again, request) = p.retry(t).unwrap();
        assert!(again > n && request == ask("a") && p.body.is_empty() && p.failure.is_empty());
        p.tick(false, t + S(100)); assert!(p.visible, "it does not hide while it works");
        assert!(p.retry(t).is_none());
    }
    #[test] fn copies_and_places() {
        let (mut p, t) = (Popup::new(8.0), Instant::now());
        assert_eq!(p.copy(), None);
        p.preview(t);
        let own = p.copy().unwrap();
        assert!(p.is_own_copy(&own) && !p.is_own_copy("x"));
        assert_eq!(place((100, 100), (760, 220), (0, 0, 2560, 1600)), (114, 114));
        assert_eq!(place((2500, 1590), (760, 220), (0, 0, 2560, 1600)), (1792, 1372));
        assert_eq!(place((-1900, 10), (760, 220), (-1920, 0, 0, 1080)), (-1886, 24));
    }
}
