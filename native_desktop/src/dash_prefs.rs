//! Dashboard preferences and pure calculations: custom time ranges, source multi-select,
//! monthly budget, and custom model prices. Persisted via `theme::Layout` in `native_ui.json`.
use crate::dashboard::{
    calc_model_cost, civil_from_days, days_from_civil, days_in_month, format_compact,
    lookup_official_price, weekday_from_days, ModelPrice,
};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Sources listed only when the backend found them on this computer, as `agents.rs` in the backend.
pub const FURTHER_SOURCES: &[(&str, &str)] = &[
    ("gemini", "Gemini CLI"), ("qoder", "Qoder"), ("qoder_cn", "Qoder CN"), ("codebuddy", "CodeBuddy"), ("grok", "Grok Build"), ("kimi", "Kimi Code"),
    ("minimax_code", "MiniMax Code"), ("devin", "Devin"), ("droid", "Droid"), ("cline", "Cline"), ("stepcode", "StepCode"), ("raft", "Raft"), ("cindy", "Cindy"),
    ("liveagent", "LiveAgent"), ("alma", "Alma"), ("catpaw", "CatPaw"), ("dim", "Dim"), ("openmausbot", "OpenMausBot"), ("wsl", "WSL 里的 Agent"),
];
fn every_source() -> impl Iterator<Item = &'static (&'static str, &'static str)> { MODEL_SOURCES.iter().chain(FURTHER_SOURCES) }
pub fn further_source(id: &str) -> Option<&'static str> { FURTHER_SOURCES.iter().find(|s| s.0 == id).map(|s| s.0) }
pub fn source_name(id: &str) -> Option<&'static str> { every_source().find(|s| s.0 == id).map(|s| s.1) }

/// Fixed model sources matching `MODEL_SOURCE_OPTIONS` in `webui/app.js`.
pub const MODEL_SOURCES: &[(&str, &str)] = &[
    ("claude", "Claude 本机直读"),
    ("cc_haha", "cc-haha"),
    ("dsh", "DSH"),
    ("hermes", "Hermes"),
    ("codex", "Codex"),
    ("zcode", "ZCode"),
    ("pi", "Pi / OMP"),
    ("opencode", "OpenCode"),
    ("xiaomi_mimo", "Xiaomi MiMo 桌面端"),
    ("workbuddy", "WorkBuddy"),
    ("antigravity", "Antigravity"),
];

pub fn default_sources() -> BTreeSet<String> {
    every_source().map(|(id, _)| (*id).to_owned()).collect()
}

pub fn is_known_source(id: &str) -> bool {
    every_source().any(|(k, _)| *k == id)
}

pub fn sanitize_sources(raw: &Value) -> Option<BTreeSet<String>> {
    let arr = raw.as_array()?;
    let mut out = BTreeSet::new();
    for item in arr {
        if let Some(id) = item.as_str() {
            if is_known_source(id) {
                out.insert(id.to_owned());
            }
        }
    }
    Some(out)
}

/// A saved choice made before a source existed says nothing about it: such a source starts switched on.
/// `seen` lists the sources known when the choice was saved.
pub fn add_unseen(chosen: &mut BTreeSet<String>, seen: Option<&Value>) {
    if chosen.is_empty() { return; }
    let known = |id: &str| match seen.and_then(Value::as_array) {
        Some(list) => list.iter().any(|v| v == id),
        None => further_source(id).is_none(),
    };
    chosen.extend(every_source().filter(|s| !known(s.0)).map(|s| s.0.to_owned()));
}

pub fn sanitize_budget(raw: &Value) -> Option<f64> {
    let n = raw.as_f64()?;
    (n.is_finite() && n > 0.0).then_some(n)
}

fn valid_price_num(v: &Value) -> Option<f64> {
    let n = v.as_f64()?;
    (n.is_finite() && n >= 0.0).then_some(n)
}

