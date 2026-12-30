//! News and daily briefings: collecting, ranking, pictures and translation (`ai_fetcher.py`).
use crate::{fetch::{self, Net}, py, translate::Translator};
use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc};
use regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashSet},
    fs,
    path::Path,
    sync::{LazyLock, Mutex},
};

const NEWS_SOURCES: [(&str, &str, &str); 5] = [
    ("机器之心", "https://www.jiqizhixin.com/rss", "industry"),
    ("量子位", "https://www.qbitai.com/feed", "industry"),
    ("TechCrunch AI", "https://techcrunch.com/category/artificial-intelligence/feed/", "industry"),
    ("The Verge AI", "https://www.theverge.com/rss/ai-artificial-intelligence/index.xml", "industry"),
    ("HuggingFace Papers", "", "research"),
];

const MODELS_KW: [&str; 13] = [
    "发布", "上新", "开源", "旗舰", "weights", "open-weight", "unveil", "releases", "launches",
    "open-sourc", "debut", "推出", "上线",
];
const DEV_KW: [&str; 13] = [
    "编程", "编码", "代码生成", "coding", "cli", "ide", "copilot", "cursor", "开发者", "developer",
    "编程助手", "编程 agent", "coding agent",
];
const RESEARCH_KW: [&str; 11] = [
    "论文", "paper", "arxiv", "benchmark", "评测", "scaling", "训练", "dataset", "模型架构",
    "推理能力", "study finds",
];
const INDUSTRY_KW: [&str; 21] = [
    "融资", "收购", "估值", "监管", "起诉", "裁员", "芯片", "算力", "数据中心", "funding",
    "acquisition", "regulation", "lawsuit", "sues", "layoff", "chip", "data center", "ipo",
    "market", "禁止", "ban",
];

const HF_PAPERS_URL: &str = "https://huggingface.co/papers";
const V2EX_HOT_URL: &str = "https://www.v2ex.com/api/topics/hot.json";
const V2EX_NODES: [&str; 22] = [
    "程序员", "人工智能", "机器学习", "深度学习", "大模型", "开源", "分享创造", "算法", "云计算",
    "数据库", "Python", "Node.js", "Go", "Rust", "前端", "后端", "Linux", "Windows", "macOS",
    "硬件", "AI", "奇思妙想",
];

const TRANS_FALLBACK: [&str; 3] = ["local", "api", "cloud"];


static DYN_IMG_HOSTS: LazyLock<Mutex<BTreeSet<String>>> =
    LazyLock::new(|| Mutex::new(BTreeSet::new()));

static HTML_TAG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"<[^>]+>").unwrap());
static WS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
static NON_WORD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\W+").unwrap());
static DATA_PROPS_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"data-props="([^"]{200,})""#).unwrap());
static OG_IMAGE_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta[^>]+(?:property|name)=["']og:image(?::secure_url)?["'][^>]*>"#).unwrap()
});
static OG_IMAGE_TAG_RE_REV: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)<meta[^>]+content=["'][^"']+["'][^>]*(?:property|name)=["']og:image["'][^>]*>"#)
        .unwrap()
});
static META_CONTENT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)content=["']([^"']+)["']"#).unwrap());
static OG_IMAGE_JUNK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)logo|sprite|favicon|icon|avatar|spinner|placeholder").unwrap());
static PRIVATE_HOST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(localhost|\d{1,3}(?:\.\d{1,3}){3}|.*\.local)$").unwrap());
static XML_ENCODING_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)encoding\s*=\s*["']([^"']+)["']"#).unwrap());

fn category_name(cat: &str) -> &'static str {
    match cat {
        "models" => "模型发布",
        "dev" => "编程 Agent",
        "research" => "前沿论文",
        "industry" => "行业动态",
        _ => "",
    }
}

fn strip_html(text: &str) -> String {
    let no_tags = HTML_TAG_RE.replace_all(text, " ");
    WS_RE.replace_all(&no_tags, " ").trim().to_owned()
}

/// `_has_cjk`: matches CJK Unified Ideographs only, same as `ai_fetcher.py`.
fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))
}

/// Decodes numeric character references and common HTML named entities (semicolon-terminated).
fn html_unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after_amp = &rest[amp + 1..];
        let limit = after_amp.len().min(32);
        let search = &after_amp[..after_amp.floor_char_boundary_compat(limit)];
        if let Some(semi) = search.find(';') {
            let entity = &after_amp[..semi];
            if !entity.contains('&') {
                if let Some(decoded) = decode_html_entity(entity) {
                    out.push_str(decoded.as_str());
                    rest = &after_amp[semi + 1..];
                    continue;
                }
            }
        }
        out.push('&');
        rest = after_amp;
    }
    out.push_str(rest);
    out
}

trait FloorCharBoundaryCompat {
    fn floor_char_boundary_compat(&self, index: usize) -> usize;
}
impl FloorCharBoundaryCompat for str {
    fn floor_char_boundary_compat(&self, mut index: usize) -> usize {
        if index >= self.len() {
            return self.len();
        }
        while index > 0 && !self.is_char_boundary(index) {
            index -= 1;
        }
        index
    }
}

fn decode_html_entity(entity: &str) -> Option<String> {
    if let Some(num) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let cp = u32::from_str_radix(num, 16).ok()?;
        return Some(numeric_ref_char(cp).to_string());
    }
    if let Some(num) = entity.strip_prefix('#') {
        if num.is_empty() || !num.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let cp = num.parse::<u32>().ok()?;
        return Some(numeric_ref_char(cp).to_string());
    }
    let s = match entity {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => "\u{00A0}",
        "ndash" => "\u{2013}",
        "mdash" => "\u{2014}",
        "lsquo" => "\u{2018}",
        "rsquo" => "\u{2019}",
        "sbquo" => "\u{201A}",
        "ldquo" => "\u{201C}",
        "rdquo" => "\u{201D}",
        "bdquo" => "\u{201E}",
        "hellip" => "\u{2026}",
        "bull" => "\u{2022}",
        "middot" => "\u{00B7}",
        "prime" => "\u{2032}",
        "Prime" => "\u{2033}",
        "laquo" => "\u{00AB}",
        "raquo" => "\u{00BB}",
        "lsaquo" => "\u{2039}",
        "rsaquo" => "\u{203A}",
        "minus" => "\u{2212}",
        "times" => "\u{00D7}",
        "divide" => "\u{00F7}",
        "plusmn" => "\u{00B1}",
        "deg" => "\u{00B0}",
        "micro" => "\u{00B5}",
        "para" => "\u{00B6}",
        "sect" => "\u{00A7}",
        "dagger" => "\u{2020}",
        "Dagger" => "\u{2021}",
        "permil" => "\u{2030}",
        "frac14" => "\u{00BC}",
        "frac12" => "\u{00BD}",
        "frac34" => "\u{00BE}",
        "copy" => "\u{00A9}",
        "reg" => "\u{00AE}",
        "trade" => "\u{2122}",
        "euro" => "\u{20AC}",
        "pound" => "\u{00A3}",
        "yen" => "\u{00A5}",
        "cent" => "\u{00A2}",
        "ensp" => "\u{2002}",
        "emsp" => "\u{2003}",
        "thinsp" => "\u{2009}",
        "zwnj" => "\u{200C}",
        "zwj" => "\u{200D}",
        "larr" => "\u{2190}",
        "uarr" => "\u{2191}",
        "rarr" => "\u{2192}",
        "darr" => "\u{2193}",
        "harr" => "\u{2194}",
        "ne" => "\u{2260}",
        "le" => "\u{2264}",
        "ge" => "\u{2265}",
        "asymp" => "\u{2248}",
        "equiv" => "\u{2261}",
        "infin" => "\u{221E}",
        "iexcl" => "\u{00A1}",
        "iquest" => "\u{00BF}",
        "shy" => "\u{00AD}",
        "macr" => "\u{00AF}",
        "acute" => "\u{00B4}",
        "cedil" => "\u{00B8}",
        "sup1" => "\u{00B9}",
        "sup2" => "\u{00B2}",
        "sup3" => "\u{00B3}",
        "ordf" => "\u{00AA}",
        "ordm" => "\u{00BA}",
        "not" => "\u{00AC}",
        _ => return None,
    };
    Some(s.to_owned())
}

