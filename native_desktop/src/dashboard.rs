//! Native dashboard: aligns cards, metrics, pricing, charts and read-only layout with `webui/`.
use crate::{
    dash_insight,
    dash_cards,
    dash_prefs::{self, Range},
    theme, DashAgentCard, DashAgentPair, DashCalDay, DashExtra, DashGridItem, DashHiddenCard,
    DashImgSlot, DashLayoutRow, DashModelRow, DashPrefsState, DashPriceRow, DashQuotaSrc,
    DashQuotaWin, DashSourceOption, DashState, DashStreamRow, DashSysRow, DashWeatherDay,
    MainWindow, Tool,
};
use serde_json::{json, Value};
use slint::{ComponentHandle, Global, Model, SharedString, Timer, TimerMode, VecModel};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    io::Read,
    rc::Rc,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_BODY: u64 = 16 * 1024 * 1024;
const DEFAULT_ORDER: &[&str] = dash_cards::DEFAULT_VISIBLE_ORDER;
const TZ_PRESETS: [(&str, &str); 7] = [
    ("local", "本地"),
    ("Asia/Shanghai", "北京"),
    ("Asia/Tokyo", "东京"),
    ("Europe/London", "伦敦"),
    ("America/New_York", "纽约"),
    ("America/Los_Angeles", "洛杉矶"),
    ("UTC", "UTC"),
];

thread_local! {
    static ACTIVE_STORE: RefCell<Option<Rc<RefCell<DashStore>>>> = const { RefCell::new(None) };
}

// ---------- Calendar & Local Time Helpers (std-only) ----------

#[cfg(windows)]
mod win_time {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    pub struct SystemTimeWin {
        pub year: u16,
        pub month: u16,
        pub day_of_week: u16,
        pub day: u16,
        pub hour: u16,
        pub minute: u16,
        pub second: u16,
        pub milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetLocalTime(st: *mut SystemTimeWin);
        pub fn GetSystemTime(st: *mut SystemTimeWin);
    }
}

/// Howard Hinnant's Gregorian calendar conversion: days since 1970-01-01.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Inverse of `days_from_civil`: returns `(year, month 1..=12, day 1..=31)`.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    (year as i32, m as u32, d as u32)
}

/// 0 = Sunday .. 6 = Saturday (1970-01-01 was Thursday = 4).
pub fn weekday_from_days(days: i64) -> usize {
    (days + 4).rem_euclid(7) as usize
}

pub fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub fn local_utc_offset_secs() -> i64 {
    #[cfg(windows)]
    {
        let (mut loc, mut utc) = (
            win_time::SystemTimeWin::default(),
            win_time::SystemTimeWin::default(),
        );
        unsafe {
            win_time::GetLocalTime(&mut loc);
            win_time::GetSystemTime(&mut utc);
        }
        let to_secs = |t: win_time::SystemTimeWin| -> i64 {
            days_from_civil(i32::from(t.year), u32::from(t.month), u32::from(t.day)) * 86_400
                + i64::from(t.hour) * 3600
                + i64::from(t.minute) * 60
                + i64::from(t.second)
        };
        let diff = to_secs(loc) - to_secs(utc);
        // Round to nearest minute so a second tick between the two calls cannot skew the offset.
        ((diff + 30).div_euclid(60)) * 60
    }
    #[cfg(not(windows))]
    {
        0
    }
}

pub fn split_timestamp(unix_secs: i64, offset_secs: i64) -> (i32, u32, u32, u32, u32, u32, usize) {
    let shifted = unix_secs.saturating_add(offset_secs);
    let days = shifted.div_euclid(86_400);
    let sod = shifted.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    let hh = (sod / 3600) as u32;
    let mm = ((sod % 3600) / 60) as u32;
    let ss = (sod % 60) as u32;
    (y, m, d, hh, mm, ss, weekday_from_days(days))
}

pub fn local_midnight_unix(now_secs: i64, offset_secs: i64) -> i64 {
    let (y, m, d, ..) = split_timestamp(now_secs, offset_secs);
    days_from_civil(y, m, d) * 86_400 - offset_secs
}

pub fn local_month_start_unix(now_secs: i64, offset_secs: i64) -> i64 {
    let (y, m, ..) = split_timestamp(now_secs, offset_secs);
    days_from_civil(y, m, 1) * 86_400 - offset_secs
}

pub fn format_date_key(year: i32, month: u32, day: u32) -> String {
    format!("{year:04}-{month:02}-{day:02}")
}

/// Parses ISO-8601 timestamps like `2026-12-20T09:17:05Z` or `2026-12-20T09:17:05+08:00`.
pub fn parse_iso_to_unix(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i32 = s.get(0..4)?.parse().ok()?;
    let m: u32 = s.get(5..7)?.parse().ok()?;
    let d: u32 = s.get(8..10)?.parse().ok()?;
    let hh: i64 = s.get(11..13)?.parse().ok()?;
    let mm: i64 = s.get(14..16)?.parse().ok()?;
    let ss: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let mut base = days_from_civil(y, m, d) * 86_400 + hh * 3600 + mm * 60 + ss;
    let rest = &s[19..];
    let rest = if let Some(after_dot) = rest.strip_prefix('.') {
        after_dot.trim_start_matches(|c: char| c.is_ascii_digit())
    } else {
        rest
    };
    if rest.is_empty() || rest == "Z" || rest == "z" {
        return Some(base);
    }
    let sign = if rest.starts_with('+') {
        1
    } else if rest.starts_with('-') {
        -1
    } else {
        return Some(base);
    };
    let tz = &rest[1..];
    let (oh, om) = if let Some((h, m)) = tz.split_once(':') {
        (h.parse::<i64>().ok()?, m.parse::<i64>().ok()?)
    } else if tz.len() == 4 {
        (tz[..2].parse::<i64>().ok()?, tz[2..].parse::<i64>().ok()?)
    } else if tz.len() == 2 {
        (tz.parse::<i64>().ok()?, 0)
    } else {
        return None;
    };
    base -= sign * (oh * 3600 + om * 60);
    Some(base)
}

pub fn parse_tz_offset(tz: &str, local_offset_secs: i64) -> (i64, String) {
    let trimmed = tz.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("local") {
        return (local_offset_secs, "本地".into());
    }
    match trimmed {
        "Asia/Shanghai" => return (8 * 3600, "北京".into()),
        "Asia/Tokyo" => return (9 * 3600, "东京".into()),
        "Europe/London" => return (0, "伦敦".into()),
        "Europe/Paris" => return (3600, "巴黎".into()),
        "America/New_York" => return (-5 * 3600, "纽约".into()),
        "America/Los_Angeles" => return (-8 * 3600, "洛杉矶".into()),
        "UTC" | "utc" => return (0, "UTC".into()),
        _ => {}
    }
    let body = trimmed
        .strip_prefix("UTC")
        .or_else(|| trimmed.strip_prefix("utc"))
        .unwrap_or(trimmed);
    if let Some(sign) = body
        .starts_with('+')
        .then_some(1i64)
        .or_else(|| body.starts_with('-').then_some(-1i64))
    {
        let rest = &body[1..];
        let (h, m) = if let Some((hs, ms)) = rest.split_once(':') {
            (hs.parse::<i64>().ok(), ms.parse::<i64>().ok())
        } else {
            (rest.parse::<i64>().ok(), Some(0))
        };
        if let (Some(h), Some(m)) = (h, m) {
            if h <= 14 && m < 60 {
                return (sign * (h * 3600 + m * 60), trimmed.to_ascii_uppercase());
            }
        }
    }
    (local_offset_secs, "本地".into())
}

// ---------- Formatting Helpers (aligned with webui/app.js) ----------

pub fn format_int_commas(n: i64) -> String {
    let neg = n < 0;
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + usize::from(neg));
    if neg {
        out.push('-');
    }
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

pub fn format_compact(num: f64) -> String {
    if !num.is_finite() {
        return "0".into();
    }
    let abs = num.abs();
    if abs >= 1e9 {
        format!("{:.2}B", num / 1e9)
    } else if abs >= 1e6 {
        let v = num / 1e6;
        if v.abs() < 10.0 {
            format!("{v:.2}M")
        } else {
            format!("{v:.1}M")
        }
    } else if abs >= 1e3 {
        format!("{:.1}K", num / 1e3)
    } else {
        format_int_commas(num.round() as i64)
    }
}

pub fn format_currency(val: f64) -> String {
    if !val.is_finite() || val == 0.0 {
        return "$0.00".into();
    }
    if val >= 1_000_000.0 {
        format!("${:.2}M", val / 1e6)
    } else if val >= 1000.0 {
        let whole = val.trunc() as i64;
        let cents = ((val - whole as f64).abs() * 100.0).round() as i64;
        if cents >= 100 {
            format!("${}.00", format_int_commas(whole + 1))
        } else {
            format!("${}.{cents:02}", format_int_commas(whole))
        }
    } else if val.abs() < 0.01 {
        format!("${val:.4}")
    } else {
        format!("${val:.2}")
    }
}

pub fn format_money(val: f64) -> String {
    if !val.is_finite() {
        return "$0.00".into();
    }
    if val.abs() >= 1000.0 {
        format!("${:.2}K", val / 1000.0)
    } else {
        format!("${val:.2}")
    }
}

pub fn format_percent(ratio: f64) -> String {
    if !ratio.is_finite() {
        return "0.0%".into();
    }
    format!("{:.1}%", ratio * 100.0)
}

pub fn format_relative(ts: f64, now_secs: f64) -> String {
    if ts <= 0.0 || !ts.is_finite() {
        return "—".into();
    }
    let diff = now_secs - ts;
    if diff < 90.0 {
        "刚刚".into()
    } else if diff < 3600.0 {
        format!("{} 分钟前", (diff / 60.0).floor() as i64)
    } else if diff < 86_400.0 {
        format!("{} 小时前", (diff / 3600.0).floor() as i64)
    } else {
        format!("{} 天前", (diff / 86_400.0).floor() as i64)
    }
}

pub fn format_uptime(sec: u64) -> String {
    if sec < 60 {
        return "—".into();
    }
    let d = sec / 86_400;
    let h = (sec % 86_400) / 3600;
    if d > 0 {
        format!("已运行 {d} 天 {h} 小时")
    } else {
        format!("已运行 {h} 小时")
    }
}

pub fn format_speed(bps: f64) -> String {
    if !bps.is_finite() || bps <= 0.0 {
        return "0 B/s".into();
    }
    if bps >= 1_048_576.0 {
        format!("{:.1} MB/s", bps / 1_048_576.0)
    } else if bps >= 1024.0 {
        format!("{:.0} KB/s", bps / 1024.0)
    } else {
        format!("{:.0} B/s", bps)
    }
}

pub fn nice_max(v: f64) -> f64 {
    if !v.is_finite() || v <= 0.0 {
        return 1.0;
    }
    let exp = 10f64.powf(v.log10().floor());
    for m in [1.0, 1.5, 2.0, 3.0, 5.0, 7.5, 10.0] {
        if v <= m * exp {
            return m * exp;
        }
    }
    10.0 * exp
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn wmo_weather_text(code: Option<i64>) -> &'static str {
    match code {
        Some(0) => "晴",
        Some(1) => "大部晴",
        Some(2) => "多云",
        Some(3) => "阴",
        Some(45) => "雾",
        Some(48) => "雾凇",
        Some(51 | 53) => "毛毛雨",
        Some(55) => "浓毛毛雨",
        Some(56 | 57) => "冻毛毛雨",
        Some(61) => "小雨",
        Some(63) => "中雨",
        Some(65) => "大雨",
        Some(66 | 67) => "冻雨",
        Some(71) => "小雪",
        Some(73) => "中雪",
        Some(75) => "大雪",
        Some(77) => "雪粒",
        Some(80 | 81) => "阵雨",
        Some(82) => "强阵雨",
        Some(85 | 86) => "阵雪",
        Some(95) => "雷暴",
        Some(96 | 99) => "雷暴冰雹",
        _ => "未知",
    }
}

pub(crate) fn json_f64(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().filter(|x| x.is_finite()).unwrap_or(0.0),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|x| x.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

pub(crate) fn json_u64(v: &Value) -> u64 {
    json_f64(v).max(0.0).round() as u64
}

// ---------- Built-in Official Model Pricing (aligned with webui/app.js OFFICIAL_MODEL_PRICING) ----------

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub cache_hit: f64,
}

