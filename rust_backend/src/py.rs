//! Python semantics that stored data and the web UI already depend on.
use chrono::{DateTime, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::{json, Value};
use std::{collections::HashMap, fs::{self, Metadata}, io::{self, Write}, path::Path, sync::atomic::{AtomicU32, Ordering}, time::UNIX_EPOCH};

pub fn truthy(v: &Value) -> bool {
    match v { Value::Null => false, Value::Bool(b) => *b, Value::Number(n) => n.as_f64() != Some(0.0), Value::String(s) => !s.is_empty(), Value::Array(a) => !a.is_empty(), Value::Object(o) => !o.is_empty() }
}
/// `str(value or "")`
pub fn text(v: &Value) -> String {
    match v { Value::String(s) => s.clone(), Value::Bool(true) => "True".into(), v if !truthy(v) => String::new(), v => v.to_string() }
}
/// First truthy value as text: `a or b or ""`.
pub fn either(items: &[&Value]) -> String { items.iter().find(|v| truthy(v)).map(|v| text(v)).unwrap_or_default() }
/// `int(value or 0)`
pub fn int(v: &Value) -> i64 {
    match v { Value::Number(n) => n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or(0.0) as i64), Value::Bool(b) => *b as i64, Value::String(s) => s.trim().parse().unwrap_or(0), _ => 0 }
}
pub fn round(value: f64, digits: usize) -> f64 { format!("{value:.digits$}").parse().unwrap_or(value) }
/// Writes beside the target and renames, so a reader never sees half a file.
pub fn replace_file(path: &Path, data: &[u8]) -> io::Result<()> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let dir = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".xy-{}-{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    let result = (|| {
        let mut file = fs::File::create_new(&tmp)?;
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if result.is_err() { let _ = fs::remove_file(&tmp); }
    result
}
/// A cache file; readers do not depend on the indentation.
pub fn write_json(path: &Path, v: &Value) -> io::Result<()> { replace_file(path, &serde_json::to_vec_pretty(v)?) }
/// An answer for the page without sign-ins: the fields that hold one are left out wherever they are.
pub fn without_secrets(mut v: Value) -> Value {
    const NAMES: [&str; 11] = ["credential", "authPayload", "access_token", "refresh_token", "id_token", "accessToken", "refreshToken", "securityOauthToken", "cookie", "password", "api_key"];
    fn clean(v: &mut Value) {
        match v {
            // `token` alone is also the name of a count.
            Value::Object(o) => { o.retain(|k, x| !NAMES.contains(&k.as_str()) && !(k == "token" && (x.is_string() || x.is_object()))); o.values_mut().for_each(clean); }
            Value::Array(a) => a.iter_mut().for_each(clean),
            _ => {}
        }
    }
    clean(&mut v);
    v
}
pub fn head(s: &str, chars: usize) -> &str { s.char_indices().nth(chars).map_or(s, |(i, _)| &s[..i]) }
pub fn clip(s: &str, chars: usize) -> String { let h = head(s, chars); if h.len() == s.len() { s.into() } else { format!("{h}\n... (truncated)") } }
/// `str.splitlines()`
pub fn splitlines(s: &str) -> Vec<&str> {
    let (mut out, mut start) = (Vec::new(), 0);
    let mut it = s.char_indices().peekable();
    while let Some((i, c)) = it.next() {
        if !matches!(c, '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}') { continue; }
        out.push(&s[start..i]);
        start = i + c.len_utf8();
        if c == '\r' && it.peek().is_some_and(|(_, n)| *n == '\n') { it.next(); start += 1; }
    }
    if start < s.len() { out.push(&s[start..]); }
    out
}