fn numeric_ref_char(cp: u32) -> char {
    if cp == 0 {
        return '\u{FFFD}';
    }
    char::from_u32(cp).unwrap_or('\u{FFFD}')
}

/// `urllib.parse.quote_plus` for `urlencode` query parameters.
fn quote_plus(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn url_netloc(url: &str) -> &str {
    let Some((_, after_scheme)) = url.split_once("://") else {
        return "";
    };
    after_scheme.split(['/', '?', '#']).next().unwrap_or("")
}

fn strip_rfc822_comments(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut depth = 0usize;
    for c in raw.chars() {
        match c {
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn month_number(s: &str) -> Option<u32> {
    match s.to_ascii_lowercase().as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

/// Timezone abbreviations recognized by Python's `email._parseaddr._timezones`.
fn rfc822_tz_offset(tz: &str) -> Option<i32> {
    let upper = tz.to_ascii_uppercase();
    let hours = match upper.as_str() {
        "UT" | "UTC" | "GMT" | "Z" => return Some(0),
        "AST" => -4,
        "ADT" => -3,
        "EST" => -5,
        "EDT" => -4,
        "CST" => -6,
        "CDT" => -5,
        "MST" => -7,
        "MDT" => -6,
        "PST" => -8,
        "PDT" => -7,
        _ => {
            let (sign, rest) = if let Some(r) = tz.strip_prefix('+') {
                (1i32, r)
            } else if let Some(r) = tz.strip_prefix('-') {
                (-1i32, r)
            } else {
                return None;
            };
            let digits = rest.replace(':', "");
            if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let h = digits[0..2].parse::<i32>().ok()?;
            let m = digits[2..4].parse::<i32>().ok()?;
            if h > 23 || m > 59 {
                return None;
            }
            return Some(sign * (h * 3600 + m * 60));
        }
    };
    Some(hours * 3600)
}

fn parse_rfc822(raw: &str) -> Option<DateTime<Utc>> {
    if let Ok(dt) = DateTime::parse_from_rfc2822(raw) {
        return DateTime::from_timestamp_micros(dt.timestamp_micros());
    }
    let cleaned = strip_rfc822_comments(raw);
    let body = match cleaned.split_once(',') {
        Some((wd, rest)) if wd.trim().bytes().all(|b| b.is_ascii_alphabetic()) => rest,
        _ => cleaned.as_str(),
    };
    let tokens: Vec<&str> = body.split_whitespace().collect();
    if tokens.len() < 4 {
        return None;
    }
    let day = tokens[0].parse::<u32>().ok()?;
    let month = month_number(tokens[1])?;
    let mut year = tokens[2].parse::<i32>().ok()?;
    // Matches Python email._parseaddr two-digit year pivot (> 68 -> 19xx, else 20xx).
    if year < 100 {
        year += if year > 68 { 1900 } else { 2000 };
    }
    let tparts: Vec<&str> = tokens[3].split(':').collect();
    if tparts.len() != 2 && tparts.len() != 3 {
        return None;
    }
    let hour = tparts[0].parse::<u32>().ok()?;
    let minute = tparts[1].parse::<u32>().ok()?;
    let second = if tparts.len() == 3 {
        tparts[2].parse::<u32>().ok()?
    } else {
        0
    };
    let date = NaiveDate::from_ymd_opt(year, month, day)?;
    let time = NaiveTime::from_hms_opt(hour, minute, second)?;
    let naive = NaiveDateTime::new(date, time);
    let tz_token = tokens.get(4).copied();
    let offset_secs = tz_token.and_then(rfc822_tz_offset);
    match offset_secs {
        Some(secs) => {
            let off = FixedOffset::east_opt(secs)?;
            let dt = off.from_local_datetime(&naive).earliest()?;
            DateTime::from_timestamp_micros(dt.timestamp_micros())
        }
        None => {
            // Python's parsedate_to_datetime returns naive without a known zone; .astimezone(utc) treats it as local time.
            let dt = Local.from_local_datetime(&naive).earliest()?;
            DateTime::from_timestamp_micros(dt.timestamp_micros())
        }
    }
}

/// `_parse_time`: RFC822 -> ISO 8601 -> truncated fallback formats, returning UTC.
fn parse_time(raw: &str) -> Option<DateTime<Utc>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(dt) = parse_rfc822(raw) {
        return Some(dt);
    }
    let iso = raw.replace('Z', "+00:00");
    let iso_t = iso.replacen(' ', "T", 1);
    if let Ok(dt) = DateTime::parse_from_rfc3339(&iso_t) {
        return DateTime::from_timestamp_micros(dt.timestamp_micros());
    }
    for fmt in [
        "%Y-%m-%dT%H:%M:%S%.f%z",
        "%Y-%m-%dT%H:%M:%S%z",
        "%Y-%m-%dT%H:%M%.f%z",
        "%Y-%m-%dT%H:%M%z",
    ] {
        if let Ok(dt) = DateTime::parse_from_str(&iso_t, fmt) {
            return DateTime::from_timestamp_micros(dt.timestamp_micros());
        }
    }
    if let Some(naive) = [
        "%Y-%m-%dT%H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
    ]
    .iter()
    .find_map(|f| NaiveDateTime::parse_from_str(&iso_t, f).ok())
    .or_else(|| NaiveDate::parse_from_str(&iso_t, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))
    {
        return Some(Utc.from_utc_datetime(&naive));
    }
    for (fmt, len, date_only) in [
        ("%Y-%m-%dT%H:%M:%S", 19, false),
        ("%Y-%m-%d %H:%M:%S", 19, false),
        ("%Y-%m-%d", 10, true),
    ] {
        let slice = py::head(raw, len);
        let parsed = if date_only {
            NaiveDate::parse_from_str(slice, fmt).ok().and_then(|d| d.and_hms_opt(0, 0, 0))
        } else {
            NaiveDateTime::parse_from_str(slice, fmt).ok()
        };
        if let Some(naive) = parsed {
            return Some(Utc.from_utc_datetime(&naive));
        }
    }
    None
}

fn classify<'a>(title: &str, summary: &str, source_default: &'a str) -> &'a str {
    let combined = format!("{title} {summary}");
    for candidate in [title, combined.as_str()] {
        let text = candidate.to_lowercase();
        if INDUSTRY_KW.iter().any(|kw| text.contains(kw)) {
            return "industry";
        }
        if MODELS_KW.iter().any(|kw| text.contains(kw)) {
            return "models";
        }
        if DEV_KW.iter().any(|kw| text.contains(kw)) {
            return "dev";
        }
        if source_default == "research" {
            return "research";
        }
        if RESEARCH_KW.iter().any(|kw| text.contains(kw)) {
            return "research";
        }
    }
    source_default
}

/// ElementTree-compatible `.text`: text/CDATA before the first element child.
fn el_text(node: Node) -> String {
    let mut out = String::new();
    for ch in node.children() {
        if ch.is_element() {
            break;
        }
        if ch.is_text() {
            if let Some(t) = ch.text() {
                out.push_str(t);
            }
        }
    }
    out
}

fn feed_entry_image(el: Node) -> String {
    for sub in el.descendants().filter(|n| n.is_element()) {
        let tag = sub.tag_name().name();
        if tag == "img" {
            let src = sub.attribute("src").unwrap_or("").trim();
            if src.starts_with("http") {
                return src.to_owned();
            }
        } else if matches!(tag, "thumbnail" | "enclosure")
            || (tag == "content" && sub.attribute("url").is_some_and(|u| !u.is_empty()))
        {
            let ctype = sub.attribute("type").unwrap_or("").to_lowercase();
            let src = sub.attribute("url").unwrap_or("").trim();
            if src.starts_with("http") && (ctype.is_empty() || ctype.contains("image")) {
                return src.to_owned();
            }
        }
    }
    String::new()
}

fn decode_utf16(bytes: &[u8], le: bool) -> Option<String> {
    if bytes.len() % 2 != 0 {
        return None;
    }
    let units = bytes
        .chunks_exact(2)
        .map(|c| if le { u16::from_le_bytes([c[0], c[1]]) } else { u16::from_be_bytes([c[0], c[1]]) });
    char::decode_utf16(units).collect::<Result<String, _>>().ok()
}

fn decode_xml(bytes: &[u8]) -> Option<String> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return std::str::from_utf8(rest).ok().map(str::to_owned);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16(rest, true);
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16(rest, false);
    }
    if bytes.starts_with(b"<?xml") {
        let head_len = bytes.len().min(256);
        let head = String::from_utf8_lossy(&bytes[..head_len]);
        if let Some(end) = head.find("?>") {
            if let Some(cap) = XML_ENCODING_RE.captures(&head[..end]) {
                let enc = cap[1].trim().to_ascii_lowercase();
                return match enc.as_str() {
                    "utf-8" | "utf8" => std::str::from_utf8(bytes).ok().map(str::to_owned),
                    "us-ascii" | "ascii" => bytes.is_ascii().then(|| String::from_utf8_lossy(bytes).into_owned()),
                    "iso-8859-1" | "iso8859-1" | "latin-1" | "latin1" | "latin_1" => {
                        Some(bytes.iter().map(|&b| b as char).collect())
                    }
                    "utf-16le" | "utf16le" => decode_utf16(bytes, true),
                    "utf-16be" | "utf16be" => decode_utf16(bytes, false),
                    _ => None,
                };
            }
        }
    }
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FeedEntry {
    title: String,
    link: String,
    summary: String,
    pub_dt: Option<DateTime<Utc>>,
    image: String,
}

fn parse_feed(xml_bytes: &[u8]) -> Vec<FeedEntry> {
    let Some(xml_text) = decode_xml(xml_bytes) else {
        return Vec::new();
    };
    let opts = ParsingOptions {
        allow_dtd: true,
        ..ParsingOptions::default()
    };
    let Ok(doc) = Document::parse_with_options(&xml_text, opts) else {
        return Vec::new();
    };
    let mut items = Vec::new();
    for el in doc.root_element().descendants().filter(|n| n.is_element()) {
        let tag = el.tag_name().name();
        if tag != "item" && tag != "entry" {
            continue;
        }
        let (mut title, mut link, mut summary) = (String::new(), String::new(), String::new());
        let mut pub_dt = None;
        for child in el.descendants().filter(|n| n.is_element()) {
            match child.tag_name().name() {
                "title" if title.is_empty() => title = strip_html(&el_text(child)),
                "link" if link.is_empty() => {
                    let href = child.attribute("href").unwrap_or("");
                    link = if !href.is_empty() {
                        href.to_owned()
                    } else {
                        el_text(child).trim().to_owned()
                    };
                }
                "description" | "summary" | "content" if summary.is_empty() => {
                    let s = strip_html(&el_text(child));
                    summary = py::head(&s, 220).to_owned();
                }
                "pubDate" | "published" | "updated" | "date" if pub_dt.is_none() => {
                    pub_dt = parse_time(&el_text(child));
                }
                _ => {}
            }
        }
        if !title.is_empty() {
            items.push(FeedEntry {
                title,
                link,
                summary,
                pub_dt,
                image: feed_entry_image(el),
            });
        }
    }
    items
}

struct RawNews {
    title: String,
    summary: String,
    category: &'static str,
    source: &'static str,
    source_url: String,
    pub_dt: Option<DateTime<Utc>>,
    heat: Option<i64>,
    org: String,
    force: bool,
    image: String,
}

fn fetch_hf_daily_papers(net: &Net) -> Result<Vec<RawNews>, String> {
    let raw = net.text(HF_PAPERS_URL, 20).map_err(|e| e.to_string())?;
    for cap in DATA_PROPS_RE.captures_iter(&raw) {
        let Ok(data) = serde_json::from_str::<Value>(&html_unescape(&cap[1])) else {
            continue;
        };
        let Some(papers) = data
            .as_object()
            .and_then(|o| o.get("dailyPapers"))
            .and_then(Value::as_array)
            .filter(|a| !a.is_empty())
        else {
            continue;
        };
        let mut out = Vec::new();
        for p in papers {
            if !p.is_object() {
                continue;
            }
            let title = strip_html(&py::text(&p["title"]));
            if title.is_empty() {
                continue;
            }
            let org = &p["organization"];
            let org_name = py::either(&[&org["fullname"], &org["name"]]);
            let paper = &p["paper"];
            let pid = py::text(&paper["id"]);
            let img = paper["mediaUrls"]
                .as_array()
                .and_then(|arr| {
                    arr.iter().find_map(|u| {
                        let s = u.as_str()?;
                        let path = s.to_lowercase();
                        let path = path.split('?').next().unwrap_or("");
                        (path.ends_with(".jpg")
                            || path.ends_with(".jpeg")
                            || path.ends_with(".png")
                            || path.ends_with(".webp"))
                        .then(|| s.to_owned())
                    })
                })
                .unwrap_or_default();
            let summary = strip_html(&py::text(&p["summary"]));
            out.push(RawNews {
                title: py::head(&title, 150).to_owned(),
                summary: py::head(&summary, 220).to_owned(),
                category: "research",
                source: "HuggingFace Papers",
                source_url: if !pid.is_empty() {
                    format!("https://huggingface.co/papers/{pid}")
                } else {
                    HF_PAPERS_URL.to_owned()
                },
                pub_dt: parse_time(&py::text(&p["publishedAt"])),
                heat: Some(py::int(&paper["upvotes"])),
                org: strip_html(&org_name),
                force: true,
                image: img,
            });
        }
        out.truncate(20);
        return Ok(out);
    }
    Ok(Vec::new())
}

fn fetch_v2ex_hot(net: &Net) -> Result<Vec<RawNews>, String> {
    let raw = net.text(V2EX_HOT_URL, 12).map_err(|e| e.to_string())?;
    let parsed: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let Some(rows) = parsed.as_array() else {
        return Err("V2EX 响应不是数组".into());
    };
    let mut out = Vec::new();
    for t in rows {
        if !t.is_object() {
            continue;
        }
        let node = py::text(&t["node"]["title"]);
        if !V2EX_NODES.contains(&node.as_str()) {
            continue;
        }
        let title = strip_html(&py::text(&t["title"]));
        if title.is_empty() {
            continue;
        }
        let content = strip_html(&py::text(&t["content"]));
        let pub_dt = match &t["created"] {
            Value::Number(n) if n.as_f64().is_some_and(|x| x.is_finite() && x != 0.0) => {
                let secs = n.as_f64().unwrap().floor() as i64;
                secs.checked_mul(1_000_000)
                    .and_then(DateTime::from_timestamp_micros)
            }
            Value::Bool(true) => DateTime::from_timestamp_micros(1_000_000),
            _ => None,
        };
        let url = if py::truthy(&t["url"]) {
            py::text(&t["url"])
        } else {
            "https://www.v2ex.com/".to_owned()
        };
        let summary_src = if !content.is_empty() { &content } else { &title };
        out.push(RawNews {
            title: py::head(&title, 150).to_owned(),
            summary: py::head(summary_src, 220).to_owned(),
            category: classify(&title, &content, "dev"),
            source: "V2EX 热点",
            source_url: url,
            pub_dt,
            heat: Some(py::int(&t["replies"])),
            org: String::new(),
            force: true,
            image: String::new(),
        });
    }
    Ok(out)
}

fn hot_score(it: &RawNews, now_utc: DateTime<Utc>) -> f64 {
    let mut score = match it.heat {
        Some(h) if h > 0 => (1.0 + h as f64).log10() * 8.0,
        _ => 2.0,
    };
    if let Some(pub_dt) = it.pub_dt {
        let hours = (now_utc.timestamp_micros() - pub_dt.timestamp_micros()) as f64 / 1e6 / 3600.0;
        score += (6.0 - hours / 6.0).max(0.0);
    }
    score
}

fn register_image_host(url: &str) {
    let netloc = url_netloc(url).to_lowercase();
    let h = netloc
        .rsplit('@')
        .next()
        .unwrap_or("")
        .split(':')
        .next()
        .unwrap_or("");
    if h.is_empty() || !h.contains('.') || PRIVATE_HOST_RE.is_match(h) {
        return;
    }
    DYN_IMG_HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(h.to_owned());
}

fn load_dyn_image_hosts(path: &Path) {
    let Some(data) = fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
    else {
        return;
    };
    let Some(hosts) = data.get("image_hosts").and_then(Value::as_array) else {
        return;
    };
    let mut guard = DYN_IMG_HOSTS.lock().unwrap_or_else(|e| e.into_inner());
    for h in hosts {
        if let Some(s) = h.as_str() {
            if s.contains('.') && !PRIVATE_HOST_RE.is_match(s) {
                guard.insert(s.to_lowercase());
            }
        }
    }
}

fn save_dyn_image_hosts() -> Vec<String> {
    DYN_IMG_HOSTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .cloned()
        .collect()
}

fn og_image_of(net: &Net, url: &str) -> Option<String> {
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return None;
    }
    if url_netloc(url).to_lowercase().contains("v2ex.com") {
        return None;
    }
    let full = net.text(url, 10).ok()?;
    let page = py::head(&full, 300_000);
    let m = OG_IMAGE_TAG_RE
        .find(page)
        .or_else(|| OG_IMAGE_TAG_RE_REV.find(page))?;
    let cap = META_CONTENT_RE.captures(m.as_str())?;
    let img = html_unescape(&cap[1]).trim().to_owned();
    if img.starts_with("http") && !OG_IMAGE_JUNK_RE.is_match(&img) {
        register_image_host(&img);
        Some(img)
    } else {
        None
    }
}