impl ModelPrice {
    const fn new(input: f64, output: f64, cache_hit: f64) -> Self {
        Self {
            input,
            output,
            cache_hit,
        }
    }
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn has_word(hay: &str, needle: &str) -> bool {
    let hb = hay.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || nb.len() > hb.len() {
        return false;
    }
    let mut i = 0;
    while i + nb.len() <= hb.len() {
        if &hb[i..i + nb.len()] == nb {
            let left_ok = i == 0 || !is_word_char(hb[i - 1]);
            let right_ok = i + nb.len() == hb.len() || !is_word_char(hb[i + nb.len()]);
            if left_ok && right_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// Checks whether `hay` contains `a` followed later by `b`.
fn contains_in_order(hay: &str, a: &str, b: &str) -> bool {
    hay.find(a).is_some_and(|i| hay[i + a.len()..].contains(b))
}

/// Normalizes separators (`-`, `_`, `.`, whitespace) to single spaces while preserving alphanumeric tokens.
fn norm_tokens(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Collapses all non-alphanumeric characters to empty for tight token matching (e.g. `gpt-6.1-sol` -> `gpt61sol`).
fn compact_alnum(s: &str) -> String {
    s.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// Checks if `needle` occurs in `hay` and the character immediately after is NOT a digit or `.`.
fn has_not_followed_by_ver(hay: &str, needle: &str) -> bool {
    let bytes = hay.as_bytes();
    let mut pos = 0;
    while let Some(rel) = hay[pos..].find(needle) {
        let end = pos + rel + needle.len();
        let next = bytes.get(end).copied();
        if !matches!(next, Some(b'0'..=b'9' | b'.')) {
            return true;
        }
        pos += rel + 1;
    }
    false
}

/// Matches built-in `OFFICIAL_MODEL_PRICING` from `webui/app.js` in identical priority order.
/// Returns `None` when the model is not covered by the built-in table so callers can report unpriced models.
pub fn lookup_official_price(model_name: &str) -> Option<ModelPrice> {
    let raw = model_name.trim();
    if raw.is_empty() {
        return None;
    }
    let low = raw.to_ascii_lowercase();
    let tok = norm_tokens(&low);
    let cmp = compact_alnum(&low);

    // Anthropic Claude 5
    if cmp.contains("fable52") {
        return Some(ModelPrice::new(8.0, 40.0, 0.8));
    }
    if cmp.contains("opus56") || cmp.contains("opus55") {
        return Some(ModelPrice::new(4.0, 20.0, 0.4));
    }
    if cmp.contains("sonnet56") || cmp.contains("sonnet55") {
        return Some(ModelPrice::new(2.0, 10.0, 0.2));
    }
    if cmp.contains("haiku55") {
        return Some(ModelPrice::new(0.1, 0.5, 0.01));
    }

    // Anthropic Claude 3 / 3.5 / 3.7
    if cmp.contains("claude37sonnet") {
        return Some(ModelPrice::new(3.0, 15.0, 0.3));
    }
    if cmp.contains("claude35sonnet")
        || cmp.contains("claudesonnet")
        || has_not_followed_by_ver(&tok, "sonnet 3 5")
        || has_not_followed_by_ver(&low, "sonnet-3.5")
        || has_not_followed_by_ver(&low, "sonnet 3.5")
        || has_not_followed_by_ver(&low, "sonnet-3")
        || has_not_followed_by_ver(&low, "sonnet 3")
    {
        return Some(ModelPrice::new(3.0, 15.0, 0.3));
    }
    if (cmp.contains("claude3opus") || cmp.contains("claudeopus"))
        && has_not_followed_by_ver(&low, "opus")
    {
        return Some(ModelPrice::new(15.0, 75.0, 1.5));
    }
    if cmp.contains("claude35haiku")
        || cmp.contains("claudehaiku")
        || has_not_followed_by_ver(&tok, "haiku 3 5")
        || has_not_followed_by_ver(&low, "haiku-3.5")
        || has_not_followed_by_ver(&low, "haiku 3.5")
        || has_not_followed_by_ver(&low, "haiku-3")
        || has_not_followed_by_ver(&low, "haiku 3")
    {
        return Some(ModelPrice::new(0.8, 4.0, 0.08));
    }

    // Google Gemini 4 / 3.8
    if cmp.contains("gemini4neon")
        || ["m532", "m533", "m534", "m535", "m537"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some(ModelPrice::new(2.0, 10.0, 0.5));
    }
    if cmp.contains("gemini4argon")
        || ["m668", "m417", "m418", "m419", "m421"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some(ModelPrice::new(2.0, 10.0, 0.5));
    }
    if cmp.contains("gemini4carbon") || low.contains("m670") {
        return Some(ModelPrice::new(2.0, 10.0, 0.5));
    }
    if cmp.contains("gemini4helium") || cmp.contains("geminihelium") {
        return Some(ModelPrice::new(2.0, 10.0, 0.5));
    }
    if cmp.contains("gemini4hydrogen")
        || ["m525", "m526", "m527", "m528", "m529", "m530", "m531"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some(ModelPrice::new(1.5, 7.5, 0.375));
    }
    if contains_in_order(&low, "orchestrator", "executor") || low.contains("m669") {
        return Some(ModelPrice::new(1.5, 7.5, 0.375));
    }
    if cmp.contains("gemini38flash")
        || ["m318", "m319", "m320", "m322"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some(ModelPrice::new(0.75, 3.75, 0.1875));
    }
    if cmp.contains("gemini37flash")
        || ["m298", "m299", "m300", "m301"]
            .iter()
            .any(|k| low.contains(k))
    {
        return Some(ModelPrice::new(0.50, 2.50, 0.125));
    }
    if cmp.contains("gemini35flashlite") {
        return Some(ModelPrice::new(0.30, 2.50, 0.075));
    }
    if contains_in_order(&low, "gemini", "flash") || contains_in_order(&low, "gemini", "tiered") {
        return Some(ModelPrice::new(0.10, 0.40, 0.025));
    }
    if contains_in_order(&low, "gemini", "pro") || contains_in_order(&low, "gemini", "argon") {
        return Some(ModelPrice::new(1.25, 5.00, 0.3125));
    }

    // OpenAI GPT-6 / GPT-5
    if cmp.contains("gpt6astra") {
        return Some(ModelPrice::new(10.0, 50.0, 5.0));
    }
    if cmp.contains("gpt61sol") || has_word(&low, "sol") {
        return Some(ModelPrice::new(2.0, 10.0, 1.0));
    }
    if ((cmp.contains("gpt5") || cmp.contains("gpt6")) && cmp.contains("terra"))
        || contains_in_order(&low, "codex", "terra")
    {
        return Some(ModelPrice::new(1.0, 5.0, 0.5));
    }
    if (cmp.contains("gpt5") || cmp.contains("gpt6")) && cmp.contains("luna") {
        return Some(ModelPrice::new(0.1, 0.5, 0.05));
    }
    if cmp.contains("gpt55instant") {
        return Some(ModelPrice::new(5.0, 30.0, 2.5));
    }
    if cmp.contains("gpt53codex") {
        return Some(ModelPrice::new(1.75, 14.0, 0.875));
    }

    // OpenAI GPT-4 / o-series
    if cmp.contains("gpt4omini") {
        return Some(ModelPrice::new(0.15, 0.60, 0.075));
    }
    if cmp.contains("gpt4o") && tok.contains("4o") {
        return Some(ModelPrice::new(2.50, 10.0, 1.25));
    }
    if cmp.contains("o1mini") {
        return Some(ModelPrice::new(1.10, 4.40, 0.55));
    }
    if cmp.contains("o3mini") {
        return Some(ModelPrice::new(1.10, 4.40, 0.55));
    }
    if has_word(&low, "o3") {
        return Some(ModelPrice::new(2.0, 8.0, 1.0));
    }
    if has_word(&low, "o1") {
        return Some(ModelPrice::new(15.0, 60.0, 7.50));
    }

    // DeepSeek
    if low.contains("deepseek") && cmp.contains("v4pro") {
        return Some(ModelPrice::new(1.32, 3.96, 0.132));
    }
    if low.contains("deepseek") && cmp.contains("v41flash") {
        return Some(ModelPrice::new(0.30, 1.20, 0.03));
    }
    if low.contains("deepseek") && cmp.contains("v4flashvision") {
        return Some(ModelPrice::new(0.44, 1.32, 0.044));
    }
    if contains_in_order(&low, "deepseek", "reasoner") || cmp.contains("deepseekr1") {
        return Some(ModelPrice::new(0.55, 2.19, 0.14));
    }
    if contains_in_order(&low, "deepseek", "chat")
        || contains_in_order(&low, "deepseek", "v3")
        || contains_in_order(&low, "deepseek", "flash")
    {
        return Some(ModelPrice::new(0.14, 0.28, 0.014));
    }

    // Zhipu GLM
    if cmp.contains("glm53flash") {
        return Some(ModelPrice::new(0.15, 0.50, 0.075));
    }
    if cmp.contains("glm53") {
        return Some(ModelPrice::new(1.40, 4.40, 0.70));
    }
    if contains_in_order(&low, "glm", "flash") {
        return Some(ModelPrice::new(0.06, 0.06, 0.03));
    }
    if low.contains("glm") {
        return Some(ModelPrice::new(1.00, 1.00, 0.50));
    }

    // Qwen / Qoder
    if cmp.contains("qwen38max") || low.contains("qmodel_38max") {
        return Some(ModelPrice::new(2.0, 6.0, 0.50));
    }
    if cmp.contains("qwen38flash") || low.contains("qfmodel") {
        return Some(ModelPrice::new(0.15, 0.47, 0.03));
    }
    if cmp.contains("qwen3827b") {
        return Some(ModelPrice::new(0.50, 3.00, 0.10));
    }
    if cmp.contains("qwen37plus") {
        return Some(ModelPrice::new(0.40, 1.60, 0.10));
    }
    if contains_in_order(&low, "qwen", "turbo") {
        return Some(ModelPrice::new(0.05, 0.20, 0.01));
    }
    if contains_in_order(&low, "qwen", "plus") {
        return Some(ModelPrice::new(0.40, 1.20, 0.10));
    }
    if contains_in_order(&low, "qwen", "max") {
        return Some(ModelPrice::new(1.60, 6.40, 0.40));
    }

    // MiMo / MiniMax
    if cmp.contains("mimov26pro") || cmp.contains("mimo26pro") {
        return Some(ModelPrice::new(0.435, 0.87, 0.0435));
    }
    if cmp.contains("mimov26flash") || cmp.contains("mimo26flash") {
        return Some(ModelPrice::new(0.14, 0.28, 0.014));
    }
    if cmp.contains("minimaxm31flash") || cmp.contains("minimax31flash") {
        return Some(ModelPrice::new(0.15, 0.60, 0.03));
    }
    if (cmp.contains("minimaxm3") || cmp.contains("minimax3"))
        && (has_word(&low, "m3") || has_word(&low, "3") || cmp.ends_with("m3"))
    {
        return Some(ModelPrice::new(0.30, 1.20, 0.06));
    }
    if low.contains("mimo") || low.contains("minimax") {
        return Some(ModelPrice::new(0.15, 0.60, 0.03));
    }

    // StepFun
    if cmp.contains("step5") {
        return Some(ModelPrice::new(1.0, 2.7, 0.20));
    }
    if cmp.contains("step37flash") {
        return Some(ModelPrice::new(0.10, 0.40, 0.02));
    }
    if low.contains("step") {
        return Some(ModelPrice::new(0.10, 0.40, 0.02));
    }

    // Kimi / Moonshot
    if cmp.contains("kimik31") || cmp.contains("kimi31") {
        return Some(ModelPrice::new(2.0, 10.0, 0.50));
    }
    if cmp.contains("kimik27") || cmp.contains("kimi27") {
        return Some(ModelPrice::new(0.95, 4.0, 0.20));
    }

    // Grok
    if cmp.contains("grok47") {
        return Some(ModelPrice::new(2.0, 6.0, 0.50));
    }

    None
}

pub fn calc_model_cost(input: f64, output: f64, cache_read: f64, price: ModelPrice) -> f64 {
    let cost = (input.max(0.0) * price.input
        + output.max(0.0) * price.output
        + cache_read.max(0.0) * price.cache_hit)
        / 1_000_000.0;
    if cost.is_finite() {
        cost.max(0.0)
    } else {
        0.0
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct CostEstimate {
    pub total_usd: f64,
    pub priced_models: usize,
    pub unpriced_models: Vec<String>,
    pub total_tokens: u64,
}

pub fn estimate_sources_cost(payload: &Value) -> Option<CostEstimate> {
    let (total_usd, priced_models, _custom, unpriced_models, total_tokens) =
        dash_prefs::estimate_cost_with_prices(payload, None, &BTreeMap::new())?;
    Some(CostEstimate {
        total_usd,
        priced_models,
        unpriced_models,
        total_tokens,
    })
}

// ---------- Layout Parsing (read-only dashboardLayout + dashboardCards) ----------

fn is_wide_card(id: &str) -> bool {
    dash_cards::is_wide_card(id)
}

pub fn known_card(id: &str) -> Option<&'static str> {
    dash_cards::known_card(id)
}

pub fn resolve_card_order(layout: Option<&Value>) -> Vec<&'static str> {
    dash_cards::resolve_card_order(layout)
}

pub fn pack_layout_rows(cards: &[&'static str]) -> Vec<DashLayoutRow> {
    let mut rows = Vec::new();
    let mut pending: Option<(usize, &'static str)> = None;
    for (idx, &card) in cards.iter().enumerate() {
        if is_wide_card(card) {
            if let Some((first_idx, first)) = pending.take() {
                rows.push(DashLayoutRow {
                    first: first.into(),
                    second: SharedString::default(),
                    first_idx: first_idx as i32,
                    second_idx: -1,
                    first_title: dash_cards::card_title(first).into(),
                    second_title: SharedString::default(),
                });
            }
            rows.push(DashLayoutRow {
                first: card.into(),
                second: SharedString::default(),
                first_idx: idx as i32,
                second_idx: -1,
                first_title: dash_cards::card_title(card).into(),
                second_title: SharedString::default(),
            });
        } else if let Some((first_idx, first)) = pending.take() {
            rows.push(DashLayoutRow {
                first: first.into(),
                second: card.into(),
                first_idx: first_idx as i32,
                second_idx: idx as i32,
                first_title: dash_cards::card_title(first).into(),
                second_title: dash_cards::card_title(card).into(),
            });
        } else {
            pending = Some((idx, card));
        }
    }
    if let Some((first_idx, first)) = pending {
        rows.push(DashLayoutRow {
            first: first.into(),
            second: SharedString::default(),
            first_idx: first_idx as i32,
            second_idx: -1,
            first_title: dash_cards::card_title(first).into(),
            second_title: SharedString::default(),
        });
    }
    rows
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AppearanceDashConfig {
    pub order: Vec<&'static str>,
    pub hidden: Vec<&'static str>,
    pub sizes: BTreeMap<String, (u8, u8)>,
    pub layout_sig: dash_cards::LayoutSignature,
    pub agents_order: Vec<String>,
    pub agents_hidden: HashSet<String>,
    pub weather_city: String,
    pub clock_timezone: String,
    pub img_cards: [dash_cards::ImgCardConfig; 4],
}

pub fn parse_appearance_dashboard(v: &Value) -> AppearanceDashConfig {
    let cfg = &v["config"];
    let layout = cfg.get("dashboardLayout");
    let (order, hidden) = dash_cards::resolve_card_layout(layout);
    let sizes = dash_cards::resolve_card_sizes(layout);
    let layout_sig = dash_cards::layout_signature(cfg);
    let agents_order = layout
        .and_then(|l| l["agentsOrder"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let agents_hidden = layout
        .and_then(|l| l["agentsHidden"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let cards = &cfg["dashboardCards"];
    let weather_city = cards["weather"]["city"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 40)
        .unwrap_or("")
        .to_owned();
    let clock_timezone = cards["clock"]["timezone"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 60)
        .unwrap_or("local")
        .to_owned();
    let img_cards = dash_cards::parse_img_cards(v);
    AppearanceDashConfig {
        order,
        hidden,
        sizes,
        layout_sig,
        agents_order,
        agents_hidden,
        weather_city,
        clock_timezone,
        img_cards,
    }
}

// ---------- Chart Downsampling & SVG Path Generators ----------

/// Reduces a series to at most `max_points` while keeping endpoints and local peaks.
pub fn downsample_series(values: &[f64], max_points: usize) -> Vec<f64> {
    if values.is_empty() || max_points == 0 {
        return Vec::new();
    }
    if values.len() <= max_points || max_points < 3 {
        return values.iter().take(max_points).copied().collect();
    }
    let n = values.len();
    let mut out = Vec::with_capacity(max_points);
    out.push(values[0]);
    let interior = max_points - 2;
    for i in 0..interior {
        let start = 1 + (i * (n - 2)) / interior;
        let end = (1 + ((i + 1) * (n - 2)) / interior).max(start + 1).min(n - 1);
        let peak = values[start..end]
            .iter()
            .copied()
            .fold(0.0_f64, f64::max);
        out.push(peak);
    }
    out.push(values[n - 1]);
    out
}

fn push_cmd(buf: &mut String, prefix: char, x: f64, y: f64) {
    use std::fmt::Write;
    if !buf.is_empty() {
        buf.push(' ');
    }
    let _ = write!(buf, "{prefix} {x:.1} {y:.1}");
}

/// Scales the x coordinates of `M`, `L`, `C`, `Q` commands built for a 640-unit plot.
#[cfg(test)]
fn stretch_x(path: &str, width: f32) -> String {
    stretch_xy(path, width, 1.0, 1.0)
}

/// Scales X (from 640) and optionally Y (from `base_h`) coordinates across `M`/`L`/`C` commands.
fn stretch_xy(path: &str, width: f32, height: f32, base_h: f64) -> String {
    let kx = f64::from(width) / 640.0;
    let ky = f64::from(height) / base_h.max(1.0);
    let scale_y = (ky - 1.0).abs() > 1e-6;
    let mut out = String::with_capacity(path.len() + 16);
    let mut in_pairs = false;
    let mut x_next = false;
    for token in path.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        match token.parse::<f64>() {
            Ok(val) if in_pairs && x_next => {
                use std::fmt::Write;
                let _ = write!(out, "{:.1}", val * kx);
                x_next = false;
            }
            Ok(val) if in_pairs && !x_next => {
                if scale_y {
                    use std::fmt::Write;
                    let _ = write!(out, "{:.1}", val * ky);
                } else {
                    out.push_str(token);
                }
                x_next = true;
            }
            Ok(_) => out.push_str(token),
            Err(_) => {
                out.push_str(token);
                in_pairs = matches!(token, "M" | "L" | "C" | "Q" | "S" | "T");
                x_next = in_pairs;
            }
        }
    }
    out
}

fn monotone_cubic_slopes(xs: &[f64], ys: &[f64]) -> Vec<f64> {
    let n = xs.len();
    if n < 2 || ys.len() != n {
        return vec![0.0; n];
    }
    let segs = n - 1;
    let mut d = vec![0.0_f64; segs];
    for i in 0..segs {
        let dx = xs[i + 1] - xs[i];
        d[i] = if dx.abs() > 1e-6 { (ys[i + 1] - ys[i]) / dx } else { 0.0 };
    }
    let mut m = vec![0.0_f64; n];
    m[0] = d[0];
    m[segs] = d[segs - 1];
    for i in 1..segs {
        if d[i - 1] * d[i] > 0.0 {
            m[i] = 0.5 * (d[i - 1] + d[i]);
        }
    }
    for i in 0..segs {
        if d[i].abs() < 1e-9 {
            m[i] = 0.0;
            m[i + 1] = 0.0;
        } else {
            let alpha = m[i] / d[i];
            let beta = m[i + 1] / d[i];
            let sq = alpha * alpha + beta * beta;
            if sq > 9.0 {
                let tau = 3.0 / sq.sqrt();
                m[i] = tau * alpha * d[i];
                m[i + 1] = tau * beta * d[i];
            }
        }
    }
    m
}

pub fn build_rate_vt_paths(
    values: &[f64],
    max_points: usize,
    w: f64,
    h: f64,
    max_val: f64,
) -> (String, String, String) {
    let pad_t = 10.0;
    let pad_b = 8.0;
    let inner_h = (h - pad_t - pad_b).max(1.0);
    let base_y = pad_t + inner_h;

    let mut grid = String::new();
    for g in [0.0, 0.5, 1.0] {
        let y = pad_t + g * inner_h;
        push_cmd(&mut grid, 'M', 0.0, y);
        push_cmd(&mut grid, 'L', w, y);
    }

    let sampled = downsample_series(values, max_points);
    let n = sampled.len();
    if n < 2 || max_val <= 0.0 {
        return (grid, String::new(), String::new());
    }
    let y_of = |v: f64| pad_t + inner_h - (v.clamp(0.0, max_val) / max_val) * inner_h;
    let xs: Vec<f64> = (0..n).map(|i| dash_cards::vt_x(i, n, w)).collect();
    let ys: Vec<f64> = sampled.iter().map(|&v| y_of(v)).collect();

    // Fritsch-Carlson monotone cubic Hermite spline avoids sharp zig-zags and overshoot.
    let segs = n - 1;
    let m = monotone_cubic_slopes(&xs, &ys);

    let mut line = String::with_capacity(n * 42);
    let mut area = String::with_capacity(n * 42 + 40);
    push_cmd(&mut line, 'M', xs[0], ys[0]);
    push_cmd(&mut area, 'M', xs[0], ys[0]);
    for i in 0..segs {
        let dx = xs[i + 1] - xs[i];
        let cx1 = xs[i] + dx / 3.0;
        let cy1 = (ys[i] + m[i] * dx / 3.0).clamp(pad_t, base_y);
        let cx2 = xs[i + 1] - dx / 3.0;
        let cy2 = (ys[i + 1] - m[i + 1] * dx / 3.0).clamp(pad_t, base_y);
        use std::fmt::Write;
        let seg = format!(
            " C {cx1:.1} {cy1:.1} {cx2:.1} {cy2:.1} {:.1} {:.1}",
            xs[i + 1],
            ys[i + 1]
        );
        let _ = write!(line, "{seg}");
        let _ = write!(area, "{seg}");
    }
    push_cmd(&mut area, 'L', w, base_y);
    push_cmd(&mut area, 'L', 0.0, base_y);
    area.push_str(" Z");
    (grid, area, line)
}

pub fn build_stacked_area_paths(
    layers: &[Vec<f64>; 4],
    w: f64,
    h: f64,
    max_val: f64,
) -> (String, [String; 4]) {
    let pad_t = 10.0;
    let pad_b = 8.0;
    let inner_h = (h - pad_t - pad_b).max(1.0);
    let mut grid = String::new();
    for g in [0.0, 0.5, 1.0] {
        let y = pad_t + g * inner_h;
        push_cmd(&mut grid, 'M', 0.0, y);
        push_cmd(&mut grid, 'L', w, y);
    }
    let mut out = [String::new(), String::new(), String::new(), String::new()];
    let n = layers[0].len();
    if n < 2 || max_val <= 0.0 {
        return (grid, out);
    }
    let base_y = pad_t + inner_h;
    let xs: Vec<f64> = (0..n).map(|i| dash_cards::area_x(i, n, w)).collect();
    let y_of = |v: f64| pad_t + inner_h - (v.clamp(0.0, max_val) / max_val) * inner_h;

    let mut prev = vec![0.0; n];
    let mut prev_ys = vec![base_y; n];
    let mut prev_m = vec![0.0; n];
    for (li, series) in layers.iter().enumerate() {
        if series.len() != n || series.iter().all(|&v| v <= 0.0) {
            continue;
        }
        let cum: Vec<f64> = prev.iter().zip(series).map(|(a, b)| a + b.max(0.0)).collect();
        let cum_ys: Vec<f64> = cum.iter().map(|&v| y_of(v)).collect();
        let cum_m = monotone_cubic_slopes(&xs, &cum_ys);

        let mut path = String::with_capacity(n * 84);
        push_cmd(&mut path, 'M', xs[0], cum_ys[0]);
        for i in 0..(n - 1) {
            let dx = xs[i + 1] - xs[i];
            let cx1 = xs[i] + dx / 3.0;
            let cy1 = (cum_ys[i] + cum_m[i] * dx / 3.0).clamp(pad_t, base_y);
            let cx2 = xs[i + 1] - dx / 3.0;
            let cy2 = (cum_ys[i + 1] - cum_m[i + 1] * dx / 3.0).clamp(pad_t, base_y);
            use std::fmt::Write;
            let _ = write!(
                path,
                " C {cx1:.1} {cy1:.1} {cx2:.1} {cy2:.1} {:.1} {:.1}",
                xs[i + 1],
                cum_ys[i + 1]
            );
        }
        push_cmd(&mut path, 'L', xs[n - 1], prev_ys[n - 1]);
        for i in (0..(n - 1)).rev() {
            let dx = xs[i + 1] - xs[i];
            let cx2 = xs[i + 1] - dx / 3.0;
            let cy2 = (prev_ys[i + 1] - prev_m[i + 1] * dx / 3.0).clamp(pad_t, base_y);
            let cx1 = xs[i] + dx / 3.0;
            let cy1 = (prev_ys[i] + prev_m[i] * dx / 3.0).clamp(pad_t, base_y);
            use std::fmt::Write;
            let _ = write!(
                path,
                " C {cx2:.1} {cy2:.1} {cx1:.1} {cy1:.1} {:.1} {:.1}",
                xs[i],
                prev_ys[i]
            );
        }
        path.push_str(" Z");
        out[li] = path;
        prev = cum;
        prev_ys = cum_ys;
        prev_m = cum_m;
    }
    (grid, out)
}

// Resting Claude starburst geometry (`zpClaudeShape` in `webui/app.js`), drawn 1:1 in the same 120x120 viewbox.
pub const CLAUDE_STATIC_SPOKES: [(f64, f64); 12] = [
    (10.5, 39.4),
    (42.5, 40.8),
    (81.0, 40.1),
    (102.5, 40.8),
    (130.0, 40.9),
    (148.0, 39.3),
    (182.5, 40.0),
    (212.0, 39.6),
    (235.5, 37.7),
    (271.0, 40.1),
    (305.5, 40.7),
    (334.5, 44.0),
];

// Official 8-keyframe Claude morph table (`ZP_MORPH_F` in `webui/app.js`).
const CLAUDE_MORPH_FRAMES: [[(f64, f64); 12]; 8] = [
    [(20.0, 22.5), (42.0, 21.5), (58.0, 21.0), (89.0, 30.6), (115.0, 28.3), (139.0, 27.3), (174.0, 26.3), (213.0, 27.2), (246.0, 29.4), (286.0, 26.8), (320.0, 27.0), (359.0, 24.1)],
    [(18.0, 27.2), (45.0, 25.6), (64.0, 24.0), (89.0, 21.6), (116.0, 19.5), (138.0, 28.3), (175.0, 29.1), (210.0, 28.3), (241.0, 29.3), (283.0, 25.7), (316.0, 27.3), (359.0, 27.5)],
    [(18.0, 28.1), (49.0, 27.0), (65.0, 27.4), (97.0, 25.4), (122.0, 22.6), (144.0, 21.6), (171.0, 19.8), (206.0, 31.8), (237.0, 30.4), (276.0, 24.8), (312.0, 27.6), (356.0, 25.8)],
    [(14.0, 26.2), (46.0, 27.1), (67.0, 26.2), (101.0, 27.3), (127.0, 26.1), (148.0, 23.9), (178.0, 21.8), (207.0, 19.8), (237.0, 32.1), (271.0, 27.8), (305.0, 27.5), (348.0, 26.1)],
    [(13.0, 25.9), (46.0, 26.5), (66.0, 26.0), (103.0, 27.8), (133.0, 27.8), (155.0, 27.2), (185.0, 25.9), (212.0, 23.5), (236.0, 22.0), (273.0, 28.0), (302.0, 28.2), (346.0, 26.3)],
    [(5.0, 27.0), (35.0, 24.3), (57.0, 24.7), (97.0, 25.6), (130.0, 27.2), (155.0, 26.8), (188.0, 26.8), (216.0, 26.0), (241.0, 24.1), (274.0, 21.5), (305.0, 20.7), (342.0, 29.3)],
    [(6.0, 27.8), (36.0, 28.0), (55.0, 26.7), (94.0, 26.3), (126.0, 25.8), (154.0, 25.7), (189.0, 27.2), (220.0, 29.6), (245.0, 28.3), (280.0, 23.5), (306.0, 21.2), (342.0, 18.3)],
    [(15.0, 19.7), (36.0, 22.0), (57.0, 29.0), (90.0, 27.5), (120.0, 28.0), (143.0, 25.2), (182.0, 26.3), (221.0, 28.1), (248.0, 28.5), (287.0, 26.9), (321.0, 24.6), (355.0, 21.5)],
];

fn spoke_lerp(a_deg: f64, a_len: f64, b_deg: f64, b_len: f64, f: f64) -> (f64, f64) {
    let mut d = b_deg;
    if d - a_deg > 180.0 {
        d -= 360.0;
    }
    if a_deg - d > 180.0 {
        d += 360.0;
    }
    (a_deg + (d - a_deg) * f, a_len + (b_len - a_len) * f)
}

pub fn claude_morph_shape(frame: f64) -> [(f64, f64); 12] {
    let n = CLAUDE_MORPH_FRAMES.len();
    let p = ((frame % n as f64) + n as f64) % n as f64;
    let i = (p.floor() as usize).min(n - 1);
    let f = p - i as f64;
    let a = &CLAUDE_MORPH_FRAMES[i];
    let b = &CLAUDE_MORPH_FRAMES[(i + 1) % n];
    let scale = 1.37; // `ZP_MORPH_SC`
    std::array::from_fn(|k| {
        let la = (a[k].1 - 2.3) * scale;
        let lb = (b[k].1 - 2.3) * scale;
        spoke_lerp(a[k].0, la, b[k].0, lb, f)
    })
}

pub fn build_claude_star_path(spokes: &[(f64, f64); 12]) -> String {
    let c = 60.0_f64;
    let mut star = String::with_capacity(280);
    for &(deg, len) in spokes {
        let rad = deg.to_radians();
        push_cmd(&mut star, 'M', c, c);
        push_cmd(&mut star, 'L', c + rad.cos() * len, c + rad.sin() * len);
    }
    star
}

pub fn build_burst_paths(minutes_output: &[f64]) -> (String, String, String) {
    let c = 60.0_f64;
    let n = minutes_output.len();
    let max = minutes_output.iter().copied().fold(1.0_f64, f64::max);
    let (mut old, mut recent) = (String::new(), String::new());
    // Dotted ring at r=54.5 (`stroke-dasharray="1 5"`); Slint paths have no dash pattern.
    for i in 0..57 {
        let a = i as f64 / 57.0 * std::f64::consts::TAU;
        let b = a + 1.0 / 54.5;
        push_cmd(&mut old, 'M', c + a.cos() * 54.5, c + a.sin() * 54.5);
        push_cmd(&mut old, 'L', c + b.cos() * 54.5, c + b.sin() * 54.5);
    }
    if n > 0 {
        let recent_from = n.saturating_sub(10);
        for (i, &out_tok) in minutes_output.iter().enumerate() {
            let deg = (i as f64 / n as f64) * 360.0 - 90.0;
            let rad = deg.to_radians();
            let len = if out_tok > 0.0 {
                2.5 + (out_tok / max) * 6.5
            } else {
                1.2
            };
            let (r0, r1) = (50.0, 50.0 + len);
            let target = if i >= recent_from { &mut recent } else { &mut old };
            push_cmd(target, 'M', c + rad.cos() * r0, c + rad.sin() * r0);
            push_cmd(target, 'L', c + rad.cos() * r1, c + rad.sin() * r1);
        }
    }
    let star = build_claude_star_path(&CLAUDE_STATIC_SPOKES);
    (old, recent, star)
}

/// Generates a closed annular sector polygon using M/L/Z so software rendering never depends on SVG arc flags.
pub fn build_donut_arc_path(
    cx: f64,
    cy: f64,
    r_outer: f64,
    r_inner: f64,
    start_frac: f64,
    end_frac: f64,
) -> String {
    let span = (end_frac - start_frac).clamp(0.0, 1.0);
    if span <= 0.0005 {
        return String::new();
    }
    let steps = ((span * 64.0).ceil() as usize).clamp(4, 64);
    let a0 = -std::f64::consts::FRAC_PI_2 + start_frac * std::f64::consts::TAU;
    let sweep = span * std::f64::consts::TAU;
    let mut path = String::with_capacity((steps + 1) * 28);
    for i in 0..=steps {
        let a = a0 + sweep * (i as f64 / steps as f64);
        push_cmd(
            &mut path,
            if i == 0 { 'M' } else { 'L' },
            cx + a.cos() * r_outer,
            cy + a.sin() * r_outer,
        );
    }
    for i in (0..=steps).rev() {
        let a = a0 + sweep * (i as f64 / steps as f64);
        push_cmd(&mut path, 'L', cx + a.cos() * r_inner, cy + a.sin() * r_inner);
    }
    path.push_str(" Z");
    path
}

/// Groups heatmap `(col, row, level)` cells into 5 SVG Path strings fitted inside a 640x96 viewbox.
pub fn build_heatmap_paths(cells: &[(usize, usize, u8)], cols: usize) -> [String; 5] {
    let mut out = [
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ];
    if cols == 0 || cells.is_empty() {
        return out;
    }
    let (pitch_x, pitch_y) = dash_cards::heatmap_pitch(cols, 640.0, 96.0);
    let gap_x = (pitch_x * 0.18).clamp(1.0, 3.0);
    let gap_y = (pitch_y * 0.18).clamp(1.0, 3.0);
    let cw = (pitch_x - gap_x).max(1.5);
    let ch = (pitch_y - gap_y).max(1.5);
    for &(col, row, lv) in cells {
        if col >= cols || row >= 7 {
            continue;
        }
        let idx = usize::from(lv.min(4));
        let x0 = col as f64 * pitch_x;
        let y0 = row as f64 * pitch_y;
        let x1 = x0 + cw;
        let y1 = y0 + ch;
        let buf = &mut out[idx];
        push_cmd(buf, 'M', x0, y0);
        push_cmd(buf, 'L', x1, y0);
        push_cmd(buf, 'L', x1, y1);
        push_cmd(buf, 'L', x0, y1);
        buf.push_str(" Z");
    }
    out
}

// ---------- Card View Models & Pure Parsers ----------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeroView {
    pub available: bool,
    pub active: bool,
    pub rate: String,
    pub unit: String,
    pub hour_tokens: String,
    pub hour_reqs: String,
    pub note: String,
    pub burst_old: String,
    pub burst_recent: String,
    pub star_path: String,
}

pub fn parse_hero(pulse: Option<&Value>, per_min: bool, error: Option<&str>) -> HeroView {
    let (_, _, star) = build_burst_paths(&[]);
    let Some(p) = pulse.filter(|v| v.is_object() && v["available"].as_bool() != Some(false)) else {
        let note = error
            .map(str::to_owned)
            .or_else(|| pulse.and_then(|v| v["reason"].as_str()).map(|r| format!("实时数据不可用：{r}")))
            .unwrap_or_else(|| "实时数据暂不可用（/api/stats/pulse）".into());
        return HeroView {
            available: false,
            active: false,
            rate: "暂无数据".into(),
            unit: if per_min { "tok / min" } else { "tok / s" }.into(),
            hour_tokens: "—".into(),
            hour_reqs: "—".into(),
            note,
            burst_old: String::new(),
            burst_recent: String::new(),
            star_path: star,
        };
    };
    let rate10 = &p["rate10"];
    let rate60 = &p["rate60"];
    let out10 = json_f64(&rate10["output_tokens"]);
    let rate_str = if per_min {
        let r = if !rate10["output_per_minute"].is_null() {
            json_f64(&rate10["output_per_minute"])
        } else {
            (out10 / 10.0).round()
        };
        format_compact(r)
    } else {
        let r = if !rate10["output_per_second"].is_null() {
            json_f64(&rate10["output_per_second"])
        } else {
            out10 / 600.0
        };
        if r >= 100.0 {
            format_compact(r.round())
        } else if r > 0.0 {
            format!("{r:.1}")
        } else {
            "0".into()
        }
    };
    let minutes_out: Vec<f64> = p["minutes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| json_f64(&m["output_tokens"]))
        .collect();
    let active = minutes_out.iter().rev().take(2).any(|&v| v > 0.0);
    let (burst_old, burst_recent, star_path) = build_burst_paths(&minutes_out);
    HeroView {
        available: true,
        active,
        rate: rate_str,
        unit: if per_min { "tok / min" } else { "tok / s" }.into(),
        hour_tokens: format_compact(json_f64(&rate60["output_tokens"])),
        hour_reqs: format_int_commas(json_u64(&rate60["requests"]) as i64),
        note: "全 Agent 纯文本生成速率 · 本机直读".into(),
        burst_old,
        burst_recent,
        star_path,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RateVtView {
    pub models: Vec<String>,
    pub subtitle: String,
    pub peak: String,
    pub avg: String,
    pub now: String,
    pub status: String,
    pub grid: String,
    pub area: String,
    pub line: String,
    pub y_top: String,
    pub y_mid: String,
    pub y_bot: String,
    pub x_labels: Vec<String>,
}

pub fn parse_rate_vt(
    pulse: Option<&Value>,
    rate_series: Option<&Value>,
    vt_range: i32,
    vt_mode: i32,
    selected_model: &str,
    vt_err: Option<&str>,
    vt_loading: bool,
) -> RateVtView {
    let use_series = vt_range != 60
        && rate_series.is_some_and(|v| {
            v["available"].as_bool() != Some(false)
                && v["minutes"].is_array()
                && v["range_min"].as_i64() == Some(i64::from(vt_range))
        });
    let (src_minutes, by_model, models_raw, bucket_sec, range_min) = if use_series {
        let v = rate_series.unwrap();
        let names: Vec<String> = v["models"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        (
            v["minutes"].as_array().cloned().unwrap_or_default(),
            v["minutes_by_model"].as_object().cloned(),
            names,
            v["bucket_sec"].as_i64().unwrap_or(60).max(1),
            v["range_min"].as_i64().unwrap_or(i64::from(vt_range)),
        )
    } else if let Some(p) =
        pulse.filter(|v| v["available"].as_bool() != Some(false) && v["minutes"].is_array())
    {
        let mut names: BTreeSet<String> = p["models_60m"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        if let Some(obj) = p["minutes_by_model"].as_object() {
            for k in obj.keys() {
                names.insert(k.clone());
            }
        }
        (
            p["minutes"].as_array().cloned().unwrap_or_default(),
            p["minutes_by_model"].as_object().cloned(),
            names.into_iter().collect(),
            60,
            60,
        )
    } else {
        return RateVtView {
            models: vec!["全部模型".into()],
            subtitle: "最近 1 小时速率轨迹 · 曲线下方面积 ∫v·dt = 累计总量".into(),
            peak: "峰值 v: —".into(),
            avg: "均值 v: —".into(),
            now: "当前 v: —".into(),
            status: vt_err
                .map(str::to_owned)
                .unwrap_or_else(|| "暂无实时速率数据".into()),
            y_bot: "0".into(),
            ..Default::default()
        };
    };

    let mut model_opts = vec!["全部模型".to_owned()];
    let mut sorted_models = models_raw;
    sorted_models.sort();
    sorted_models.dedup();
    model_opts.extend(sorted_models.iter().cloned());
    if !selected_model.is_empty() && !sorted_models.iter().any(|m| m == selected_model) {
        model_opts.push(selected_model.to_owned());
    }

    let range_label = if range_min == 60 {
        "1 小时".into()
    } else if range_min % 60 == 0 {
        format!("{} 小时", range_min / 60)
    } else {
        format!("{range_min} 分钟")
    };
    let viz_tip = match vt_mode {
        1 => "请求频次轨迹 · 曲线下方面积 ∫v·dt = 累计请求次数",
        2 => "全口径吞吐速率 · 曲线下方面积 ∫v·dt = 累计吞吐 Token",
        _ => "纯文本生成速率 · 曲线下方面积 ∫v·dt = 累计生成 Token",
    };
    let mut subtitle = if selected_model.is_empty() {
        format!("最近 {range_label} {viz_tip}")
    } else {
        format!("最近 {range_label} · {selected_model} {viz_tip}")
    };
    if vt_range != 60 && range_min != i64::from(vt_range) {
        if let Some(err) = vt_err {
            subtitle.push_str(&format!(" · {err}，暂显近 1 小时"));
        } else if vt_loading {
            subtitle.push_str(" · 加载中…");
        }
    }

    if src_minutes.is_empty() {
        return RateVtView {
            models: model_opts,
            subtitle,
            peak: "峰值 v: —".into(),
            avg: "均值 v: —".into(),
            now: "当前 v: —".into(),
            status: "暂无速率数据".into(),
            y_bot: "0".into(),
            ..Default::default()
        };
    }

    let active_buckets: Vec<Value> = if selected_model.is_empty() {
        src_minutes
    } else if let Some(arr) = by_model
        .as_ref()
        .and_then(|m| m.get(selected_model))
        .and_then(Value::as_array)
    {
        arr.clone()
    } else {
        vec![json!({"requests": 0, "tokens": 0, "output_tokens": 0}); src_minutes.len()]
    };

    let b = bucket_sec as f64;
    let values: Vec<f64> = active_buckets
        .iter()
        .map(|m| match vt_mode {
            1 => json_f64(&m["requests"]) * 60.0 / b,
            2 => json_f64(&m["tokens"]) / b,
            _ => json_f64(&m["output_tokens"]) / b,
        })
        .collect();

    let n = values.len();
    let v_now = values.last().copied().unwrap_or(0.0);
    let v_peak = values.iter().copied().fold(0.0_f64, f64::max);
    let v_avg = if n > 0 {
        values.iter().sum::<f64>() / n as f64
    } else {
        0.0
    };
    let is_rate_tok = vt_mode != 1;
    let unit = if is_rate_tok { "tok/s" } else { "req/min" };
    let fmt_v = |v: f64| -> String {
        if is_rate_tok {
            if v >= 100.0 {
                format_compact(v.round())
            } else if v > 0.0 {
                format!("{v:.1}")
            } else {
                "0".into()
            }
        } else {
            format_int_commas(v.round() as i64)
        }
    };
    let floor_max = match vt_mode {
        1 => 6.0,
        2 => 60.0,
        _ => 20.0,
    };
    let top = nice_max(v_peak.max(floor_max));
    let (grid, area, line) = build_rate_vt_paths(&values, 96, 640.0, 132.0, top);

    let step = [15, 30, 60, 120, 180, 360, 720]
        .into_iter()
        .find(|&s| range_min / s <= 4)
        .unwrap_or(1440);
    let mut ticks = Vec::new();
    let mut ago = range_min;
    while ago >= 0 {
        if ago == 0 {
            ticks.push("现在".into());
        } else if ago % 60 == 0 {
            ticks.push(format!("{}h 前", ago / 60));
        } else {
            ticks.push(format!("{ago}m 前"));
        }
        ago -= step;
    }
    if ticks.last().map(String::as_str) != Some("现在") {
        ticks.push("现在".into());
    }

    let fmt_y = |v: f64| {
        if vt_mode == 2 {
            format_compact(v.round())
        } else {
            format_int_commas(v.round() as i64)
        }
    };

    RateVtView {
        models: model_opts,
        subtitle,
        peak: format!("峰值 v: {} {unit}", fmt_v(v_peak)),
        avg: format!("均值 v: {} {unit}", fmt_v(v_avg)),
        now: format!("当前 v: {} {unit}", fmt_v(v_now)),
        status: String::new(),
        grid,
        area,
        line,
        y_top: fmt_y(top),
        y_mid: fmt_y(top * 0.5),
        y_bot: "0".into(),
        x_labels: ticks,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KpiView {
    pub win_label: String,
    pub tokens: String,
    pub tokens_sub: String,
    pub cost: String,
    pub cost_badge: String,
    pub cost_sub: String,
    pub inout: String,
    pub inout_share: String,
    pub inout_sub: String,
    pub input_ratio: f32,
    pub hit: String,
    pub hit_sub: String,
    pub hit_track: String,
    pub hit_arc: String,
}

/// Cost the backend reports per tool; `None` when no tool reports one.
pub fn reported_cost(tools: &[Tool]) -> Option<(f64, usize)> {
    let costs: Vec<f64> = tools
        .iter()
        .filter(|t| t.cost_anomaly != Some(true))
        .filter_map(|t| t.cost_usd.filter(|c| c.is_finite() && *c > 0.0))
        .collect();
    (!costs.is_empty()).then(|| (costs.iter().sum(), costs.len()))
}

pub fn parse_kpis(
    model_sources: Option<&Value>,
    days: i32,
    error: Option<&str>,
    reported: Option<(f64, usize)>,
) -> KpiView {
    parse_kpis_with_prefs(
        model_sources,
        Range::from_days(days),
        error,
        reported,
        &dash_prefs::default_sources(),
        &BTreeMap::new(),
    )
}

pub fn parse_kpis_with_prefs(
    model_sources: Option<&Value>,
    range: Range,
    error: Option<&str>,
    reported: Option<(f64, usize)>,
    enabled_sources: &BTreeSet<String>,
    custom_prices: &BTreeMap<String, ModelPrice>,
) -> KpiView {
    let win = range.label().to_owned();
    let track = build_donut_arc_path(50.0, 50.0, 44.0, 31.0, 0.0, 0.999);
    let Some(ms) = model_sources.filter(|v| v["sources"].is_array()) else {
        let sub = error.unwrap_or("来源统计暂不可用").to_owned();
        return KpiView {
            win_label: win,
            tokens: "暂无数据".into(),
            tokens_sub: sub.clone(),
            cost: "暂无数据".into(),
            cost_badge: String::new(),
            cost_sub: sub.clone(),
            inout: "暂无数据".into(),
            inout_share: String::new(),
            inout_sub: sub.clone(),
            input_ratio: 0.5,
            hit: "暂无数据".into(),
            hit_sub: sub,
            hit_track: track,
            hit_arc: String::new(),
        };
    };

    // Cost card stays unfiltered by `enabled_sources` (matching webui/app.js getMergedCostTotal).
    let cost_est = dash_prefs::estimate_cost_with_prices(ms, None, custom_prices);
    let (cost_usd, priced_models, custom_used, unpriced_models, cost_tokens) = cost_est
        .clone()
        .unwrap_or((0.0, 0, 0, Vec::new(), 0));
    let (cost_text, cost_badge, cost_sub) = if let Some((usd, count)) = reported {
        (
            format_currency(usd),
            "全 Agent".into(),
            format!("{count} 个工具上报的费用合计"),
        )
    } else if cost_est.is_none() {
        (
            "不可用".into(),
            String::new(),
            "当前没有可用的统计来源".into(),
        )
    } else if custom_prices.is_empty() && unpriced_models.is_empty() {
        if cost_tokens == 0 {
            (
                "$0.00".into(),
                "官方价估算".into(),
                "所选时间范围内无用量".into(),
            )
        } else {
            (
                format_currency(cost_usd),
                "官方价估算".into(),
                format!("按内置官方定价表估算 · {priced_models} 个模型"),
            )
        }
    } else if unpriced_models.is_empty() {
        let badge = if custom_used > 0 {
            format!("自定义定价 ({})", custom_prices.len())
        } else {
            "官方价估算".into()
        };
        (
            format_currency(cost_usd),
            badge,
            format!("估算 · {priced_models} 个模型（自定义 {custom_used}）"),
        )
    } else if priced_models > 0 {
        let suffix = if custom_used > 0 {
            format!(" · 自定义 {custom_used}")
        } else {
            String::new()
        };
        (
            format!("~{}", format_currency(cost_usd)),
            "估算".into(),
            format!(
                "估算 · {} 个模型无价格（未计入）{suffix}",
                unpriced_models.len()
            ),
        )
    } else {
        (
            "暂无定价".into(),
            "估算".into(),
            format!("估算 · {} 个模型均无价格", unpriced_models.len()),
        )
    };

    if enabled_sources.is_empty() {
        let empty_msg = "请在「来源」中至少勾选一个来源".to_owned();
        return KpiView {
            win_label: win,
            tokens: "未选择来源".into(),
            tokens_sub: empty_msg.clone(),
            cost: cost_text,
            cost_badge,
            cost_sub,
            inout: "未选择来源".into(),
            inout_share: String::new(),
            inout_sub: empty_msg.clone(),
            input_ratio: 0.5,
            hit: "未选择来源".into(),
            hit_sub: empty_msg,
            hit_track: track,
            hit_arc: String::new(),
        };
    }

    let sources = ms["sources"].as_array().unwrap();
    let included: Vec<&Value> = sources
        .iter()
        .filter(|s| {
            s["available"].as_bool() == Some(true)
                && s["id"]
                    .as_str()
                    .is_some_and(|id| enabled_sources.contains(id))
        })
        .collect();
    if included.is_empty() {
        let unavail = "已选来源当前不可用".to_owned();
        return KpiView {
            win_label: win,
            tokens: "不可用".into(),
            tokens_sub: unavail.clone(),
            cost: cost_text,
            cost_badge,
            cost_sub,
            inout: "不可用".into(),
            inout_share: String::new(),
            inout_sub: unavail.clone(),
            input_ratio: 0.5,
            hit: "不可用".into(),
            hit_sub: unavail,
            hit_track: track,
            hit_arc: String::new(),
        };
    }

    let mut total_tokens = 0u64;
    let mut input = 0u64;
    let mut output = 0u64;
    let mut cache_read = 0u64;
    let mut cache_write = 0u64;
    let mut cache_creation = 0u64;
    let mut cache_denom = 0u64;
    for src in &included {
        total_tokens = total_tokens.saturating_add(json_u64(&src["total_tokens"]));
        for m in src["models"].as_array().into_iter().flatten() {
            let m_in = json_u64(&m["input"]);
            let m_out = json_u64(&m["output"]);
            let m_cr = json_u64(&m["cache_read"]);
            let m_cw = json_u64(&m["cache_write"]);
            let m_cc = json_u64(&m["cache_creation"]);
            let m_cd = json_u64(&m["cache_denominator"]);
            input = input.saturating_add(m_in);
            output = output.saturating_add(m_out);
            cache_read = cache_read.saturating_add(m_cr);
            cache_write = cache_write.saturating_add(m_cw);
            cache_creation = cache_creation.saturating_add(m_cc);
            let denom = if m_cd > 0 {
                m_cd
            } else {
                m_in.saturating_add(m_cr).saturating_add(m_cc)
            };
            cache_denom = cache_denom.saturating_add(denom);
        }
    }

    let io_sum = input.saturating_add(output);
    let out_share = if io_sum > 0 {
        format!("输出占 {:.1}%", output as f64 / io_sum as f64 * 100.0)
    } else {
        "—".into()
    };
    let input_ratio = if io_sum > 0 {
        (input as f64 / io_sum as f64) as f32
    } else {
        0.5
    };

    let (hit_text, hit_sub, hit_arc) = if cache_denom > 0 {
        let hit = (cache_read as f64 / cache_denom as f64).clamp(0.0, 1.0);
        let arc = build_donut_arc_path(50.0, 50.0, 44.0, 31.0, 0.0, hit.min(0.999));
        (
            format_percent(hit),
            format!(
                "读 {} · 写 {}",
                format_compact(cache_read as f64),
                format_compact((cache_creation + cache_write) as f64)
            ),
            arc,
        )
    } else {
        ("暂无数据".into(), "暂无缓存基数".into(), String::new())
    };

    let overlap = if included.len() > 1 {
        " · 来源未去重"
    } else {
        ""
    };

    KpiView {
        win_label: win,
        tokens: format_compact(total_tokens as f64),
        tokens_sub: format!("{} 个已选可用来源{overlap}", included.len()),
        cost: cost_text,
        cost_badge,
        cost_sub,
        inout: format!(
            "{} / {}",
            format_compact(input as f64),
            format_compact(output as f64)
        ),
        inout_share: out_share,
        inout_sub: format!(
            "缓存读取 {} · {} 个来源",
            format_compact(cache_read as f64),
            included.len()
        ),
        input_ratio,
        hit: hit_text,
        hit_sub,
        hit_track: track,
        hit_arc,
    }
}

#[derive(Clone, Debug, Default)]
pub struct QuotaView {
    pub available: bool,
    pub error: String,
    pub updated: String,
    pub sources: Vec<DashQuotaSrc>,
}

pub fn parse_quota(payload: Option<&Value>, offset_secs: i64, error: Option<&str>) -> QuotaView {
    let Some(data) = payload.filter(|v| v["ok"].as_bool() == Some(true)) else {
        return QuotaView {
            available: false,
            error: error
                .map(str::to_owned)
                .or_else(|| payload.and_then(|v| v["error"].as_str()).map(str::to_owned))
                .unwrap_or_else(|| "额度缓存不可用".into()),
            updated: "只读缓存".into(),
            sources: Vec::new(),
        };
    };
    let updated = data["generated_at"]
        .as_str()
        .and_then(parse_iso_to_unix)
        .map(|ts| {
            let (_, _, _, hh, mm, ss, _) = split_timestamp(ts, offset_secs);
            format!("更新于 {hh:02}:{mm:02}:{ss:02}")
        })
        .unwrap_or_else(|| "只读缓存".into());

    let mut out = Vec::new();
    for src in data["sources"].as_array().into_iter().flatten() {
        let id = src["id"].as_str().unwrap_or("unknown");
        let plan_raw = src["plan"].as_str().unwrap_or("");
        let plan = match plan_raw {
            "chatgptplusplan" | "plus" => "PLUS".to_owned(),
            "team" => "TEAM".to_owned(),
            "pro" => "PRO".to_owned(),
            "Google AI Pro" => "AI PRO".to_owned(),
            other => other.to_ascii_uppercase(),
        };
        let status = src["status"].as_str().unwrap_or("error");
        let status_ok = status == "ok";
        let status_text = match status {
            "ok" => String::new(),
            "signed_out" => "登录过期".into(),
            "no_credential" => "无凭据".into(),
            "not_running" => "未运行".into(),
            "rate_limited" => "请求受限".into(),
            "error" => "网络失败".into(),
            other => other.to_owned(),
        };

        let mut windows = Vec::new();
        if status_ok {
            let win_obj = if src["windows"].is_object() {
                Some(&src["windows"])
            } else if src["groups"]["gemini"].is_object() {
                Some(&src["groups"]["gemini"])
            } else {
                None
            };
            if let Some(obj) = win_obj {
                for (wk, label) in [("five_hour", "5h"), ("weekly", "w"), ("monthly", "m")] {
                    let w = &obj[wk];
                    if !w.is_object() {
                        continue;
                    }
                    let known = w["remaining_percent"].is_number();
                    let pct = json_f64(&w["remaining_percent"]).clamp(0.0, 100.0);
                    let level = if !known {
                        0
                    } else if pct <= 5.0 {
                        2
                    } else if pct <= 15.0 {
                        1
                    } else {
                        0
                    };
                    let reset_text = w["resets_at_epoch"]
                        .as_i64()
                        .or_else(|| w["resets_at_epoch"].as_f64().map(|x| x as i64))
                        .or_else(|| w["resets_at"].as_str().and_then(parse_iso_to_unix))
                        .map(|ts| {
                            let (_, m, d, hh, mm, _, _) = split_timestamp(ts, offset_secs);
                            format!("{m:02}-{d:02} {hh:02}:{mm:02}")
                        })
                        .unwrap_or_default();
                    windows.push(DashQuotaWin {
                        label: label.into(),
                        pct: pct as f32,
                        pct_text: if known { format!("{pct:.0}%") } else { "—".into() }.into(),
                        reset_text: reset_text.into(),
                        level,
                    });
                }
            }
        }
        out.push(DashQuotaSrc {
            id: id.into(),
            title: id.to_ascii_uppercase().into(),
            plan: plan.into(),
            status_ok,
            status_text: status_text.into(),
            windows: windows.as_slice().into(),
        });
    }
    QuotaView {
        available: true,
        error: String::new(),
        updated,
        sources: out,
    }
}

fn tool_focus_key(t: &Tool) -> Option<String> {
    if let Some(app) = t.app_type.as_deref().filter(|s| !s.is_empty()) {
        return Some(app.to_owned());
    }
    let name = t.name.as_deref().unwrap_or("");
    let group = t.group.as_deref().unwrap_or("");
    if group == "Hermes" || name.starts_with("Hermes·") {
        let sub = name.split('·').nth(1).unwrap_or("");
        return Some(format!("hermes:{sub}"));
    }
    if name == "ZCode" || group == "ZCode" {
        return Some("zcode".into());
    }
    if name == "Codex" || group == "Codex" {
        return Some("codex".into());
    }
    if name.eq_ignore_ascii_case("dsh") || group == "DSH" {
        return Some("dsh".into());
    }
    if name == "Antigravity" || group == "Antigravity" {
        return Some("antigravity".into());
    }
    if name.contains("Pi") || name.contains("OMP") {
        return Some("pi".into());
    }
    if name.starts_with("Claude") {
        return Some("claude".into());
    }
    None
}

fn tool_tag(t: &Tool) -> String {
    let app = t.app_type.as_deref().unwrap_or("");
    let name = t.name.as_deref().unwrap_or("");
    match app {
        "claude" => return "CC".into(),
        "cc_haha" => return "CH".into(),
        "claude-desktop" => return "CD".into(),
        "codex" => return "CX".into(),
        "gemini" => return "GM".into(),
        "pi" => return "pi".into(),
        "grokbuild" => return "GB".into(),
        "dsh" => return "DS".into(),
        "zcode" => return "ZC".into(),
        "antigravity" => return "AG".into(),
        _ => {}
    }
    if name.starts_with("Claude") {
        return "CC".into();
    }
    if name == "Codex" {
        return "CX".into();
    }
    if name == "DSH" {
        return "DS".into();
    }
    if name == "ZCode" {
        return "ZC".into();
    }
    if name == "Antigravity" {
        return "AG".into();
    }
    if name.contains("Pi") || name.contains("OMP") {
        return "pi".into();
    }
    if t.group.as_deref() == Some("Hermes") || name.starts_with("Hermes·") {
        return name
            .split('·')
            .nth(1)
            .unwrap_or("H")
            .chars()
            .take(2)
            .collect();
    }
    let tag: String = name.chars().take(2).collect();
    if tag.is_empty() {
        "?".into()
    } else {
        tag.to_uppercase()
    }
}

pub(crate) fn app_short(app: &str) -> String {
    if let Some(rest) = app.strip_prefix("hermes:") {
        format!("H·{rest}")
    } else {
        match app {
            "antigravity" => "antigravity".into(),
            "cc_haha" => "cc-haha".into(),
            "codex" => "Codex".into(),
            "dsh" => "DSH".into(),
            "pi" => "Pi/OMP".into(),
            "" => "?".into(),
            other => dash_prefs::source_name(other).filter(|_| dash_prefs::further_source(other).is_some()).unwrap_or(other).to_owned(),
        }
    }
}

/// Model source a tool card belongs to, as `zpToolSourceId` in webui/app.js.
fn tool_source_id(t: &Tool) -> Option<&'static str> {
    let app = t.app_type.as_deref().unwrap_or("");
    let name = t.name.as_deref().unwrap_or("");
    if let Some(id) = dash_prefs::further_source(app) {
        return Some(id);
    }
    Some(match app {
        "claude" | "claude-desktop" => "claude",
        "cc_haha" => "cc_haha",
        "codex" => "codex",
        "zcode" => "zcode",
        _ if app == "pi" || name.contains("Pi") || name.contains("OMP") => "pi",
        "dsh" => "dsh",
        "opencode" => "opencode",
        "xiaomi_mimo" => "xiaomi_mimo",
        "workbuddy" => "workbuddy",
        "commandcode" => "commandcode",
        "antigravity" => "antigravity",
        _ if t.group.as_deref() == Some("Hermes") || name.starts_with("Hermes·") => "hermes",
        _ => match name {
            "Codex" => "codex",
            "ZCode" => "zcode",
            "DSH" => "dsh",
            "Antigravity" => "antigravity",
            _ => return None,
        },
    })
}

fn tool_effective_tokens(t: &Tool) -> Option<u64> {
    if t.available == Some(false) {
        return None;
    }
    if let Some(tok) = t.tokens.as_ref() {
        if tok["available"].as_bool() != Some(false) && !tok["total_tokens"].is_null() {
            return Some(json_u64(&tok["total_tokens"]));
        }
    }
    t.total_tokens
}

pub fn parse_agents(
    tools: &[Tool],
    pulse: Option<&Value>,
    now_secs: f64,
    focus_app: &str,
    ag_order: &[String],
    ag_hidden: &HashSet<String>,
    enabled_sources: &BTreeSet<String>,
    all_time: bool,
) -> Vec<DashAgentPair> {
    if tools.is_empty() {
        return Vec::new();
    }
    let last_map = pulse.and_then(|p| p["tools_last"].as_object());
    let grand: u64 = tools
        .iter()
        .filter_map(tool_effective_tokens)
        .fold(0u64, u64::saturating_add)
        .max(1);
    let top: u64 = tools
        .iter()
        .filter_map(tool_effective_tokens)
        .max()
        .unwrap_or(0);

    let mut ranked: Vec<(String, &Tool)> = tools
        .iter()
        .map(|t| {
            let key = tool_focus_key(t).unwrap_or_else(|| t.name.clone().unwrap_or_default());
            (key, t)
        })
        .filter(|(k, _)| !ag_hidden.contains(k))
        // Shares stay relative to all tools; only the cards follow the source selection.
        .filter(|(_, t)| tool_source_id(t).is_none_or(|id| enabled_sources.contains(id)))
        .filter(|(_, t)| {
            all_time || tool_effective_tokens(t).unwrap_or(0) > 0 || t.requests.unwrap_or(0) > 0
        })
        .collect();

    let _ = ag_order;
    ranked.sort_by(|(_, a), (_, b)| {
        let avail_a = a.available != Some(false);
        let avail_b = b.available != Some(false);
        avail_b
            .cmp(&avail_a)
            .then_with(|| tool_effective_tokens(b).cmp(&tool_effective_tokens(a)))
            .then_with(|| b.requests.unwrap_or(0).cmp(&a.requests.unwrap_or(0)))
            .then_with(|| a.name.as_deref().unwrap_or("").cmp(b.name.as_deref().unwrap_or("")))
    });

    let cards: Vec<DashAgentCard> = ranked
        .into_iter()
        .map(|(key, t)| {
            let avail = t.available != Some(false);
            let tokens = tool_effective_tokens(t);
            let tokens_text = tokens
                .map(|v| format_compact(v as f64))
                .unwrap_or_else(|| "无用量数据".into());
            let cost_text = if t.cost_anomaly == Some(true) {
                String::new()
            } else {
                t.cost_usd
                    .filter(|c| c.is_finite() && *c > 0.0)
                    .map(format_money)
                    .unwrap_or_default()
            };
            let focus_key = tool_focus_key(t);
            let when_ts = focus_key
                .as_deref()
                .and_then(|fk| last_map.and_then(|m| m.get(fk)))
                .or_else(|| {
                    t.app_type
                        .as_deref()
                        .and_then(|a| last_map.and_then(|m| m.get(a)))
                })
                .map(json_f64)
                .unwrap_or(0.0);
            let when_text = if when_ts > 0.0 {
                format_relative(when_ts, now_secs)
            } else {
                "—".into()
            };
            let sub_text = if avail {
                let req_str = t
                    .requests
                    .map(|r| format!("{} 次请求", format_int_commas(r as i64)))
                    .unwrap_or_else(|| "暂无请求数据".into());
                if let Some(tv) = tokens {
                    let share = tv as f64 / grand as f64 * 100.0;
                    format!("{req_str} · 占 {share:.1}%")
                } else {
                    req_str
                }
            } else {
                "本地无用量记录".into()
            };
            let ratio = if top == 0 {
                0.0
            } else {
                tokens.unwrap_or(0) as f32 / top as f32
            };
            let focusable = focus_key.is_some();
            let focused = focusable && !focus_app.is_empty() && focus_key.as_deref() == Some(focus_app);
            DashAgentCard {
                key: focus_key.unwrap_or(key).into(),
                tag: tool_tag(t).into(),
                hermes: t.name.as_deref().is_some_and(|n| n.starts_with("Hermes")),
                name: t
                    .name
                    .as_deref()
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("未知工具")
                    .into(),
                tokens_text: tokens_text.into(),
                cost_text: cost_text.into(),
                sub_text: sub_text.into(),
                when_text: when_text.into(),
                ratio,
                focusable,
                focused,
                available: avail,
            }
        })
        .collect();

    let mut pairs = Vec::with_capacity(cards.len().div_ceil(2));
    let mut it = cards.into_iter();
    while let Some(left) = it.next() {
        if let Some(right) = it.next() {
            pairs.push(DashAgentPair {
                has_right: true,
                left,
                right,
            });
        } else {
            pairs.push(DashAgentPair {
                has_right: false,
                left,
                right: DashAgentCard::default(),
            });
        }
    }
    pairs
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AreaView {
    pub status: String,
    pub note: String,
    pub grid: String,
    pub layers: [String; 4],
    pub y_top: String,
    pub y_mid: String,
    pub y_bot: String,
}

pub fn parse_area(
    pulse: Option<&Value>,
    area_day: i32,
    area_mode: i32,
    show: [bool; 4],
    focus_app: &str,
    cur_hour: usize,
) -> AreaView {
    let Some(p) = pulse.filter(|v| v["available"].as_bool() != Some(false)) else {
        return AreaView {
            status: "逐小时堆叠数据暂不可用（/api/stats/pulse）".into(),
            y_bot: "0".into(),
            ..Default::default()
        };
    };
    let cost_mode = area_mode == 1;
    let (buckets, note) = if area_day == 1 {
        (p["hours_yesterday"].as_array(), "昨日 24 小时".to_owned())
    } else if !focus_app.is_empty() {
        if let Some(app_hours) = p["hours_today_by_app"][focus_app].as_array() {
            (Some(app_hours), format!("今日 · {}", app_short(focus_app)))
        } else {
            (p["hours_today"].as_array(), "堆叠图=全源".to_owned())
        }
    } else {
        (p["hours_today"].as_array(), "今日".to_owned())
    };
    let Some(buckets) = buckets.filter(|a| !a.is_empty()) else {
        return AreaView {
            status: "暂无按小时数据".into(),
            note,
            y_bot: "0".into(),
            ..Default::default()
        };
    };

    let n = if area_day == 1 {
        buckets.len().min(24)
    } else {
        (cur_hour + 1).clamp(2, buckets.len().min(24))
    };
    let val_of = |bucket: &Value, k: usize| -> f64 {
        if !cost_mode {
            return match k {
                0 => json_f64(&bucket["input"]),
                1 => json_f64(&bucket["output"]),
                2 => json_f64(&bucket["cache_creation"]),
                _ => json_f64(&bucket["cache_read"]),
            };
        }
        if !bucket["input_cost"].is_null() {
            return match k {
                0 => json_f64(&bucket["input_cost"]),
                1 => json_f64(&bucket["output_cost"]),
                2 => json_f64(&bucket["cache_creation_cost"]),
                _ => json_f64(&bucket["cache_read_cost"]),
            };
        }
        let tot = json_f64(&bucket["input"])
            + json_f64(&bucket["output"])
            + json_f64(&bucket["cache_creation"])
            + json_f64(&bucket["cache_read"]);
        if tot <= 0.0 {
            return 0.0;
        }
        let part = match k {
            0 => json_f64(&bucket["input"]),
            1 => json_f64(&bucket["output"]),
            2 => json_f64(&bucket["cache_creation"]),
            _ => json_f64(&bucket["cache_read"]),
        };
        json_f64(&bucket["cost"]) * (part / tot)
    };

    let mut layers: [Vec<f64>; 4] = [vec![0.0; n], vec![0.0; n], vec![0.0; n], vec![0.0; n]];
    let mut totals = vec![0.0; n];
    for h in 0..n {
        let b = &buckets[h];
        for k in 0..4 {
            if show[k] {
                let v = val_of(b, k).max(0.0);
                layers[k][h] = v;
                totals[h] += v;
            }
        }
    }
    let raw_max = totals.iter().copied().fold(0.0_f64, f64::max);
    let max_val = nice_max(raw_max.max(if cost_mode { 0.01 } else { 1.0 }));
    let (grid, paths) = build_stacked_area_paths(&layers, 640.0, 150.0, max_val);
    let fmt_y = |v: f64| {
        if cost_mode {
            format_money(v)
        } else {
            format_compact(v)
        }
    };
    AreaView {
        status: String::new(),
        note,
        grid,
        layers: paths,
        y_top: fmt_y(max_val),
        y_mid: fmt_y(max_val * 0.5),
        y_bot: if cost_mode { "$0.00".into() } else { "0".into() },
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelsView {
    pub status: String,
    pub count_text: String,
    pub notice: String,
    pub total_text: String,
    pub source_ids: Vec<String>,
    pub source_labels: Vec<String>,
    pub legend: Vec<DashModelRow>,
    pub rows: Vec<DashModelRow>,
    pub total_count: i32,
    pub donuts: [String; 6],
}

pub fn parse_models(
    model_sources: Option<&Value>,
    selected_source: &str,
    expanded: bool,
    error: Option<&str>,
) -> ModelsView {
    parse_models_with_prefs(
        model_sources,
        selected_source,
        expanded,
        error,
        &dash_prefs::default_sources(),
    )
}

pub fn parse_models_with_prefs(
    model_sources: Option<&Value>,
    selected_source: &str,
    expanded: bool,
    error: Option<&str>,
    enabled_sources: &BTreeSet<String>,
) -> ModelsView {
    let Some(ms) = model_sources.filter(|v| v["sources"].is_array()) else {
        return ModelsView {
            status: error.unwrap_or("模型来源统计暂不可用").into(),
            total_text: "—".into(),
            source_ids: vec!["all".into()],
            source_labels: vec!["全部合并".into()],
            ..Default::default()
        };
    };
    let sources = ms["sources"].as_array().unwrap();
    let mut source_ids = vec!["all".to_owned()];
    let mut source_labels = vec!["全部合并".to_owned()];
    for s in sources {
        if s["available"].as_bool() == Some(true) && s["has_data"].as_bool() == Some(true) {
            if let Some(id) = s["id"].as_str().filter(|x| !x.is_empty()) {
                source_ids.push(id.to_owned());
                source_labels.push(s["name"].as_str().unwrap_or(id).to_owned());
            }
        }
    }
    let effective = if source_ids.iter().any(|id| id == selected_source) {
        selected_source
    } else {
        "all"
    };
    if effective == "all" && enabled_sources.is_empty() {
        return ModelsView {
            status: "未选择来源".into(),
            notice: "请在「来源」中至少勾选一个来源。".into(),
            total_text: "—".into(),
            source_ids,
            source_labels,
            ..Default::default()
        };
    }
    let included: Vec<&Value> = sources
        .iter()
        .filter(|s| {
            s["available"].as_bool() == Some(true)
                && if effective == "all" {
                    s["id"]
                        .as_str()
                        .is_some_and(|id| enabled_sources.contains(id))
                } else {
                    s["id"].as_str() == Some(effective)
                }
        })
        .collect();
    let total_all: u64 = included
        .iter()
        .map(|s| json_u64(&s["total_tokens"]))
        .fold(0u64, u64::saturating_add);

    struct Acc {
        requests: u64,
        sessions: u64,
        total: u64,
        cache_read: u64,
        cache_denom: u64,
    }
    let mut merged: BTreeMap<String, Acc> = BTreeMap::new();
    for s in &included {
        for m in s["models"].as_array().into_iter().flatten() {
            let name = m["model"]
                .as_str()
                .filter(|x| !x.trim().is_empty())
                .unwrap_or("(unknown)")
                .to_owned();
            let row = merged.entry(name).or_insert(Acc {
                requests: 0,
                sessions: 0,
                total: 0,
                cache_read: 0,
                cache_denom: 0,
            });
            row.requests = row.requests.saturating_add(json_u64(&m["requests"]));
            row.sessions = row.sessions.saturating_add(json_u64(&m["sessions"]));
            row.total = row.total.saturating_add(json_u64(&m["total_tokens"]));
            row.cache_read = row.cache_read.saturating_add(json_u64(&m["cache_read"]));
            let cd = json_u64(&m["cache_denominator"]);
            let denom = if cd > 0 {
                cd
            } else {
                json_u64(&m["input"])
                    .saturating_add(json_u64(&m["cache_read"]))
                    .saturating_add(json_u64(&m["cache_creation"]))
            };
            row.cache_denom = row.cache_denom.saturating_add(denom);
        }
    }

    let mut list: Vec<(String, Acc)> = merged.into_iter().collect();
    list.sort_by(|a, b| b.1.total.cmp(&a.1.total).then_with(|| a.0.cmp(&b.0)));
    let denom_all = if total_all > 0 {
        total_all
    } else {
        list.iter().map(|(_, a)| a.total).fold(0u64, u64::saturating_add)
    };

    let notice = if effective == "all" {
        let names: Vec<&str> = included
            .iter()
            .filter_map(|s| s["name"].as_str().or_else(|| s["id"].as_str()))
            .collect();
        format!(
            "已选来源：{}。来源记录可能重叠，未跨来源去重。",
            if names.is_empty() {
                "无".into()
            } else {
                names.join("、")
            }
        )
    } else {
        included
            .first()
            .and_then(|s| s["note"].as_str())
            .unwrap_or("按该来源本机用量计算模型份额。")
            .to_owned()
    };

    if list.is_empty() {
        return ModelsView {
            status: "当前时间范围内没有可用的模型用量。".into(),
            notice,
            total_text: "—".into(),
            source_ids,
            source_labels,
            ..Default::default()
        };
    }

    // Donut slices: Top 5 + "其他模型"
    let mut donuts = [
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
        String::new(),
    ];
    let mut legend = Vec::new();
    let mut acc_frac = 0.0_f64;
    let mut top5_sum = 0u64;
    for (i, (name, a)) in list.iter().take(5).enumerate() {
        top5_sum = top5_sum.saturating_add(a.total);
        let share = if denom_all > 0 {
            a.total as f64 / denom_all as f64
        } else {
            0.0
        };
        if share > 0.0 {
            donuts[i] = build_donut_arc_path(
                60.0,
                60.0,
                54.0,
                34.0,
                acc_frac,
                (acc_frac + share).min(0.999),
            );
            acc_frac += share;
        }
        legend.push(DashModelRow {
            rank: (i + 1) as i32,
            name: name.as_str().into(),
            req_text: SharedString::default(),
            tok_text: format_compact(a.total as f64).into(),
            hit_text: SharedString::default(),
            share_text: format!("{:.1}%", share * 100.0).into(),
            share: share as f32,
            color_idx: i as i32,
        });
    }
    let other_tokens = denom_all.saturating_sub(top5_sum);
    if other_tokens > 0 && list.len() > 5 {
        let share = other_tokens as f64 / denom_all as f64;
        donuts[5] = build_donut_arc_path(
            60.0,
            60.0,
            54.0,
            34.0,
            acc_frac,
            (acc_frac + share).min(0.999),
        );
        legend.push(DashModelRow {
            rank: 6,
            name: "其他模型".into(),
            req_text: SharedString::default(),
            tok_text: format_compact(other_tokens as f64).into(),
            hit_text: SharedString::default(),
            share_text: format!("{:.1}%", share * 100.0).into(),
            share: share as f32,
            color_idx: 5,
        });
    }

    let total_count = list.len() as i32;
    let limit = if expanded { list.len() } else { list.len().min(10) };
    let rows: Vec<DashModelRow> = list
        .iter()
        .take(limit)
        .enumerate()
        .map(|(idx, (name, a))| {
            let share = if denom_all > 0 {
                a.total as f64 / denom_all as f64
            } else {
                0.0
            };
            let hit = if a.cache_denom > 0 {
                format_percent((a.cache_read as f64 / a.cache_denom as f64).clamp(0.0, 1.0))
            } else {
                "—".into()
            };
            let req_text = if effective == "hermes" {
                format_int_commas(a.sessions as i64)
            } else if effective == "all" && a.sessions > 0 {
                format!(
                    "{} / {}",
                    format_compact(a.requests as f64),
                    format_compact(a.sessions as f64)
                )
            } else {
                format_int_commas(a.requests as i64)
            };
            DashModelRow {
                rank: (idx + 1) as i32,
                name: name.as_str().into(),
                req_text: req_text.into(),
                tok_text: format_compact(a.total as f64).into(),
                hit_text: hit.into(),
                share_text: format!("{:.1}%", share * 100.0).into(),
                share: share as f32,
                color_idx: idx.min(5) as i32,
            }
        })
        .collect();

    ModelsView {
        status: String::new(),
        count_text: format!("共 {total_count} 个模型"),
        notice,
        total_text: format_compact(denom_all as f64),
        source_ids,
        source_labels,
        legend,
        rows,
        total_count,
        donuts,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct HeatmapView {
    pub available: bool,
    pub sub: String,
    pub peak: String,
    pub streak: String,
    pub note: String,
    pub levels: [String; 5],
}

pub fn parse_heatmap(
    heatmap: Option<&Value>,
    days: i32,
    metric: i32,
    today_days: i64,
    error: Option<&str>,
) -> HeatmapView {
    parse_heatmap_with_prefs(
        heatmap,
        days,
        metric,
        today_days,
        error,
        &dash_prefs::default_sources(),
    )
}

pub fn parse_heatmap_with_prefs(
    heatmap: Option<&Value>,
    days: i32,
    metric: i32,
    today_days: i64,
    error: Option<&str>,
    enabled_sources: &BTreeSet<String>,
) -> HeatmapView {
    if enabled_sources.is_empty() {
        return HeatmapView {
            available: false,
            sub: "未选择来源".into(),
            peak: "峰值 —".into(),
            streak: "连续 — 天".into(),
            note: "请在「来源」中至少勾选一个来源".into(),
            levels: Default::default(),
        };
    }
    let Some(data) = heatmap.filter(|v| {
        v["available"].as_bool() != Some(false) && v["entries"].is_array()
    }) else {
        return HeatmapView {
            available: false,
            sub: error.unwrap_or("热力图数据暂不可用").into(),
            peak: "峰值 —".into(),
            streak: "连续 — 天".into(),
            note: "等待 /api/stats/daily-heatmap".into(),
            levels: Default::default(),
        };
    };

    let days = match days {
        90 | 180 | 365 => days,
        _ => 180,
    };
    let mut by_date: HashMap<String, u64> = HashMap::new();
    for entry in data["entries"].as_array().into_iter().flatten() {
        let Some(date) = entry["date"].as_str() else {
            continue;
        };
        let mut day_val = 0u64;
        if let Some(sources) = entry["sources"].as_object() {
            for (src_id, s) in sources {
                if !enabled_sources.contains(src_id.as_str()) {
                    continue;
                }
                let v = match metric {
                    1 => json_u64(&s["input"]).saturating_add(json_u64(&s["output"])),
                    2 => json_u64(&s["output"]),
                    3 => json_u64(&s["requests"]),
                    _ => json_u64(&s["total"]),
                };
                day_val = day_val.saturating_add(v);
            }
        }
        by_date.insert(date.to_owned(), day_val);
    }

    let start_day = today_days - i64::from(days - 1);
    let mut vals = Vec::with_capacity(days as usize);
    for i in 0..i64::from(days) {
        let (y, m, d) = civil_from_days(start_day + i);
        let key = format_date_key(y, m, d);
        vals.push(by_date.get(&key).copied().unwrap_or(0));
    }

    let mut pos: Vec<u64> = vals.iter().copied().filter(|&v| v > 0).collect();
    pos.sort_unstable();
    let q_at = |p: f64| -> u64 {
        if pos.is_empty() {
            0
        } else {
            let idx = ((pos.len() - 1) as f64 * p).floor() as usize;
            pos[idx.min(pos.len() - 1)]
        }
    };
    let (q1, q2, q3) = (q_at(0.25), q_at(0.50), q_at(0.75));
    let max_val = pos.last().copied().unwrap_or(0);
    let level_of = |v: u64| -> u8 {
        if v == 0 || max_val == 0 {
            0
        } else if pos.len() < 4 || q1 == q3 {
            ((v as f64 / max_val as f64 * 4.0).ceil() as u8).clamp(1, 4)
        } else if v <= q1 {
            1
        } else if v <= q2 {
            2
        } else if v <= q3 {
            3
        } else {
            4
        }
    };

    let sum_metric: u64 = vals.iter().copied().fold(0u64, u64::saturating_add);
    let active_days = vals.iter().filter(|&&v| v > 0).count();
    let mut streak = 0usize;
    let mut idx = vals.len();
    if idx > 0 && vals[idx - 1] == 0 {
        idx -= 1;
    }
    while idx > 0 && vals[idx - 1] > 0 {
        streak += 1;
        idx -= 1;
    }

    // Monday = 0 .. Sunday = 6
    let start_dow = (weekday_from_days(start_day) + 6) % 7;
    let cols = (start_dow + vals.len()).div_ceil(7);
    let cells: Vec<(usize, usize, u8)> = vals
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let slot = start_dow + i;
            (slot / 7, slot % 7, level_of(v))
        })
        .collect();
    let levels = build_heatmap_paths(&cells, cols);

    let fmt_m = |v: u64| {
        if metric == 3 {
            format!("{} 次", format_compact(v as f64))
        } else {
            format!("{} tokens", format_compact(v as f64))
        }
    };
    let metric_name = match metric {
        1 => "新输入 + 输出",
        2 => "纯输出生成",
        3 => "请求数",
        _ => "总 Token",
    };

    HeatmapView {
        available: true,
        sub: format!("近 {days} 天 · 累计 {} · 活跃 {active_days} 天", fmt_m(sum_metric)),
        peak: if max_val > 0 {
            format!("峰值 {}", format_compact(max_val as f64))
        } else {
            "峰值 —".into()
        },
        streak: format!("连续 {streak} 天"),
        note: format!("{metric_name} · 日期按本机自然日"),
        levels,
    }
}

#[derive(Clone, Debug, Default)]
pub struct StreamView {
    pub agent_label: String,
    pub meta: String,
    pub empty: String,
    pub rows: Vec<DashStreamRow>,
    pub total_count: i32,
}

pub fn parse_stream(
    pulse: Option<&Value>,
    focus_app: &str,
    focus_name: &str,
    expanded: bool,
    offset_secs: i64,
) -> StreamView {
    let Some(p) = pulse.filter(|v| v["recent"].is_array()) else {
        return StreamView {
            agent_label: "全部 Agent".into(),
            meta: "—".into(),
            empty: "逐请求数据暂不可用（/api/stats/pulse）".into(),
            rows: Vec::new(),
            total_count: 0,
        };
    };
    let recent: Vec<&Value> = p["recent"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| focus_app.is_empty() || r["app"].as_str() == Some(focus_app))
        .collect();
    let ripple: Vec<&Value> = p["ripple"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| focus_app.is_empty() || r["app"].as_str() == Some(focus_app))
        .collect();
    let cost30: f64 = ripple.iter().map(|r| json_f64(&r["cost"])).sum();
    let latest_model = recent
        .first()
        .and_then(|r| r["model"].as_str())
        .filter(|s| !s.is_empty());
    let agent_label = if !focus_app.is_empty() {
        let base = if focus_name.is_empty() {
            app_short(focus_app)
        } else {
            focus_name.to_owned()
        };
        match latest_model {
            Some(m) => format!("聚焦: {base} · {m}"),
            None => format!("聚焦: {base}"),
        }
    } else {
        match latest_model {
            Some(m) => format!("全部 Agent · 最新: {m}"),
            None => "全部 Agent".into(),
        }
    };
    let total_count = recent.len() as i32;
    let limit = if expanded { recent.len() } else { recent.len().min(12) };
    let rows: Vec<DashStreamRow> = recent
        .into_iter()
        .take(limit)
        .map(|r| {
            let tok = json_u64(&r["input"])
                .saturating_add(json_u64(&r["output"]))
                .saturating_add(json_u64(&r["cache_read"]))
                .saturating_add(json_u64(&r["cache_creation"]));
            let ts = json_f64(&r["ts"]) as i64;
            let time = if ts > 0 {
                let (_, _, _, hh, mm, ss, _) = split_timestamp(ts, offset_secs);
                format!("{hh:02}:{mm:02}:{ss:02}")
            } else {
                "—".into()
            };
            let status_code = r["status"].as_i64().unwrap_or(200);
            let ok = (200..400).contains(&status_code);
            let status = match r["kind"].as_str() {
                Some("sess") => "会话".into(),
                Some("call") => "调用".into(),
                _ => status_code.to_string(),
            };
            let cost_v = json_f64(&r["cost"]);
            let lat_ms = json_f64(&r["latency_ms"]);
            DashStreamRow {
                time: time.into(),
                app: app_short(r["app"].as_str().unwrap_or("")).into(),
                model: r["model"].as_str().filter(|s| !s.is_empty()).unwrap_or("—").into(),
                tokens: format_compact(tok as f64).into(),
                cost: if cost_v > 0.0 {
                    format_money(cost_v)
                } else {
                    "—".into()
                }
                .into(),
                status: status.into(),
                ok,
                latency: if lat_ms > 0.0 {
                    format!("{:.1}s", lat_ms / 1000.0)
                } else {
                    "—".into()
                }
                .into(),
            }
        })
        .collect();
    StreamView {
        agent_label,
        meta: format!("30 分钟 {} 次 · {}", ripple.len(), format_money(cost30)),
        empty: "30 分钟内暂无请求".into(),
        rows,
        total_count,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ClockView {
    pub time: String,
    pub week: String,
    pub date: String,
    pub tz_label: String,
}

pub fn format_clock(now_secs: i64, tz: &str, local_offset_secs: i64) -> ClockView {
    let (offset, tz_label) = parse_tz_offset(tz, local_offset_secs);
    let (y, m, d, hh, mm, ss, wd) = split_timestamp(now_secs, offset);
    let week_chars = ["日", "一", "二", "三", "四", "五", "六"];
    let hello = if hh < 5 {
        "夜深了"
    } else if hh < 9 {
        "早上好"
    } else if hh < 12 {
        "上午好"
    } else if hh < 14 {
        "中午好"
    } else if hh < 18 {
        "下午好"
    } else if hh < 23 {
        "晚上好"
    } else {
        "夜深了"
    };
    ClockView {
        time: format!("{hh:02}:{mm:02}:{ss:02}"),
        week: format!("周{}", week_chars[wd % 7]),
        date: format!("{y} 年 {m} 月 {d} 日 · {hello}"),
        tz_label,
    }
}

#[derive(Clone, Debug, Default)]
pub struct WeatherView {
    pub ok: bool,
    pub empty: String,
    pub temp: String,
    pub text: String,
    pub meta: String,
    pub days: Vec<DashWeatherDay>,
}

pub fn parse_weather(payload: Option<&Value>, city: &str, error: Option<&str>) -> WeatherView {
    if city.trim().is_empty() {
        return WeatherView {
            ok: false,
            empty: "未设置城市（请在外观配置中设置）".into(),
            temp: "—".into(),
            ..Default::default()
        };
    }
    let Some(w) = payload.filter(|v| v["ok"].as_bool() == Some(true)) else {
        let msg = error
            .map(str::to_owned)
            .or_else(|| payload.and_then(|v| v["error"].as_str()).map(str::to_owned))
            .unwrap_or_else(|| "天气数据暂不可用".into());
        return WeatherView {
            ok: false,
            empty: msg,
            temp: "—".into(),
            ..Default::default()
        };
    };
    let cur = &w["current"];
    let fmt_opt = |v: &Value, suffix: &str| -> String {
        v.as_f64()
            .filter(|x| x.is_finite())
            .map(|x| format!("{}{suffix}", x.round() as i64))
            .unwrap_or_else(|| "—".into())
    };
    let temp = fmt_opt(&cur["temp"], "°C");
    let text = w["text"]
        .as_str()
        .filter(|s| !s.is_empty())
        .unwrap_or("未知")
        .to_owned();
    let meta = format!(
        "体感 {} · 湿度 {} · 风 {}",
        fmt_opt(&cur["feels"], "°"),
        fmt_opt(&cur["humidity"], "%"),
        fmt_opt(&cur["wind"], " km/h")
    );
    let week_names = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    let days: Vec<DashWeatherDay> = w["daily"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4)
        .enumerate()
        .map(|(i, d)| {
            let date_str = d["date"].as_str().unwrap_or("");
            let label = if i == 0 {
                "今天".to_owned()
            } else if date_str.len() >= 10 {
                let y = date_str[0..4].parse::<i32>().ok();
                let m = date_str[5..7].parse::<u32>().ok();
                let day = date_str[8..10].parse::<u32>().ok();
                if let (Some(y), Some(m), Some(day)) = (y, m, day) {
                    week_names[weekday_from_days(days_from_civil(y, m, day)) % 7].to_owned()
                } else {
                    date_str.to_owned()
                }
            } else {
                format!("第 {} 天", i + 1)
            };
            DashWeatherDay {
                label: label.into(),
                date: date_str.into(),
                cond: wmo_weather_text(d["code"].as_i64()).into(),
                hi: fmt_opt(&d["max"], "°").into(),
                lo: fmt_opt(&d["min"], "°").into(),
            }
        })
        .collect();
    WeatherView {
        ok: true,
        empty: String::new(),
        temp,
        text,
        meta,
        days,
    }
}

#[derive(Clone, Debug, Default)]
pub struct SysmonView {
    pub ok: bool,
    pub error: String,
    pub uptime: String,
    pub rows: Vec<DashSysRow>,
}

pub fn parse_sysmon(payload: Option<&Value>, error: Option<&str>) -> SysmonView {
    let Some(d) = payload.filter(|v| v["ok"].as_bool() == Some(true)) else {
        return SysmonView {
            ok: false,
            error: error
                .map(str::to_owned)
                .or_else(|| payload.and_then(|v| v["error"].as_str()).map(str::to_owned))
                .unwrap_or_else(|| "系统监控不可用".into()),
            uptime: "—".into(),
            rows: Vec::new(),
        };
    };
    let level = |pct: f64| {
        if pct >= 85.0 {
            2
        } else if pct >= 65.0 {
            1
        } else {
            0
        }
    };
    let mut rows = Vec::new();
    let cpu = json_f64(&d["cpu"]).clamp(0.0, 100.0);
    rows.push(DashSysRow {
        label: "CPU".into(),
        value_text: if d["cpu"].is_number() { format!("{cpu:.0}%") } else { "—".into() }.into(),
        pct: cpu as f32,
        level: level(cpu),
        detail: d["cpu_name"].as_str().unwrap_or("").into(),
        is_net: false,
    });
    if d["mem"].is_object() {
        let mp = json_f64(&d["mem"]["percent"]).clamp(0.0, 100.0);
        rows.push(DashSysRow {
            label: "内存".into(),
            value_text: format!("{mp:.0}%").into(),
            pct: mp as f32,
            level: level(mp),
            detail: SharedString::default(),
            is_net: false,
        });
    }
    if d["net"].is_object() {
        let down = format_speed(json_f64(&d["net"]["down_bps"]));
        let up = format_speed(json_f64(&d["net"]["up_bps"]));
        rows.push(DashSysRow {
            label: "网速".into(),
            value_text: format!("↓ {down}  ↑ {up}").into(),
            pct: 0.0,
            level: 0,
            detail: SharedString::default(),
            is_net: true,
        });
    }
    for disk in d["disks"].as_array().into_iter().flatten() {
        let drive = disk["drive"].as_str().unwrap_or("盘");
        let pct = json_f64(&disk["percent"]).clamp(0.0, 100.0);
        rows.push(DashSysRow {
            label: drive.into(),
            value_text: format!("{pct:.0}%").into(),
            pct: pct as f32,
            level: level(pct),
            detail: SharedString::default(),
            is_net: false,
        });
    }
    SysmonView {
        ok: true,
        error: String::new(),
        uptime: format_uptime(json_u64(&d["uptime_s"])),
        rows,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BudgetView {
    pub ok: bool,
    pub badge: String,
    pub today: String,
    pub month: String,
    pub forecast: String,
    pub avg: String,
    pub note: String,
    pub has_budget: bool,
    pub over_budget: bool,
    pub pct_text: String,
}

pub fn parse_budget(
    today_ms: Option<&Value>,
    mtd_ms: Option<&Value>,
    passed_days: u32,
    month_days: u32,
    error: Option<&str>,
) -> BudgetView {
    parse_budget_with_prefs(
        today_ms,
        mtd_ms,
        passed_days,
        month_days,
        error,
        &dash_prefs::default_sources(),
        None,
        &BTreeMap::new(),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn parse_budget_with_prefs(
    today_ms: Option<&Value>,
    mtd_ms: Option<&Value>,
    passed_days: u32,
    month_days: u32,
    error: Option<&str>,
    enabled_sources: &BTreeSet<String>,
    budget: Option<f64>,
    custom_prices: &BTreeMap<String, ModelPrice>,
) -> BudgetView {
    let custom_total = custom_prices.len();
    let default_badge = if custom_total > 0 {
        format!("自定义定价 ({custom_total})")
    } else {
        "官方价估算".into()
    };
    if enabled_sources.is_empty() {
        return BudgetView {
            ok: false,
            badge: default_badge,
            today: "未选择来源".into(),
            month: "未选择来源".into(),
            forecast: "未选择来源".into(),
            avg: "未选择来源".into(),
            note: "请在「来源」中至少勾选一个来源".into(),
            has_budget: budget.is_some(),
            over_budget: false,
            pct_text: String::new(),
        };
    }
    let today_est = today_ms.and_then(|v| dash_prefs::estimate_cost_with_prices(v, Some(enabled_sources), custom_prices));
    let mtd_est = mtd_ms.and_then(|v| dash_prefs::estimate_cost_with_prices(v, Some(enabled_sources), custom_prices));
    if today_est.is_none() && mtd_est.is_none() {
        return BudgetView {
            ok: false,
            badge: default_badge,
            today: "暂无数据".into(),
            month: "暂无数据".into(),
            forecast: "暂无数据".into(),
            avg: "暂无数据".into(),
            note: error.unwrap_or("本月花费统计暂不可用").into(),
            has_budget: budget.is_some(),
            over_budget: false,
            pct_text: String::new(),
        };
    }
    let today_cost = today_est.as_ref().map_or(0.0, |e| e.0);
    let mtd_cost = mtd_est.as_ref().map_or(today_cost, |e| e.0.max(today_cost));
    let passed = passed_days.max(1) as f64;
    let total_days = month_days.max(1) as f64;
    let avg_day = mtd_cost / passed;
    let forecast = avg_day * total_days;

    let mut unpriced = BTreeSet::<String>::new();
    let mut priced_any = false;
    for est in [today_est.as_ref(), mtd_est.as_ref()].into_iter().flatten() {
        if est.1 > 0 {
            priced_any = true;
        }
        for name in &est.3 {
            unpriced.insert(name.clone());
        }
    }
    let prefix = if !unpriced.is_empty() && priced_any {
        "~"
    } else {
        ""
    };
    let (badge, note) = if custom_total > 0 && !unpriced.is_empty() {
        (
            format!("自定义定价 ({custom_total})"),
            format!("已自定义 {custom_total} 个 · {} 个模型无价格（未计入）", unpriced.len()),
        )
    } else if !unpriced.is_empty() {
        (
            "估算".into(),
            format!("估算 · {} 个模型无内置价格（未计入）", unpriced.len()),
        )
    } else if custom_total > 0 {
        (
            format!("自定义定价 ({custom_total})"),
            format!("已自定义 {custom_total} 个模型价格"),
        )
    } else {
        (
            "官方价估算".into(),
            "按内置官方定价表折算今日与本月花费".into(),
        )
    };
    let has_mtd = mtd_est.is_some() || today_est.is_some();
    let has_priced = priced_any || unpriced.is_empty();
    let metrics = dash_prefs::eval_budget_metrics(mtd_cost, forecast, budget, has_mtd && has_priced);
    let fmt_or_missing = |v: f64, has_source: bool| -> String {
        if !has_source {
            "暂无数据".into()
        } else if !priced_any && !unpriced.is_empty() {
            "暂无定价".into()
        } else {
            format!("{prefix}{}", format_money(v))
        }
    };
    let forecast_base = fmt_or_missing(forecast, has_mtd);
    let forecast_text = match budget.filter(|b| b.is_finite() && *b > 0.0) {
        Some(limit) => format!("{forecast_base} / {}", format_money(limit)),
        None => forecast_base,
    };
    BudgetView {
        ok: true,
        badge,
        today: fmt_or_missing(today_cost, today_est.is_some()),
        month: fmt_or_missing(mtd_cost, has_mtd),
        forecast: forecast_text,
        avg: fmt_or_missing(avg_day, has_mtd),
        note,
        has_budget: metrics.has_budget,
        over_budget: metrics.over_budget,
        pct_text: metrics.pct_text,
    }
}

// ---------- Demo & Loopback Smoke Fixtures (synthetic only) ----------

fn demo_pulse() -> Value {
    let now = now_unix_secs();
    let minutes: Vec<Value> = (0..60)
        .map(|i| {
            let out = if i >= 50 {
                (i as u64 - 48) * 180
            } else {
                ((i as u64 * 37) % 5) * 90
            };
            let req = if out > 0 { 1 + (i as u64 % 3) } else { 0 };
            json!({
                "requests": req,
                "tokens": out * 4,
                "output_tokens": out,
                "cost": (out as f64) * 0.000012,
                "by_model": {
                    "Claude Sonnet 5.5": {"requests": req, "tokens": out * 3, "output_tokens": out * 3 / 4, "cost": (out as f64) * 0.000009},
                    "Gemini 4 Neon": {"requests": if req > 0 { 1 } else { 0 }, "tokens": out, "output_tokens": out / 4, "cost": (out as f64) * 0.000003}
                }
            })
        })
        .collect();
    let by_model_sonnet: Vec<Value> = minutes
        .iter()
        .map(|m| m["by_model"]["Claude Sonnet 5.5"].clone())
        .collect();
    let by_model_neon: Vec<Value> = minutes
        .iter()
        .map(|m| m["by_model"]["Gemini 4 Neon"].clone())
        .collect();
    let hours_today: Vec<Value> = (0..24)
        .map(|h| {
            let base = if h <= 18 { ((h % 7) + 1) * 18_000 } else { 0 };
            json!({
                "input": base,
                "output": base / 4,
                "cache_creation": base / 5,
                "cache_read": base * 2,
                "requests": if base > 0 { 12 + h } else { 0 },
                "cost": (base as f64) * 0.000006
            })
        })
        .collect();
    let hours_yesterday: Vec<Value> = (0..24)
        .map(|h| {
            let base = ((h % 5) + 1) * 14_000;
            json!({
                "input": base,
                "output": base / 4,
                "cache_creation": base / 6,
                "cache_read": base * 2,
                "requests": 8 + (h % 6),
                "cost": (base as f64) * 0.000005
            })
        })
        .collect();
    json!({
        "available": true,
        "now": now,
        "minutes": minutes,
        "minutes_by_model": {
            "Claude Sonnet 5.5": by_model_sonnet,
            "Gemini 4 Neon": by_model_neon
        },
        "models_60m": ["Claude Sonnet 5.5", "Gemini 4 Neon"],
        "rate10": {
            "tokens": 58_000,
            "output_tokens": 11_700,
            "per_minute": 5800,
            "per_second": 96.7,
            "output_per_minute": 1170,
            "output_per_second": 19.5,
            "requests": 18
        },
        "rate60": {
            "tokens": 192_000,
            "output_tokens": 38_400,
            "requests": 64
        },
        "hours_today": hours_today,
        "hours_yesterday": hours_yesterday,
        "hours_today_by_app": {
            "claude": hours_today
        },
        "ripple": [
            {"ts": now - 120, "app": "claude", "model": "Claude Sonnet 5.5", "input": 1200, "output": 460, "cache_read": 18000, "cache_creation": 600, "cost": 0.014, "status": 200, "latency_ms": 2300},
            {"ts": now - 420, "app": "codex", "model": "GPT-6.1 Terra", "input": 950, "output": 320, "cache_read": 9400, "cache_creation": 0, "cost": 0.008, "status": 200, "latency_ms": 1800, "kind": "call"}
        ],
        "recent": [
            {"ts": now - 120, "app": "claude", "model": "Claude Sonnet 5.5", "input": 1200, "output": 460, "cache_read": 18000, "cache_creation": 600, "cost": 0.014, "status": 200, "latency_ms": 2300},
            {"ts": now - 420, "app": "codex", "model": "GPT-6.1 Terra", "input": 950, "output": 320, "cache_read": 9400, "cache_creation": 0, "cost": 0.008, "status": 200, "latency_ms": 1800, "kind": "call"},
            {"ts": now - 900, "app": "antigravity", "model": "Gemini 4 Neon", "input": 2100, "output": 680, "cache_read": 12000, "cache_creation": 0, "cost": 0.0, "status": 200, "latency_ms": 3100}
        ],
        "tools_last": {
            "claude": now - 120,
            "codex": now - 420,
            "antigravity": now - 900
        }
    })
}

fn demo_rate_series(range: i32) -> Value {
    let (range_min, bucket_sec) = match range {
        180 => (180, 60),
        360 => (360, 120),
        720 => (720, 240),
        1440 => (1440, 480),
        _ => (60, 60),
    };
    let count = (range_min * 60 / bucket_sec) as usize;
    let minutes: Vec<Value> = (0..count)
        .map(|i| {
            let out = ((i as u64 * 17 + 5) % 11) * 240;
            json!({
                "requests": 1 + (i % 4),
                "tokens": out * 4,
                "output_tokens": out,
                "cost": (out as f64) * 0.00001
            })
        })
        .collect();
    json!({
        "available": true,
        "now": now_unix_secs(),
        "range_min": range_min,
        "bucket_sec": bucket_sec,
        "minutes": minutes,
        "minutes_by_model": {
            "Claude Sonnet 5.5": minutes
        },
        "models": ["Claude Sonnet 5.5"]
    })
}

fn demo_model_sources() -> Value {
    json!({
        "generated_at": "2026-12-20 09:17:05",
        "sources": [
            {
                "id": "claude",
                "name": "Claude 本机直读",
                "available": true,
                "has_data": true,
                "requests": 742,
                "sessions": 28,
                "total_tokens": 2_380_000,
                "note": "示例来源数据",
                "models": [
                    {"model": "Claude Sonnet 5.5", "requests": 520, "sessions": 20, "input": 220_000, "output": 140_000, "cache_read": 1_520_000, "cache_write": 0, "cache_creation": 120_000, "cache_denominator": 1_860_000, "total_tokens": 2_000_000},
                    {"model": "Synthetic Unpriced Model", "requests": 222, "sessions": 8, "input": 80_000, "output": 40_000, "cache_read": 260_000, "cache_write": 0, "cache_creation": 0, "cache_denominator": 340_000, "total_tokens": 380_000}
                ]
            },
            {
                "id": "codex",
                "name": "Codex",
                "available": true,
                "has_data": true,
                "requests": 319,
                "sessions": 12,
                "total_tokens": 958_000,
                "note": "示例来源数据",
                "models": [
                    {"model": "GPT-6.1 Terra", "requests": 319, "sessions": 12, "input": 160_000, "output": 98_000, "cache_read": 700_000, "cache_write": 0, "cache_creation": 0, "cache_denominator": 860_000, "total_tokens": 958_000}
                ]
            },
            {
                "id": "antigravity",
                "name": "Antigravity",
                "available": true,
                "has_data": true,
                "requests": 84,
                "sessions": 5,
                "total_tokens": 246_000,
                "note": "示例来源数据",
                "models": [
                    {"model": "Gemini 4 Neon", "requests": 84, "sessions": 5, "input": 46_000, "output": 30_000, "cache_read": 170_000, "cache_write": 0, "cache_creation": 0, "cache_denominator": 216_000, "total_tokens": 246_000}
                ]
            }
        ]
    })
}

fn demo_heatmap() -> Value {
    let off = local_utc_offset_secs();
    let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
    let today = days_from_civil(y, m, d);
    let entries: Vec<Value> = (0..180)
        .map(|i| {
            let (yy, mm, dd) = civil_from_days(today - 179 + i);
            let total = if i % 4 == 0 {
                0
            } else {
                ((i as u64 * 13 + 7) % 19 + 1) * 45_000
            };
            json!({
                "date": format_date_key(yy, mm, dd),
                "sources": {
                    "claude": {"total": total, "input": total / 6, "output": total / 10, "cache_read": total * 2 / 3, "cache_write": total / 15, "requests": total / 8000}
                }
            })
        })
        .collect();
    json!({"available": true, "days": 365, "entries": entries})
}

fn demo_quota() -> Value {
    let now = now_unix_secs();
    json!({
        "ok": true,
        "generated_at": "2026-12-20T09:17:05Z",
        "sources": [
            {
                "id": "codex",
                "plan": "plus",
                "status": "ok",
                "windows": {
                    "five_hour": {"remaining_percent": 78.0, "resets_at_epoch": now + 9000},
                    "weekly": {"remaining_percent": 64.0, "resets_at_epoch": now + 240_000}
                }
            },
            {
                "id": "claude",
                "plan": "pro",
                "status": "ok",
                "windows": {
                    "five_hour": {"remaining_percent": 92.0, "resets_at_epoch": now + 12_000},
                    "weekly": {"remaining_percent": 81.0, "resets_at_epoch": now + 310_000}
                }
            },
            {
                "id": "antigravity",
                "plan": "Google AI Pro",
                "status": "not_running"
            }
        ]
    })
}

fn demo_weather() -> Value {
    json!({
        "ok": true,
        "city": "示例城市",
        "text": "多云",
        "current": {"temp": 18.4, "feels": 17.8, "humidity": 56, "wind": 11.2, "is_day": 1, "code": 2},
        "daily": [
            {"date": "2026-12-20", "code": 2, "max": 20.0, "min": 11.0},
            {"date": "2026-12-21", "code": 0, "max": 22.0, "min": 12.0},
            {"date": "2026-12-22", "code": 61, "max": 17.0, "min": 10.0},
            {"date": "2026-12-23", "code": 1, "max": 21.0, "min": 11.0}
        ]
    })
}

fn demo_sysmon() -> Value {
    json!({
        "ok": true,
        "cpu": 24.5,
        "cpu_cores": 16,
        "cpu_name": "Demo CPU",
        "mem": {"total": 34_359_738_368_u64, "used": 15_032_385_536_u64, "percent": 43.8},
        "net": {"down_bps": 128_400, "up_bps": 24_100},
        "disks": [
            {"drive": "C:", "total": 536_870_912_000_u64, "used": 280_000_000_000_u64, "percent": 52.1},
            {"drive": "F:", "total": 1_099_511_627_776_u64, "used": 410_000_000_000_u64, "percent": 37.3}
        ],
        "uptime_s": 102_400
    })
}

/// Loopback smoke fixture handler for the new dashboard routes. Existing routes stay in `main.rs`.
pub fn smoke_fixture_response(path: &str) -> Option<(&'static str, Value)> {
    match path {
        "/api/stats/pulse" => Some(("200 OK", demo_pulse())),
        p if p.starts_with("/api/stats/rate-series?") => {
            let range = p
                .split("range=")
                .nth(1)
                .and_then(|s| s.split('&').next())
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(60);
            Some(("200 OK", demo_rate_series(range)))
        }
        p if p == "/api/stats/model-sources"
            || p.starts_with("/api/stats/model-sources?since=")
            || p.starts_with("/api/stats/model-sources?start=") =>
        {
            Some(("200 OK", demo_model_sources()))
        }
        "/api/stats/tools?days=all" => Some((
            "200 OK",
            json!({"tools":[{"name":"Claude Code","requests":742,"total_tokens":2_380_000}]}),
        )),
        p if p == "/api/stats/insight" || p.starts_with("/api/stats/insight?") => Some(("200 OK", dash_insight::demo())),
        "/api/quota/overview" => Some(("200 OK", demo_quota())),
        p if p.starts_with("/api/weather?") => Some(("200 OK", demo_weather())),
        "/api/sysmon" => Some(("200 OK", demo_sysmon())),
        _ => None,
    }
}

// ---------- HTTP Helper & Window Visibility ----------

fn fetch_json(port: u16, path: &str, timeout_secs: u64) -> Result<Value, &'static str> {
    let cfg = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(timeout_secs)))
        .max_redirects(0)
        .proxy(None)
        .build();
    let agent: ureq::Agent = cfg.into();
    let mut resp = agent
        .get(&format!("http://127.0.0.1:{port}{path}"))
        .call()
        .map_err(|_| "本机接口未连接或超时")?;
    if resp.status() != 200 {
        return Err("本机接口返回异常");
    }
    let mut data = Vec::new();
    resp.body_mut()
        .as_reader()
        .take(MAX_BODY + 1)
        .read_to_end(&mut data)
        .map_err(|_| "读取本机接口失败")?;
    if data.len() as u64 > MAX_BODY {
        return Err("响应体积超出上限");
    }
    serde_json::from_slice(&data).map_err(|_| "响应格式无效")
}

fn window_visible(ui: &MainWindow) -> bool {
    if !ui.window().is_visible() {
        return false;
    }
    #[cfg(windows)]
    {
        use slint::winit_030::{winit, WinitWindowAccessor};
        use windows_sys::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
        };
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Some(vis) = ui
            .window()
            .with_winit_window(|w| {
                let handle = w.window_handle().ok()?;
                if let RawWindowHandle::Win32(h) = handle.as_raw() {
                    let hwnd = h.hwnd.get() as HWND;
                    Some(unsafe { IsWindowVisible(hwnd) != 0 && IsIconic(hwnd) == 0 })
                } else {
                    None
                }
            })
            .flatten()
        {
            return vis;
        }
    }
    true
}

// ---------- State Store & UI Synchronization ----------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MorphMode {
    Idle,
    BlendIn,
    Loop,
    BlendOut,
}

struct MorphAnim {
    mode: MorphMode,
    epoch: Instant,
    t0: Instant,
    k: f64,
    timer: Timer,
}

impl Default for MorphAnim {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            mode: MorphMode::Idle,
            epoch: now,
            t0: now,
            k: 0.0,
            timer: Timer::default(),
        }
    }
}

impl MorphAnim {
    fn pause(&mut self) {
        self.timer.stop();
        self.mode = MorphMode::Idle;
        self.k = 0.0;
    }

    fn current_path(&mut self, now: Instant) -> (String, bool) {
        const BLEND_SECS: f64 = 0.65;
        const CYCLE_SECS: f64 = 1.6;
        let ease = |f: f64| f * f * (3.0 - 2.0 * f);
        let t = (now.saturating_duration_since(self.epoch)).as_secs_f64();
        let frame = (t / CYCLE_SECS) * (CLAUDE_MORPH_FRAMES.len() as f64);
        let morph = claude_morph_shape(frame);
        match self.mode {
            MorphMode::Idle => (build_claude_star_path(&CLAUDE_STATIC_SPOKES), true),
            MorphMode::Loop => (build_claude_star_path(&morph), false),
            MorphMode::BlendIn => {
                let f = ((now.saturating_duration_since(self.t0)).as_secs_f64() / BLEND_SECS).clamp(0.0, 1.0);
                let k = ease(f);
                self.k = k;
                let blended = std::array::from_fn(|i| {
                    spoke_lerp(
                        CLAUDE_STATIC_SPOKES[i].0,
                        CLAUDE_STATIC_SPOKES[i].1,
                        morph[i].0,
                        morph[i].1,
                        k,
                    )
                });
                if f >= 1.0 {
                    self.mode = MorphMode::Loop;
                    self.k = 1.0;
                }
                (build_claude_star_path(&blended), false)
            }
            MorphMode::BlendOut => {
                let f = ((now.saturating_duration_since(self.t0)).as_secs_f64() / BLEND_SECS).clamp(0.0, 1.0);
                let k = ease(1.0 - f);
                self.k = k;
                let blended = std::array::from_fn(|i| {
                    spoke_lerp(
                        CLAUDE_STATIC_SPOKES[i].0,
                        CLAUDE_STATIC_SPOKES[i].1,
                        morph[i].0,
                        morph[i].1,
                        k,
                    )
                });
                if f >= 1.0 {
                    self.mode = MorphMode::Idle;
                    self.k = 0.0;
                    return (build_claude_star_path(&CLAUDE_STATIC_SPOKES), true);
                }
                (build_claude_star_path(&blended), false)
            }
        }
    }
}

struct DashStore {
    port: u16,
    demo: bool,
    persist: bool,
    layout: Rc<RefCell<theme::Layout>>,
    range: Range,
    hero_per_min: bool,
    vt_range: i32,
    vt_mode: i32,
    vt_model: String,
    vt_models: Vec<String>,
    vt_loading: bool,
    vt_error: Option<String>,
    agent_filter_keys: Vec<String>,
    agent_filter_labels: Vec<String>,
    area_agent: String,
    stream_agent: String,
    ripple_agent: String,
    cal_year: i32,
    cal_month: u32,
    cal_target: i32,
    area_day: i32,
    area_mode: i32,
    area_show: [bool; 4],
    model_source: String,
    model_source_ids: Vec<String>,
    models_expanded: bool,
    hm_days: i32,
    hm_metric: i32,
    stream_expanded: bool,
    clock_tz: String,
    clock_tz_idx: usize,
    appearance: AppearanceDashConfig,

    // User preferences (persisted in native_ui.json when `persist == true`)
    enabled_sources: BTreeSet<String>,
    budget: Option<f64>,
    custom_prices: BTreeMap<String, ModelPrice>,

    // Preference panel UI state (session-only)
    custom_open: bool,
    custom_start: String,
    custom_end: String,
    custom_error: String,
    custom_summary: String,
    sources_open: bool,
    budget_open: bool,
    budget_error: String,
    pricing_open: bool,
    pricing_query: String,
    pricing_error: String,

    // Cached endpoint payloads & independent errors
    pulse: Option<Value>,
    pulse_err: Option<String>,
    rate_series: Option<Value>,
    model_sources: Option<Value>,
    model_sources_err: Option<String>,
    budget_today: Option<Value>,
    budget_mtd: Option<Value>,
    budget_err: Option<String>,
    budget_ts: Option<Instant>,
    heatmap: Option<Value>,
    heatmap_err: Option<String>,
    heatmap_ts: Option<Instant>,
    insight: Option<Value>,
    insight_err: Option<String>,
    insight_gen: Arc<AtomicU64>,
    rank_tab: usize,
    quota: Option<Value>,
    quota_err: Option<String>,
    weather: Option<Value>,
    weather_err: Option<String>,
    sysmon: Option<Value>,
    sysmon_err: Option<String>,
    tools: Vec<Tool>,
    tools_range: Option<Range>,
    /// Range that `model_sources` was read for; the old numbers stay visible while a new range loads.
    ms_range: Option<Range>,

    // Per-endpoint concurrency & stale-response guards
    pulse_busy: Arc<AtomicBool>,
    pulse_gen: Arc<AtomicU64>,
    vt_gen: Arc<AtomicU64>,
    ms_gen: Arc<AtomicU64>,
    budget_busy: Arc<AtomicBool>,
    budget_gen: Arc<AtomicU64>,
    hm_busy: Arc<AtomicBool>,
    hm_gen: Arc<AtomicU64>,
    quota_busy: Arc<AtomicBool>,
    quota_gen: Arc<AtomicU64>,
    appr_busy: Arc<AtomicBool>,
    appr_gen: Arc<AtomicU64>,
    weather_gen: Arc<AtomicU64>,
    sysmon_busy: Arc<AtomicBool>,
    sysmon_gen: Arc<AtomicU64>,

    // Layout editing state
    editing: bool,
    edit_saving: bool,
    edit_base_sig: dash_cards::LayoutSignature,
    draft_order: Vec<&'static str>,
    draft_hidden: Vec<&'static str>,
    draft_sizes: BTreeMap<String, (u8, u8)>,
    card_rects: HashMap<String, dash_cards::CardRect>,
    drag_source: String,
    drag_target: String,

    // Custom image cards (img-1 .. img-4)
    img_cards: [dash_cards::ImgCardConfig; 4],
    img_decoded: [Option<dash_cards::DecodedRgba>; 4],
    img_status: [String; 4],
    img_busy: [bool; 4],
    img_picker_busy: Arc<AtomicBool>,
    img_decode_gen: [Arc<AtomicU64>; 4],

    // Cached ripple view for hover hit-testing
    ripple_view: dash_cards::RippleView,
    // Official Claude starburst 8-keyframe morph animation
    morph: MorphAnim,
}

fn default_today_start_str() -> String {
    let off = local_utc_offset_secs();
    let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
    format!("{y:04}-{m:02}-{d:02} 00:00")
}

fn collect_agent_filters(tools: &[Tool], pulse: Option<&Value>) -> (Vec<String>, Vec<String>) {
    let mut keys = vec![String::new()];
    let mut labels = vec!["全部 Agent".to_owned()];
    let mut seen = HashSet::new();
    let mut push_pair = |k: String, lbl: String| {
        if !k.is_empty() && seen.insert(k.clone()) {
            keys.push(k);
            labels.push(lbl);
        }
    };
    for t in tools {
        if let Some(k) = tool_focus_key(t) {
            let lbl = t
                .name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| app_short(&k));
            push_pair(k, lbl);
        }
    }
    if let Some(p) = pulse {
        if let Some(obj) = p["hours_today_by_app"].as_object() {
            for k in obj.keys() {
                push_pair(k.clone(), app_short(k));
            }
        }
        for arr_key in ["recent", "ripple"] {
            if let Some(arr) = p[arr_key].as_array() {
                for item in arr {
                    if let Some(k) = item["app"].as_str().filter(|s| !s.is_empty()) {
                        push_pair(k.to_owned(), app_short(k));
                    }
                }
            }
        }
    }
    (keys, labels)
}

impl DashStore {
    fn new(port: u16, demo: bool, persist: bool, layout: Rc<RefCell<theme::Layout>>) -> Self {
        let (enabled_sources, budget, custom_prices) = if persist {
            let l = layout.borrow();
            (
                l.dash_sources.clone().unwrap_or_else(dash_prefs::default_sources),
                l.dash_budget,
                l.dash_prices.clone(),
            )
        } else {
            (dash_prefs::default_sources(), None, BTreeMap::new())
        };
        let default_hidden: Vec<&'static str> = dash_cards::ALL_CARDS
            .iter()
            .filter(|c| c.default_hidden)
            .map(|c| c.id)
            .collect();
        let off = local_utc_offset_secs();
        let (now_y, now_m, ..) = split_timestamp(now_unix_secs(), off);
        Self {
            port,
            demo,
            persist,
            layout,
            range: Range::Days7,
            hero_per_min: false,
            vt_range: 60,
            vt_mode: 0,
            vt_model: String::new(),
            vt_models: vec!["全部模型".into()],
            vt_loading: false,
            vt_error: None,
            agent_filter_keys: vec![String::new()],
            agent_filter_labels: vec!["全部 Agent".into()],
            area_agent: String::new(),
            stream_agent: String::new(),
            ripple_agent: String::new(),
            cal_year: now_y,
            cal_month: now_m,
            cal_target: 0,
            area_day: 0,
            area_mode: 0,
            area_show: [true, true, true, true],
            model_source: "all".into(),
            model_source_ids: vec!["all".into()],
            models_expanded: false,
            hm_days: 180,
            hm_metric: 0,
            stream_expanded: false,
            clock_tz: "local".into(),
            clock_tz_idx: 0,
            appearance: AppearanceDashConfig {
                order: DEFAULT_ORDER.to_vec(),
                hidden: default_hidden,
                sizes: dash_cards::default_sizes_map(),
                clock_timezone: "local".into(),
                img_cards: std::array::from_fn(|_| dash_cards::ImgCardConfig {
                    img: String::new(),
                    fit: "contain".into(),
                }),
                ..Default::default()
            },
            enabled_sources,
            budget,
            custom_prices,
            custom_open: false,
            custom_start: default_today_start_str(),
            custom_end: String::new(),
            custom_error: String::new(),
            custom_summary: String::new(),
            sources_open: false,
            budget_open: false,
            budget_error: String::new(),
            pricing_open: false,
            pricing_query: String::new(),
            pricing_error: String::new(),
            pulse: None,
            pulse_err: None,
            rate_series: None,
            model_sources: None,
            model_sources_err: None,
            budget_today: None,
            budget_mtd: None,
            budget_err: None,
            budget_ts: None,
            heatmap: None,
            heatmap_err: None,
            heatmap_ts: None,
            insight: None,
            insight_err: None,
            insight_gen: Arc::new(AtomicU64::new(0)),
            rank_tab: 0,
            quota: None,
            quota_err: None,
            weather: None,
            weather_err: None,
            sysmon: None,
            sysmon_err: None,
            tools: Vec::new(),
            tools_range: None,
            ms_range: None,
            pulse_busy: Arc::new(AtomicBool::new(false)),
            pulse_gen: Arc::new(AtomicU64::new(0)),
            vt_gen: Arc::new(AtomicU64::new(0)),
            ms_gen: Arc::new(AtomicU64::new(0)),
            budget_busy: Arc::new(AtomicBool::new(false)),
            budget_gen: Arc::new(AtomicU64::new(0)),
            hm_busy: Arc::new(AtomicBool::new(false)),
            hm_gen: Arc::new(AtomicU64::new(0)),
            quota_busy: Arc::new(AtomicBool::new(false)),
            quota_gen: Arc::new(AtomicU64::new(0)),
            appr_busy: Arc::new(AtomicBool::new(false)),
            appr_gen: Arc::new(AtomicU64::new(0)),
            weather_gen: Arc::new(AtomicU64::new(0)),
            sysmon_busy: Arc::new(AtomicBool::new(false)),
            sysmon_gen: Arc::new(AtomicU64::new(0)),
            editing: false,
            edit_saving: false,
            edit_base_sig: dash_cards::LayoutSignature::default(),
            draft_order: Vec::new(),
            draft_hidden: Vec::new(),
            draft_sizes: BTreeMap::new(),
            card_rects: HashMap::new(),
            drag_source: String::new(),
            drag_target: String::new(),
            img_cards: std::array::from_fn(|_| dash_cards::ImgCardConfig {
                img: String::new(),
                fit: "contain".into(),
            }),
            img_decoded: std::array::from_fn(|_| None),
            img_status: std::array::from_fn(|_| String::new()),
            img_busy: [false; 4],
            img_picker_busy: Arc::new(AtomicBool::new(false)),
            img_decode_gen: std::array::from_fn(|_| Arc::new(AtomicU64::new(0))),
            ripple_view: dash_cards::RippleView::default(),
            morph: MorphAnim::default(),
        }
    }

    fn active_order(&self) -> &[&'static str] {
        if self.editing {
            &self.draft_order
        } else {
            &self.appearance.order
        }
    }

    fn active_hidden(&self) -> &[&'static str] {
        if self.editing {
            &self.draft_hidden
        } else {
            &self.appearance.hidden
        }
    }

    fn active_sizes(&self) -> &BTreeMap<String, (u8, u8)> {
        if self.editing {
            &self.draft_sizes
        } else {
            &self.appearance.sizes
        }
    }

    fn save_prefs(&self) {
        if !self.persist {
            return;
        }
        let mut l = self.layout.borrow_mut();
        l.dash_sources = Some(self.enabled_sources.clone());
        l.dash_budget = self.budget;
        l.dash_prices = self.custom_prices.clone();
        l.save();
    }

    fn render_prefs(&self, ui: &MainWindow) {
        let ps = DashPrefsState::get(ui);
        ps.set_custom_open(self.custom_open);
        ps.set_custom_error(self.custom_error.as_str().into());
        ps.set_custom_summary(self.custom_summary.as_str().into());
        ps.set_custom_active(self.range.is_custom());

        ps.set_sources_open(self.sources_open);
        let opts: Vec<DashSourceOption> = dash_prefs::build_source_options(
            self.model_sources.as_ref(),
            self.model_sources_err.is_some(),
            &self.enabled_sources,
        )
        .into_iter()
        .map(|o| DashSourceOption {
            id: o.id.into(),
            name: o.name.into(),
            status: o.status.into(),
            level: o.level,
            usage: o.usage.into(),
            selected: o.selected,
        })
        .collect();
        ps.set_sources_selected(opts.iter().filter(|o| o.selected).count() as i32);
        ps.set_sources_total(opts.len() as i32);
        ps.set_source_options(opts.as_slice().into());

        ps.set_budget_open(self.budget_open);
        ps.set_budget_error(self.budget_error.as_str().into());
        ps.set_budget_has(self.budget.is_some());

        ps.set_pricing_open(self.pricing_open);
        ps.set_pricing_error(self.pricing_error.as_str().into());
        ps.set_pricing_custom_count(self.custom_prices.len() as i32);
        self.render_pricing_rows(ui);
    }

    /// Separate from `render_prefs`, which also runs on background refreshes and would undo typing.
    fn render_custom_inputs(&self, ui: &MainWindow) {
        let ps = DashPrefsState::get(ui);
        ps.set_custom_start(self.custom_start.as_str().into());
        ps.set_custom_end(self.custom_end.as_str().into());
        let (start_date, start_hour) = dash_prefs::split_date_hour(&self.custom_start)
            .unwrap_or_else(|| (String::new(), 0));
        let (end_date, end_hour_opt) = match dash_prefs::split_date_hour(&self.custom_end) {
            Some((d, h)) => (d, Some(h as i32)),
            None => (String::new(), None),
        };
        let end_hour = end_hour_opt.unwrap_or(-1);
        ps.set_cal_month_label(format!("{:04} 年 {:02} 月", self.cal_year, self.cal_month).into());
        ps.set_cal_target(self.cal_target);
        ps.set_cal_start_hour(start_hour as i32);
        ps.set_cal_end_hour(end_hour);
        let start_btn = if start_date.is_empty() {
            "开始：未选择".to_owned()
        } else {
            format!("开始：{start_date} {start_hour:02}:00")
        };
        let end_btn = if end_date.is_empty() {
            "结束：至今".to_owned()
        } else {
            format!("结束：{end_date} {:02}:00", end_hour.max(0))
        };
        ps.set_cal_start_btn(start_btn.into());
        ps.set_cal_end_btn(end_btn.into());
        let cells: Vec<DashCalDay> =
            dash_prefs::build_calendar_days(self.cal_year, self.cal_month, &start_date, &end_date)
                .into_iter()
                .map(|c| DashCalDay {
                    label: c.label.into(),
                    date_key: c.date_key.into(),
                    in_month: c.in_month,
                    is_start: c.is_start,
                    is_end: c.is_end,
                    in_range: c.in_range,
                })
                .collect();
        ps.set_cal_days(cells.as_slice().into());
    }

    fn render_pricing_rows(&self, ui: &MainWindow) {
        let models = dash_prefs::collect_price_models(
            &[
                self.model_sources.as_ref(),
                self.budget_today.as_ref(),
                self.budget_mtd.as_ref(),
            ],
            &self.custom_prices,
        );
        let rows: Vec<DashPriceRow> =
            dash_prefs::build_price_rows(&models, &self.custom_prices, &self.pricing_query)
                .into_iter()
                .map(|r| DashPriceRow {
                    model: r.model.into(),
                    input: r.input.into(),
                    output: r.output.into(),
                    cache_hit: r.cache_hit.into(),
                    status: r.status.into(),
                    is_custom: r.is_custom,
                })
                .collect();
        // Rows hold text fields: replace only what changed, so unsaved input in other rows survives.
        let ps = DashPrefsState::get(ui);
        let current = ps.get_pricing_rows();
        let same_models = current.row_count() == rows.len()
            && current.iter().zip(&rows).all(|(a, b)| a.model == b.model);
        match current.as_any().downcast_ref::<VecModel<DashPriceRow>>() {
            Some(list) if same_models => {
                for (i, row) in rows.into_iter().enumerate() {
                    if list.row_data(i).as_ref() != Some(&row) {
                        list.remove(i);
                        list.insert(i, row);
                    }
                }
            }
            _ => ps.set_pricing_rows(Rc::new(VecModel::from(rows)).into()),
        }
    }

    fn apply_layout(&self, ui: &MainWindow) {
        let order = self.active_order();
        let hidden = self.active_hidden();
        let sizes = self.active_sizes();
        let rows = pack_layout_rows(order);
        let (placed, total_rows) = dash_cards::place_grid_cards(order, sizes);
        let grid_items: Vec<DashGridItem> = placed
            .into_iter()
            .map(|p| DashGridItem {
                id: p.id.into(),
                title: p.title.into(),
                order_index: p.order_index as i32,
                col: i32::from(p.col),
                row: i32::from(p.row),
                span_w: i32::from(p.w),
                span_h: i32::from(p.h),
            })
            .collect();
        let ds = DashState::get(ui);
        ds.set_layout_rows(rows.as_slice().into());
        ds.set_grid_items(grid_items.as_slice().into());
        ds.set_grid_total_rows(i32::from(total_rows));
        let de = DashExtra::get(ui);
        de.set_visible_count(order.len() as i32);
        let hidden_rows: Vec<DashHiddenCard> = hidden
            .iter()
            .map(|&id| DashHiddenCard {
                id: id.into(),
                title: dash_cards::card_title(id).into(),
            })
            .collect();
        de.set_hidden_cards(hidden_rows.as_slice().into());
    }

    fn clear_hovers(ui: &MainWindow) {
        let de = DashExtra::get(ui);
        de.set_area_tip_show(false);
        de.set_vt_tip_show(false);
        de.set_hm_tip_show(false);
        de.set_ripple_tip_show(false);
    }

    fn render_ripple(&mut self, ui: &MainWindow) {
        let de = DashExtra::get(ui);
        let w = f64::from(de.get_ripple_w());
        let r_name = if self.ripple_agent.is_empty() {
            String::new()
        } else {
            app_short(&self.ripple_agent)
        };
        let v = dash_cards::parse_ripple(
            self.pulse.as_ref(),
            &self.ripple_agent,
            &r_name,
            w,
        );
        de.set_ripple_agent_label(v.agent_label.as_str().into());
        de.set_ripple_count_label(v.count_label.as_str().into());
        de.set_ripple_status(v.status.as_str().into());
        de.set_ripple_base_path(v.base_path.as_str().into());
        de.set_ripple_ok_path(v.ok_path.as_str().into());
        de.set_ripple_bad_path(v.bad_path.as_str().into());
        de.set_ripple_bad_dots(v.bad_dots.as_str().into());
        self.ripple_view = v;
    }

    fn render_img_slot(&self, ui: &MainWindow, idx: usize) {
        let Some(&slot_id) = dash_cards::IMG_SLOTS.get(idx) else {
            return;
        };
        let cfg = &self.img_cards[idx];
        let fit = dash_cards::normalize_fit(&cfg.fit);
        let (has_img, img) = match self.img_decoded[idx].as_ref() {
            Some(rgba) if !cfg.img.is_empty() => (true, dash_cards::rgba_to_slint_image(rgba)),
            _ => (false, slint::Image::default()),
        };
        let slot = DashImgSlot {
            id: slot_id.into(),
            title: dash_cards::card_title(slot_id).into(),
            has_img,
            img,
            fit: fit.into(),
            fit_label: dash_cards::fit_label(fit).into(),
            status: self.img_status[idx].as_str().into(),
            busy: self.img_busy[idx],
        };
        let de = DashExtra::get(ui);
        match idx {
            0 => de.set_img_1(slot),
            1 => de.set_img_2(slot),
            2 => de.set_img_3(slot),
            _ => de.set_img_4(slot),
        }
    }

    fn render_all_imgs(&self, ui: &MainWindow) {
        for idx in 0..4 {
            self.render_img_slot(ui, idx);
        }
    }

    fn render_hero(&mut self, ui: &MainWindow) {
        let v = parse_hero(self.pulse.as_ref(), self.hero_per_min, Some(self.pulse_err.as_deref().unwrap_or("正在读取…")));
        let ds = DashState::get(ui);
        ds.set_pulse_loading(false);
        ds.set_pulse_available(v.available);
        ds.set_pulse_error(self.pulse_err.as_deref().unwrap_or("").into());
        ds.set_hero_per_min(self.hero_per_min);
        ds.set_hero_rate(v.rate.into());
        ds.set_hero_unit(v.unit.into());
        ds.set_hero_hour_tokens(v.hour_tokens.into());
        ds.set_hero_hour_reqs(v.hour_reqs.into());
        ds.set_hero_note(v.note.into());
        ds.set_hero_burst_old(v.burst_old.into());
        ds.set_hero_burst_recent(v.burst_recent.into());

        let now = Instant::now();
        if v.active {
            if self.morph.mode == MorphMode::Idle {
                self.morph.mode = MorphMode::BlendIn;
                self.morph.t0 = now;
                self.morph.epoch = now;
                let weak = ui.as_weak();
                self.morph.timer.start(TimerMode::Repeated, Duration::from_millis(33), move || {
                    if let Some(u) = weak.upgrade() {
                        if u.get_page() != 0 || !window_visible(&u) {
                            return;
                        }
                        let mut stop = false;
                        let mut next_path: Option<String> = None;
                        ACTIVE_STORE.with(|slot| {
                            if let Some(st) = slot.borrow().as_ref() {
                                if let Ok(mut s) = st.try_borrow_mut() {
                                    let (path, finished) = s.morph.current_path(Instant::now());
                                    if finished {
                                        s.morph.timer.stop();
                                        stop = true;
                                    }
                                    next_path = Some(path);
                                }
                            }
                        });
                        if let Some(path) = next_path {
                            DashState::get(&u).set_hero_star_path(path.into());
                        }
                        let _ = stop;
                    }
                });
            } else if self.morph.mode == MorphMode::BlendOut {
                self.morph.mode = MorphMode::BlendIn;
                self.morph.t0 = now - Duration::from_secs_f64((self.morph.k * 0.65).clamp(0.0, 0.65));
            }
            let (path, _) = self.morph.current_path(now);
            ds.set_hero_star_path(path.into());
        } else {
            if self.morph.mode == MorphMode::Loop {
                self.morph.mode = MorphMode::BlendOut;
                self.morph.t0 = now;
            } else if self.morph.mode == MorphMode::BlendIn {
                self.morph.mode = MorphMode::BlendOut;
                self.morph.t0 = now - Duration::from_secs_f64(((1.0 - self.morph.k) * 0.65).clamp(0.0, 0.65));
            }
            if self.morph.mode == MorphMode::Idle {
                self.morph.timer.stop();
                ds.set_hero_star_path(v.star_path.into());
            } else {
                let (path, finished) = self.morph.current_path(now);
                if finished {
                    self.morph.timer.stop();
                }
                ds.set_hero_star_path(path.into());
            }
        }
    }

    fn render_rate_vt(&mut self, ui: &MainWindow) {
        let v = parse_rate_vt(
            self.pulse.as_ref(),
            self.rate_series.as_ref(),
            self.vt_range,
            self.vt_mode,
            &self.vt_model,
            self.vt_error.as_deref(),
            self.vt_loading,
        );
        self.vt_models = v.models.clone();
        let idx = if self.vt_model.is_empty() {
            0
        } else {
            self.vt_models
                .iter()
                .position(|m| m == &self.vt_model)
                .unwrap_or(0)
        };
        let ds = DashState::get(ui);
        ds.set_vt_range(self.vt_range);
        ds.set_vt_mode(self.vt_mode);
        let model_labels: Vec<SharedString> = self
            .vt_models
            .iter()
            .map(|s| SharedString::from(s.as_str()))
            .collect();
        ds.set_vt_models(model_labels.as_slice().into());
        ds.set_vt_model_index(idx as i32);
        ds.set_vt_subtitle(v.subtitle.into());
        ds.set_vt_peak(v.peak.into());
        ds.set_vt_avg(v.avg.into());
        ds.set_vt_now(v.now.into());
        ds.set_vt_status(v.status.into());
        let vt_w = ds.get_vt_w();
        let vt_h = ds.get_vt_h();
        ds.set_vt_grid_path(stretch_xy(&v.grid, vt_w, vt_h, 132.0).into());
        ds.set_vt_area_path(stretch_xy(&v.area, vt_w, vt_h, 132.0).into());
        ds.set_vt_line_path(stretch_xy(&v.line, vt_w, vt_h, 132.0).into());
        ds.set_vt_y_top(v.y_top.into());
        ds.set_vt_y_mid(v.y_mid.into());
        ds.set_vt_y_bot(v.y_bot.into());
        let x_labels: Vec<SharedString> = v.x_labels.into_iter().map(Into::into).collect();
        ds.set_vt_x_labels(x_labels.as_slice().into());
    }

    fn render_kpis(&self, ui: &MainWindow) {
        let shown = self.ms_range.unwrap_or(self.range);
        let v = parse_kpis_with_prefs(
            self.model_sources.as_ref(),
            shown,
            Some(self.model_sources_err.as_deref().unwrap_or("正在读取…")),
            // Costs of another time range must not sit next to this one's tokens.
            reported_cost(&self.tools).filter(|_| self.tools_range == Some(shown)),
            &self.enabled_sources,
            &self.custom_prices,
        );
        let ds = DashState::get(ui);
        ds.set_kpi_win_label(v.win_label.into());
        ds.set_kpi_tokens(v.tokens.into());
        ds.set_kpi_tokens_sub(v.tokens_sub.into());
        ds.set_kpi_cost(v.cost.into());
        ds.set_kpi_cost_badge(v.cost_badge.into());
        ds.set_kpi_cost_sub(v.cost_sub.into());
        ds.set_kpi_inout(v.inout.into());
        ds.set_kpi_inout_share(v.inout_share.into());
        ds.set_kpi_inout_sub(v.inout_sub.into());
        ds.set_kpi_input_ratio(v.input_ratio);
        ds.set_kpi_hit(v.hit.into());
        ds.set_kpi_hit_sub(v.hit_sub.into());
        ds.set_kpi_hit_track_path(v.hit_track.into());
        ds.set_kpi_hit_arc_path(v.hit_arc.into());
    }

    fn render_quota(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let v = parse_quota(self.quota.as_ref(), off, self.quota_err.as_deref());
        let ds = DashState::get(ui);
        ds.set_quota_loading(false);
        ds.set_quota_available(v.available);
        ds.set_quota_error(v.error.into());
        ds.set_quota_updated(v.updated.into());
        ds.set_quota_sources(v.sources.as_slice().into());
    }

    fn render_agent_filters(&mut self, ui: &MainWindow) {
        let (keys, labels) = collect_agent_filters(&self.tools, self.pulse.as_ref());
        self.agent_filter_keys = keys;
        self.agent_filter_labels = labels;
        let sl_labels: Vec<SharedString> =
            self.agent_filter_labels.iter().cloned().map(Into::into).collect();
        let find_idx = |k: &str| -> i32 {
            self.agent_filter_keys
                .iter()
                .position(|item| item == k)
                .unwrap_or(0) as i32
        };
        if find_idx(&self.area_agent) == 0 && !self.area_agent.is_empty() {
            self.area_agent.clear();
        }
        if find_idx(&self.stream_agent) == 0 && !self.stream_agent.is_empty() {
            self.stream_agent.clear();
        }
        if find_idx(&self.ripple_agent) == 0 && !self.ripple_agent.is_empty() {
            self.ripple_agent.clear();
        }
        let ds = DashState::get(ui);
        ds.set_agent_filter_labels(sl_labels.as_slice().into());
        ds.set_area_agent_index(find_idx(&self.area_agent));
        ds.set_stream_agent_index(find_idx(&self.stream_agent));
        let de = DashExtra::get(ui);
        de.set_ripple_agent_labels(sl_labels.as_slice().into());
        de.set_ripple_agent_index(find_idx(&self.ripple_agent));
    }

    fn render_agents(&self, ui: &MainWindow) {
        let pairs = parse_agents(
            &self.tools,
            self.pulse.as_ref(),
            now_unix_secs() as f64,
            "",
            &self.appearance.agents_order,
            &self.appearance.agents_hidden,
            &self.enabled_sources,
            self.tools_range == Some(Range::All),
        );
        let mut flat: Vec<DashAgentCard> = Vec::with_capacity(pairs.len() * 2);
        for p in &pairs {
            flat.push(p.left.clone());
            if p.has_right {
                flat.push(p.right.clone());
            }
        }
        let ds = DashState::get(ui);
        ds.set_agent_pairs(pairs.as_slice().into());
        ds.set_agent_rows(flat.as_slice().into());
        ds.set_agent_empty(
            if self.tools_range.is_none() {
                "正在读取…"
            } else if self.tools.is_empty() {
                "暂无工具统计数据"
            } else {
                "当前时间范围和已选来源内没有活跃的 Agent"
            }
            .into(),
        );
    }

    fn render_area(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let (_, _, _, hh, ..) = split_timestamp(now_unix_secs(), off);
        let v = parse_area(
            self.pulse.as_ref(),
            self.area_day,
            self.area_mode,
            self.area_show,
            &self.area_agent,
            hh as usize,
        );
        let ds = DashState::get(ui);
        ds.set_area_day(self.area_day);
        ds.set_area_mode(self.area_mode);
        ds.set_area_show_in(self.area_show[0]);
        ds.set_area_show_out(self.area_show[1]);
        ds.set_area_show_cw(self.area_show[2]);
        ds.set_area_show_cr(self.area_show[3]);
        ds.set_area_status(v.status.into());
        ds.set_area_note(v.note.into());
        let area_w = ds.get_area_w();
        let area_h = ds.get_area_h();
        ds.set_area_grid_path(stretch_xy(&v.grid, area_w, area_h, 150.0).into());
        ds.set_area_layer_0(stretch_xy(&v.layers[0], area_w, area_h, 150.0).into());
        ds.set_area_layer_1(stretch_xy(&v.layers[1], area_w, area_h, 150.0).into());
        ds.set_area_layer_2(stretch_xy(&v.layers[2], area_w, area_h, 150.0).into());
        ds.set_area_layer_3(stretch_xy(&v.layers[3], area_w, area_h, 150.0).into());
        ds.set_area_y_top(v.y_top.into());
        ds.set_area_y_mid(v.y_mid.into());
        ds.set_area_y_bot(v.y_bot.into());
    }

    fn render_models(&mut self, ui: &MainWindow) {
        let v = parse_models_with_prefs(
            self.model_sources.as_ref(),
            &self.model_source,
            self.models_expanded,
            Some(self.model_sources_err.as_deref().unwrap_or("正在读取…")),
            &self.enabled_sources,
        );
        self.model_source_ids = v.source_ids;
        let idx = self
            .model_source_ids
            .iter()
            .position(|id| id == &self.model_source)
            .unwrap_or(0);
        if idx == 0 {
            self.model_source = "all".into();
        }
        let ds = DashState::get(ui);
        ds.set_models_status(v.status.into());
        ds.set_models_count_text(v.count_text.into());
        ds.set_models_notice(v.notice.into());
        ds.set_models_total_text(v.total_text.into());
        let labels: Vec<SharedString> = v.source_labels.into_iter().map(Into::into).collect();
        ds.set_model_source_labels(labels.as_slice().into());
        ds.set_model_source_index(idx as i32);
        ds.set_model_legend(v.legend.as_slice().into());
        ds.set_model_rows(v.rows.as_slice().into());
        ds.set_models_expanded(self.models_expanded);
        ds.set_models_total_count(v.total_count);
        ds.set_model_donut_0(v.donuts[0].as_str().into());
        ds.set_model_donut_1(v.donuts[1].as_str().into());
        ds.set_model_donut_2(v.donuts[2].as_str().into());
        ds.set_model_donut_3(v.donuts[3].as_str().into());
        ds.set_model_donut_4(v.donuts[4].as_str().into());
        ds.set_model_donut_5(v.donuts[5].as_str().into());
    }

    fn render_insight(&self, ui: &MainWindow) {
        let ds = DashState::get(ui);
        let v = self.insight.as_ref();
        ds.set_ins_status(dash_insight::status(v, self.insight_err.as_deref()).into());
        ds.set_ins_range(self.range.label().into());
        ds.set_rank_tab(self.rank_tab as i32);
        if let Some(v) = v {
            let (bars, peak) = dash_insight::hours(v);
            ds.set_ins_tiles(dash_insight::tiles(v).as_slice().into());
            ds.set_ins_hours(bars.as_slice().into());
            ds.set_ins_peak(peak.into());
            ds.set_rank_rows(dash_insight::ranks(v, self.rank_tab, &self.custom_prices, now_unix_secs() as f64).as_slice().into());
        }
    }

    fn render_heatmap(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
        let v = parse_heatmap_with_prefs(
            self.heatmap.as_ref(),
            self.hm_days,
            self.hm_metric,
            days_from_civil(y, m, d),
            Some(self.heatmap_err.as_deref().unwrap_or("正在读取…")),
            &self.enabled_sources,
        );
        let ds = DashState::get(ui);
        ds.set_hm_available(v.available);
        ds.set_hm_sub(v.sub.into());
        ds.set_hm_peak(v.peak.into());
        ds.set_hm_streak(v.streak.into());
        ds.set_hm_note(v.note.into());
        ds.set_hm_days(self.hm_days);
        ds.set_hm_metric(self.hm_metric);
        let (hm_w, hm_h) = (ds.get_hm_w(), ds.get_hm_h().max(32.0));
        ds.set_hm_lv0(stretch_xy(&v.levels[0], hm_w, hm_h, 96.0).into());
        ds.set_hm_lv1(stretch_xy(&v.levels[1], hm_w, hm_h, 96.0).into());
        ds.set_hm_lv2(stretch_xy(&v.levels[2], hm_w, hm_h, 96.0).into());
        ds.set_hm_lv3(stretch_xy(&v.levels[3], hm_w, hm_h, 96.0).into());
        ds.set_hm_lv4(stretch_xy(&v.levels[4], hm_w, hm_h, 96.0).into());
    }

    fn render_stream(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let s_name = if self.stream_agent.is_empty() {
            String::new()
        } else {
            app_short(&self.stream_agent)
        };
        let v = parse_stream(
            self.pulse.as_ref(),
            &self.stream_agent,
            &s_name,
            self.stream_expanded,
            off,
        );
        let ds = DashState::get(ui);
        ds.set_stream_agent_label(v.agent_label.into());
        ds.set_stream_meta(v.meta.into());
        ds.set_stream_empty(v.empty.into());
        ds.set_stream_rows(v.rows.as_slice().into());
        ds.set_stream_expanded(self.stream_expanded);
        ds.set_stream_total_count(v.total_count);
    }

    fn render_clock(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let v = format_clock(now_unix_secs(), &self.clock_tz, off);
        let ds = DashState::get(ui);
        ds.set_clock_time(v.time.into());
        ds.set_clock_week(v.week.into());
        ds.set_clock_date(v.date.into());
        ds.set_clock_tz_label(v.tz_label.into());
    }

    fn render_weather(&self, ui: &MainWindow) {
        let city = self.appearance.weather_city.as_str();
        let v = parse_weather(self.weather.as_ref(), city, self.weather_err.as_deref());
        let ds = DashState::get(ui);
        ds.set_weather_city(city.into());
        ds.set_weather_ok(v.ok);
        ds.set_weather_empty(v.empty.into());
        ds.set_weather_temp(v.temp.into());
        ds.set_weather_text(v.text.into());
        ds.set_weather_meta(v.meta.into());
        ds.set_weather_days(v.days.as_slice().into());
    }

    fn render_sysmon(&self, ui: &MainWindow) {
        let v = parse_sysmon(self.sysmon.as_ref(), self.sysmon_err.as_deref());
        let ds = DashState::get(ui);
        ds.set_sysmon_ok(v.ok);
        ds.set_sysmon_error(v.error.into());
        ds.set_sysmon_uptime(v.uptime.into());
        ds.set_sysmon_rows(v.rows.as_slice().into());
    }

    fn render_budget(&self, ui: &MainWindow) {
        let off = local_utc_offset_secs();
        let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
        let v = parse_budget_with_prefs(
            self.budget_today.as_ref(),
            self.budget_mtd.as_ref(),
            d,
            days_in_month(y, m),
            Some(self.budget_err.as_deref().unwrap_or("正在读取…")),
            &self.enabled_sources,
            self.budget,
            &self.custom_prices,
        );
        let ds = DashState::get(ui);
        ds.set_budget_ok(v.ok);
        ds.set_budget_badge(v.badge.into());
        ds.set_budget_today(v.today.into());
        ds.set_budget_month(v.month.into());
        ds.set_budget_forecast(v.forecast.into());
        ds.set_budget_avg(v.avg.into());
        ds.set_budget_note(v.note.into());
        let ps = DashPrefsState::get(ui);
        ps.set_budget_has(v.has_budget);
        ps.set_budget_over(v.over_budget);
        ps.set_budget_pct_text(v.pct_text.into());
    }

    fn render_all(&mut self, ui: &MainWindow) {
        self.apply_layout(ui);
        self.render_hero(ui);
        self.render_rate_vt(ui);
        self.render_kpis(ui);
        self.render_quota(ui);
        self.render_agent_filters(ui);
        self.render_agents(ui);
        self.render_area(ui);
        self.render_models(ui);
        self.render_heatmap(ui);
        self.render_stream(ui);
        self.render_ripple(ui);
        self.render_all_imgs(ui);
        self.render_clock(ui);
        self.render_weather(ui);
        self.render_sysmon(ui);
        self.render_budget(ui);
        self.render_prefs(ui);
    }
}

// ---------- Independent Async Fetchers ----------

fn spawn_pulse(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.pulse_busy.clone(), s.pulse_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.pulse = Some(demo_pulse());
        s.pulse_err = None;
        s.render_agent_filters(ui);
        s.render_hero(ui);
        s.render_rate_vt(ui);
        s.render_area(ui);
        s.render_stream(ui);
        s.render_ripple(ui);
        s.render_agents(ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, "/api/stats/pulse", 15);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            s.pulse = Some(v);
                            s.pulse_err = None;
                        }
                        Err(e) => {
                            s.pulse_err = Some(e.into());
                        }
                    }
                    s.render_hero(&ui);
                    s.render_rate_vt(&ui);
                    s.render_area(&ui);
                    s.render_stream(&ui);
                    s.render_ripple(&ui);
                    s.render_agents(&ui);
                }
            });
        });
    });
}

fn spawn_rate_series(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, range, gen_arc) = {
        let mut s = store.borrow_mut();
        if s.vt_range == 60 {
            s.rate_series = None;
            s.vt_loading = false;
            s.vt_error = None;
            s.render_rate_vt(ui);
            return;
        }
        s.vt_loading = true;
        s.vt_error = None;
        s.render_rate_vt(ui);
        (s.demo, s.port, s.vt_range, s.vt_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.rate_series = Some(demo_rate_series(range));
        s.vt_loading = false;
        s.vt_error = None;
        s.render_rate_vt(ui);
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, &format!("/api/stats/rate-series?range={range}"), 15);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    s.vt_loading = false;
                    match res {
                        Ok(v) => {
                            s.rate_series = Some(v);
                            s.vt_error = None;
                        }
                        Err(e) => {
                            s.rate_series = None;
                            s.vt_error = Some(e.into());
                        }
                    }
                    s.render_rate_vt(&ui);
                }
            });
        });
    });
}

fn model_sources_path(range: Range, now_secs: i64, offset_secs: i64) -> String {
    match range {
        Range::All => "/api/stats/model-sources".into(),
        Range::Today => format!(
            "/api/stats/model-sources?since={}",
            local_midnight_unix(now_secs, offset_secs)
        ),
        Range::Days7 => format!(
            "/api/stats/model-sources?since={}",
            (now_secs - 7 * 86_400).max(1)
        ),
        Range::Days30 => format!(
            "/api/stats/model-sources?since={}",
            (now_secs - 30 * 86_400).max(1)
        ),
        Range::Custom { .. } => format!("/api/stats/model-sources?{}", range.to_query_param()),
    }
}

fn spawn_model_sources(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, range, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.range, s.ms_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        let data = demo_model_sources();
        s.model_sources = Some(data.clone());
        s.model_sources_err = None;
        s.ms_range = Some(range);
        if range == Range::Today {
            s.budget_today = Some(data);
        }
        s.render_kpis(ui);
        s.render_models(ui);
        s.render_prefs(ui);
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let path = model_sources_path(range, now_unix_secs(), local_utc_offset_secs());
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, &path, 25);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            if range == Range::Today {
                                s.budget_today = Some(v.clone());
                                s.render_budget(&ui);
                            }
                            s.model_sources = Some(v);
                            s.ms_range = Some(range);
                            s.model_sources_err = None;
                        }
                        Err(e) => {
                            s.model_sources = None;
                            s.ms_range = None;
                            s.model_sources_err = Some(e.into());
                        }
                    }
                    s.render_kpis(&ui);
                    s.render_models(&ui);
                    s.render_prefs(&ui);
                }
            });
        });
    });
}