/// Drops only invalid entries so a single corrupt row never wipes other custom prices.
pub fn sanitize_prices(raw: &Value) -> BTreeMap<String, ModelPrice> {
    let Some(obj) = raw.as_object() else {
        return BTreeMap::new();
    };
    let mut out = BTreeMap::new();
    for (k, v) in obj {
        let key = k.trim();
        if key.is_empty() || key.chars().count() > 160 {
            continue;
        }
        let Some(entry) = v.as_object() else {
            continue;
        };
        let (Some(input), Some(output), Some(cache_hit)) = (
            entry.get("input").and_then(valid_price_num),
            entry.get("output").and_then(valid_price_num),
            entry
                .get("cacheHit")
                .or_else(|| entry.get("cache_hit"))
                .and_then(valid_price_num),
        ) else {
            continue;
        };
        out.insert(
            key.to_owned(),
            ModelPrice {
                input,
                output,
                cache_hit,
            },
        );
    }
    out
}

pub fn prices_to_json(prices: &BTreeMap<String, ModelPrice>) -> Value {
    let mut map = Map::new();
    for (k, p) in prices {
        map.insert(
            k.clone(),
            json!({
                "input": p.input,
                "output": p.output,
                "cacheHit": p.cache_hit,
            }),
        );
    }
    Value::Object(map)
}

// ---------- Time Range ----------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Range {
    Today,
    Days7,
    Days30,
    All,
    Custom { start: i64, end: Option<i64> },
}

impl Range {
    pub fn from_days(days: i32) -> Self {
        match days {
            1 => Self::Today,
            7 => Self::Days7,
            30 => Self::Days30,
            _ => Self::All,
        }
    }

    /// Maps preset ranges back to legacy integer `days` for Slint bindings; custom maps to `-1`.
    pub fn legacy_days(self) -> i32 {
        match self {
            Self::Today => 1,
            Self::Days7 => 7,
            Self::Days30 => 30,
            Self::All => 0,
            Self::Custom { .. } => -1,
        }
    }

    pub fn is_custom(self) -> bool {
        matches!(self, Self::Custom { .. })
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Today => "今日",
            Self::Days7 => "7 天",
            Self::Days30 => "30 天",
            Self::All => "全部",
            Self::Custom { .. } => "自定义",
        }
    }

    pub fn to_query_param(self) -> String {
        match self {
            Self::Today => "days=1".into(),
            Self::Days7 => "days=7".into(),
            Self::Days30 => "days=30".into(),
            Self::All => "days=all".into(),
            Self::Custom {
                start,
                end: Some(end),
            } => format!("start={start}&end={end}"),
            Self::Custom { start, end: None } => format!("start={start}"),
        }
    }

    pub fn tools_path(self) -> String {
        format!("/api/stats/tools?{}", self.to_query_param())
    }
}

#[cfg(windows)]
mod tz_win {
    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct SystemTimeWin {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn TzSpecificLocalTimeToSystemTime(
            tz: *const core::ffi::c_void,
            local_time: *const SystemTimeWin,
            utc_time: *mut SystemTimeWin,
        ) -> i32;
    }