fn enrich_images(net: &Net, items: &mut [Value], url_key: &str, image_key: &str, limit: Option<usize>, max_workers: usize) {
    let end = limit.map_or(items.len(), |n| n.min(items.len()));
    let todo: Vec<(usize, String)> = items[..end]
        .iter()
        .enumerate()
        .filter(|(_, it)| !py::truthy(&it[image_key]))
        .map(|(i, it)| (i, py::text(&it[url_key])))
        .collect();
    if todo.is_empty() {
        return;
    }
    let total = todo.len();
    let results = fetch::parallel(&todo, max_workers, |(_, url)| og_image_of(net, url));
    let mut ok = 0usize;
    for ((idx, _), img) in todo.into_iter().zip(results) {
        if let Some(img) = img {
            if let Some(obj) = items[idx].as_object_mut() {
                obj.insert(image_key.to_owned(), Value::String(img));
                ok += 1;
            }
        }
    }
    eprintln!("[fetch] og:image 补抓 {ok}/{total} 条");
}

fn enrich_briefing_images(net: &Net, briefings: &mut [Value], latest_days: usize, max_workers: usize) {
    let mut jobs = Vec::new();
    for (bi, b) in briefings.iter().enumerate().take(latest_days) {
        let Some(secs) = b.get("sections").and_then(Value::as_array) else {
            continue;
        };
        for (si, s) in secs.iter().enumerate() {
            let orig = s
                .get("links")
                .and_then(Value::as_array)
                .and_then(|links| {
                    links.iter().find_map(|l| {
                        let u = py::text(&l["url"]);
                        (!u.is_empty()
                        ).then_some(u)
                    })
                });
            if let Some(orig) = orig {
                jobs.push((bi, si, orig));
            }
        }
    }
    if jobs.is_empty() {
        return;
    }
    let total = jobs.len();
    let results = fetch::parallel(&jobs, max_workers, |(_, _, url)| og_image_of(net, url));
    let mut ok = 0usize;
    for ((bi, si, _), img) in jobs.into_iter().zip(results) {
        if let Some(img) = img {
            if let Some(sec) = briefings
                .get_mut(bi)
                .and_then(|b| b.get_mut("sections"))
                .and_then(Value::as_array_mut)
                .and_then(|secs| secs.get_mut(si))
                .and_then(Value::as_object_mut)
            {
                sec.insert("image".to_owned(), Value::String(img));
                ok += 1;
            }
        }
    }
    eprintln!("[fetch] 要闻帖子配图补抓 {ok}/{total} 节");
}

