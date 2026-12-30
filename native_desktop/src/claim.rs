//! Epic claim: reads the store page, decides the next step and clicks it (`epic_claimer.judge_page`,
//! `tray_app._claim_drive_one`). Signing in and captchas are always left to the user.
use serde_json::{json, Value};
use std::time::Duration;

const CHECKOUT: &[&str] = &["添加到库", "add to library", "下订单", "place order", "提交订单", "确认订单"];
const AGREE: &[&str] = &["我同意", "i agree", "同意并继续"];
const AGE: &[&str] = &["继续", "查看游戏", "查看产品", "我已年满", "continue", "view game", "view product"];
const COOKIE: &[&str] = &["接受所有 cookie", "接受所有", "accept all cookies", "accept all"];
const GET: &[&str] = &["立即领取", "获取", "claim", "get"];
const OWNED: &[&str] = &["in library", "in your library", "已在库中", "在库中", "已拥有"];
const DONE: &[&str] = &["it's all yours", "it’s all yours", "is epic games launcher installed", "download the epic games launcher", "thanks for your order", "thank you for your order", "它是你的了",
    "谢谢您的购买", "感谢您的购买", "感谢您的订购", "谢谢您的订购", "谢谢您的订单", "感谢您的订单"];
const LOGIN: &[&str] = &["登录", "sign in"];
const ABOUT_AGE: &[&str] = &["成人", "年龄", "成熟受众", "出生日期", "date of birth", "mature", "age restricted", "18+"];
const BLOCKED: &str = "Epic 拒绝：操作无法执行（可能被风控/IP 限制）";
const LIMITED: &str = "Epic 限制：账户暂时无法领取更多免费游戏，请等待 24 小时或更换网络";
const REGION: &str = "此产品在当前地区不可用";
const REFUSED: &[(&str, &str)] = &[
    ("抱歉，您正在执行的操作无法按照请求执行", "Epic 拒绝：抱歉，您正在执行的操作无法按照请求执行"),
    ("sorry, the operation you are performing cannot be performed as requested", BLOCKED),
    ("sorry, the operation you are trying to perform could not be completed as requested", BLOCKED),
    ("您的帐户目前无法下载更多的免费游戏", LIMITED), ("unable to download more free games", LIMITED),
    ("unavailable in your region", REGION), ("在您所在的地区不可用", REGION), ("failed to challenge captcha", "人机验证失败，请稍后重试"),
];

/// What the page shows, and the button to press or the reason of a refusal. The order matters:
/// an owned game still has a "get" button, and the order layer lies over the page's own button.
fn judge(probe: &Value) -> (&'static str, Option<String>) {
    let texts = |key: &str| probe[key].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>();
    let buttons = texts("btns");
    let lower = |key: &str| probe[key].as_str().unwrap_or("").to_lowercase();
    let (body, url) = (lower("body"), lower("url"));
    let shows = |words: &[&str]| words.iter().any(|w| body.contains(w));
    let button = |words: &[&str], whole: bool| buttons.iter().find(|b| { let b = b.to_lowercase(); words.iter().any(|w| if whole { b == *w } else { b.contains(w) }) }).map(|b| b.to_string());
    if url.contains("/switch-account") { return ("switch_account", None); }
    if url.contains("/login") { return ("login", None); }
    if button(OWNED, false).is_some() || shows(OWNED) { return ("owned", None); }
    if shows(DONE) { return ("done", None); }
    if probe["hasCaptcha"] == true { return ("captcha", None); }
    if let Some((_, why)) = REFUSED.iter().find(|(text, _)| body.contains(text)) { return ("declined", Some(why.to_string())); }
    if let Some(b) = button(AGREE, false).or_else(|| button(CHECKOUT, false)) { return ("checkout", Some(b)); }
    if shows(ABOUT_AGE) {
        if let Some(b) = button(AGE, true) { return ("age_gate", Some(b)); }
        if !texts("ageCombos").is_empty() { return ("age_gate", None); }
    }
    if let Some(b) = button(COOKIE, false) { return ("cookie", Some(b)); }
    if let Some(b) = button(GET, true) { return ("get", Some(b)); }
    if button(LOGIN, true).is_some() || body.starts_with("登录") { return ("login", None); }
    ("unknown", None)
}
fn describe(kind: &str) -> &'static str {
    match kind {
        "get" => "获取中", "checkout" => "订单确认中", "age_gate" => "年龄验证", "cookie" => "提示确认", "captcha" => "安全验证中", "login" => "需要登录",
        "switch_account" => "确认登录账号", "owned" => "已在库中", "done" => "领取成功", "declined" => "领取被拒绝", _ => "页面加载中",
    }
}

