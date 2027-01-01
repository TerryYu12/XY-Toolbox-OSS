//! Epic claim: reads the store page, decides the next step and clicks it (`epic_claimer.judge_page`,
//! `tray_app._claim_drive_one`). Signing in and captchas are always left to the user.
use serde_json::{json, Value};
use std::time::Duration;

const FREE_CHECKOUT: &[&str] = &[
    "添加到库", "add to library", "添加到您的库", "新增至收藏庫", "新增至資料庫",
];
const LEGACY_CHECKOUT: &[&str] = &[
    "下订单", "place order", "place your order", "complete order", "提交订单", "确认订单",
];
const PAID_CHECKOUT: &[&str] = &[
    "pay now", "purchase", "complete purchase", "confirm purchase", "立即支付", "去支付", "支付",
];
const AGREE: &[&str] = &["我同意", "i agree", "同意并继续", "i accept", "我接受"];
const AGE: &[&str] = &["继续", "查看游戏", "查看产品", "我已年满", "continue", "view game", "view product"];
const COOKIE: &[&str] = &["接受所有 cookie", "接受所有", "accept all cookies", "accept all"];
const GET: &[&str] = &["立即领取", "获取", "claim", "get"];
const OWNED: &[&str] = &["in library", "in your library", "已在库中", "在库中", "已拥有"];
const REQUIRES_BASE: &[&str] = &["requires base game", "需要基础游戏", "需要本体"];
const COMING_SOON: &[&str] = &["coming soon", "即将推出", "即将上线"];
const PRICED_CTA: &[&str] = &["buy now", "purchase", "pre-order", "立即购买", "购买", "预购"];
const UNAVAILABLE_CTA: &[&str] = &["unavailable", "not available", "不可用", "暂不可用", "不可领"];
const REGION_PHRASES: &[&str] = &[
    "unavailable in your platform or region",
    "not available in your platform or region",
    "unavailable in your region",
    "not available in your region",
    "not available in your country",
    "在您所在的地区不可用",
    "地区不可用",
    "区域不可用",
    "平台不可用",
];
const DONE: &[&str] = &[
    "it's all yours", "it’s all yours", "is epic games launcher installed",
    "download the epic games launcher", "thanks for your order", "thank you for your order",
    "has been added to your library", "added to your library", "它是你的了",
    "谢谢您的购买", "感谢您的购买", "感谢您的订购", "谢谢您的订购", "谢谢您的订单", "感谢您的订单",
    "已添加到您的库",
];
const LOGIN: &[&str] = &["登录", "sign in"];
const ABOUT_AGE: &[&str] = &["成人", "年龄", "成熟受众", "出生日期", "date of birth", "mature", "age restricted", "18+"];
const BLOCKED: &str = "Epic 拒绝：操作无法执行（可能被风控/IP 限制）";
const LIMITED: &str = "Epic 限制：账户暂时无法领取更多免费游戏，请等待 24 小时或更换网络";
const REGION: &str = "此产品在当前地区或平台不可用";
const RATE_LIMIT_TEXTS: &[&str] = &[
    "您的帐户目前无法下载更多的免费游戏",
    "unable to download more free games",
    "unable to download any more free games",
];
const REFUSED: &[(&str, &str)] = &[
    ("抱歉，您正在执行的操作无法按照请求执行", "Epic 拒绝：抱歉，您正在执行的操作无法按照请求执行"),
    ("sorry, the operation you are performing cannot be performed as requested", BLOCKED),
    ("sorry, the operation you are trying to perform could not be completed as requested", BLOCKED),
    ("failed to challenge captcha", "人机验证失败，请稍后重试"),
];