fn translate_zh(text: &str, configured: &str, translator: &Translator) -> Option<String> {
    if text.is_empty() || has_cjk(text) {
        return None;
    }
    let mut order = Vec::with_capacity(4);
    order.push(configured);
    for eng in TRANS_FALLBACK {
        if eng != configured {
            order.push(eng);
        }
    }
    for eng in order {
        if let Ok(zh) = translator.with_engine(text, "zh", eng) {
            if !zh.is_empty() && has_cjk(&zh) {
                return Some(zh);
            }
        }
    }
    None
}

fn batch_translate_zh(items: &mut [Value], translator: &Translator, max_workers: usize) {
    let mut jobs = Vec::new();
    for (idx, it) in items.iter().enumerate() {
        for field in ["title", "summary"] {
            let t = py::text(&it[field]);
            if !t.is_empty() && !has_cjk(&t) {
                jobs.push((idx, field, t));
            }
        }
    }
    if jobs.is_empty() {
        return;
    }
    let cfg = translator.engine();
    let configured = if cfg.is_empty() { "cloud" } else { cfg.as_str() };
    let total = jobs.len();
    let results = fetch::parallel(&jobs, max_workers, |(_, _, text)| {
        translate_zh(text, configured, translator)
    });
    let mut ok = 0usize;
    for ((idx, field, _), zh) in jobs.into_iter().zip(results) {
        if let Some(zh) = zh {
            if let Some(obj) = items[idx].as_object_mut() {
                obj.insert(format!("{field}_zh"), Value::String(zh));
                ok += 1;
            }
        }
    }
    if ok == 0 {
        eprintln!(
            "[fetch] 新闻翻译全部失败（{total} 条字段），本期保留英文原文（配置引擎={configured}，兜底 {TRANS_FALLBACK:?} 均不可用）"
        );
    } else if ok < total {
        eprintln!("[fetch] 新闻翻译部分成功 {ok}/{total}（配置引擎={configured}）");
    } else {
        eprintln!("[fetch] 新闻翻译完成 {ok}/{total}（配置引擎={configured}）");
    }
}