/// The browser window; a stand-in in tests.
pub trait Page {
    fn is_open(&self) -> bool;
    /// Result of the script; `None` while the page changes or after the window was closed.
    fn eval(&self, script: &str) -> Option<Value>;
    /// A click the page cannot tell from a real one; the user's mouse does not move.
    fn click(&self, x: f64, y: f64) -> bool;
    fn wait(&self, time: Duration);
    /// Time that passed, including waits.
    fn clock(&self) -> Duration;
    fn to_front(&self);
}
const fn ms(n: u64) -> Duration { Duration::from_millis(n) }
/// The scripts answer with JSON in a string.
fn ask(page: &dyn Page, script: &str) -> Option<Value> {
    match page.eval(script)? { Value::String(s) => serde_json::from_str(&s).ok(), Value::Null => None, v => Some(v) }
}
fn press(page: &dyn Page, place: Option<Value>) -> bool {
    place.and_then(|p| Some((p["x"].as_f64()?, p["y"].as_f64()?))).is_some_and(|(x, y)| page.click(x, y))
}
pub fn banner(page: &dyn Page, text: &str, color: &str) {
    page.eval(&format!("(function(){{var b=document.getElementById('xy-claim-banner');if(!b){{b=document.createElement('div');b.id='xy-claim-banner';document.body.appendChild(b);}}b.textContent={};b.style.cssText='position:fixed;top:0;left:0;right:0;z-index:999999;padding:10px 16px;color:#fff;font:14px/1.5 sans-serif;text-align:center;background:{color}';}})()", json!(text)));
}
pub const BLUE: &str = "#3b82f6";
pub const GREEN: &str = "#16a34a";
pub const RED: &str = "#dc2626";

/// Presses the button with this text; false when there is none.
fn press_text(page: &dyn Page, text: &str) -> bool {
    let fill = |script: &str| script.replace("\"__TEXT__\"", &json!(text).to_string());
    press(page, ask(page, &fill(include_str!("claim/find_text.js")))) || page.eval(&fill(include_str!("claim/click_text.js"))).is_some_and(|v| v != "not-found" && !v.is_null())
}
fn press_selector(page: &dyn Page, selector: &str) {
    let fill = |script: &str| script.replace("__SEL__", &json!(selector).to_string());
    if !press(page, ask(page, &fill(include_str!("claim/find_selector.js")))) { page.eval(&fill(include_str!("claim/click_selector.js"))); }
}
fn fill_birthday(page: &dyn Page) -> bool {
    let Some(Value::Array(fields)) = ask(page, include_str!("claim/age_fields.js")) else { return false };
    // Each field counts for the first name that fits it, each name for the first field.
    let names: [(&[&str], u32); 3] = [(&["year", "年"], 1990), (&["month", "月"], 1), (&["day", "日", "天"], 1)];
    let mut found: [Option<Value>; 3] = Default::default();
    for field in fields {
        let label = format!("{} {}", field["label"].as_str().unwrap_or(""), field["text"].as_str().unwrap_or("")).to_lowercase();
        if let Some(i) = names.iter().position(|(words, _)| words.iter().any(|w| label.contains(w))) { found[i].get_or_insert(field); }
    }
    if found.iter().any(Option::is_none) { return false; }
    for (field, (_, value)) in found.into_iter().zip(names) {
        if !press(page, field) { return false; }
        page.wait(ms(500));
        if !press(page, ask(page, &include_str!("claim/age_option.js").replace("__TARGET__", &value.to_string()))) { return false; }
        page.wait(ms(400));
    }
    true
}