const CURRENCY_CODES: &[&str] = &[
    "USD", "EUR", "GBP", "CNY", "RMB", "HKD", "TWD", "JPY", "KRW", "CAD", "AUD", "NZD",
    "CHF", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF", "RON", "BGN", "TRY", "RUB", "UAH",
    "INR", "IDR", "MYR", "PHP", "SGD", "THB", "VND", "BRL", "MXN", "ARS", "CLP", "COP",
    "PEN", "ZAR", "SAR", "AED", "ILS", "QAR", "KWD", "EGP", "KZT",
];
const CURRENCY_SIGNS: &[char] = &['¥', '$', '€', '£', '₩', '₹', '₽', '₺', '₴', '₫', '₱', '₪', '￥'];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderTotal {
    Free,
    Paid,
    Unknown,
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Extracts the `/p/<slug>` or `/bundle/<slug>` product slug from a store URL, ignoring locale prefixes and queries.
pub fn slug_of(url: &str) -> Option<String> {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    let pos = base.find("/p/").map(|i| i + 3).or_else(|| base.find("/bundle/").map(|i| i + 8))?;
    let rest = &base[pos..];
    let seg = rest.split('/').next().unwrap_or("").trim();
    if seg.is_empty() {
        return None;
    }
    Some(percent_decode(seg).to_lowercase())
}

fn url_path(url: &str) -> &str {
    let base = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(rest) = base.strip_prefix("https://").or_else(|| base.strip_prefix("http://")) {
        rest.find('/').map_or("/", |i| &rest[i..])
    } else {
        base
    }
}

/// True when `current` belongs to the same product page (or mock path) as `expected`.
pub fn same_item_url(current: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return true;
    }
    if let Some(exp_slug) = slug_of(expected) {
        return slug_of(current).as_deref() == Some(exp_slug.as_str());
    }
    url_path(current) == url_path(expected)
}

fn url_is_auth_or_checkout(url: &str) -> bool {
    let low = url.to_lowercase();
    low.contains("/login") || low.contains("/switch-account") || low.contains("/checkout") || low.contains("/purchase")
}

/// Parses a checkout `Total` row candidate string into `Free`, `Paid`, or `Unknown`.
pub fn parse_order_total(raw: &str) -> OrderTotal {
    let shown = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if shown.is_empty() {
        return OrderTotal::Unknown;
    }
    if shown.eq_ignore_ascii_case("free") || shown == "免费" || shown == "免費" {
        return OrderTotal::Free;
    }
    // Extract number runs: `\d+(?:[.,'’ ]\d+)*`
    let chars: Vec<(usize, char)> = shown.char_indices().collect();
    let mut tokens: Vec<(usize, usize, &str)> = Vec::new();
    let mut idx = 0;
    while idx < chars.len() {
        if chars[idx].1.is_ascii_digit() {
            let start_byte = chars[idx].0;
            let mut end_idx = idx;
            while end_idx + 1 < chars.len() {
                let next_c = chars[end_idx + 1].1;
                if next_c.is_ascii_digit() {
                    end_idx += 1;
                } else if matches!(next_c, '.' | ',' | '\'' | '’' | ' ')
                    && end_idx + 2 < chars.len()
                    && chars[end_idx + 2].1.is_ascii_digit()
                {
                    end_idx += 2;
                } else {
                    break;
                }
            }
            let end_byte = if end_idx + 1 < chars.len() { chars[end_idx + 1].0 } else { shown.len() };
            tokens.push((start_byte, end_byte, &shown[start_byte..end_byte]));
            idx = end_idx + 1;
        } else {
            idx += 1;
        }
    }
    if tokens.len() != 1 {
        return OrderTotal::Unknown;
    }
    let (start, end, num) = tokens[0];
    let is_bare = start == 0 && end == shown.len();
    let num_bytes = num.as_bytes();
    let has_cents = num_bytes.len() >= 3
        && matches!(num_bytes[num_bytes.len() - 3], b'.' | b',')
        && num_bytes[num_bytes.len() - 2].is_ascii_digit()
        && num_bytes[num_bytes.len() - 1].is_ascii_digit();

    let lead_raw = &shown[..start];
    let lead_trim = lead_raw.trim_end();
    let has_lead_sign = lead_trim.chars().next_back().is_some_and(|c| CURRENCY_SIGNS.contains(&c));
    let has_lead_code = lead_raw.len() > lead_trim.len() && {
        let tok = lead_trim.rsplit(' ').next().unwrap_or("");
        tok.len() == 3 && CURRENCY_CODES.contains(&tok)
    };

    let trail_raw = &shown[end..];
    let trail_trim = trail_raw.trim_start();
    let has_trail_sign = trail_trim.chars().next().is_some_and(|c| CURRENCY_SIGNS.contains(&c));
    let has_trail_code = trail_raw.len() > trail_trim.len() && {
        let tok = trail_trim.split(' ').next().unwrap_or("");
        tok.len() == 3 && CURRENCY_CODES.contains(&tok)
    };

    if !(is_bare || has_cents || has_lead_sign || has_lead_code || has_trail_sign || has_trail_code) {
        return OrderTotal::Unknown;
    }
    if num.bytes().filter(|b| b.is_ascii_digit()).all(|b| b == b'0') {
        OrderTotal::Free
    } else {
        OrderTotal::Paid
    }
}