fn spawn_budget(store: &Rc<RefCell<DashStore>>, ui: &MainWindow, force: bool) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        if !force
            && s.budget_ts
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
            && s.budget_today.is_some()
            && s.budget_mtd.is_some()
        {
            return;
        }
        (s.demo, s.port, s.budget_busy.clone(), s.budget_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.budget_today = Some(demo_model_sources());
        s.budget_mtd = Some(demo_model_sources());
        s.budget_err = None;
        s.budget_ts = Some(Instant::now());
        s.render_budget(ui);
        s.render_pricing_rows(ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let now = now_unix_secs();
    let off = local_utc_offset_secs();
    let p_today = format!(
        "/api/stats/model-sources?since={}",
        local_midnight_unix(now, off)
    );
    let p_mtd = format!(
        "/api/stats/model-sources?since={}",
        local_month_start_unix(now, off)
    );
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let r_today = fetch_json(port, &p_today, 20);
        let r_mtd = fetch_json(port, &p_mtd, 25);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    s.budget_ts = Some(Instant::now());
                    match (&r_today, &r_mtd) {
                        (Err(e), Err(_)) => {
                            s.budget_err = Some((*e).into());
                        }
                        _ => {
                            s.budget_err = None;
                            if let Ok(v) = r_today {
                                s.budget_today = Some(v);
                            }
                            if let Ok(v) = r_mtd {
                                s.budget_mtd = Some(v);
                            }
                        }
                    }
                    s.render_budget(&ui);
                    s.render_pricing_rows(&ui);
                }
            });
        });
    });
}