fn fetch_news(net: &Net, translator: &Translator) -> (Vec<Value>, usize) {
    let now_utc = net.now().with_timezone(&Utc);
    let now_us = now_utc.timestamp_micros();
    let cutoff = DateTime::from_timestamp_micros(now_us - 24 * 3600 * 1_000_000).unwrap_or(now_utc);
    let fallback_cutoff =
        DateTime::from_timestamp_micros(now_us - 48 * 3600 * 1_000_000).unwrap_or(now_utc);

    let mut all_items = Vec::new();
    let mut ok_sources = 0usize;
    for (source_name, url, default_cat) in NEWS_SOURCES {
        if url.is_empty() {
            continue;
        }
        let body = match net.get(url, 12) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[fetch] {source_name} 抓取失败: {e}");
                continue;
            }
        };
        ok_sources += 1;
        for entry in parse_feed(&body) {
            let summary = if entry.summary.is_empty() {
                py::head(&entry.title, 120).to_owned()
            } else {
                entry.summary
            };
            let category = classify(&entry.title, &summary, default_cat);
            all_items.push(RawNews {
                title: py::head(&entry.title, 150).to_owned(),
                summary,
                category,
                source: source_name,
                source_url: entry.link,
                pub_dt: entry.pub_dt,
                heat: None,
                org: String::new(),
                force: false,
                image: entry.image,
            });
        }
    }

    match fetch_hf_daily_papers(net) {
        Ok(hf_items) if !hf_items.is_empty() => {
            all_items.extend(hf_items);
            ok_sources += 1;
        }
        Ok(_) => {}
        Err(e) => eprintln!("[fetch] HuggingFace Papers 抓取失败: {e}"),
    }
    match fetch_v2ex_hot(net) {
        Ok(v2_items) if !v2_items.is_empty() => {
            all_items.extend(v2_items);
            ok_sources += 1;
        }
        Ok(_) => {}
        Err(e) => eprintln!("[fetch] V2EX 抓取失败: {e}"),
    }

    let in_window = |it: &RawNews, since: DateTime<Utc>| {
        it.force || it.pub_dt.map_or(false, |p| p >= since)
    };
    let keep_24: Vec<bool> = all_items.iter().map(|it| in_window(it, cutoff)).collect();
    let count_24 = keep_24.iter().filter(|&&k| k).count();
    let keep_mask = if count_24 >= 24 {
        keep_24
    } else {
        let keep_48: Vec<bool> = all_items.iter().map(|it| in_window(it, fallback_cutoff)).collect();
        if keep_48.iter().any(|&k| k) {
            keep_48
        } else {
            all_items.iter().map(|it| it.pub_dt.is_some()).collect()
        }
    };
    let windowed: Vec<RawNews> = all_items
        .into_iter()
        .zip(keep_mask)
        .filter_map(|(it, keep)| keep.then_some(it))
        .collect();

    let mut scored: Vec<(f64, RawNews)> = windowed
        .into_iter()
        .map(|it| (hot_score(&it, now_utc), it))
        .collect();
    // Stable sort descending by (hot_score, pub_dt or datetime.min).
    scored.sort_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| b.1.pub_dt.cmp(&a.1.pub_dt))
    });

    let mut seen = HashSet::new();
    let mut dedup = Vec::new();
    for (score, it) in scored {
        let stripped = NON_WORD_RE.replace_all(&it.title.to_lowercase(), "").into_owned();
        let key = py::head(&stripped, 28).to_owned();
        if !key.is_empty() && seen.insert(key) {
            dedup.push((score, it));
        }
    }

    let ten_days_ago =
        DateTime::from_timestamp_micros(now_us - 10 * 24 * 3600 * 1_000_000).unwrap_or(now_utc);
    dedup.retain(|(_, it)| {
        !matches!(it.category, "models" | "research")
            || it.pub_dt.map_or(true, |p| p >= ten_days_ago)
    });

    let mut out = Vec::new();
    for (i, (score, it)) in dedup.into_iter().take(60).enumerate() {
        let pub_dt = it.pub_dt.unwrap_or(now_utc);
        let local = pub_dt.with_timezone(&Local);
        let cat_name = category_name(it.category);
        let mut tags = Vec::new();
        for t in [it.source, cat_name, it.org.as_str()] {
            if !t.is_empty() {
                tags.push(Value::String(t.to_owned()));
            }
        }
        let mut obj = Map::new();
        obj.insert("id".into(), json!(format!("news-{}-{i}", local.format("%Y%m%d%H%M"))));
        obj.insert("title".into(), json!(it.title));
        obj.insert("summary".into(), json!(it.summary));
        obj.insert("category".into(), json!(it.category));
        obj.insert(
            "category_name".into(),
            json!(if cat_name.is_empty() { "行业动态" } else { cat_name }),
        );
        obj.insert("source".into(), json!(it.source));
        obj.insert("source_url".into(), json!(it.source_url));
        obj.insert("published_at".into(), json!(local.format("%Y-%m-%d %H:%M").to_string()));
        obj.insert("tags".into(), Value::Array(tags));
        obj.insert("heat".into(), json!(py::round(score, 1)));
        obj.insert("hot".into(), json!(i < 6));
        obj.insert("image".into(), json!(it.image));
        out.push(Value::Object(obj));
    }

    enrich_images(net, &mut out, "source_url", "image", Some(36), 6);
    batch_translate_zh(&mut out, translator, 3);
    (out, ok_sources)
}