fn match_button<'a>(buttons: &[&'a str], words: &[&str], whole: bool) -> Option<String> {
    buttons
        .iter()
        .find(|b| {
            let lb = b.to_lowercase();
            words.iter().any(|w| if whole { lb == *w } else { lb.contains(w) })
        })
        .map(|b| (*b).to_string())
}

fn is_paid_button_label(label: &str) -> bool {
    let lb = label.trim().to_lowercase();
    PAID_CHECKOUT.iter().any(|w| lb == *w)
        || (lb.starts_with("pay ") && lb.chars().any(|c| c.is_ascii_digit()))
}

fn str_list(v: &Value) -> Vec<&str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

/// Evaluates page probe JSON with strict zero-price checkout guard (`is_official` permits legacy Place Order when Total is unreadable).
pub fn judge_with(probe: &Value, is_official: bool) -> (&'static str, Option<String>) {
    let buttons = str_list(&probe["btns"]);
    let lower = |v: &Value| v.as_str().unwrap_or("").to_lowercase();
    let (body, url) = (lower(&probe["body"]), lower(&probe["url"]));
    let content_gate = lower(&probe["contentGate"]);
    let co = &probe["checkout"];
    let checkout_active = co["active"] == true;
    let checkout_body = lower(&co["body"]);
    let checkout_error = lower(&co["errorText"]);
    let combined_text = format!("{body}\n{checkout_body}\n{checkout_error}\n{content_gate}");

    if url.contains("/switch-account") {
        return ("switch_account", None);
    }
    if url.contains("/login") {
        return ("login", None);
    }
    if probe["launcherPrompt"] == true {
        return ("done", None);
    }

    // Main product CTA check: when `purchase-cta-button` is reported, do not guess ownership from page body.
    if let Some(cta) = probe.get("cta").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        let lcta = cta.to_lowercase();
        if OWNED.iter().any(|w| lcta.contains(w)) {
            return ("owned", None);
        }
        if REQUIRES_BASE.iter().any(|w| lcta.contains(w)) {
            return ("skip_base", Some("需要先拥有基础游戏".to_string()));
        }
        if UNAVAILABLE_CTA.iter().any(|w| lcta.contains(w)) {
            return ("skip_region", Some(REGION.to_string()));
        }
        if COMING_SOON.iter().any(|w| lcta.contains(w)) {
            return ("skip_priced", Some("当前暂不可领取（即将上线）".to_string()));
        }
        if PRICED_CTA.iter().any(|w| lcta == *w || lcta.contains("buy now") || lcta.contains("立即购买")) {
            return ("skip_priced", Some(format!("商品页显示付费按钮（{cta}），已跳过")));
        }
    } else if match_button(&buttons, OWNED, false).is_some() || OWNED.iter().any(|w| body.contains(w)) {
        return ("owned", None);
    }

    if DONE.iter().any(|w| body.contains(w) || checkout_body.contains(w)) {
        return ("done", None);
    }
    if probe["hasCaptcha"] == true {
        return ("captcha", None);
    }
    if co["hasPin"] == true {
        return ("pin", None);
    }
    if REGION_PHRASES.iter().any(|w| combined_text.contains(w)) {
        return ("skip_region", Some(REGION.to_string()));
    }
    if RATE_LIMIT_TEXTS.iter().any(|w| combined_text.contains(w)) {
        return ("declined", Some(LIMITED.to_string()));
    }
    if let Some((_, why)) = REFUSED.iter().find(|(text, _)| combined_text.contains(text)) {
        return ("declined", Some((*why).to_string()));
    }

    // Zero-price checkout gate.
    let mut total_status = OrderTotal::Unknown;
    for raw in str_list(&co["totalTexts"]) {
        match parse_order_total(raw) {
            OrderTotal::Paid => {
                total_status = OrderTotal::Paid;
                break;
            }
            OrderTotal::Free => total_status = OrderTotal::Free,
            OrderTotal::Unknown => {}
        }
    }
    if total_status == OrderTotal::Paid {
        return ("abort_price", Some("结算页总价非 0 元，已中止下单".to_string()));
    }

    if checkout_active {
        let c_btns = str_list(&co["btns"]);
        let c_dis = str_list(&co["disabledBtns"]);
        let has_paid = c_btns.iter().chain(c_dis.iter()).any(|b| is_paid_button_label(b));
        let has_free = c_btns.iter().chain(c_dis.iter()).any(|b| {
            let lb = b.to_lowercase();
            FREE_CHECKOUT.iter().any(|w| lb.contains(w))
        });
        if has_paid && !has_free {
            return ("abort_price", Some("结算页为付费下单按钮，已中止下单".to_string()));
        }
        if let Some(b) = match_button(&c_btns, AGREE, false).or_else(|| match_button(&buttons, AGREE, false)) {
            return ("checkout", Some(b));
        }
        if let Some(b) = match_button(&c_btns, FREE_CHECKOUT, false) {
            return ("checkout", Some(b));
        }
        if let Some(b) = match_button(&c_btns, LEGACY_CHECKOUT, false) {
            if total_status == OrderTotal::Free || (total_status == OrderTotal::Unknown && is_official) {
                return ("checkout", Some(b));
            }
            return ("price_unconfirmed", None);
        }
    }

    if let Some(b) = match_button(&buttons, AGREE, false) {
        return ("checkout", Some(b));
    }
    if let Some(b) = match_button(&buttons, FREE_CHECKOUT, false) {
        return ("checkout", Some(b));
    }
    if let Some(b) = match_button(&buttons, LEGACY_CHECKOUT, false) {
        if total_status == OrderTotal::Free || (total_status == OrderTotal::Unknown && is_official) {
            return ("checkout", Some(b));
        }
        return ("price_unconfirmed", None);
    }

    if ABOUT_AGE.iter().any(|w| body.contains(w) || content_gate.contains(w)) {
        if let Some(b) = match_button(&buttons, AGE, true) {
            return ("age_gate", Some(b));
        }
        if !str_list(&probe["ageCombos"]).is_empty() {
            return ("age_gate", None);
        }
    }
    if let Some(b) = match_button(&buttons, COOKIE, false) {
        return ("cookie", Some(b));
    }
    if let Some(b) = match_button(&buttons, GET, true) {
        return ("get", Some(b));
    }
    if match_button(&buttons, LOGIN, true).is_some() || body.starts_with("登录") {
        return ("login", None);
    }
    ("unknown", None)
}