/// Reading the session files takes a while the first time; until then the cards say how far it is and ask again.
fn spawn_insight(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, range, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.range, s.insight_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.insight = Some(dash_insight::demo());
        s.render_insight(ui);
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let path = model_sources_path(range, now_unix_secs(), local_utc_offset_secs()).replace("model-sources", "insight");
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, &path, 20);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            let again = ACTIVE_STORE.with(|slot| {
                let slot = slot.borrow();
                let st = slot.as_ref()?;
                let mut s = st.borrow_mut();
                s.insight_err = res.as_ref().err().map(|e| e.to_string());
                if let Ok(v) = res {
                    s.insight = Some(v);
                }
                s.render_insight(&ui);
                (s.insight.as_ref().is_some_and(|v| v["ready"] != true) && ui.get_page() == 0).then(|| st.clone())
            });
            if let Some(st) = again {
                let weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_secs(3), move || {
                    if let Some(ui) = weak.upgrade() {
                        spawn_insight(&st, &ui);
                    }
                });
            }
        });
    });
}

fn spawn_heatmap(store: &Rc<RefCell<DashStore>>, ui: &MainWindow, force: bool) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        if !force
            && s.heatmap.is_some()
            && s.heatmap_ts
                .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        (s.demo, s.port, s.hm_busy.clone(), s.hm_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.heatmap = Some(demo_heatmap());
        s.heatmap_err = None;
        s.heatmap_ts = Some(Instant::now());
        s.render_heatmap(ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, "/api/stats/daily-heatmap?days=365", 35);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            s.heatmap = Some(v);
                            s.heatmap_err = None;
                            s.heatmap_ts = Some(Instant::now());
                        }
                        Err(e) => {
                            s.heatmap_err = Some(e.into());
                        }
                    }
                    s.render_heatmap(&ui);
                }
            });
        });
    });
}