/// `st_mtime`: seconds with the same float rounding as Python.
pub fn mtime(m: &Metadata) -> f64 {
    m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0.0, |d| d.as_secs() as f64 + d.subsec_nanos() as f64 * 1e-9)
}
/// Text without an offset is local time, as in `datetime.astimezone()`.
pub fn time(v: &Value) -> Option<DateTime<FixedOffset>> {
    if !truthy(v) { return None; }
    if let Some(mut n) = v.as_f64() {
        if n > 1e12 { n /= 1000.0; }
        let (whole, part) = (n.floor(), n - n.floor());
        return Some(DateTime::from_timestamp_micros(whole as i64 * 1_000_000 + (part * 1e6).round_ties_even() as i64)?.fixed_offset());
    }
    let s = v.as_str()?.trim().replacen(' ', "T", 1);
    if let Ok(d) = DateTime::parse_from_rfc3339(&s) { return micros(d); }
    for f in ["%Y-%m-%dT%H:%M:%S%.f%z", "%Y-%m-%dT%H:%M%z"] { if let Ok(d) = DateTime::parse_from_str(&s, f) { return micros(d); } }
    let naive = ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"].iter().find_map(|f| NaiveDateTime::parse_from_str(&s, f).ok())
        .or_else(|| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok().and_then(|d| d.and_hms_opt(0, 0, 0)))?;
    micros(Local.from_local_datetime(&naive).earliest()?.fixed_offset())
}
fn micros(d: DateTime<FixedOffset>) -> Option<DateTime<FixedOffset>> { Some(DateTime::from_timestamp_micros(d.timestamp_micros())?.with_timezone(d.offset())) }
pub fn local(v: &Value) -> String { time(v).map_or("-".into(), |d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()) }
/// `int(dt.timestamp() * 1000)`, including its float truncation.
pub fn millis(v: &Value) -> Option<i64> { time(v).map(|d| (d.timestamp_micros() as f64 / 1e6 * 1000.0) as i64) }
pub fn seconds_between(a: &Value, b: &Value) -> Value {
    match (time(a), time(b)) { (Some(a), Some(b)) => json!(round((b.timestamp_micros() - a.timestamp_micros()) as f64 / 1e6, 1)), _ => Value::Null }
}
pub fn now() -> f64 { Utc::now().timestamp_micros() as f64 / 1e6 }