/// Returns (items written, sources that answered); too little news keeps the old cache.
pub fn refresh_news(net: &Net, dir: &Path, translator: &Translator) -> (usize, usize) {
    let cache_path = dir.join("ai_news_cache.json");
    load_dyn_image_hosts(&cache_path);
    let (items, ok) = fetch_news(net, translator);
    if !items.is_empty() && ok >= 2 {
        let count = items.len();
        let mut root = Map::new();
        root.insert("updated_at".into(), Value::String(net.stamp()));
        root.insert("image_hosts".into(), json!(save_dyn_image_hosts()));
        root.insert("items".into(), Value::Array(items));
        if let Err(e) = py::write_json(&cache_path, &Value::Object(root)) {
            eprintln!("[fetch] 新闻刷新异常: {e}");
            return (0, 0);
        }
        eprintln!("[fetch] 新闻缓存已更新: {count} 条 / {ok} 源");
        (count, ok)
    } else {
        eprintln!("[fetch] 新闻抓取结果不足（{} 条 / {ok} 源），保留旧缓存", items.len());
        (0, ok)
    }
}

/// One issue per day from the toolbox's own news, for when no edited briefing can be had. Days already written keep the
/// stories that have since left the news list.
fn digest_briefings(news: &Value, earlier: &[Value]) -> Vec<Value> {
    const STORIES: usize = 15;
    // A story can be translated only on a later day: its address tells it is the same one.
    let same = |a: &Value, b: &Value| a["heading"] == b["heading"] || (a["links"][0]["url"].is_string() && a["links"][0]["url"] == b["links"][0]["url"]);
    let mut days = std::collections::BTreeMap::<String, Vec<(f64, Value, String)>>::new();
    for it in news["items"].as_array().into_iter().flatten() {
        let zh = |k: &str| Some(py::text(&it[format!("{k}_zh")])).filter(|t| !t.is_empty()).unwrap_or_else(|| py::text(&it[k]));
        let (title, source, day) = (zh("title"), py::text(&it["source"]), py::head(&py::text(&it["published_at"]), 10).to_owned());
        // Forum threads are chatter, not news of the day.
        if title.is_empty() || day.len() != 10 || source.contains("V2EX") { continue; }
        let mut s = Map::new();
        s.insert("heading".into(), title.into());
        s.insert("paragraphs".into(), Some(zh("summary")).filter(|t| !t.is_empty()).into_iter().collect());
        s.insert("links".into(), Some(py::text(&it["source_url"])).filter(|u| !u.is_empty()).map(|u| json!({"label": "阅读原文", "url": u})).into_iter().collect());
        days.entry(day).or_default().push((it["heat"].as_f64().unwrap_or(0.0), s.into(), source));
    }
    days.into_iter().rev().map(|(day, mut found)| {
        let id = format!("digest-{}", day.replace('-', ""));
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let mut sections: Vec<Value> = found.iter().map(|f| f.1.clone()).collect();
        let mut sources: Vec<Value> = Vec::new();
        for (_, _, s) in &found { if !s.is_empty() && !sources.iter().any(|x| x["label"] == s.as_str()) { sources.push(json!({"label": s, "url": ""})); } }
        if let Some(old) = earlier.iter().find(|o| o["id"] == id.as_str()) {
            for s in old["sections"].as_array().into_iter().flatten() { if !sections.iter().any(|x| same(x, s)) { sections.push(s.clone()); } }
            for s in old["sources"].as_array().into_iter().flatten() { if !sources.iter().any(|x| x["label"] == s["label"]) { sources.push(s.clone()); } }
        }
        sections.truncate(STORIES);
        let url = sections[0]["links"][0]["url"].as_str().unwrap_or("").to_owned();
        json!({"id": id, "title": format!("AI 要闻汇总 · {day}（{} 条）", sections.len()), "published_at": day, "category": "要闻", "summary": "", "image": "", "image_alt": "", "url": url, "featured": true, "sections": sections, "sources": sources})
    }).collect()
}

/// Two days before the clock of `net`, as a date.
fn stale_before(net: &Net) -> String {
    chrono::NaiveDate::parse_from_str(py::head(&net.stamp(), 10), "%Y-%m-%d").map(|d| (d - chrono::Duration::days(2)).to_string()).unwrap_or_default()
}

/// The new digests, then the cached issues they do not replace; only days after `newest`, the last edited issue.
fn with_digests(mut fresh: Vec<Value>, earlier: &[Value], newest: &str) -> Vec<Value> {
    let ids: HashSet<String> = fresh.iter().map(|i| py::text(&i["id"])).collect();
    fresh.extend(earlier.iter().filter(|i| !ids.contains(&py::text(&i["id"]))).cloned());
    fresh.retain(|i| i["published_at"].as_str().is_some_and(|d| d > newest));
    fresh.truncate(300);
    fresh
}