    /// Converts a local wall time using Windows' timezone & DST rules for that exact date.
    pub fn local_to_unix(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> Option<i64> {
        if !(1970..=2100).contains(&y) {
            return None;
        }
        let local = SystemTimeWin {
            year: y as u16,
            month: m as u16,
            day: d as u16,
            hour: hh as u16,
            minute: mm as u16,
            ..Default::default()
        };
        let mut utc = SystemTimeWin::default();
        let ok = unsafe { TzSpecificLocalTimeToSystemTime(std::ptr::null(), &local, &mut utc) };
        if ok == 0 {
            return None;
        }
        Some(
            crate::dashboard::days_from_civil(
                i32::from(utc.year),
                u32::from(utc.month),
                u32::from(utc.day),
            ) * 86_400
                + i64::from(utc.hour) * 3600
                + i64::from(utc.minute) * 60
                + i64::from(utc.second),
        )
    }
}

pub fn local_wall_to_unix(y: i32, m: u32, d: u32, hh: u32, mm: u32) -> Option<i64> {
    #[cfg(windows)]
    {
        tz_win::local_to_unix(y, m, d, hh, mm)
    }
    #[cfg(not(windows))]
    {
        if !(1970..=2100).contains(&y) {
            return None;
        }
        Some(days_from_civil(y, m, d) * 86_400 + i64::from(hh) * 3600 + i64::from(mm) * 60)
    }
}

/// Parses strict `YYYY-MM-DD HH:MM` into `(year, month, day, hour, minute)`.
pub fn parse_datetime_parts(s: &str) -> Result<(i32, u32, u32, u32, u32), &'static str> {
    let t = s.trim();
    let b = t.as_bytes();
    if b.len() != 16 || b[4] != b'-' || b[7] != b'-' || b[10] != b' ' || b[13] != b':' {
        return Err("格式须为 YYYY-MM-DD HH:MM");
    }
    let digits = |a: usize, c: usize| -> Result<u32, &'static str> {
        let slice = &t[a..c];
        if !slice.bytes().all(|x| x.is_ascii_digit()) {
            return Err("格式须为 YYYY-MM-DD HH:MM");
        }
        slice.parse::<u32>().map_err(|_| "格式须为 YYYY-MM-DD HH:MM")
    };
    let y = digits(0, 4)? as i32;
    let m = digits(5, 7)?;
    let d = digits(8, 10)?;
    let hh = digits(11, 13)?;
    let mm = digits(14, 16)?;
    if !(1970..=2100).contains(&y) {
        return Err("年份须在 1970–2100 之间");
    }
    if !(1..=12).contains(&m) {
        return Err("月份须在 01–12 之间");
    }
    let max_d = days_in_month(y, m);
    if !(1..=max_d).contains(&d) {
        return Err("日期不存在");
    }
    if hh > 23 || mm > 59 {
        return Err("时间须在 00:00–23:59 之间");
    }
    Ok((y, m, d, hh, mm))
}

/// Validates and converts start/end inputs using `convert(y, m, d, hh, mm) -> Option<unix_secs>`.
pub fn parse_custom_range_with(
    start_raw: &str,
    end_raw: &str,
    convert: impl Fn(i32, u32, u32, u32, u32) -> Option<i64>,
) -> Result<Range, &'static str> {
    let start_trim = start_raw.trim();
    if start_trim.is_empty() {
        return Err("请输入开始时间（YYYY-MM-DD HH:MM）");
    }
    let (sy, sm, sd, sh, smin) = parse_datetime_parts(start_trim)?;
    let start = convert(sy, sm, sd, sh, smin).ok_or("开始时间换算失败")?;

    let end_trim = end_raw.trim();
    let end = if end_trim.is_empty() {
        None
    } else {
        let (ey, em, ed, eh, emin) = parse_datetime_parts(end_trim)?;
        let ts = convert(ey, em, ed, eh, emin).ok_or("结束时间换算失败")?;
        if ts <= start {
            return Err("结束时间需晚于开始时间");
        }
        Some(ts)
    };
    Ok(Range::Custom { start, end })
}

pub fn parse_custom_range(start_raw: &str, end_raw: &str) -> Result<Range, &'static str> {
    parse_custom_range_with(start_raw, end_raw, local_wall_to_unix)
}

pub fn format_custom_summary(start_raw: &str, end_raw: &str) -> String {
    let s = start_raw.trim();
    let e = end_raw.trim();
    if e.is_empty() {
        format!("自 {s} 起")
    } else {
        format!("{s} 至 {e}")
    }
}

// ---------- Click-to-Pick Calendar Grid & Hour Helpers ----------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CalDayCell {
    pub label: String,
    pub date_key: String,
    pub in_month: bool,
    pub is_start: bool,
    pub is_end: bool,
    pub in_range: bool,
}

pub fn shift_year_month(year: i32, month: u32, delta: i32) -> (i32, u32) {
    let total = year * 12 + (month as i32 - 1) + delta;
    let ny = total.div_euclid(12).clamp(1970, 2100);
    let nm = (total.rem_euclid(12) + 1) as u32;
    (ny, nm)
}

pub fn split_date_hour(raw: &str) -> Option<(String, u32)> {
    let (y, m, d, hh, _) = parse_datetime_parts(raw).ok()?;
    Some((format!("{y:04}-{m:02}-{d:02}"), hh))
}