fn spawn_quota(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.quota_busy.clone(), s.quota_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.quota = Some(demo_quota());
        s.quota_err = None;
        s.render_quota(ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, "/api/quota/overview", 15);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            s.quota = Some(v);
                            s.quota_err = None;
                        }
                        Err(e) => {
                            s.quota_err = Some(e.into());
                        }
                    }
                    s.render_quota(&ui);
                }
            });
        });
    });
}

fn spawn_weather(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, city, gen_arc) = {
        let s = store.borrow();
        (
            s.demo,
            s.port,
            s.appearance.weather_city.clone(),
            s.weather_gen.clone(),
        )
    };
    if city.trim().is_empty() {
        let mut s = store.borrow_mut();
        s.weather = None;
        s.weather_err = None;
        s.render_weather(ui);
        return;
    }
    if demo {
        let mut s = store.borrow_mut();
        s.weather = Some(demo_weather());
        s.weather_err = None;
        s.render_weather(ui);
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let path = format!("/api/weather?city={}", url_encode(&city));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, &path, 12);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            s.weather = Some(v);
                            s.weather_err = None;
                        }
                        Err(e) => {
                            s.weather_err = Some(e.into());
                        }
                    }
                    s.render_weather(&ui);
                }
            });
        });
    });
}

fn spawn_sysmon(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.sysmon_busy.clone(), s.sysmon_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.sysmon = Some(demo_sysmon());
        s.sysmon_err = None;
        s.render_sysmon(ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, "/api/sysmon", 6);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(v) => {
                            s.sysmon = Some(v);
                            s.sysmon_err = None;
                        }
                        Err(e) => {
                            if s.sysmon.is_none() {
                                s.sysmon_err = Some(e.into());
                            }
                        }
                    }
                    s.render_sysmon(&ui);
                }
            });
        });
    });
}