#[cfg(test)]
fn judge(probe: &Value) -> (&'static str, Option<String>) {
    judge_with(probe, true)
}

fn describe(kind: &str) -> &'static str {
    match kind {
        "get" => "获取中",
        "checkout" => "订单确认中",
        "price_unconfirmed" => "核对 0 元总价",
        "age_gate" => "年龄验证",
        "cookie" => "提示确认",
        "captcha" => "安全验证中",
        "pin" => "需要家长控制 PIN",
        "login" => "需要登录",
        "switch_account" => "确认登录账号",
        "owned" => "已在库中",
        "done" => "领取成功",
        "skip_region" => "区域不可用",
        "skip_base" => "需要本体",
        "skip_priced" => "暂不可领",
        "abort_price" => "价格异常",
        "rate_limited" => "24h 领取受限",
        "declined" => "领取被拒绝",
        _ => "页面加载中",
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
    fn navigate(&self, _url: &str) {}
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

/// Works on one game until a terminal result (`claimed`, `owned`, `skip_*`, `abort_price`, `rate_limited`, `failed`); at most three minutes.
pub fn drive(page: &dyn Page, title: &str, expected_url: &str, is_official: bool, status: &dyn Fn(&str)) -> &'static str {
    let end = page.clock() + Duration::from_secs(180);
    let (mut login, mut captcha, mut pin_hinted, mut switched, mut birthdays) = (false, false, false, false, 0);
    let mut before = "";
    let mut pressed: Option<(&str, String, Duration)> = None;
    let mut owned_at_get: Option<u64> = None;
    let mut checkout_clicked_at: Option<Duration> = None;
    let mut verify_navigated = false;
    let mut slug_wait_since: Option<Duration> = None;
    let mut unconfirmed_since: Option<Duration> = None;

    while page.clock() < end {
        page.wait(ms(1500));
        if !page.is_open() { return "failed"; }
        let probe = ask(page, include_str!("claim/probe.js")).unwrap_or(Value::Null);

        if checkout_clicked_at.is_none() {
            let url = probe["url"].as_str().unwrap_or("");
            if !url.is_empty() && !expected_url.is_empty() && !url_is_auth_or_checkout(url) && !same_item_url(url, expected_url) {
                let since = *slug_wait_since.get_or_insert_with(|| page.clock());
                if page.clock() - since >= Duration::from_secs(25) {
                    banner(page, &format!("《{title}》页面跳转超时，未能匹配商品页"), RED);
                    page.wait(ms(1500));
                    return "failed";
                }
                continue;
            }
            slug_wait_since = None;
        }

        if let Some(base_owned) = owned_at_get {
            if probe["ownedCount"].as_u64().is_some_and(|n| n > base_owned) {
                banner(page, &format!("《{title}》领取成功"), GREEN);
                page.wait(ms(2000));
                return "claimed";
            }
        }

        let (kind, text) = judge_with(&probe, is_official);
        if kind != before {
            println!("[epic] {title} -> {kind}");
            status(describe(kind));
            before = kind;
        }
        if kind != "price_unconfirmed" {
            unconfirmed_since = None;
        }

        match (kind, text) {
            ("owned", _) => {
                if checkout_clicked_at.is_some() {
                    banner(page, &format!("《{title}》领取成功"), GREEN);
                    page.wait(ms(1500));
                    return "claimed";
                }
                banner(page, &format!("《{title}》已在库中"), GREEN);
                page.wait(ms(1500));
                return "owned";
            }
            ("done", _) => {
                banner(page, &format!("《{title}》领取成功"), GREEN);
                page.wait(ms(2000));
                return "claimed";
            }
            ("skip_region" | "skip_base" | "skip_priced" | "abort_price" | "rate_limited", why) => {
                let msg = why.unwrap_or_else(|| describe(kind).to_string());
                banner(page, &format!("《{title}》{msg}"), RED);
                page.wait(ms(1500));
                return kind;
            }
            ("declined", why) => {
                let is_rate = why.as_deref() == Some(LIMITED);
                banner(page, &format!("领取失败：{}", why.unwrap_or_default()), RED);
                page.wait(ms(2000));
                return if is_rate { "rate_limited" } else { "failed" };
            }
            ("price_unconfirmed", _) => {
                let since = *unconfirmed_since.get_or_insert_with(|| page.clock());
                if page.clock() - since >= Duration::from_secs(30) {
                    banner(page, &format!("《{title}》结算页无法确认 0 元总价，已中止下单"), RED);
                    page.wait(ms(1500));
                    return "abort_price";
                }
            }
            ("captcha", _) => if !std::mem::replace(&mut captcha, true) {
                banner(page, "检测到安全验证，若弹出验证码请在窗口中完成，完成后自动继续", RED);
                page.to_front();
            },
            ("pin", _) => if !std::mem::replace(&mut pin_hinted, true) {
                banner(page, "检测到家长控制 PIN，请在窗口中输入 PIN 完成验证", BLUE);
                page.to_front();
            },
            ("login", _) => if !std::mem::replace(&mut login, true) {
                banner(page, "请在窗口中登录 Epic 账号，登录后自动继续领取", BLUE);
                page.to_front();
            },
            ("switch_account", _) => if !std::mem::replace(&mut switched, true) {
                press_selector(page, "[id^=\"account-\"]");
            },
            ("age_gate", None) => if birthdays < 2 {
                birthdays += 1;
                fill_birthday(page);
                page.wait(ms(1000));
            },
            (kind, Some(text)) => {
                // The page needs time to react; the same button is not pressed again at once.
                if pressed.as_ref().is_some_and(|(k, t, when)| *k == kind && *t == text && page.clock() - *when < Duration::from_secs(8)) {
                    continue;
                }
                let when = page.clock();
                if kind == "get" && owned_at_get.is_none() {
                    owned_at_get = Some(probe["ownedCount"].as_u64().unwrap_or(0));
                }
                if !press_text(page, &text) {
                    page.wait(ms(1000));
                } else if kind == "checkout" {
                    checkout_clicked_at = Some(when);
                }
                pressed = Some((kind, text, when));
            }
            ("unknown", None) => {
                if !verify_navigated && !expected_url.is_empty() {
                    if let Some(clicked_at) = checkout_clicked_at {
                        let empty_co = probe["checkout"]["active"] != true
                            || (probe["checkout"]["btns"].as_array().is_none_or(Vec::is_empty)
                                && probe["checkout"]["disabledBtns"].as_array().is_none_or(Vec::is_empty));
                        if empty_co && page.clock() - clicked_at > Duration::from_secs(10) {
                            verify_navigated = true;
                            status("核对入库状态");
                            page.navigate(expected_url);
                        }
                    }
                }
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

    #[test]
    fn pages_are_judged_like_python() {
        let cases: Vec<(Value, (String, Option<String>))> = serde_json::from_str(include_str!("claim/cases.json")).unwrap();
        assert!(cases.len() >= 20);
        for (probe, (kind, text)) in cases { assert_eq!(judge(&probe), (kind.as_str(), text), "{probe}"); }
        assert_eq!(judge(&Value::Null).0, "unknown");
    }

    #[test]
    fn order_total_parses_free_paid_and_noise() {
        for s in ["Free", "FREE", "免费", "免費", "0", "0.00", "¥0.00", "€0,00", "HK$ 0.00", "CHF 0.00", "0.00 USD"] {
            assert_eq!(parse_order_total(s), OrderTotal::Free, "{s}");
        }
        for s in ["5", "18.00", "¥18", "MX$129.99", "1 234,56 €", "CHF 129.99", "$19.99"] {
            assert_eq!(parse_order_total(s), OrderTotal::Paid, "{s}");
        }
        for s in ["", "GTA 5", "USD2024", "10 + 0", "VAT €0.00 Total €10.00"] {
            assert_eq!(parse_order_total(s), OrderTotal::Unknown, "{s}");
        }
    }

    #[test]
    fn zero_price_gate_blocks_paid_or_unconfirmed_non_official() {
        let paid_total = json!({
            "cta": "获取",
            "checkout": {"active": true, "btns": ["添加到库"], "totalTexts": ["¥18.00"]}
        });
        assert_eq!(judge_with(&paid_total, true).0, "abort_price");

        let paid_btn = json!({
            "cta": "获取",
            "checkout": {"active": true, "disabledBtns": ["Pay Now"], "totalTexts": []}
        });
        assert_eq!(judge_with(&paid_btn, true).0, "abort_price");

        let legacy_non_official_unknown = json!({
            "cta": "获取",
            "checkout": {"active": true, "btns": ["Place Order"], "totalTexts": []}
        });
        assert_eq!(judge_with(&legacy_non_official_unknown, false).0, "price_unconfirmed");
        assert_eq!(judge_with(&legacy_non_official_unknown, true).0, "checkout");

        let legacy_non_official_free = json!({
            "cta": "获取",
            "checkout": {"active": true, "btns": ["Place Order"], "totalTexts": ["Free"]}
        });
        assert_eq!(judge_with(&legacy_non_official_free, false).0, "checkout");
    }

    #[test]
    fn cta_isolates_owned_and_fast_skip_states() {
        // Edition/DLC on page says "在库中", but main CTA is "获取" -> must NOT misclassify as owned.
        let addon_owned = json!({
            "cta": "获取",
            "btns": ["获取", "在库中"],
            "body": "某扩展包 在库中"
        });
        assert_eq!(judge_with(&addon_owned, true), ("get", Some("获取".to_string())));

        assert_eq!(judge_with(&json!({"cta": "Requires Base Game"}), true).0, "skip_base");
        assert_eq!(judge_with(&json!({"cta": "Buy Now"}), true).0, "skip_priced");
        assert_eq!(judge_with(&json!({"cta": "Coming Soon"}), true).0, "skip_priced");
        assert_eq!(judge_with(&json!({"cta": "Unavailable"}), true).0, "skip_region");
        assert_eq!(
            judge_with(&json!({"body": "This content is currently unavailable in your platform or region."}), true).0,
            "skip_region"
        );
        assert_eq!(judge_with(&json!({"launcherPrompt": true}), true).0, "done");
        assert_eq!(
            judge_with(&json!({"body": "unable to download any more free games"}), true),
            ("declined", Some(LIMITED.to_string()))
        );
    }

    #[test]
    fn slug_matching_ignores_locale_and_query() {
        assert_eq!(slug_of("https://store.epicgames.com/zh-CN/p/foo-bar?lang=zh-CN"), Some("foo-bar".into()));
        assert_eq!(slug_of("https://store.epicgames.com/bundle/my-pack#top"), Some("my-pack".into()));
        assert!(same_item_url(
            "https://store.epicgames.com/p/unbeatable?lang=en-US",
            "https://store.epicgames.com/zh-CN/p/UNBEATABLE"
        ));
        assert!(!same_item_url(
            "https://store.epicgames.com/p/other-game",
            "https://store.epicgames.com/zh-CN/p/unbeatable"
        ));
        assert!(same_item_url("http://127.0.0.1:9000/free?x=1", "http://127.0.0.1:9000/free"));
        assert!(!same_item_url("http://127.0.0.1:9000/owned", "http://127.0.0.1:9000/free"));
    }

    /// Shows one probe after the other; the last one stays.
    struct Fake {
        probes: RefCell<Vec<Value>>,
        time: Cell<Duration>,
        clicks: Cell<u32>,
        fronts: Cell<u32>,
        navs: RefCell<Vec<String>>,
        open: Cell<bool>,
        trusted: bool,
        texts: RefCell<Vec<String>>,
    }
    impl Fake {
        fn new(probes: Vec<Value>) -> Self {
            Self {
                probes: RefCell::new(probes),
                time: Cell::default(),
                clicks: Cell::default(),
                fronts: Cell::default(),
                navs: RefCell::default(),
                open: Cell::new(true),
                trusted: true,
                texts: RefCell::default(),
            }
        }
    }
    impl Page for Fake {
        fn is_open(&self) -> bool { self.open.get() }
        fn eval(&self, script: &str) -> Option<Value> {
            if script == include_str!("claim/probe.js") {
                let mut p = self.probes.borrow_mut();
                let v = if p.len() > 1 { p.remove(0) } else { p[0].clone() };
                return Some(json!(v.to_string()));
            }
            if script == include_str!("claim/age_fields.js") {
                return Some(json!(json!([{"label": "Month", "x": 1, "y": 1}, {"label": "Day", "x": 2, "y": 1}, {"label": "Year", "x": 3, "y": 1}]).to_string()));
            }
            self.texts.borrow_mut().push(script.chars().rev().take(40).collect::<Vec<_>>().into_iter().rev().collect());
            Some(json!("{\"x\": 5, \"y\": 6}"))
        }
        fn click(&self, _: f64, _: f64) -> bool { self.clicks.set(self.clicks.get() + 1); self.trusted }
        fn wait(&self, t: Duration) { self.time.set(self.time.get() + t); }
        fn clock(&self) -> Duration { self.time.get() }
        fn to_front(&self) { self.fronts.set(self.fronts.get() + 1); }
        fn navigate(&self, url: &str) { self.navs.borrow_mut().push(url.to_owned()); }
    }
    fn run(f: &Fake) -> (&'static str, Vec<String>) {
        let seen = RefCell::new(vec![]);
        let r = drive(f, "x", "", true, &|s| seen.borrow_mut().push(s.to_owned()));
        (r, seen.into_inner())
    }
    fn shows(button: &str) -> Value { json!({"btns": [button]}) }

    #[test]
    fn a_game_is_claimed() {
        let f = Fake::new(vec![json!({}), shows("获取"), shows("获取"), shows("添加到库"), json!({"body": "thanks for your order"})]);
        assert_eq!(run(&f), ("claimed", ["页面加载中", "获取中", "订单确认中", "领取成功"].map(String::from).to_vec()));
        assert_eq!(f.clicks.get(), 2); // the second look at the same button came too soon
        assert!(f.texts.borrow()[0].contains("(\"获取\")"));
        assert_eq!(run(&Fake::new(vec![shows("在库中")])).0, "owned");
        assert_eq!(run(&Fake::new(vec![json!({"body": "Unavailable in your region"})])).0, "skip_region");
        assert_eq!(run(&Fake::new(vec![json!({"body": "unable to download any more free games"})])).0, "rate_limited");
        assert_eq!(run(&Fake::new(vec![json!({"body": "抱歉，您正在执行的操作无法按照请求执行"})])).0, "failed");
    }

    #[test]
    fn owned_count_delta_and_blank_receipt_verify_work() {
        let f = Fake::new(vec![
            json!({"cta": "获取", "btns": ["获取", "在库中"], "ownedCount": 1}),
            json!({"cta": "获取", "btns": ["获取", "在库中"], "ownedCount": 2}),
        ]);
        assert_eq!(run(&f).0, "claimed");

        // Clicks checkout, then 11+ seconds of empty/blank page -> navigates back -> sees owned -> claimed.
        let blank = json!({"url": "https://store.epicgames.com/checkout", "checkout": {"active": false}});
        let mut seq = vec![json!({"url": "https://store.epicgames.com/zh-CN/p/foo", "btns": ["添加到库"], "checkout": {"active": true, "btns": ["添加到库"]}})];
        for _ in 0..8 {
            seq.push(blank.clone());
        }
        seq.push(json!({"url": "https://store.epicgames.com/p/foo", "cta": "In Library"}));
        let f2 = Fake::new(seq);
        let seen = RefCell::new(vec![]);
        let res = drive(&f2, "foo", "https://store.epicgames.com/zh-CN/p/foo", true, &|s| seen.borrow_mut().push(s.to_owned()));
        assert_eq!(res, "claimed");
        assert_eq!(f2.navs.borrow().as_slice(), ["https://store.epicgames.com/zh-CN/p/foo"]);
    }

    #[test]
    fn stale_page_slug_is_ignored_and_times_out() {
        let f = Fake::new(vec![
            json!({"url": "https://store.epicgames.com/p/previous-game", "cta": "In Library"}),
            json!({"url": "https://store.epicgames.com/p/target-game?lang=en-US", "cta": "Get", "btns": ["Get"]}),
            json!({"url": "https://store.epicgames.com/p/target-game?lang=en-US", "body": "thanks for your order"}),
        ]);
        let r = drive(&f, "target", "https://store.epicgames.com/zh-CN/p/target-game", true, &|_| {});
        assert_eq!(r, "claimed");

        let stuck = Fake::new(vec![json!({"url": "https://store.epicgames.com/p/wrong", "cta": "In Library"})]);
        let r2 = drive(&stuck, "target", "https://store.epicgames.com/zh-CN/p/target-game", true, &|_| {});
        assert_eq!(r2, "failed");
        assert!(stuck.clock() < Duration::from_secs(30));
    }

    #[test]
    fn the_user_signs_in_and_solves_captchas() {
        let (login, captcha) = (json!({"url": "https://www.epicgames.com/id/login"}), json!({"hasCaptcha": true, "btns": ["获取"]}));
        let f = Fake::new(vec![login.clone(), login, captcha.clone(), captcha, shows("已拥有")]);
        assert_eq!(run(&f).0, "owned");
        assert_eq!((f.clicks.get(), f.fronts.get()), (0, 2));
        let f = Fake::new(vec![json!({"url": "https://www.epicgames.com/id/login"})]);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 0));
        assert!(f.clock() >= Duration::from_secs(180) && f.clock() < Duration::from_secs(185));
    }

    #[test]
    fn birthday_and_closed_window() {
        let f = Fake::new(vec![json!({"body": "date of birth", "ageCombos": ["Year"]})]);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 12)); // three fields, two clicks each, tried twice
        let f = Fake::new(vec![shows("获取")]);
        f.open.set(false);
        assert_eq!((run(&f).0, f.clicks.get()), ("failed", 0));
    }
}