/// Builds a 42-cell Monday-first calendar grid for `(year, month)` highlighting start/end/range.
pub fn build_calendar_days(
    year: i32,
    month: u32,
    start_date: &str,
    end_date: &str,
) -> Vec<CalDayCell> {
    let first_days = days_from_civil(year, month, 1);
    let dow_sun0 = weekday_from_days(first_days);
    let lead = ((dow_sun0 + 6) % 7) as i64;
    let mut cells = Vec::with_capacity(42);
    for i in 0..42_i64 {
        let (cy, cm, cd) = civil_from_days(first_days + i - lead);
        let key = format!("{cy:04}-{cm:02}-{cd:02}");
        let is_start = !start_date.is_empty() && key == start_date;
        let is_end = !end_date.is_empty() && key == end_date;
        let in_range = !start_date.is_empty()
            && !end_date.is_empty()
            && key.as_str() > start_date
            && key.as_str() < end_date;
        cells.push(CalDayCell {
            label: cd.to_string(),
            date_key: key,
            in_month: cy == year && cm == month,
            is_start,
            is_end,
            in_range,
        });
    }
    cells
}

// ---------- Source Multi-Select Status (aligned with webui/app.js 4916–4928) ----------

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SourceOptionView {
    pub id: String,
    pub name: String,
    pub status: String,
    pub level: i32,
    pub usage: String,
    pub selected: bool,
}

pub fn build_source_options(
    model_sources: Option<&Value>,
    has_error: bool,
    enabled: &BTreeSet<String>,
) -> Vec<SourceOptionView> {
    let payload_sources = model_sources
        .and_then(|v| v["sources"].as_array())
        .map(Vec::as_slice);
    let found = |id: &str| payload_sources.is_some_and(|list| list.iter().any(|s| s["id"] == id));
    every_source()
        .filter(|(id, _)| further_source(id).is_none() || found(id))
        .map(|(id, fallback_name)| {
            let src = payload_sources.and_then(|list| {
                list.iter().find(|s| s["id"].as_str() == Some(*id))
            });
            let (status, level, usage) = if let Some(s) = src {
                let avail = s["available"].as_bool() == Some(true);
                let has_data = s["has_data"].as_bool() == Some(true);
                let reason = s["reason"].as_str().unwrap_or("");
                let st = if !avail {
                    if reason.contains("失败") || reason.contains("无法读取") {
                        ("读取失败", -1)
                    } else {
                        ("未发现", 0)
                    }
                } else if !reason.is_empty() && has_data {
                    ("部分异常", -1)
                } else if has_data {
                    ("可用", 1)
                } else {
                    ("无用量", 0)
                };
                let use_txt = if avail {
                    let tok = s["total_tokens"].as_u64().or_else(|| {
                        s["total_tokens"]
                            .as_f64()
                            .filter(|f| f.is_finite() && *f >= 0.0)
                            .map(|f| f.round() as u64)
                    });
                    tok.map_or_else(|| "—".to_owned(), |n| format_compact(n as f64))
                } else {
                    "—".to_owned()
                };
                (st.0.to_owned(), st.1, use_txt)
            } else if payload_sources.is_none() && has_error {
                ("读取失败".to_owned(), -1, "—".to_owned())
            } else {
                ("未发现".to_owned(), 0, "—".to_owned())
            };
            let name = src
                .and_then(|s| s["name"].as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(*fallback_name)
                .to_owned();
            SourceOptionView {
                id: (*id).to_owned(),
                name,
                status,
                level,
                usage,
                selected: enabled.contains(*id),
            }
        })
        .collect()
}

// ---------- Budget Parsing ----------

/// Empty input clears the budget; otherwise requires a finite positive number.
pub fn parse_budget_input(raw: &str) -> Result<Option<f64>, &'static str> {
    let t = raw.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let val = t.parse::<f64>().map_err(|_| "请输入有效的正数金额")?;
    if !val.is_finite() {
        return Err("预算金额须为有限数字");
    }
    if val < 0.0 {
        return Err("预算金额不能为负数");
    }
    if val == 0.0 {
        return Ok(None);
    }
    Ok(Some(val))
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BudgetMetrics {
    pub has_budget: bool,
    pub over_budget: bool,
    pub pct_text: String,
}

pub fn eval_budget_metrics(mtd_cost: f64, forecast: f64, budget: Option<f64>, has_priced: bool) -> BudgetMetrics {
    let Some(limit) = budget.filter(|b| b.is_finite() && *b > 0.0) else {
        return BudgetMetrics::default();
    };
    if !has_priced {
        return BudgetMetrics {
            has_budget: true,
            over_budget: false,
            pct_text: "暂无定价".into(),
        };
    }
    let pct = (mtd_cost / limit * 100.0).max(0.0);
    BudgetMetrics {
        has_budget: true,
        over_budget: forecast > limit,
        pct_text: format!("已用 {pct:.0}%"),
    }
}

// ---------- Pricing Lookup & Validation ----------

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PriceKind {
    Custom,
    Official,
}

/// Lookup order: custom (trimmed exact key) -> built-in official table -> None.
pub fn lookup_price(
    model_name: &str,
    custom: &BTreeMap<String, ModelPrice>,
) -> Option<(ModelPrice, PriceKind)> {
    let key = model_name.trim();
    if key.is_empty() {
        return None;
    }
    if let Some(&price) = custom.get(key) {
        return Some((price, PriceKind::Custom));
    }
    lookup_official_price(key).map(|p| (p, PriceKind::Official))
}

pub fn parse_price_value(raw: &str) -> Result<f64, &'static str> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("请输入价格数字（可填 0）");
    }
    let n = t.parse::<f64>().map_err(|_| "价格须为有效数字")?;
    if !n.is_finite() {
        return Err("价格须为有限数字");
    }
    if n < 0.0 {
        return Err("价格不能为负数");
    }
    Ok(n)
}