fn spawn_appearance(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, busy, gen_arc) = {
        let s = store.borrow();
        (s.demo, s.port, s.appr_busy.clone(), s.appr_gen.clone())
    };
    if demo {
        let mut s = store.borrow_mut();
        s.appearance.weather_city = "示例城市".into();
        s.apply_layout(ui);
        drop(s);
        spawn_weather(store, ui);
        return;
    }
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = fetch_json(port, "/api/appearance", 10);
        busy.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            let st_opt = ACTIVE_STORE.with(|slot| slot.borrow().clone());
            if let Some(st) = st_opt {
                let (city_changed, to_decode) = {
                    let mut s = st.borrow_mut();
                    let mut jobs: Vec<(usize, String, Arc<AtomicU64>)> = Vec::new();
                    if let Ok(v) = res {
                        let parsed = parse_appearance_dashboard(&v);
                        let changed = parsed.weather_city != s.appearance.weather_city;
                        s.clock_tz = parsed.clock_timezone.clone();
                        s.clock_tz_idx = TZ_PRESETS
                            .iter()
                            .position(|(k, _)| *k == s.clock_tz)
                            .unwrap_or(0);
                        // Keep in-progress edit draft & baseline intact while editing layout.
                        if s.editing {
                            s.appearance.agents_order = parsed.agents_order;
                            s.appearance.agents_hidden = parsed.agents_hidden;
                            s.appearance.weather_city = parsed.weather_city;
                            s.appearance.clock_timezone = parsed.clock_timezone;
                            s.appearance.img_cards = parsed.img_cards.clone();
                        } else {
                            s.appearance = parsed.clone();
                        }
                        for i in 0..4 {
                            if s.img_busy[i] {
                                continue;
                            }
                            let next = &parsed.img_cards[i];
                            if next.img != s.img_cards[i].img {
                                s.img_cards[i] = next.clone();
                                s.img_decoded[i] = None;
                                if next.img.is_empty() {
                                    s.img_decode_gen[i].fetch_add(1, Ordering::AcqRel);
                                    s.img_status[i].clear();
                                    s.render_img_slot(&ui, i);
                                } else {
                                    s.img_status[i] = "加载图片中…".into();
                                    s.render_img_slot(&ui, i);
                                    jobs.push((i, next.img.clone(), s.img_decode_gen[i].clone()));
                                }
                            } else if next.fit != s.img_cards[i].fit {
                                s.img_cards[i].fit = next.fit.clone();
                                s.render_img_slot(&ui, i);
                            }
                        }
                        s.apply_layout(&ui);
                        s.render_agents(&ui);
                        s.render_clock(&ui);
                        s.render_weather(&ui);
                        (changed, jobs)
                    } else {
                        (false, jobs)
                    }
                };
                for (idx, data_url, gen_arc) in to_decode {
                    spawn_decode_img(&ui, idx, data_url, gen_arc);
                }
                if city_changed {
                    spawn_weather(&st, &ui);
                }
            }
        });
    });
}