/// Returns the number of issues written; when every source fails the old cache stays.
pub fn refresh_briefings(net: &Net, dir: &Path) -> usize {
    let mut chosen: Option<(Vec<Value>, &'static str, String)> = None;
    let cached = |name: &str| fs::read(dir.join(name)).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
    // An edited source can answer and yet have stopped writing; the days after its last issue are filled in as well.
    let newest = chosen.iter().flat_map(|c| &c.0).filter_map(|i| i["published_at"].as_str()).max().unwrap_or("").to_owned();
    if chosen.is_none() || newest < stale_before(net) {
        let old = cached("ai_briefings_cache.json");
        let earlier = old["items"].as_array().map_or(&[][..], Vec::as_slice);
        let mut items = with_digests(digest_briefings(&cached("ai_news_cache.json"), earlier), earlier, &newest);
        if !items.is_empty() {
            let (edited, url) = chosen.take().map_or((Vec::new(), String::new()), |c| (c.0, c.2));
            items.extend(edited);
            chosen = Some((items, "digest", url));
        }
    }
    let Some((mut items, provider, source_url)) = chosen.filter(|(v, _, _)| !v.is_empty()) else {
        eprintln!("[fetch] 每日要闻各源全失败（保留旧缓存）");
        return 0;
    };
    let cache_path = dir.join("ai_briefings_cache.json");
    load_dyn_image_hosts(&cache_path);
    enrich_briefing_images(net, &mut items, 2, 6);
    let count = items.len();
    let mut root = Map::new();
    root.insert("updated_at".into(), Value::String(net.stamp()));
    root.insert("provider".into(), Value::String(provider.to_owned()));
    root.insert("source_url".into(), Value::String(source_url));
    root.insert("image_hosts".into(), json!(save_dyn_image_hosts()));
    root.insert("items".into(), Value::Array(items));
    if let Err(e) = py::write_json(&cache_path, &Value::Object(root)) {
        eprintln!("[fetch] 每日要闻写入异常: {e}");
        return 0;
    }
    eprintln!("[fetch] 每日要闻已更新（{provider}）: {count} 期");
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            static SEQ: AtomicUsize = AtomicUsize::new(0);
            let dir = std::env::temp_dir().join(format!(
                "xy-news-test-{}-{}-{}",
                tag,
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn write(&self, name: &str, content: &str) {
            fs::write(self.0.join(name), content).unwrap();
        }
        fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parse_time_variants() {
        // RFC822 with GMT, numeric offset, EST, and no timezone.
        assert_eq!(
            parse_time("Mon, 12 Oct 2026 08:30:00 GMT").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        assert_eq!(
            parse_time("Mon, 12 Oct 2026 08:30:00 +0800").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 00:30:00"
        );
        assert_eq!(
            parse_time("Mon, 12 Oct 2026 08:30:00 EST").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 13:30:00"
        );
        assert_eq!(
            parse_time("Mon, 12 Oct 26 08:30 UTC").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        assert_eq!(
            parse_time("12 Oct 99 08:30:00 -0000").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "1999-10-12 08:30:00"
        );
        // Naive RFC822 is interpreted in local time.
        let naive = NaiveDateTime::parse_from_str("2026-10-12 08:30:00", "%Y-%m-%d %H:%M:%S").unwrap();
        let expected_local_utc = Local.from_local_datetime(&naive).earliest().unwrap().with_timezone(&Utc);
        assert_eq!(parse_time("12 Oct 2026 08:30:00"), Some(expected_local_utc));

        // ISO 8601 with Z, offset, and naive (UTC).
        assert_eq!(
            parse_time("2026-10-12T08:30:00Z").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        assert_eq!(
            parse_time("2026-10-12T08:30:00.5+08:00").unwrap().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            "2026-10-12 00:30:00.500"
        );
        assert_eq!(
            parse_time("2026-10-12T08:30:00").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        // Truncated fallbacks.
        assert_eq!(
            parse_time("2026-10-12T08:30:00 trailing junk").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        assert_eq!(
            parse_time("2026-10-12 08:30:00 trailing").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 08:30:00"
        );
        assert_eq!(
            parse_time("2026-10-12 extra").unwrap().format("%Y-%m-%d %H:%M:%S").to_string(),
            "2026-10-12 00:00:00"
        );
        assert_eq!(parse_time(""), None);
        assert_eq!(parse_time("not a date"), None);
    }

    #[test]
    fn classify_priority_and_fallback() {
        assert_eq!(classify("某公司完成融资并发布新模型", "", "research"), "industry");
        assert_eq!(classify("OpenAI releases new model", "coding agent", "industry"), "models");
        assert_eq!(classify("全新编程助手", "", "industry"), "dev");
        assert_eq!(classify("New KV cache method", "for developers", "research"), "research");
        assert_eq!(classify("普通动态", "发布全新权重", "industry"), "models");
        assert_eq!(classify("无命中标题", "无命中摘要", "industry"), "industry");
        assert_eq!(classify("Scaling law study finds", "", "industry"), "research");
    }

    #[test]
    fn parse_feeds_rss_atom_rdf_and_errors() {
        let rss = br#"<?xml version="1.0" encoding="UTF-8"?>
        <rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/">
          <channel>
            <item>
              <title><![CDATA[Hello <b>World</b>]]></title>
              <link>https://example.com/1</link>
              <description>&lt;p&gt;Summary text&lt;/p&gt;</description>
              <pubDate>Mon, 12 Oct 2026 08:30:00 GMT</pubDate>
              <media:thumbnail url="https://example.com/thumb.jpg" type="image/jpeg"/>
            </item>
            <item>
              <description>missing title skipped</description>
            </item>
          </channel>
        </rss>"#;
        let entries = parse_feed(rss);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].title, "Hello World");
        assert_eq!(entries[0].link, "https://example.com/1");
        assert_eq!(entries[0].summary, "Summary text");
        assert_eq!(entries[0].image, "https://example.com/thumb.jpg");
        assert!(entries[0].pub_dt.is_some());

        let atom = br#"<?xml version="1.0" encoding="UTF-8"?>
        <feed xmlns="http://www.w3.org/2005/Atom">
          <entry>
            <title>Verge Story</title>
            <link href="https://www.theverge.com/story"/>
            <content type="xhtml"><div><p>Inner</p><img src="https://cdn.vox-cdn.com/pic.png"/></div></content>
            <published>2026-10-12T10:00:00Z</published>
          </entry>
        </feed>"#;
        let entries = parse_feed(atom);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].link, "https://www.theverge.com/story");
        assert_eq!(entries[0].image, "https://cdn.vox-cdn.com/pic.png");
        assert_eq!(entries[0].summary, "");

        let rdf = br#"<?xml version="1.0" encoding="ISO-8859-1"?>
        <rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns="http://purl.org/rss/1.0/" xmlns:dc="http://purl.org/dc/elements/1.1/">
          <item>
            <title>Caf&#233; AI</title>
            <link>https://example.com/rdf</link>
            <dc:date>2026-10-12T05:00:00Z</dc:date>
          </item>
        </rdf:RDF>"#;
        let entries = parse_feed(rdf);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].title, "Café AI");

        assert!(parse_feed(b"<broken").is_empty());
        assert!(parse_feed(b"\xff\xfe\x00").is_empty());
        assert!(parse_feed(br#"<?xml version="1.0" encoding="gbk"?><rss><channel/></rss>"#).is_empty());
    }

    #[test]
    fn html_unescape_cases() {
        assert_eq!(html_unescape("&quot;a&quot; &amp; &#39;b&#39; &#x4e2d; &#25991;"), "\"a\" & 'b' 中 文");
        assert_eq!(html_unescape("a &mdash; b &hellip; &copy;"), "a \u{2014} b \u{2026} \u{00A9}");
        assert_eq!(html_unescape("&a&amp; &unknown; &"), "&a& &unknown; &");
        assert_eq!(html_unescape("&#0; &#9999999;"), "\u{FFFD} \u{FFFD}");
    }

    #[test]
    fn og_image_and_host_filtering() {
        let dir = TempDir::new("og");
        dir.write("ok.html", r#"<html><head><meta property="og:image" content="https://img-ok.example.org/a.jpg?x=1&amp;y=2"/></head></html>"#);
        dir.write("rev.html", r#"<html><head><meta content="https://img-rev.example.org/pic.webp" name="og:image"/></head></html>"#);
        dir.write("junk.html", r#"<html><head><meta property="og:image" content="https://example.org/site-logo.png"/></head></html>"#);
        dir.write("none.html", r#"<html><head></head></html>"#);
        dir.write(
            "index.json",
            &json!({
                "now": 1791793800,
                "pages": {
                    "https://example.org/ok": {"file": "ok.html"},
                    "https://example.org/rev": {"file": "rev.html"},
                    "https://example.org/junk": {"file": "junk.html"},
                    "https://example.org/none": {"file": "none.html"}
                }
            })
            .to_string(),
        );
        let net = Net::new(Some(dir.path()));
        assert_eq!(
            og_image_of(&net, "https://example.org/ok"),
            Some("https://img-ok.example.org/a.jpg?x=1&y=2".into())
        );
        assert_eq!(
            og_image_of(&net, "https://example.org/rev"),
            Some("https://img-rev.example.org/pic.webp".into())
        );
        assert_eq!(og_image_of(&net, "https://example.org/junk"), None);
        assert_eq!(og_image_of(&net, "https://example.org/none"), None);
        assert_eq!(og_image_of(&net, "https://www.v2ex.com/t/1"), None);
        assert_eq!(og_image_of(&net, "ftp://example.org/ok"), None);

        let hosts = save_dyn_image_hosts();
        assert!(hosts.contains(&"img-ok.example.org".to_owned()));
        assert!(hosts.contains(&"img-rev.example.org".to_owned()));

        register_image_host("https://localhost/a.png");
        register_image_host("https://127.0.0.1:8080/a.png");
        register_image_host("https://printer.local/a.png");
        let hosts = save_dyn_image_hosts();
        assert!(!hosts.iter().any(|h| h == "localhost" || h == "127.0.0.1" || h == "printer.local"));
    }

    #[test]
    fn hf_and_v2ex_missing_and_empty() {
        let dir = TempDir::new("hfv2");
        let pad = " ".repeat(220);
        let empty_props = json!({"dailyPapers": [], "pad": pad})
            .to_string()
            .replace('"', "&quot;");
        dir.write("hf_empty.html", &format!(r#"<div data-props="{empty_props}"></div>"#));
        dir.write("v2_empty.json", "[]");
        dir.write(
            "index.json",
            &json!({
                "now": 1791793800,
                "pages": {
                    HF_PAPERS_URL: {"file": "hf_empty.html"},
                    V2EX_HOT_URL: {"file": "v2_empty.json"}
                }
            })
            .to_string(),
        );
        let net = Net::new(Some(dir.path()));
        assert!(fetch_hf_daily_papers(&net).unwrap().is_empty());
        assert!(fetch_v2ex_hot(&net).unwrap().is_empty());

        let dir2 = TempDir::new("hfv2_bad");
        dir2.write("v2_bad.json", r#"[{"node":{"title":"推广"},"title":"ad"},{"node":{"title":"AI"},"title":"Good","created":1791790000}]"#);
        let props = json!({
            "dailyPapers": [
                {"title": "Paper A", "summary": "pad summary", "publishedAt": "2026-10-12T00:00:00Z", "paper": {"id": "2610.00001", "upvotes": 42, "mediaUrls": ["https://hf.co/vid.mp4", "https://hf.co/fig.png?v=1"]}, "organization": {"fullname": "Org A", "name": "orga"}},
                {"title": ""}
            ],
            "padding": pad
        })
        .to_string()
        .replace('"', "&quot;");
        dir2.write("hf_ok.html", &format!(r#"<div data-props="{props}"></div>"#));
        dir2.write(
            "index.json",
            &json!({
                "now": 1791793800,
                "pages": {
                    HF_PAPERS_URL: {"file": "hf_ok.html"},
                    V2EX_HOT_URL: {"file": "v2_bad.json"}
                }
            })
            .to_string(),
        );
        let net2 = Net::new(Some(dir2.path()));
        let hf = fetch_hf_daily_papers(&net2).unwrap();
        assert_eq!(hf.len(), 1);
        assert_eq!(hf[0].source_url, "https://huggingface.co/papers/2610.00001");
        assert_eq!(hf[0].image, "https://hf.co/fig.png?v=1");
        assert_eq!(hf[0].org, "Org A");
        assert_eq!(hf[0].heat, Some(42));

        let v2 = fetch_v2ex_hot(&net2).unwrap();
        assert_eq!(v2.len(), 1);
        assert_eq!(v2[0].title, "Good");
        assert_eq!(v2[0].summary, "Good");
        assert_eq!(v2[0].source_url, "https://www.v2ex.com/");
        assert_eq!(v2[0].heat, Some(0));
    }

    #[test]
    fn own_digest_groups_by_day_and_keeps_earlier_stories() {
        let dir = TempDir::new("digest");
        let item = |t: &str, day: &str, source: &str, heat: f64| json!({"title": t, "summary": "S", "source": source, "source_url": format!("https://e.com/{t}"), "published_at": format!("{day} 08:00"), "heat": heat});
        dir.write("ai_news_cache.json", &json!({"items": [item("low", "2026-12-28", "A", 1.0), item("top", "2026-12-28", "B", 9.0), item("chat", "2026-12-28", "V2EX 热点", 99.0), item("next", "2026-12-29", "A", 1.0)]}).to_string());
        let old = digest_briefings(&json!({"items": [item("gone", "2026-12-28", "C", 5.0)]}), &[]);
        let earlier = [old, vec![json!({"id": "other", "published_at": "2026-09-29"})]].concat();
        let news: Value = serde_json::from_slice(&fs::read(dir.path().join("ai_news_cache.json")).unwrap()).unwrap();
        let issues = digest_briefings(&news, &earlier);
        assert_eq!(issues.iter().map(|i| i["id"].as_str().unwrap()).collect::<Vec<_>>(), ["digest-20261229", "digest-20261228"]);
        assert_eq!(issues[1]["sections"].as_array().unwrap().iter().map(|s| s["heading"].as_str().unwrap()).collect::<Vec<_>>(), ["top", "low", "gone"]);
        assert_eq!(issues[1]["sources"].as_array().unwrap().len(), 3);
        assert!(digest_briefings(&json!({"items": []}), &earlier).is_empty());
        let mut later = item("top", "2026-12-28", "B", 9.0);
        (later["title_zh"], later["summary_zh"]) = ("头条".into(), "摘要".into());
        let again = digest_briefings(&json!({"items": [later]}), &issues);
        assert_eq!(again[0]["sections"].as_array().unwrap().iter().map(|s| s["heading"].as_str().unwrap()).collect::<Vec<_>>(), ["头条", "low", "gone"]);
        assert_eq!(again[0]["sections"][0]["paragraphs"], json!(["摘要"]));
        let days = |v: Vec<Value>| v.iter().map(|i| i["published_at"].as_str().unwrap().to_owned()).collect::<Vec<_>>();
        assert_eq!(days(with_digests(issues.clone(), &earlier, "")), ["2026-12-29", "2026-12-28", "2026-09-29"]);
        assert_eq!(days(with_digests(issues, &earlier, "2026-12-28")), ["2026-12-29"]);
    }

}