pub fn parse_price_row(input_raw: &str, output_raw: &str, hit_raw: &str) -> Result<ModelPrice, &'static str> {
    Ok(ModelPrice {
        input: parse_price_value(input_raw)?,
        output: parse_price_value(output_raw)?,
        cache_hit: parse_price_value(hit_raw)?,
    })
}

fn fmt_price_num(v: f64) -> String {
    if !v.is_finite() || v < 0.0 {
        String::new()
    } else if v == 0.0 {
        "0".into()
    } else {
        let s = format!("{v:.4}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PriceRowView {
    pub model: String,
    pub input: String,
    pub output: String,
    pub cache_hit: String,
    pub status: String,
    pub is_custom: bool,
}

/// Collects models seen in current payloads plus any user-customized keys (no unused catalog bloat).
pub fn collect_price_models(
    payloads: &[Option<&Value>],
    custom: &BTreeMap<String, ModelPrice>,
) -> Vec<String> {
    let mut set = BTreeSet::<String>::new();
    for payload in payloads.iter().copied().flatten() {
        if let Some(sources) = payload["sources"].as_array() {
            for s in sources {
                if let Some(models) = s["models"].as_array() {
                    for m in models {
                        if let Some(name) = m["model"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                            set.insert(name.to_owned());
                        }
                    }
                }
            }
        }
    }
    for k in custom.keys() {
        let t = k.trim();
        if !t.is_empty() {
            set.insert(t.to_owned());
        }
    }
    set.into_iter().collect()
}

pub fn build_price_rows(
    models: &[String],
    custom: &BTreeMap<String, ModelPrice>,
    query: &str,
) -> Vec<PriceRowView> {
    let needle = query.trim().to_lowercase();
    models
        .iter()
        .filter(|m| needle.is_empty() || m.to_lowercase().contains(&needle))
        .map(|model| match lookup_price(model, custom) {
            Some((p, PriceKind::Custom)) => PriceRowView {
                model: model.clone(),
                input: fmt_price_num(p.input),
                output: fmt_price_num(p.output),
                cache_hit: fmt_price_num(p.cache_hit),
                status: "自定义".into(),
                is_custom: true,
            },
            Some((p, PriceKind::Official)) => PriceRowView {
                model: model.clone(),
                input: fmt_price_num(p.input),
                output: fmt_price_num(p.output),
                cache_hit: fmt_price_num(p.cache_hit),
                status: "内置".into(),
                is_custom: false,
            },
            None => PriceRowView {
                model: model.clone(),
                input: String::new(),
                output: String::new(),
                cache_hit: String::new(),
                status: "无价格".into(),
                is_custom: false,
            },
        })
        .collect()
}

pub fn estimate_cost_with_prices(
    payload: &Value,
    enabled_filter: Option<&BTreeSet<String>>,
    custom: &BTreeMap<String, ModelPrice>,
) -> Option<(f64, usize, usize, Vec<String>, u64)> {
    let sources = payload["sources"].as_array()?;
    let mut available_any = false;
    let mut total_usd = 0.0;
    let mut total_tokens = 0u64;
    let mut priced = BTreeSet::<String>::new();
    let mut custom_used = BTreeSet::<String>::new();
    let mut unpriced = BTreeSet::<String>::new();
    for src in sources {
        if src["available"].as_bool() != Some(true) {
            continue;
        }
        if let Some(allowed) = enabled_filter {
            let id = src["id"].as_str().unwrap_or("");
            if !allowed.contains(id) {
                continue;
            }
        }
        available_any = true;
        let tok_src = src["total_tokens"]
            .as_u64()
            .or_else(|| src["total_tokens"].as_f64().filter(|f| f.is_finite() && *f >= 0.0).map(|f| f.round() as u64))
            .unwrap_or(0);
        total_tokens = total_tokens.saturating_add(tok_src);
        if let Some(models) = src["models"].as_array() {
            for m in models {
                let name = m["model"].as_str().unwrap_or("(unknown)").trim();
                let inp = m["input"].as_f64().filter(|f| f.is_finite()).unwrap_or(0.0);
                let out = m["output"].as_f64().filter(|f| f.is_finite()).unwrap_or(0.0);
                let cr = m["cache_read"].as_f64().filter(|f| f.is_finite()).unwrap_or(0.0);
                let tok = m["total_tokens"].as_u64().unwrap_or(0);
                if inp <= 0.0 && out <= 0.0 && cr <= 0.0 && tok == 0 {
                    continue;
                }
                match lookup_price(name, custom) {
                    Some((price, kind)) => {
                        total_usd += calc_model_cost(inp, out, cr, price);
                        priced.insert(name.to_owned());
                        if kind == PriceKind::Custom {
                            custom_used.insert(name.to_owned());
                        }
                    }
                    None => {
                        unpriced.insert(if name.is_empty() {
                            "(unknown)".into()
                        } else {
                            name.to_owned()
                        });
                    }
                }
            }
        }
    }
    if !available_any {
        return None;
    }
    Some((
        total_usd,
        priced.len(),
        custom_used.len(),
        unpriced.into_iter().collect(),
        total_tokens,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::Layout;

    #[test]
    fn custom_range_parsing_handles_valid_invalid_order_and_open_end() {
        let fake_tz = |y: i32, m: u32, d: u32, hh: u32, mm: u32| -> Option<i64> {
            // Simulate DST: summer (June) UTC+2, winter (Dec) UTC+1.
            let offset = if m == 6 { 2 * 3600 } else { 3600 };
            Some(days_from_civil(y, m, d) * 86_400 + i64::from(hh) * 3600 + i64::from(mm) * 60 - offset)
        };
        let open = parse_custom_range_with("2026-06-15 08:30", "", fake_tz).unwrap();
        assert_eq!(
            open,
            Range::Custom {
                start: days_from_civil(2026, 6, 15) * 86_400 + 6 * 3600 + 30 * 60,
                end: None
            }
        );
        assert!(open.to_query_param().starts_with("start=") && !open.to_query_param().contains("end="));

        let closed = parse_custom_range_with("2026-12-01 00:00", "2026-12-02 12:00", fake_tz).unwrap();
        assert!(closed.to_query_param().contains("&end="));

        // Error cases
        assert!(parse_custom_range_with("", "", fake_tz).is_err());
        assert!(parse_custom_range_with("2026-12-01", "", fake_tz).is_err());
        assert!(parse_custom_range_with("2026-02-30 00:00", "", fake_tz).is_err());
        assert!(parse_custom_range_with("2026-12-01 25:00", "", fake_tz).is_err());
        assert!(parse_custom_range_with("2026-12-02 10:00", "2026-12-01 10:00", fake_tz).is_err());
        assert!(parse_custom_range_with("2026-12-02 10:00", "2026-12-02 10:00", fake_tz).is_err());
    }

    #[test]
    fn sources_filter_totals_and_empty_selection_are_distinct() {
        let payload = json!({
            "sources": [
                {"id": "claude", "name": "Claude", "available": true, "has_data": true, "total_tokens": 1000, "models": [{"model": "Claude Sonnet 5.5", "input": 100, "output": 50, "cache_read": 200, "total_tokens": 1000}]},
                {"id": "codex", "available": true, "has_data": false, "total_tokens": 0},
                {"id": "dsh", "available": false, "reason": "读取失败"},
                {"id": "hermes", "available": true, "has_data": true, "reason": "部分日志跳过", "total_tokens": 500}
            ]
        });
        let mut sel = BTreeSet::new();
        sel.insert("claude".into());
        let opts = build_source_options(Some(&payload), false, &sel);
        assert_eq!(opts.len(), MODEL_SOURCES.len());
        let status_of = |id: &str| opts.iter().find(|o| o.id == id).unwrap().status.as_str();
        assert_eq!(status_of("claude"), "可用");
        assert_eq!(status_of("codex"), "无用量");
        assert_eq!(status_of("dsh"), "读取失败");
        assert_eq!(status_of("hermes"), "部分异常");
        assert_eq!(status_of("zcode"), "未发现");

        let only_claude = crate::dashboard::parse_kpis_with_prefs(Some(&payload), Range::Days7, None, None, &sel, &BTreeMap::new());
        assert_eq!(only_claude.tokens, "1.0K");
        assert!(only_claude.tokens_sub.contains("1 个已选可用来源"));

        let empty = BTreeSet::new();
        let none_kpi = crate::dashboard::parse_kpis_with_prefs(Some(&payload), Range::Days7, None, None, &empty, &BTreeMap::new());
        assert_eq!(none_kpi.tokens, "未选择来源");
        assert_eq!(none_kpi.inout, "未选择来源");
        assert_eq!(none_kpi.hit, "未选择来源");
        // Cost card stays independent of source selection.
        assert_ne!(none_kpi.cost, "未选择来源");
    }

    #[test]
    fn price_lookup_order_zero_and_rejects_bad_numbers() {
        let mut custom = BTreeMap::new();
        custom.insert("Claude Sonnet 5.5".to_owned(), ModelPrice { input: 0.0, output: 0.0, cache_hit: 0.0 });
        custom.insert("my-local-model".to_owned(), ModelPrice { input: 1.5, output: 2.5, cache_hit: 0.1 });

        assert_eq!(
            lookup_price("  Claude Sonnet 5.5  ", &custom),
            Some((ModelPrice { input: 0.0, output: 0.0, cache_hit: 0.0 }, PriceKind::Custom))
        );
        assert_eq!(lookup_price("my-local-model", &custom).unwrap().1, PriceKind::Custom);
        assert_eq!(lookup_price("gpt-4o", &custom).unwrap().1, PriceKind::Official);
        assert_eq!(lookup_price("completely-unknown-xyz", &custom), None);

        assert_eq!(parse_price_row("0", "0.0", "0.5").unwrap(), ModelPrice { input: 0.0, output: 0.0, cache_hit: 0.5 });
        for bad in ["-1", "abc", "", "NaN", "inf", "-inf"] {
            assert!(parse_price_value(bad).is_err(), "expected err for {bad}");
        }
    }

    #[test]
    fn budget_percentage_and_overspend_flag() {
        assert_eq!(parse_budget_input("").unwrap(), None);
        assert_eq!(parse_budget_input("0").unwrap(), None);
        assert_eq!(parse_budget_input("300").unwrap(), Some(300.0));
        assert!(parse_budget_input("-10").is_err());
        assert!(parse_budget_input("NaN").is_err());
        assert!(parse_budget_input("inf").is_err());

        let under = eval_budget_metrics(50.0, 150.0, Some(200.0), true);
        assert!(under.has_budget && !under.over_budget);
        assert_eq!(under.pct_text, "已用 25%");

        let over = eval_budget_metrics(120.0, 360.0, Some(200.0), true);
        assert!(over.has_budget && over.over_budget);
        assert_eq!(over.pct_text, "已用 60%");

        let unpriced = eval_budget_metrics(0.0, 0.0, Some(200.0), false);
        assert!(unpriced.has_budget && !unpriced.over_budget);
        assert_eq!(unpriced.pct_text, "暂无定价");
    }

    #[test]
    fn native_ui_json_round_trips_and_preserves_unknown_keys() {
        let raw = json!({
            "railCollapsed": true,
            "groupsCollapsed": ["ai"],
            "density": 0.82,
            "lastTheme": "sepia",
            "futureFeature": {"enabled": true},
            "dashSources": ["claude", "codex", "nonexistent"],
            "dashSourcesSeen": default_sources(),
            "dashBudget": 250.5,
            "dashPrices": {
                "good-model": {"input": 0, "output": 2.5, "cacheHit": 0.1},
                "bad-neg": {"input": -1, "output": 2.0, "cacheHit": 0.0},
                "bad-type": "invalid"
            }
        });
        let loaded = Layout::from_json(&raw);
        assert_eq!(loaded.dash_sources.as_ref().unwrap().len(), 2);
        assert_eq!(loaded.dash_budget, Some(250.5));
        assert_eq!(loaded.dash_prices.len(), 1);
        assert!(loaded.dash_prices.contains_key("good-model"));
        assert_eq!(loaded.extra.get("futureFeature"), Some(&json!({"enabled": true})));

        let saved = loaded.to_json();
        assert_eq!(saved["futureFeature"], json!({"enabled": true}));
        assert_eq!(saved["dashBudget"], json!(250.5));
        assert_eq!(saved["dashPrices"]["good-model"]["input"], json!(0.0));
        assert!(saved["dashPrices"].get("bad-neg").is_none());

        // Saved before the further agents existed: they start switched on, a source switched off before stays off.
        let older = Layout::from_json(&json!({"dashSources": ["claude"]})).dash_sources.unwrap();
        assert!(older.contains("claude") && older.contains("gemini") && !older.contains("codex"));

        // Bad fields are dropped individually without corrupting siblings.
        let bad = Layout::from_json(&json!({
            "dashSources": "broken",
            "dashBudget": -5,
            "dashPrices": 123,
            "lastTheme": "ocean",
            "keepMe": 42
        }));
        assert_eq!(bad.dash_sources, None);
        assert_eq!(bad.dash_budget, None);
        assert!(bad.dash_prices.is_empty());
        assert_eq!(bad.theme, "ocean");
        assert_eq!(bad.to_json()["keepMe"], json!(42));

        // Explicit empty source selection must survive round-trip.
        let empty_sel = Layout::from_json(&json!({"dashSources": []}));
        assert_eq!(empty_sel.dash_sources, Some(BTreeSet::new()));
        assert_eq!(empty_sel.to_json()["dashSources"], json!([]));
    }

    #[test]
    fn calendar_grid_builds_42_cells_and_range_highlights() {
        // 2026-12-01 is Tuesday -> Monday-first lead = 1 (prev month Nov 30 at idx 0).
        let cells = build_calendar_days(2026, 12, "2026-12-10", "2026-12-12");
        assert_eq!(cells.len(), 42);
        assert_eq!(cells[0].date_key, "2026-11-30");
        assert!(!cells[0].in_month);
        assert_eq!(cells[1].date_key, "2026-12-01");
        assert!(cells[1].in_month);
        let c10 = cells.iter().find(|c| c.date_key == "2026-12-10").unwrap();
        let c11 = cells.iter().find(|c| c.date_key == "2026-12-11").unwrap();
        let c12 = cells.iter().find(|c| c.date_key == "2026-12-12").unwrap();
        assert!(c10.is_start && !c10.in_range);
        assert!(c11.in_range && !c11.is_start && !c11.is_end);
        assert!(c12.is_end && !c12.in_range);
        assert_eq!(shift_year_month(2026, 12, 1), (2027, 1));
        assert_eq!(shift_year_month(2026, 1, -1), (2025, 12));
        assert_eq!(
            split_date_hour("2026-12-23 14:00"),
            Some(("2026-12-23".into(), 14))
        );
    }
}