fn spawn_decode_img(ui: &MainWindow, idx: usize, data_url: String, gen_arc: Arc<AtomicU64>) {
    let expected = gen_arc.fetch_add(1, Ordering::AcqRel) + 1;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = dash_cards::decode_image_data_url(&data_url);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            if gen_arc.load(Ordering::Acquire) != expected {
                return;
            }
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    match res {
                        Ok(rgba) => {
                            s.img_decoded[idx] = Some(rgba);
                            s.img_status[idx].clear();
                        }
                        Err(err) => {
                            s.img_decoded[idx] = None;
                            s.img_status[idx] = format!("图片不可用：{err}");
                        }
                    }
                    s.render_img_slot(&ui, idx);
                }
            });
        });
    });
}

fn save_layout_blocking(
    port: u16,
    base_sig: &dash_cards::LayoutSignature,
    order: &[&str],
    hidden: &[&str],
    sizes: &BTreeMap<String, (u8, u8)>,
) -> Result<Value, (String, Option<Value>)> {
    let agent = crate::settings::client(15);
    let fresh = match crate::settings::get_json(&agent, port, "/api/appearance") {
        Ok((200, v)) => v,
        Ok((st, v)) => {
            return Err((
                crate::settings::api_error_message(st, &v, "读取当前配置失败"),
                None,
            ));
        }
        Err(e) => return Err((e, None)),
    };
    let merged = match dash_cards::prepare_layout_save(&fresh, base_sig, order, hidden, sizes) {
        Ok(m) => m,
        Err(dash_cards::LayoutMergeError::Conflict) => {
            return Err((
                "布局已在别处修改，未覆盖；已重新读取最新布局".into(),
                Some(fresh),
            ));
        }
        Err(dash_cards::LayoutMergeError::Invalid(msg)) => {
            return Err((msg.into(), None));
        }
    };
    match crate::settings::post_json(&agent, port, "/api/appearance", &merged) {
        Ok((200, body)) if body["ok"].as_bool() != Some(false) => {}
        Ok((st, body)) => return Err((crate::settings::appearance_save_error(st, &body), None)),
        Err(e) => return Err((format!("保存失败：{e}"), None)),
    }
    let readback = match crate::settings::get_json(&agent, port, "/api/appearance") {
        Ok((200, v)) => v,
        Ok((st, v)) => {
            return Err((
                format!(
                    "保存回读失败：{}",
                    crate::settings::api_error_message(st, &v, "读取失败")
                ),
                None,
            ));
        }
        Err(e) => return Err((format!("保存回读失败：{e}"), None)),
    };
    dash_cards::verify_layout_readback(&readback, order, hidden, sizes)
        .map_err(|e| (e.to_owned(), None))?;
    Ok(readback)
}

fn spawn_save_layout(store: &Rc<RefCell<DashStore>>, ui: &MainWindow) {
    let (demo, port, base_sig, order, hidden, sizes) = {
        let mut s = store.borrow_mut();
        if !s.editing || s.edit_saving {
            return;
        }
        if s.demo {
            s.appearance.order = s.draft_order.clone();
            s.appearance.hidden = s.draft_hidden.clone();
            s.appearance.sizes = s.draft_sizes.clone();
            s.editing = false;
            s.drag_source.clear();
            s.drag_target.clear();
            s.card_rects.clear();
            let de = DashExtra::get(ui);
            de.set_editing(false);
            de.set_saving(false);
            de.set_drag_source("".into());
            de.set_drag_target("".into());
            de.set_edit_error("".into());
            de.set_edit_notice("示例模式：布局已更新（未写入本机配置）".into());
            s.apply_layout(ui);
            return;
        }
        s.edit_saving = true;
        let de = DashExtra::get(ui);
        de.set_saving(true);
        de.set_edit_error("".into());
        de.set_edit_notice("".into());
        (
            s.demo,
            s.port,
            s.edit_base_sig.clone(),
            s.draft_order.clone(),
            s.draft_hidden.clone(),
            s.draft_sizes.clone(),
        )
    };
    let _ = demo;
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let res = save_layout_blocking(port, &base_sig, &order, &hidden, &sizes);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    s.edit_saving = false;
                    let de = DashExtra::get(&ui);
                    de.set_saving(false);
                    match res {
                        Ok(readback) => {
                            let parsed = parse_appearance_dashboard(&readback);
                            s.appearance.order = parsed.order;
                            s.appearance.hidden = parsed.hidden;
                            s.appearance.sizes = parsed.sizes;
                            s.appearance.layout_sig = parsed.layout_sig;
                            s.editing = false;
                            s.drag_source.clear();
                            s.drag_target.clear();
                            s.card_rects.clear();
                            de.set_editing(false);
                            de.set_drag_source("".into());
                            de.set_drag_target("".into());
                            de.set_edit_error("".into());
                            de.set_edit_notice("布局已保存".into());
                            s.apply_layout(&ui);
                        }
                        Err((reason, Some(fresh))) => {
                            let parsed = parse_appearance_dashboard(&fresh);
                            s.appearance.order = parsed.order.clone();
                            s.appearance.hidden = parsed.hidden.clone();
                            s.appearance.sizes = parsed.sizes.clone();
                            s.appearance.layout_sig = parsed.layout_sig.clone();
                            s.draft_order = parsed.order;
                            s.draft_hidden = parsed.hidden;
                            s.draft_sizes = parsed.sizes;
                            s.edit_base_sig = parsed.layout_sig;
                            s.drag_source.clear();
                            s.drag_target.clear();
                            s.card_rects.clear();
                            de.set_drag_source("".into());
                            de.set_drag_target("".into());
                            de.set_edit_error(reason.into());
                            s.apply_layout(&ui);
                        }
                        Err((reason, None)) => {
                            de.set_edit_error(reason.into());
                        }
                    }
                }
            });
        });
    });
}

#[derive(Clone, Copy)]
enum ImgAction {
    Pick,
    CycleFit,
    Remove,
}

enum ImgOutcome {
    Cancelled,
    Saved(Option<(dash_cards::ImgCardConfig, Option<dash_cards::DecodedRgba>)>),
    Failed(String),
}

fn persist_img_card(
    port: u16,
    slot_id: &str,
    card: Option<&dash_cards::ImgCardConfig>,
) -> Result<(), String> {
    let agent = crate::settings::client(20);
    let fresh = match crate::settings::get_json(&agent, port, "/api/appearance") {
        Ok((200, v)) => v,
        Ok((st, v)) => {
            return Err(crate::settings::api_error_message(st, &v, "读取当前配置失败"));
        }
        Err(e) => return Err(e),
    };
    let merged = dash_cards::prepare_img_card_save(&fresh, slot_id, card).map_err(str::to_owned)?;
    match crate::settings::post_json(&agent, port, "/api/appearance", &merged) {
        Ok((200, body)) if body["ok"].as_bool() != Some(false) => {}
        Ok((st, body)) => return Err(crate::settings::appearance_save_error(st, &body)),
        Err(e) => return Err(format!("保存失败：{e}")),
    }
    let readback = match crate::settings::get_json(&agent, port, "/api/appearance") {
        Ok((200, v)) => v,
        Ok((st, v)) => {
            return Err(format!(
                "保存回读失败：{}",
                crate::settings::api_error_message(st, &v, "读取失败")
            ));
        }
        Err(e) => return Err(format!("保存回读失败：{e}")),
    };
    dash_cards::verify_img_card_readback(&readback, slot_id, card).map_err(str::to_owned)
}

fn run_img_action_blocking(
    demo: bool,
    port: u16,
    slot_id: &str,
    current_cfg: &dash_cards::ImgCardConfig,
    action: ImgAction,
    picker_busy: &AtomicBool,
) -> ImgOutcome {
    let payload: Option<(dash_cards::ImgCardConfig, Option<dash_cards::DecodedRgba>)> = match action
    {
        ImgAction::Pick => {
            let picked = dash_cards::pick_image_file_blocking();
            picker_busy.store(false, Ordering::Release);
            let path = match picked {
                Ok(Some(p)) => p,
                Ok(None) => return ImgOutcome::Cancelled,
                Err(e) => return ImgOutcome::Failed(e),
            };
            let meta = match std::fs::metadata(&path) {
                Ok(m) => m,
                Err(_) => return ImgOutcome::Failed("无法读取所选图片文件".into()),
            };
            if meta.len() > dash_cards::MAX_IMG_FILE_BYTES as u64 {
                return ImgOutcome::Failed("图片体积超过 20 MB 上限".into());
            }
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(_) => return ImgOutcome::Failed("读取图片文件失败".into()),
            };
            let fname = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            let data_url = match dash_cards::compress_image_bytes(&bytes, fname) {
                Ok(u) => u,
                Err(e) => return ImgOutcome::Failed(e),
            };
            let decoded = match dash_cards::decode_image_data_url(&data_url) {
                Ok(d) => d,
                Err(e) => return ImgOutcome::Failed(e),
            };
            let fit = dash_cards::normalize_fit(&current_cfg.fit).to_owned();
            Some((dash_cards::ImgCardConfig { img: data_url, fit }, Some(decoded)))
        }
        ImgAction::CycleFit => {
            if current_cfg.img.is_empty() {
                return ImgOutcome::Cancelled;
            }
            let next_fit = dash_cards::next_img_fit(&current_cfg.fit).to_owned();
            Some((
                dash_cards::ImgCardConfig {
                    img: current_cfg.img.clone(),
                    fit: next_fit,
                },
                None,
            ))
        }
        ImgAction::Remove => None,
    };
    if !demo {
        let save_cfg = payload.as_ref().map(|(c, _)| c);
        if let Err(err) = persist_img_card(port, slot_id, save_cfg) {
            return ImgOutcome::Failed(err);
        }
    }
    ImgOutcome::Saved(payload)
}

fn spawn_img_action(
    store: &Rc<RefCell<DashStore>>,
    ui: &MainWindow,
    slot_id: String,
    action: ImgAction,
) {
    let Some(idx) = dash_cards::img_slot_index(&slot_id) else {
        return;
    };
    let (demo, port, current_cfg, picker_busy) = {
        let mut s = store.borrow_mut();
        if s.editing || s.img_busy[idx] {
            return;
        }
        if matches!(action, ImgAction::Pick) && s.img_picker_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        s.img_busy[idx] = true;
        s.img_status[idx] = match action {
            ImgAction::Pick => "等待选择图片…",
            ImgAction::CycleFit => "正在保存填充方式…",
            ImgAction::Remove => "正在移除图片…",
        }
        .into();
        s.render_img_slot(ui, idx);
        (
            s.demo,
            s.port,
            s.img_cards[idx].clone(),
            s.img_picker_busy.clone(),
        )
    };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let outcome =
            run_img_action_blocking(demo, port, &slot_id, &current_cfg, action, &picker_busy);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ACTIVE_STORE.with(|slot| {
                if let Some(st) = slot.borrow().as_ref() {
                    let mut s = st.borrow_mut();
                    s.img_busy[idx] = false;
                    // Only a saved change may discard a decode still in flight; a cancelled pick must not.
                    if matches!(
                        outcome,
                        ImgOutcome::Saved(None) | ImgOutcome::Saved(Some((_, Some(_))))
                    ) {
                        s.img_decode_gen[idx].fetch_add(1, Ordering::AcqRel);
                    }
                    match outcome {
                        ImgOutcome::Cancelled => {
                            let loading =
                                !s.img_cards[idx].img.is_empty() && s.img_decoded[idx].is_none();
                            s.img_status[idx] = if loading { "加载图片中…".into() } else { String::new() };
                        }
                        ImgOutcome::Failed(err) => {
                            s.img_status[idx] = err;
                        }
                        ImgOutcome::Saved(Some((cfg, decoded_opt))) => {
                            s.img_cards[idx] = cfg.clone();
                            s.appearance.img_cards[idx] = cfg;
                            if let Some(rgba) = decoded_opt {
                                s.img_decoded[idx] = Some(rgba);
                            }
                            s.img_status[idx] = if s.demo {
                                "示例模式：已更新预览（未写入本机配置）".into()
                            } else {
                                String::new()
                            };
                        }
                        ImgOutcome::Saved(None) => {
                            let empty = dash_cards::ImgCardConfig {
                                img: String::new(),
                                fit: "contain".into(),
                            };
                            s.img_cards[idx] = empty.clone();
                            s.appearance.img_cards[idx] = empty;
                            s.img_decoded[idx] = None;
                            s.img_status[idx] = if s.demo {
                                "示例模式：已移除预览".into()
                            } else {
                                String::new()
                            };
                        }
                    }
                    s.render_img_slot(&ui, idx);
                }
            });
        });
    });
}