/// Works on one game until it is `claimed`, `owned` or `failed`; at most three minutes.
pub fn drive(page: &dyn Page, title: &str, status: &dyn Fn(&str)) -> &'static str {
    let end = page.clock() + Duration::from_secs(180);
    let (mut login, mut captcha, mut switched, mut birthdays) = (false, false, false, 0);
    let mut before = "";
    let mut pressed: Option<(&str, String, Duration)> = None;
    while page.clock() < end {
        page.wait(ms(1500));
        if !page.is_open() { return "failed"; }
        let probe = ask(page, include_str!("claim/probe.js")).unwrap_or(Value::Null);
        let (kind, text) = judge(&probe);
        if kind != before { println!("[epic] {title} -> {kind}"); status(describe(kind)); before = kind; }
        match (kind, text) {
            ("owned", _) => { banner(page, &format!("《{title}》已在库中"), GREEN); page.wait(ms(1500)); return "owned"; }
            ("done", _) => { banner(page, &format!("《{title}》领取成功"), GREEN); page.wait(ms(2000)); return "claimed"; }
            ("declined", why) => { banner(page, &format!("领取失败：{}", why.unwrap_or_default()), RED); page.wait(ms(2000)); return "failed"; }
            ("captcha", _) => if !std::mem::replace(&mut captcha, true) { banner(page, "检测到安全验证，若弹出验证码请在窗口中完成，完成后自动继续", RED); page.to_front(); },
            ("login", _) => if !std::mem::replace(&mut login, true) { banner(page, "请在窗口中登录 Epic 账号，登录后自动继续领取", BLUE); page.to_front(); },
            ("switch_account", _) => if !std::mem::replace(&mut switched, true) { press_selector(page, "[id^=\"account-\"]"); },
            ("age_gate", None) => if birthdays < 2 { birthdays += 1; fill_birthday(page); page.wait(ms(1000)); },
            (kind, Some(text)) => {
                // The page needs time to react; the same button is not pressed again at once.
                if pressed.as_ref().is_some_and(|(k, t, when)| *k == kind && *t == text && page.clock() - *when < Duration::from_secs(8)) { continue; }
                let when = page.clock();
                if !press_text(page, &text) { page.wait(ms(1000)); }
                pressed = Some((kind, text, when));
            }
            _ => {}
        }
    }
    "failed"
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test] fn pages_are_judged_like_python() {
        let cases: Vec<(Value, (String, Option<String>))> = serde_json::from_str(include_str!("claim/cases.json")).unwrap();
        assert!(cases.len() >= 20);
        for (probe, (kind, text)) in cases { assert_eq!(judge(&probe), (kind.as_str(), text), "{probe}"); }
        assert_eq!(judge(&Value::Null).0, "unknown");
    }
    /// Shows one probe after the other; the last one stays.
    struct Fake { probes: RefCell<Vec<Value>>, time: Cell<Duration>, clicks: Cell<u32>, fronts: Cell<u32>, open: Cell<bool>, trusted: bool, texts: RefCell<Vec<String>> }
    impl Fake { fn new(probes: Vec<Value>) -> Self { Self { probes: RefCell::new(probes), time: Cell::default(), clicks: Cell::default(), fronts: Cell::default(), open: Cell::new(true), trusted: true, texts: RefCell::default() } } }
    impl Page for Fake {
        fn is_open(&self) -> bool { self.open.get() }
        fn eval(&self, script: &str) -> Option<Value> {
            if script == include_str!("claim/probe.js") { let mut p = self.probes.borrow_mut(); let v = if p.len() > 1 { p.remove(0) } else { p[0].clone() }; return Some(json!(v.to_string())); }
            if script == include_str!("claim/age_fields.js") { return Some(json!(json!([{"label": "Month", "x": 1, "y": 1}, {"label": "Day", "x": 2, "y": 1}, {"label": "Year", "x": 3, "y": 1}]).to_string())); }
            self.texts.borrow_mut().push(script.chars().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect());
            Some(json!("{\"x\": 5, \"y\": 6}"))
        }
        fn click(&self, _: f64, _: f64) -> bool { self.clicks.set(self.clicks.get() + 1); self.trusted }
        fn wait(&self, t: Duration) { self.time.set(self.time.get() + t); }
        fn clock(&self) -> Duration { self.time.get() }
        fn to_front(&self) { self.fronts.set(self.fronts.get() + 1); }
    }
    fn run(f: &Fake) -> (&'static str, Vec<String>) { let seen = RefCell::new(vec![]); let r = drive(f, "x", &|s| seen.borrow_mut().push(s.to_owned())); (r, seen.into_inner()) }
    fn shows(button: &str) -> Value { json!({"btns": [button]}) }

    #[test] fn a_game_is_claimed() {
        let f = Fake::new(vec![json!({}), shows("获取"), shows("获取"), shows("添加到库"), json!({"body": "thanks for your order"})]);
        assert_eq!(run(&f), ("claimed", ["页面加载中", "获取中", "订单确认中", "领取成功"].map(String::from).to_vec()));
        assert_eq!(f.clicks.get(), 2); // the second look at the same button came too soon
        assert!(f.texts.borrow()[0].contains("(\"获取\")"));
        assert_eq!(run(&Fake::new(vec![shows("在库中")])).0, "owned");
        assert_eq!(run(&Fake::new(vec![json!({"body": "Unavailable in your region"})])).0, "failed");
    }
    #[test] fn the_user_signs_in_and_solves_captchas() {
        let (login, captcha) = (json!({"url": "https://www.epicgames.com/id/login"}), json!({"hasCaptcha": true, "btns": ["获取"]}));
        let f = Fake::new(vec![login.clone(), login, captcha.clone(), captcha, shows("已拥有")]);
        assert_eq!(run(&f).0, "owned");
        assert_eq!((f.clicks.get(), f.fronts.get()), (0, 2));
        let f = Fake::new(vec![json!({"url": "https://www.epicgames.com/id/login"})]);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 0));
        assert!(f.clock() >= Duration::from_secs(180) && f.clock() < Duration::from_secs(185));
    }
    #[test] fn birthday_and_closed_window() {
        let f = Fake::new(vec![json!({"body": "date of birth", "ageCombos": ["Year"]})]);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 12)); // three fields, two clicks each, tried twice
        let f = Fake::new(vec![shows("获取")]);
        f.open.set(false);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 0));
    }
}