/// `difflib.unified_diff(old, new, "a/<label>", "b/<label>", n=2, lineterm="")`; other algorithms choose different hunks.
pub fn unified_diff(old: &str, new: &str, label: &str, max: usize) -> String {
    let (a, b) = (splitlines(old), splitlines(new));
    let codes = opcodes(&a, &b);
    let mut out = Vec::<String>::new();
    for group in grouped(codes, 2) {
        if out.is_empty() { out.push(format!("--- a/{label}")); out.push(format!("+++ b/{label}")); }
        let (first, last) = (group[0], group[group.len() - 1]);
        out.push(format!("@@ -{} +{} @@", range(first.1, last.2), range(first.3, last.4)));
        for (equal, i1, i2, j1, j2) in group {
            if equal { out.extend(a[i1..i2].iter().map(|l| format!(" {l}"))); continue; }
            out.extend(a[i1..i2].iter().map(|l| format!("-{l}")));
            out.extend(b[j1..j2].iter().map(|l| format!("+{l}")));
        }
    }
    clip(&out.join("\n"), max)
}
type Code = (bool, usize, usize, usize, usize);
fn range(start: usize, stop: usize) -> String {
    match stop - start { 1 => format!("{}", start + 1), 0 => format!("{start},0"), n => format!("{},{n}", start + 1) }
}
fn opcodes(a: &[&str], b: &[&str]) -> Vec<Code> {
    let mut index = HashMap::<&str, Vec<usize>>::new();
    for (j, line) in b.iter().enumerate() { index.entry(line).or_default().push(j); }
    // difflib ignores lines filling more than 1% of a long file while searching for anchors
    if b.len() >= 200 { let limit = b.len() / 100 + 1; index.retain(|_, v| v.len() <= limit); }
    let (mut queue, mut blocks) = (vec![(0, a.len(), 0, b.len())], Vec::new());
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let (mut bi, mut bj, mut size) = (alo, blo, 0);
        let mut lengths = HashMap::<usize, usize>::new();
        for i in alo..ahi {
            let mut next = HashMap::new();
            for &j in index.get(a[i]).into_iter().flatten().filter(|j| (blo..bhi).contains(*j)) {
                let k = j.checked_sub(1).and_then(|p| lengths.get(&p)).copied().unwrap_or(0) + 1;
                next.insert(j, k);
                if k > size { (bi, bj, size) = (i + 1 - k, j + 1 - k, k); }
            }
            lengths = next;
        }
        while bi > alo && bj > blo && a[bi - 1] == b[bj - 1] { bi -= 1; bj -= 1; size += 1; }
        while bi + size < ahi && bj + size < bhi && a[bi + size] == b[bj + size] { size += 1; }
        if size == 0 { continue; }
        blocks.push((bi, bj, size));
        if alo < bi && blo < bj { queue.push((alo, bi, blo, bj)); }
        if bi + size < ahi && bj + size < bhi { queue.push((bi + size, ahi, bj + size, bhi)); }
    }
    blocks.sort_unstable();
    let mut merged = Vec::<(usize, usize, usize)>::new();
    for (i, j, k) in blocks {
        match merged.last_mut() { Some(p) if p.0 + p.2 == i && p.1 + p.2 == j => p.2 += k, _ => merged.push((i, j, k)) }
    }
    merged.push((a.len(), b.len(), 0));
    let (mut i, mut j, mut codes) = (0, 0, Vec::new());
    for (ai, bj, size) in merged {
        if i < ai || j < bj { codes.push((false, i, ai, j, bj)); }
        (i, j) = (ai + size, bj + size);
        if size > 0 { codes.push((true, ai, i, bj, j)); }
    }
    codes
}
fn grouped(mut codes: Vec<Code>, n: usize) -> Vec<Vec<Code>> {
    if let Some(c) = codes.first_mut().filter(|c| c.0) { c.1 = c.1.max(c.2.saturating_sub(n)); c.3 = c.3.max(c.4.saturating_sub(n)); }
    if let Some(c) = codes.last_mut().filter(|c| c.0) { c.2 = c.2.min(c.1 + n); c.4 = c.4.min(c.3 + n); }
    let (mut out, mut group) = (Vec::new(), Vec::new());
    for (equal, mut i1, i2, mut j1, j2) in codes {
        if equal && i2 - i1 > 2 * n {
            group.push((true, i1, i2.min(i1 + n), j1, j2.min(j1 + n)));
            out.push(std::mem::take(&mut group));
            i1 = i1.max(i2.saturating_sub(n)); j1 = j1.max(j2.saturating_sub(n));
        }
        group.push((equal, i1, i2, j1, j2));
    }
    if !group.is_empty() && !(group.len() == 1 && group[0].0) { out.push(group); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn times_match_python() {
        assert_eq!(millis(&json!("2026-11-27 01:05:00.1234567+00:00")), Some(1795741500123));
        assert_eq!(millis(&json!("2026-11-27T01:05:00Z")), millis(&json!(1795741500)));
        assert_eq!(millis(&json!(1795741500000i64)), millis(&json!(1795741500)));
        assert_eq!((millis(&json!("bad")), local(&Value::Null)), (None, "-".into()));
    }
    #[test] fn text_helpers_match_python() {
        assert_eq!(splitlines("a\r\nb\u{2028}c\n\nd\n"), ["a", "b", "c", "", "d"]);
        assert_eq!((clip("中文字", 2), clip("中文", 2)), ("中文\n... (truncated)".into(), "中文".into()));
        assert_eq!(unified_diff("a\nb\nc\nd\ne\nf", "a\nb\nc\nX\ne\nf", "t", 8000), "--- a/t\n+++ b/t\n@@ -2,5 +2,5 @@\n b\n c\n-d\n+X\n e\n f");
        assert_eq!(unified_diff("x", "x", "t", 8000), "");
        assert_eq!(unified_diff("", "n", "t", 8000), "--- a/t\n+++ b/t\n@@ -0,0 +1 @@\n+n");
    }
}