fn install_extra_callbacks(ui: &MainWindow, store: &Rc<RefCell<DashStore>>) {
    let de = DashExtra::get(ui);

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_enter_edit(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if s.editing {
                return;
            }
            s.draft_order = s.appearance.order.clone();
            s.draft_hidden = s.appearance.hidden.clone();
            s.draft_sizes = s.appearance.sizes.clone();
            s.edit_base_sig = s.appearance.layout_sig.clone();
            s.editing = true;
            s.edit_saving = false;
            s.drag_source.clear();
            s.drag_target.clear();
            s.card_rects.clear();
            DashStore::clear_hovers(&u);
            let de = DashExtra::get(&u);
            de.set_editing(true);
            de.set_saving(false);
            de.set_drag_source("".into());
            de.set_drag_target("".into());
            de.set_edit_notice("".into());
            de.set_edit_error("".into());
            s.apply_layout(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_cancel_edit(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if s.edit_saving {
                return;
            }
            s.editing = false;
            s.drag_source.clear();
            s.drag_target.clear();
            s.card_rects.clear();
            let de = DashExtra::get(&u);
            de.set_editing(false);
            de.set_drag_source("".into());
            de.set_drag_target("".into());
            de.set_edit_error("".into());
            s.apply_layout(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_save_edit(move || {
        if let Some(u) = w.upgrade() {
            spawn_save_layout(&st, &u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_move_card(move |kind, delta| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if s.editing
                && !s.edit_saving
                && dash_cards::move_card_relative(&mut s.draft_order, kind.as_str(), delta)
            {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_resize_card(move |kind, dw, dh| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if s.editing
                && !s.edit_saving
                && dash_cards::resize_card_delta(&mut s.draft_sizes, kind.as_str(), dw, dh)
            {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_set_card_size(move |kind, width, height| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if s.editing
                && !s.edit_saving
                && dash_cards::set_card_size(&mut s.draft_sizes, kind.as_str(), width, height)
            {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_hide_card(move |kind| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if !s.editing || s.edit_saving {
                return;
            }
            let mut order = std::mem::take(&mut s.draft_order);
            let mut hidden = std::mem::take(&mut s.draft_hidden);
            let changed = dash_cards::hide_card(&mut order, &mut hidden, kind.as_str());
            s.draft_order = order;
            s.draft_hidden = hidden;
            if changed {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_add_card(move |kind| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if !s.editing || s.edit_saving {
                return;
            }
            let mut order = std::mem::take(&mut s.draft_order);
            let mut hidden = std::mem::take(&mut s.draft_hidden);
            let changed = dash_cards::add_card(&mut order, &mut hidden, kind.as_str());
            s.draft_order = order;
            s.draft_hidden = hidden;
            if changed {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let st = store.clone();
    de.on_report_card_rect(move |kind, x, y, width, height| {
        if let Ok(mut s) = st.try_borrow_mut() {
            if s.editing {
                s.card_rects.insert(
                    kind.to_string(),
                    dash_cards::CardRect {
                        x,
                        y,
                        w: width,
                        h: height,
                    },
                );
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_begin_drag(move |kind| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if !s.editing || s.edit_saving {
                return;
            }
            s.drag_source = kind.to_string();
            s.drag_target.clear();
            let de = DashExtra::get(&u);
            de.set_drag_source(kind);
            de.set_drag_target("".into());
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_drag_move(move |px, py| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            if !s.editing || s.edit_saving || s.drag_source.is_empty() {
                return;
            }
            let hit = dash_cards::hit_test_card(&s.card_rects, px, py, &s.drag_source)
                .unwrap_or_default();
            if hit != s.drag_target {
                s.drag_target = hit.clone();
                DashExtra::get(&u).set_drag_target(hit.into());
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_end_drag(move |commit| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            let src = std::mem::take(&mut s.drag_source);
            let dst = std::mem::take(&mut s.drag_target);
            let de = DashExtra::get(&u);
            de.set_drag_source("".into());
            de.set_drag_target("".into());
            if commit
                && s.editing
                && !s.edit_saving
                && !src.is_empty()
                && !dst.is_empty()
                && dash_cards::move_card_to(&mut s.draft_order, &src, &dst)
            {
                s.card_rects.clear();
                s.apply_layout(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_pick_image(move |slot_id| {
        if let Some(u) = w.upgrade() {
            spawn_img_action(&st, &u, slot_id.to_string(), ImgAction::Pick);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_cycle_image_fit(move |slot_id| {
        if let Some(u) = w.upgrade() {
            spawn_img_action(&st, &u, slot_id.to_string(), ImgAction::CycleFit);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_remove_image(move |slot_id| {
        if let Some(u) = w.upgrade() {
            spawn_img_action(&st, &u, slot_id.to_string(), ImgAction::Remove);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_ripple_resized(move || {
        if let (Some(u), Ok(mut s)) = (w.upgrade(), st.try_borrow_mut()) {
            s.render_ripple(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_hover_area(move |mx, width| {
        if let (Some(u), Ok(s)) = (w.upgrade(), st.try_borrow()) {
            let de = DashExtra::get(&u);
            if s.editing {
                de.set_area_tip_show(false);
                return;
            }
            let off = local_utc_offset_secs();
            let (_, _, _, hh, ..) = split_timestamp(now_unix_secs(), off);
            match dash_cards::format_area_tooltip(
                s.pulse.as_ref(),
                s.area_day,
                s.area_mode,
                s.area_show,
                &s.area_agent,
                hh as usize,
                f64::from(mx),
                f64::from(width),
            ) {
                Some((sx, title, body)) => {
                    de.set_area_tip_x(sx);
                    de.set_area_tip_title(title.into());
                    de.set_area_tip_body(body.into());
                    de.set_area_tip_show(true);
                }
                None => de.set_area_tip_show(false),
            }
        }
    });

    let w = ui.as_weak();
    de.on_leave_area(move || {
        if let Some(u) = w.upgrade() {
            DashExtra::get(&u).set_area_tip_show(false);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_hover_vt(move |mx, width| {
        if let (Some(u), Ok(s)) = (w.upgrade(), st.try_borrow()) {
            let de = DashExtra::get(&u);
            if s.editing {
                de.set_vt_tip_show(false);
                return;
            }
            match dash_cards::format_vt_tooltip(
                s.pulse.as_ref(),
                s.rate_series.as_ref(),
                s.vt_range,
                s.vt_mode,
                &s.vt_model,
                local_utc_offset_secs(),
                f64::from(mx),
                f64::from(width),
            ) {
                Some((sx, title, body)) => {
                    de.set_vt_tip_x(sx);
                    de.set_vt_tip_title(title.into());
                    de.set_vt_tip_body(body.into());
                    de.set_vt_tip_show(true);
                }
                None => de.set_vt_tip_show(false),
            }
        }
    });

    let w = ui.as_weak();
    de.on_leave_vt(move || {
        if let Some(u) = w.upgrade() {
            DashExtra::get(&u).set_vt_tip_show(false);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_hover_hm(move |mx, my, width, height| {
        if let (Some(u), Ok(s)) = (w.upgrade(), st.try_borrow()) {
            let de = DashExtra::get(&u);
            if s.editing {
                de.set_hm_tip_show(false);
                return;
            }
            let off = local_utc_offset_secs();
            let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
            match dash_cards::format_heatmap_tooltip(
                s.heatmap.as_ref(),
                s.hm_days,
                s.hm_metric,
                days_from_civil(y, m, d),
                f64::from(mx),
                f64::from(my),
                f64::from(width),
                f64::from(height),
            ) {
                Some((cx, cy, title, body)) => {
                    de.set_hm_tip_x(cx);
                    de.set_hm_tip_y(cy);
                    de.set_hm_tip_title(title.into());
                    de.set_hm_tip_body(body.into());
                    de.set_hm_tip_show(true);
                }
                None => de.set_hm_tip_show(false),
            }
        }
    });

    let w = ui.as_weak();
    de.on_leave_hm(move || {
        if let Some(u) = w.upgrade() {
            DashExtra::get(&u).set_hm_tip_show(false);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_hover_ripple(move |mx, width| {
        if let (Some(u), Ok(s)) = (w.upgrade(), st.try_borrow()) {
            let de = DashExtra::get(&u);
            if s.editing {
                de.set_ripple_tip_show(false);
                return;
            }
            let w_f64 = f64::from(width);
            let hit = dash_cards::ripple_nearest_from_x(
                f64::from(mx),
                &s.ripple_view.points,
                s.ripple_view.now_secs,
                w_f64,
                dash_cards::RIPPLE_TOLERANCE_PX,
            );
            if let Some(pt) = hit.and_then(|i| s.ripple_view.points.get(i)) {
                let (title, body) = dash_cards::format_ripple_tooltip(pt, local_utc_offset_secs());
                let sx = dash_cards::ripple_x(pt.ts, s.ripple_view.now_secs, w_f64) as f32;
                de.set_ripple_tip_x(sx);
                de.set_ripple_tip_title(title.into());
                de.set_ripple_tip_body(body.into());
                de.set_ripple_tip_show(true);
            } else {
                de.set_ripple_tip_show(false);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    de.on_pick_ripple_agent(move || {
        if let Some(u) = w.upgrade() {
            let idx = DashExtra::get(&u).get_ripple_agent_index();
            let mut s = st.borrow_mut();
            s.ripple_agent = s
                .agent_filter_keys
                .get(idx.max(0) as usize)
                .cloned()
                .unwrap_or_default();
            s.render_ripple(&u);
            DashStore::clear_hovers(&u);
        }
    });

    let w = ui.as_weak();
    de.on_leave_ripple(move || {
        if let Some(u) = w.upgrade() {
            DashExtra::get(&u).set_ripple_tip_show(false);
        }
    });
}

// ---------- Public Controller Attached from main.rs ----------

pub struct Controller {
    store: Rc<RefCell<DashStore>>,
    pulse_timer: Timer,
    clock_timer: Timer,
    sysmon_timer: Timer,
}

impl Controller {
    fn start_timers(&self, ui: &MainWindow) {
        let weak = ui.as_weak();
        let st = self.store.clone();
        self.pulse_timer
            .start(TimerMode::Repeated, Duration::from_secs(30), move || {
                if let Some(u) = weak.upgrade() {
                    if u.get_page() == 0 && window_visible(&u) {
                        spawn_pulse(&st, &u);
                        if st.borrow().vt_range != 60 {
                            spawn_rate_series(&st, &u);
                        }
                    }
                }
            });

        let weak = ui.as_weak();
        let st = self.store.clone();
        self.clock_timer
            .start(TimerMode::Repeated, Duration::from_secs(1), move || {
                if let Some(u) = weak.upgrade() {
                    if u.get_page() == 0 && window_visible(&u) {
                        st.borrow().render_clock(&u);
                    }
                }
            });

        let is_demo = self.store.borrow().demo;
        if !is_demo {
            let weak = ui.as_weak();
            let st = self.store.clone();
            self.sysmon_timer
                .start(TimerMode::Repeated, Duration::from_secs(5), move || {
                    if let Some(u) = weak.upgrade() {
                        if u.get_page() == 0 && window_visible(&u) {
                            spawn_sysmon(&st, &u);
                        }
                    }
                });
        }
    }

    fn stop_timers(&self) {
        self.pulse_timer.stop();
        self.clock_timer.stop();
        self.sysmon_timer.stop();
        if let Ok(mut s) = self.store.try_borrow_mut() {
            s.morph.pause();
        }
        // Requests in flight still fill the cache; dropping them left cards empty after a quick return.
    }

    pub fn refresh(&self, ui: &MainWindow) {
        if ui.get_page() != 0 {
            return;
        }
        spawn_appearance(&self.store, ui);
        spawn_pulse(&self.store, ui);
        if self.store.borrow().vt_range != 60 {
            spawn_rate_series(&self.store, ui);
        }
        spawn_model_sources(&self.store, ui);
        spawn_budget(&self.store, ui, true);
        spawn_heatmap(&self.store, ui, true);
        spawn_insight(&self.store, ui);
        spawn_quota(&self.store, ui);
        spawn_sysmon(&self.store, ui);
        if !self.store.borrow().appearance.weather_city.is_empty() {
            spawn_weather(&self.store, ui);
        }
    }

    pub fn on_page_changed(&self, ui: &MainWindow, page: i32) {
        if page == 0 {
            self.store.borrow().render_clock(ui);
            self.start_timers(ui);
            spawn_pulse(&self.store, ui);
            spawn_sysmon(&self.store, ui);
            if self.store.borrow().model_sources.is_none() {
                spawn_model_sources(&self.store, ui);
            }
            if self.store.borrow().heatmap.is_none() {
                spawn_heatmap(&self.store, ui, false);
            }
            if self.store.borrow().quota.is_none() {
                spawn_quota(&self.store, ui);
            }
            spawn_budget(&self.store, ui, false);
            spawn_insight(&self.store, ui);
        } else {
            self.stop_timers();
            DashStore::clear_hovers(ui);
        }
    }

    pub fn on_range_changed(&self, ui: &MainWindow, range: Range) {
        {
            let mut s = self.store.borrow_mut();
            s.range = range;
            if !range.is_custom() {
                s.custom_error.clear();
                s.custom_summary.clear();
            }
            s.render_prefs(ui);
        }
        if ui.get_page() == 0 {
            spawn_model_sources(&self.store, ui);
            spawn_insight(&self.store, ui);
        }
    }
}

pub fn on_tools_loaded(ui: &MainWindow, range: Range, tools: &[Tool]) {
    ACTIVE_STORE.with(|slot| {
        if let Some(st) = slot.borrow().as_ref() {
            let mut s = st.borrow_mut();
            s.tools = tools.to_vec();
            s.tools_range = Some(range);
            s.render_agent_filters(ui);
            s.render_agents(ui);
            s.render_kpis(ui);
        }
    });
}

pub fn install(
    ui: &MainWindow,
    port: u16,
    demo: bool,
    persist: bool,
    layout: Rc<RefCell<theme::Layout>>,
    on_range_selected: Rc<dyn Fn(&MainWindow, Range)>,
) -> Rc<Controller> {
    let store = Rc::new(RefCell::new(DashStore::new(port, demo, persist, layout)));
    ACTIVE_STORE.with(|slot| *slot.borrow_mut() = Some(store.clone()));
    store.borrow_mut().render_all(ui);

    let ds = DashState::get(ui);
    let ps = DashPrefsState::get(ui);

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_toggle_custom(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.custom_open = !s.custom_open;
            if s.custom_open {
                s.sources_open = false;
                s.pricing_open = false;
                if s.custom_start.trim().is_empty() {
                    s.custom_start = default_today_start_str();
                }
                s.custom_error.clear();
                s.render_custom_inputs(&u);
            }
            s.render_prefs(&u);
        }
    });

    let (w, st, cb) = (ui.as_weak(), store.clone(), on_range_selected.clone());
    ps.on_apply_custom(move |start, end| {
        if let Some(u) = w.upgrade() {
            let start_s = start.to_string();
            let end_s = end.to_string();
            match dash_prefs::parse_custom_range(&start_s, &end_s) {
                Ok(range) => {
                    {
                        let mut s = st.borrow_mut();
                        s.custom_start = start_s.trim().to_owned();
                        s.custom_end = end_s.trim().to_owned();
                        s.custom_error.clear();
                        s.custom_summary = dash_prefs::format_custom_summary(&start_s, &end_s);
                        s.custom_open = false;
                        s.render_prefs(&u);
                    }
                    cb(&u, range);
                }
                Err(msg) => {
                    let mut s = st.borrow_mut();
                    s.custom_start = start_s;
                    s.custom_end = end_s;
                    s.custom_error = msg.to_owned();
                    s.render_prefs(&u);
                }
            }
        }
    });

    let (w, st, cb) = (ui.as_weak(), store.clone(), on_range_selected.clone());
    ps.on_clear_custom(move || {
        if let Some(u) = w.upgrade() {
            {
                let mut s = st.borrow_mut();
                s.custom_start = default_today_start_str();
                s.custom_end.clear();
                s.custom_error.clear();
                s.custom_summary.clear();
                s.custom_open = false;
                s.render_custom_inputs(&u);
                s.render_prefs(&u);
            }
            cb(&u, Range::Today);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_cal_shift_month(move |delta| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            let (ny, nm) = dash_prefs::shift_year_month(s.cal_year, s.cal_month, delta);
            s.cal_year = ny;
            s.cal_month = nm;
            s.render_custom_inputs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_cal_select_target(move |tgt| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.cal_target = i32::from(tgt != 0);
            s.render_custom_inputs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_cal_pick_day(move |day| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            let d = day.to_string();
            if s.cal_target == 0 {
                let (_, sh) = dash_prefs::split_date_hour(&s.custom_start)
                    .unwrap_or_else(|| (String::new(), 0));
                s.custom_start = format!("{d} {sh:02}:00");
                if !s.custom_end.is_empty() {
                    if let Some((ed, eh)) = dash_prefs::split_date_hour(&s.custom_end) {
                        if ed < d {
                            s.custom_end = format!("{d} {eh:02}:00");
                        }
                    }
                }
                s.cal_target = 1;
            } else {
                let (sd, sh) = dash_prefs::split_date_hour(&s.custom_start)
                    .unwrap_or_else(|| (d.clone(), 0));
                let eh = dash_prefs::split_date_hour(&s.custom_end)
                    .map(|(_, h)| h)
                    .unwrap_or(23);
                if d < sd {
                    s.custom_start = format!("{d} {sh:02}:00");
                    s.custom_end = format!("{sd} {eh:02}:00");
                } else {
                    s.custom_end = format!("{d} {eh:02}:00");
                }
            }
            s.custom_error.clear();
            s.render_custom_inputs(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_cal_pick_hour(move |hh| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            let h = hh.clamp(0, 23) as u32;
            if s.cal_target == 0 {
                let (sd, _) = dash_prefs::split_date_hour(&s.custom_start)
                    .unwrap_or_else(|| (default_today_start_str()[..10].to_owned(), 0));
                s.custom_start = format!("{sd} {h:02}:00");
            } else {
                let off = local_utc_offset_secs();
                let (y, m, d, ..) = split_timestamp(now_unix_secs(), off);
                let def_d = format!("{y:04}-{m:02}-{d:02}");
                let (ed, _) =
                    dash_prefs::split_date_hour(&s.custom_end).unwrap_or((def_d, h));
                s.custom_end = format!("{ed} {h:02}:00");
            }
            s.custom_error.clear();
            s.render_custom_inputs(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_cal_set_end_now(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.custom_end.clear();
            s.cal_target = 0;
            s.custom_error.clear();
            s.render_custom_inputs(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st, cb) = (ui.as_weak(), store.clone(), on_range_selected);
    ps.on_cal_apply_preset(move |hours| {
        if let Some(u) = w.upgrade() {
            let h = i64::from(hours.max(1));
            let off = local_utc_offset_secs();
            let start_unix = now_unix_secs() - h * 3600;
            let (y, m, d, hh, ..) = split_timestamp(start_unix, off);
            let start_s = format!("{y:04}-{m:02}-{d:02} {hh:02}:00");
            if let Ok(range) = dash_prefs::parse_custom_range(&start_s, "") {
                {
                    let mut s = st.borrow_mut();
                    s.cal_year = y;
                    s.cal_month = m;
                    s.custom_start = start_s.clone();
                    s.custom_end.clear();
                    s.custom_error.clear();
                    s.custom_summary = format!("最近 {h} 小时（{start_s} 起）");
                    s.custom_open = false;
                    s.render_custom_inputs(&u);
                    s.render_prefs(&u);
                }
                cb(&u, range);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_toggle_sources_open(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.sources_open = !s.sources_open;
            if s.sources_open {
                s.custom_open = false;
                s.pricing_open = false;
            }
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_toggle_source(move |id| {
        if let Some(u) = w.upgrade() {
            let key = id.to_string();
            if !dash_prefs::is_known_source(&key) {
                return;
            }
            let mut s = st.borrow_mut();
            if !s.enabled_sources.remove(&key) {
                s.enabled_sources.insert(key);
            }
            s.save_prefs();
            s.render_agents(&u);
            s.render_kpis(&u);
            s.render_models(&u);
            s.render_heatmap(&u);
            s.render_budget(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_set_all_sources(move |all| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.enabled_sources = if all {
                dash_prefs::default_sources()
            } else {
                BTreeSet::new()
            };
            s.save_prefs();
            s.render_agents(&u);
            s.render_kpis(&u);
            s.render_models(&u);
            s.render_heatmap(&u);
            s.render_budget(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_toggle_budget_open(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.budget_open = !s.budget_open;
            s.budget_error.clear();
            let input = s
                .budget
                .map(|b| format!("{b:.2}").trim_end_matches('0').trim_end_matches('.').to_owned())
                .unwrap_or_default();
            DashPrefsState::get(&u).set_budget_input(input.into());
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_save_budget(move |raw| {
        if let Some(u) = w.upgrade() {
            match dash_prefs::parse_budget_input(raw.as_str()) {
                Ok(val) => {
                    let mut s = st.borrow_mut();
                    s.budget = val;
                    s.budget_error.clear();
                    s.budget_open = false;
                    s.save_prefs();
                    s.render_budget(&u);
                    s.render_prefs(&u);
                }
                Err(msg) => {
                    let mut s = st.borrow_mut();
                    s.budget_error = msg.to_owned();
                    s.render_prefs(&u);
                }
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_clear_budget(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.budget = None;
            s.budget_error.clear();
            s.budget_open = false;
            DashPrefsState::get(&u).set_budget_input(Default::default());
            s.save_prefs();
            s.render_budget(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_toggle_pricing_open(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.pricing_open = !s.pricing_open;
            if s.pricing_open {
                s.custom_open = false;
                s.sources_open = false;
                s.pricing_error.clear();
            }
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_filter_pricing(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.pricing_query = DashPrefsState::get(&u).get_pricing_query().to_string();
            s.render_pricing_rows(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_save_price(move |model, inp, out, hit| {
        if let Some(u) = w.upgrade() {
            let key = model.trim().to_owned();
            if key.is_empty() {
                return;
            }
            match dash_prefs::parse_price_row(inp.as_str(), out.as_str(), hit.as_str()) {
                Ok(price) => {
                    let mut s = st.borrow_mut();
                    s.custom_prices.insert(key, price);
                    s.pricing_error.clear();
                    s.save_prefs();
                    s.render_kpis(&u);
                    s.render_budget(&u);
                    s.render_prefs(&u);
                }
                Err(msg) => {
                    let mut s = st.borrow_mut();
                    s.pricing_error = format!("{key}：{msg}");
                    s.render_prefs(&u);
                }
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ps.on_reset_price(move |model| {
        if let Some(u) = w.upgrade() {
            let key = model.trim().to_owned();
            let mut s = st.borrow_mut();
            s.custom_prices.remove(&key);
            s.pricing_error.clear();
            s.save_prefs();
            s.render_kpis(&u);
            s.render_budget(&u);
            s.render_prefs(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_toggle_hero_unit(move |per_min| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.hero_per_min = per_min;
            s.render_hero(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_vt_range(move |range| {
        if let Some(u) = w.upgrade() {
            if !matches!(range, 60 | 180 | 360 | 720 | 1440) {
                return;
            }
            {
                let mut s = st.borrow_mut();
                if s.vt_range == range {
                    return;
                }
                s.vt_range = range;
                s.rate_series = None;
            }
            spawn_rate_series(&st, &u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_vt_mode(move |mode| {
        if let Some(u) = w.upgrade() {
            if !(0..=2).contains(&mode) {
                return;
            }
            let mut s = st.borrow_mut();
            s.vt_mode = mode;
            s.render_rate_vt(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_pick_vt_model(move || {
        if let Some(u) = w.upgrade() {
            let idx = DashState::get(&u).get_vt_model_index();
            let mut s = st.borrow_mut();
            s.vt_model = if idx <= 0 {
                String::new()
            } else {
                s.vt_models.get(idx as usize).cloned().unwrap_or_default()
            };
            s.render_rate_vt(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_pick_area_agent(move || {
        if let Some(u) = w.upgrade() {
            let idx = DashState::get(&u).get_area_agent_index();
            let mut s = st.borrow_mut();
            s.area_agent = s
                .agent_filter_keys
                .get(idx.max(0) as usize)
                .cloned()
                .unwrap_or_default();
            s.render_area(&u);
            DashStore::clear_hovers(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_pick_stream_agent(move || {
        if let Some(u) = w.upgrade() {
            let idx = DashState::get(&u).get_stream_agent_index();
            let mut s = st.borrow_mut();
            s.stream_agent = s
                .agent_filter_keys
                .get(idx.max(0) as usize)
                .cloned()
                .unwrap_or_default();
            s.render_stream(&u);
            DashStore::clear_hovers(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_area_day(move |day| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.area_day = i32::from(day != 0);
            s.render_area(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_area_mode(move |mode| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.area_mode = i32::from(mode != 0);
            s.render_area(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_toggle_area_series(move |idx| {
        if let Some(u) = w.upgrade() {
            if let Ok(i) = usize::try_from(idx) {
                if i < 4 {
                    let mut s = st.borrow_mut();
                    s.area_show[i] = !s.area_show[i];
                    s.render_area(&u);
                }
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_pick_model_source(move || {
        if let Some(u) = w.upgrade() {
            let idx = DashState::get(&u).get_model_source_index();
            let mut s = st.borrow_mut();
            s.model_source = s
                .model_source_ids
                .get(idx.max(0) as usize)
                .cloned()
                .unwrap_or_else(|| "all".into());
            s.models_expanded = false;
            s.render_models(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_toggle_models_expanded(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.models_expanded = !s.models_expanded;
            s.render_models(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_rank_tab(move |t| {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.rank_tab = t.clamp(0, 4) as usize;
            s.render_insight(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_hm_days(move |d| {
        if let Some(u) = w.upgrade() {
            if matches!(d, 90 | 180 | 365) {
                let mut s = st.borrow_mut();
                s.hm_days = d;
                s.render_heatmap(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_plot_resized(move || {
        if let (Some(u), Ok(mut s)) = (w.upgrade(), st.try_borrow_mut()) {
            s.render_area(&u);
            s.render_rate_vt(&u);
            s.render_heatmap(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_set_hm_metric(move |m| {
        if let Some(u) = w.upgrade() {
            if (0..=3).contains(&m) {
                let mut s = st.borrow_mut();
                s.hm_metric = m;
                s.render_heatmap(&u);
            }
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_toggle_stream_expanded(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.stream_expanded = !s.stream_expanded;
            s.render_stream(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_cycle_clock_tz(move || {
        if let Some(u) = w.upgrade() {
            let mut s = st.borrow_mut();
            s.clock_tz_idx = (s.clock_tz_idx + 1) % TZ_PRESETS.len();
            s.clock_tz = TZ_PRESETS[s.clock_tz_idx].0.to_owned();
            s.render_clock(&u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_refresh_weather(move || {
        if let Some(u) = w.upgrade() {
            spawn_weather(&st, &u);
        }
    });

    let (w, st) = (ui.as_weak(), store.clone());
    ds.on_refresh_quota(move || {
        if let Some(u) = w.upgrade() {
            spawn_quota(&st, &u);
        }
    });

    install_extra_callbacks(ui, &store);

    let controller = Rc::new(Controller {
        store,
        pulse_timer: Timer::default(),
        clock_timer: Timer::default(),
        sysmon_timer: Timer::default(),
    });
    if ui.get_page() == 0 {
        controller.start_timers(ui);
        controller.refresh(ui);
    }
    controller
}

// ---------- Unit Tests ----------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_and_iso_parsing_are_exact() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(weekday_from_days(0), 4); // Thursday
        assert_eq!(weekday_from_days(days_from_civil(2026, 12, 20)), 0); // Sunday
        assert_eq!(weekday_from_days(days_from_civil(2026, 12, 23)), 3); // Wednesday
        assert_eq!(days_in_month(2024, 2), 29);
        assert_eq!(days_in_month(2026, 2), 28);
        assert_eq!(
            parse_iso_to_unix("1970-01-01T00:00:00Z"),
            Some(0)
        );
        assert_eq!(
            parse_iso_to_unix("1970-01-01T08:00:00+08:00"),
            Some(0)
        );
        assert_eq!(parse_iso_to_unix("invalid"), None);
    }

    #[test]
    fn official_pricing_matches_known_models_and_flags_unpriced() {
        let s55 = lookup_official_price("Claude Sonnet 5.5").expect("sonnet 5.5");
        assert_eq!((s55.input, s55.output, s55.cache_hit), (2.0, 10.0, 0.2));
        let s56 = lookup_official_price("claude-sonnet-5-6").expect("sonnet 5.6");
        assert_eq!((s56.input, s56.output, s56.cache_hit), (2.0, 10.0, 0.2));
        let o56 = lookup_official_price("claude-opus-5-6").expect("opus 5.6");
        assert_eq!((o56.input, o56.output, o56.cache_hit), (4.0, 20.0, 0.4));
        let neon = lookup_official_price("Gemini 4 Neon").expect("gemini 4 neon");
        assert_eq!((neon.input, neon.output, neon.cache_hit), (2.0, 10.0, 0.5));
        let helium = lookup_official_price("Gemini 4 Helium").expect("gemini 4 helium");
        assert_eq!((helium.input, helium.output, helium.cache_hit), (2.0, 10.0, 0.5));
        assert_eq!(lookup_official_price("gemini-helium-high"), Some(helium));
        let terra = lookup_official_price("gpt-6.1-terra").expect("terra");
        assert_eq!((terra.input, terra.output, terra.cache_hit), (1.0, 5.0, 0.5));
        let mini = lookup_official_price("gpt-4o-mini").expect("4o mini");
        assert_eq!(mini.input, 0.15);
        let full = lookup_official_price("gpt-4o").expect("4o");
        assert_eq!(full.input, 2.50);
        assert!(lookup_official_price("totally-unknown-custom-llm").is_none());
        assert!(lookup_official_price("").is_none());

        let cost = calc_model_cost(1_000_000.0, 500_000.0, 2_000_000.0, s55);
        assert!((cost - 7.4).abs() < 1e-9);

        let payload = json!({
            "sources": [
                {
                    "id": "claude",
                    "available": true,
                    "total_tokens": 2_000_000,
                    "models": [
                        {"model": "Claude Sonnet 5.5", "input": 1_000_000, "output": 0, "cache_read": 0, "total_tokens": 1_000_000},
                        {"model": "Mystery-Model-X", "input": 500_000, "output": 500_000, "cache_read": 0, "total_tokens": 1_000_000}
                    ]
                }
            ]
        });
        let est = estimate_sources_cost(&payload).unwrap();
        assert_eq!(est.priced_models, 1);
        assert_eq!(est.unpriced_models, vec!["Mystery-Model-X".to_owned()]);
        assert!((est.total_usd - 2.0).abs() < 1e-9);
    }

    #[test]
    fn kpis_never_fake_zero_when_missing_and_mark_incomplete_pricing() {
        let missing = parse_kpis(None, 7, Some("接口超时"), None);
        assert_eq!(missing.tokens, "暂无数据");
        assert_eq!(missing.cost, "暂无数据");
        assert_eq!(missing.hit, "暂无数据");

        let empty_avail = parse_kpis(Some(&json!({"sources":[{"id":"a","available":false}]})), 7, None, None);
        assert_eq!(empty_avail.tokens, "不可用");

        let mixed = parse_kpis(Some(&demo_model_sources()), 7, None, None);
        assert_eq!(mixed.cost_badge, "估算");
        assert!(mixed.cost.starts_with('~'));
        assert!(mixed.cost_sub.contains("1 个模型无价格"));
        assert_eq!(mixed.win_label, "7 天");
        assert!(mixed.hit.ends_with('%'));
    }

    #[test]
    fn layout_respects_order_hidden_and_packs_compact_pairs() {
        let cfg = parse_appearance_dashboard(&json!({
            "config": {
                "dashboardLayout": {
                    "order": ["rate-vt", "clock", "weather", "unknown-card", "hero"],
                    "hidden": ["sysmon", "budget", "quota", "kpi-tokens", "kpi-cost", "kpi-inout", "kpi-hit", "agents", "models", "area", "heatmap", "stream"]
                },
                "dashboardCards": {
                    "weather": {"city": "昆明"},
                    "clock": {"timezone": "Asia/Shanghai"}
                }
            }
        }));
        assert_eq!(cfg.order, vec!["rate-vt", "clock", "weather", "hero", "insight", "ranks"]);
        assert_eq!(cfg.weather_city, "昆明");
        assert_eq!(cfg.clock_timezone, "Asia/Shanghai");
        let rows = pack_layout_rows(&cfg.order);
        assert_eq!(rows.len(), 5); // the two cards that are new to this layout take a row each
        assert_eq!((rows[0].first.as_str(), rows[0].second.as_str()), ("rate-vt", ""));
        assert_eq!((rows[1].first.as_str(), rows[1].second.as_str()), ("clock", "weather"));
        assert_eq!((rows[2].first.as_str(), rows[2].second.as_str()), ("hero", ""));
    }

    #[test]
    fn downsample_and_chart_paths_handle_empty_and_large_series() {
        assert!(downsample_series(&[], 10).is_empty());
        assert_eq!(downsample_series(&[5.0], 10), vec![5.0]);
        let big: Vec<f64> = (0..180).map(|i| if i == 90 { 999.0 } else { i as f64 }).collect();
        let reduced = downsample_series(&big, 40);
        assert_eq!(reduced.len(), 40);
        assert_eq!(reduced[0], 0.0);
        assert_eq!(*reduced.last().unwrap(), 179.0);
        assert!(reduced.iter().any(|&v| v == 999.0));

        let (grid, area, line) = build_rate_vt_paths(&big, 40, 640.0, 132.0, 1000.0);
        assert!(!grid.is_empty());
        assert!(area.starts_with('M') && area.ends_with('Z'));
        assert!(line.starts_with('M') && line.contains(" C "));
        // All emitted Bezier control/endpoint Y coords must stay bounded within [pad_t, base_y].
        for pair in line.split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-').filter(|s| !s.is_empty()).collect::<Vec<_>>().chunks(2) {
            if pair.len() == 2 {
                let y: f64 = pair[1].parse().unwrap();
                assert!((10.0..=124.0).contains(&y), "y out of bounds: {y}");
            }
        }
        assert_eq!(
            stretch_x("M 0.0 10.0 C 100.0 20.0 200.0 30.0 320.0 40.0", 1280.0),
            "M 0.0 10.0 C 200.0 20.0 400.0 30.0 640.0 40.0"
        );
        assert_eq!(
            stretch_xy("M 320.0 48.0 L 640.0 96.0 Z", 1280.0, 192.0, 96.0),
            "M 640.0 96.0 L 1280.0 192.0 Z"
        );
        assert_eq!(
            stretch_xy("M 0.0 132.0 C 160.0 66.0 480.0 33.0 640.0 10.0", 960.0, 66.0, 132.0),
            "M 0.0 66.0 C 240.0 33.0 720.0 16.5 960.0 5.0"
        );

        let m0 = claude_morph_shape(0.0);
        let m4 = claude_morph_shape(4.0);
        let p0 = build_claude_star_path(&m0);
        let p4 = build_claude_star_path(&m4);
        assert_ne!(p0, p4);
        assert!(p0.starts_with("M 60.0 60.0 L "));

        let (_, empty_area, empty_line) = build_rate_vt_paths(&[], 40, 640.0, 132.0, 100.0);
        assert!(empty_area.is_empty() && empty_line.is_empty());
    }

    #[test]
    fn stacked_area_paths_use_smooth_monotone_cubic_curves_within_bounds() {
        let layers = [
            vec![10.0, 40.0, 15.0, 80.0, 20.0, 50.0],
            vec![5.0, 20.0, 30.0, 10.0, 60.0, 25.0],
            vec![0.0; 6],
            vec![2.0, 8.0, 12.0, 6.0, 14.0, 9.0],
        ];
        let (grid, paths) = build_stacked_area_paths(&layers, 640.0, 150.0, 120.0);
        assert!(!grid.is_empty());
        assert!(paths[2].is_empty());
        for idx in [0, 1, 3] {
            let p = &paths[idx];
            assert!(p.starts_with("M "), "layer {idx} should start with M");
            assert!(p.ends_with(" Z"), "layer {idx} should end with Z");
            assert!(p.contains(" C "), "layer {idx} should emit cubic Bezier segments");
            let nums: Vec<f64> = p
                .split(|c: char| !c.is_ascii_digit() && c != '.' && c != '-')
                .filter(|s| !s.is_empty())
                .map(|s| s.parse::<f64>().unwrap())
                .collect();
            for pair in nums.chunks_exact(2) {
                let y = pair[1];
                assert!((10.0..=142.0).contains(&y), "layer {idx} y out of bounds: {y}");
            }
        }
    }

    #[test]
    fn hero_area_stream_and_rate_vt_handle_missing_and_normal_payloads() {
        let h_miss = parse_hero(None, false, None);
        assert!(!h_miss.available);
        assert_eq!(h_miss.rate, "暂无数据");

        let p = demo_pulse();
        let h_ok = parse_hero(Some(&p), false, None);
        assert!(h_ok.available);
        assert_eq!(h_ok.rate, "19.5");
        assert!(!h_ok.burst_recent.is_empty());

        let h_min = parse_hero(Some(&p), true, None);
        assert_eq!(h_min.unit, "tok / min");
        assert_eq!(h_min.rate, "1.2K");

        let vt = parse_rate_vt(Some(&p), None, 60, 0, "", None, false);
        assert!(vt.status.is_empty());
        assert!(!vt.line.is_empty());
        assert!(vt.models.len() >= 2);

        let area_today = parse_area(Some(&p), 0, 0, [true, true, true, true], "", 12);
        assert!(area_today.status.is_empty());
        assert!(!area_today.layers[0].is_empty());
        let area_yday = parse_area(Some(&p), 1, 0, [true, false, false, false], "", 12);
        assert_eq!(area_yday.note, "昨日 24 小时");
        assert!(!area_yday.layers[0].is_empty());
        assert!(area_yday.layers[1].is_empty());

        let stream = parse_stream(Some(&p), "codex", "Codex", false, 0);
        assert_eq!(stream.rows.len(), 1);
        assert_eq!(stream.rows[0].app.as_str(), "Codex");
        assert_eq!(stream.rows[0].status.as_str(), "调用");
    }

    #[test]
    fn quota_weather_sysmon_heatmap_models_and_budget_handle_edge_cases() {
        assert!(!parse_quota(None, 0, None).available);
        let q = parse_quota(Some(&demo_quota()), 8 * 3600, None);
        assert!(q.available);
        assert_eq!(q.sources.len(), 3);
        assert!(q.sources[0].status_ok);
        assert!(!q.sources[2].status_ok);
        assert_eq!(q.sources[2].status_text.as_str(), "未运行");

        let w_empty = parse_weather(None, "", None);
        assert!(!w_empty.ok);
        assert!(w_empty.empty.contains("未设置城市"));
        let w_ok = parse_weather(Some(&demo_weather()), "示例城市", None);
        assert!(w_ok.ok);
        assert_eq!(w_ok.temp, "18°C");
        assert_eq!(w_ok.days.len(), 4);

        assert!(!parse_sysmon(None, Some("离线")).ok);
        let sm = parse_sysmon(Some(&demo_sysmon()), None);
        assert!(sm.ok);
        assert!(sm.rows.len() >= 4);

        let hm_miss = parse_heatmap(None, 180, 0, 20_000, None);
        assert!(!hm_miss.available);
        let fixed_hm = json!({
            "available": true,
            "days": 90,
            "entries": [
                {"date": "2026-12-21", "sources": {"claude": {"total": 1000, "input": 200, "output": 100, "requests": 2}}},
                {"date": "2026-12-22", "sources": {"claude": {"total": 4000, "input": 800, "output": 500, "requests": 5}}},
                {"date": "2026-12-23", "sources": {"claude": {"total": 9000, "input": 1500, "output": 900, "requests": 9}}}
            ]
        });
        let hm_ok = parse_heatmap(Some(&fixed_hm), 90, 0, days_from_civil(2026, 12, 23), None);
        assert!(hm_ok.available);
        assert!(hm_ok.sub.contains("近 90 天"));
        assert_eq!(hm_ok.streak, "连续 3 天");
        assert!(hm_ok.peak.contains("9.0K"));
        assert!(!hm_ok.levels[4].is_empty());

        let ms_empty = parse_models(Some(&json!({"sources":[]})), "all", false, None);
        assert!(!ms_empty.status.is_empty());
        let ms_ok = parse_models(Some(&demo_model_sources()), "all", false, None);
        assert!(ms_ok.status.is_empty());
        assert_eq!(ms_ok.total_count, 4);
        assert!(!ms_ok.donuts[0].is_empty());

        let ag_empty = parse_agents(&[], None, 1000.0, "", &[], &HashSet::new(), &dash_prefs::default_sources(), true);
        assert!(ag_empty.is_empty());
        let ag_tools = vec![
            Tool {
                name: Some("Claude Code".into()),
                available: Some(true),
                requests: Some(10),
                total_tokens: Some(50_000),
                app_type: Some("claude".into()),
                cost_usd: Some(999_999.0),
                cost_anomaly: Some(true),
                ..Default::default()
            },
            Tool {
                name: Some("Hermes".into()),
                available: Some(false),
                ..Default::default()
            },
        ];
        let ag_pairs = parse_agents(&ag_tools, None, 1000.0, "claude", &["hermes".into(), "claude".into()], &HashSet::new(), &dash_prefs::default_sources(), true);
        let no_claude = BTreeSet::from(["hermes".to_owned()]);
        let filtered = parse_agents(&ag_tools, None, 1000.0, "", &[], &HashSet::new(), &no_claude, true);
        assert!(filtered.len() < ag_pairs.len() || filtered.iter().zip(&ag_pairs).any(|(a, b)| a != b));
        assert_eq!(ag_pairs.len(), 1);
        assert!(ag_pairs[0].has_right);
        // Sorted strictly by availability & tokens descending regardless of ag_order.
        assert_eq!(ag_pairs[0].left.name.as_str(), "Claude Code");
        assert!(ag_pairs[0].left.focused);
        assert!(ag_pairs[0].left.cost_text.is_empty());
        assert_eq!(ag_pairs[0].right.tokens_text.as_str(), "无用量数据");

        let b_miss = parse_budget(None, None, 10, 31, None);
        assert!(!b_miss.ok);
        assert_eq!(b_miss.today, "暂无数据");
        let b_ok = parse_budget(Some(&demo_model_sources()), Some(&demo_model_sources()), 10, 31, None);
        assert!(b_ok.ok);
        assert_eq!(b_ok.badge, "估算");
        assert!(b_ok.note.contains("1 个模型无内置价格"));

        let clk = format_clock(0, "Asia/Shanghai", 0);
        assert_eq!(clk.time, "08:00:00");
        assert_eq!(clk.tz_label, "北京");
        assert!(clk.date.contains("早上好"));
    }

    #[test]
    fn stretching_moves_x_only() {
        assert_eq!(stretch_x("M 0.0 10.0 L 640.0 20.0 Z M 320.0 5.0", 1280.0), "M 0.0 10.0 L 1280.0 20.0 Z M 640.0 5.0");
    }

    #[test]
    fn cost_card_prefers_reported_cost_and_skips_anomalies() {
        let tool = |cost, anomaly| Tool { cost_usd: cost, cost_anomaly: anomaly, ..Default::default() };
        assert_eq!(reported_cost(&[tool(None, None), tool(Some(0.0), None)]), None);
        let tools = [tool(Some(1.5), None), tool(Some(999_999.0), Some(true)), tool(Some(2.0), Some(false))];
        assert_eq!(reported_cost(&tools), Some((3.5, 2)));
        let view = parse_kpis(Some(&demo_model_sources()), 7, None, reported_cost(&tools));
        assert_eq!(view.cost, "$3.50");
        assert!(view.cost_sub.contains("2 个工具"));
    }

    #[test]
    fn missing_percentages_are_not_shown_as_zero() {
        let quota = json!({"ok": true, "sources": [{"id": "codex", "status": "ok",
            "windows": {"five_hour": {"remaining_percent": null}, "weekly": {"remaining_percent": 0}}}]});
        let view = parse_quota(Some(&quota), 0, None);
        let windows: Vec<_> = slint::Model::iter(&view.sources[0].windows).collect();
        assert_eq!((windows[0].pct_text.as_str(), windows[0].level), ("—", 0));
        assert_eq!((windows[1].pct_text.as_str(), windows[1].level), ("0%", 2));
        let sys = parse_sysmon(Some(&json!({"ok": true, "disks": [{"drive": "C:"}, {"drive": "D:"}, {"drive": "E:"}, {"drive": "F:"}, {"drive": "G:"}]})), None);
        assert_eq!(sys.rows[0].value_text.as_str(), "—");
        assert_eq!(sys.rows.len(), 6);
    }

    /// Values taken from the web table; the full 20k-name comparison was run once by hand.
    #[test]
    fn price_lookup_matches_web_table() {
        let price = |name| lookup_official_price(name).map(|p| (p.input, p.output, p.cache_hit));
        for name in ["Claude Opus 5.5", "claude-opus-5-5", "anthropic/claude-opus-5-5"] {
            assert_eq!(price(name), Some((4.0, 20.0, 0.4)), "{name}");
        }
        assert_eq!(price("gpt-4o"), Some((2.5, 10.0, 1.25)));
        assert_eq!(price("gpt-4-opus"), None);
        assert_eq!(price("minimax-m3"), Some((0.3, 1.2, 0.06)));
        assert_eq!(price("minimax-m3_38max"), Some((0.15, 0.6, 0.03)));
        assert_eq!(price("(unknown)"), None);
    }
}
