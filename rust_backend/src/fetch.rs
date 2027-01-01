//! Public pages read by the news and leaderboard refresh. With `--replay` the answers and the clock come from a folder,
//! so the Python and the Rust version can be compared on identical input.
use crate::https;
use chrono::{DateTime, Local, TimeZone};
use serde_json::Value;
use std::{fmt, fs, path::{Path, PathBuf}, sync::{atomic::{AtomicUsize, Ordering}, LazyLock, Mutex}, time::Duration};

const AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) XiaoyuToolbox/2.1";
const LIMIT: usize = 64 << 20;

#[derive(Debug, Clone, Default)]
pub struct Failed { pub status: Option<u32>, pub retry_after: Option<String>, pub message: String }
impl fmt::Display for Failed { fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result { f.write_str(&self.message) } }
impl From<String> for Failed { fn from(message: String) -> Self { Self { message, ..Self::default() } } }
impl From<&str> for Failed { fn from(message: &str) -> Self { message.to_owned().into() } }
pub type Fetched<T> = Result<T, Failed>;

/// `index.json` of a replay folder: `{"now": <unix seconds>, "pages": {<url>: {"file": name} | {"status": n, "retry_after": text}}}`
struct Replay { dir: PathBuf, index: Value }
pub struct Net { replay: Option<Replay> }

impl Net {
    pub fn new(replay: Option<&Path>) -> Self {
        Self { replay: replay.map(|dir| Replay { dir: dir.into(), index: fs::read(dir.join("index.json")).ok().and_then(|b| serde_json::from_slice(&b).ok()).expect("no replay index") }) }
    }
    fn replay_body(&self, r: &Replay, url: &str) -> Fetched<Vec<u8>> {
        let page = &r.index["pages"][url];
        if let Some(name) = page["file"].as_str() {
            return fs::read(r.dir.join(name)).map_err(|e| e.to_string().into());
        }
        let status = page["status"].as_u64().map(|s| s as u32);
        Err(Failed {
            status,
            retry_after: page["retry_after"].as_str().map(Into::into),
            message: status.map_or_else(|| format!("not recorded: {url}"), |s| format!("HTTP Error {s}")),
        })
    }
    /// `_http_get`: the body of a 200 answer. `url` must already be percent encoded.
    pub fn get(&self, url: &str, timeout_s: u32) -> Fetched<Vec<u8>> { self.get_as(url, timeout_s, &[("User-Agent", AGENT), ("Accept", "*/*")]) }
    pub fn get_as(&self, url: &str, timeout_s: u32, headers: &[(&str, &str)]) -> Fetched<Vec<u8>> {
        if let Some(r) = &self.replay {
            return self.replay_body(r, url);
        }
        let request = https::Request { url, headers, body: None, timeout_ms: timeout_s as i32 * 1000, proxy: true };
        let answer = https::send_full(&request, LIMIT).map_err(|e| Failed::from(e.to_string()))?;
        if answer.status == 200 { return Ok(answer.body); }
        Err(Failed { status: Some(answer.status), message: format!("HTTP Error {}", answer.status), retry_after: answer.retry_after })
    }
    /// Sends a JSON POST request and returns the body on HTTP 200.
    pub fn post_json(&self, url: &str, timeout_s: u32, headers: &[(&str, &str)], body: &[u8]) -> Fetched<Vec<u8>> {
        if let Some(r) = &self.replay {
            return self.replay_body(r, url);
        }
        let request = https::Request { url, headers, body: Some(body), timeout_ms: timeout_s as i32 * 1000, proxy: true };
        let answer = https::send_full(&request, LIMIT).map_err(|e| Failed::from(e.to_string()))?;
        if answer.status == 200 { return Ok(answer.body); }
        Err(Failed { status: Some(answer.status), message: format!("HTTP Error {}", answer.status), retry_after: answer.retry_after })
    }
    /// Best-effort HEAD request returning one response header; errors are ignored as `None`.
    pub fn head_header(&self, url: &str, timeout_s: u32, headers: &[(&str, &str)], header_name: &str) -> Option<String> {
        if let Some(r) = &self.replay {
            let hdrs = r.index["pages"][url]["headers"].as_object()?;
            return hdrs.iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(header_name))
                .and_then(|(_, v)| v.as_str())
                .map(str::to_owned);
        }
        let request = https::Request { url, headers, body: None, timeout_ms: timeout_s as i32 * 1000, proxy: true };
        https::open_method(&request, "HEAD").ok()?.custom_header(header_name)
    }
    /// The page as text; bytes that are not UTF-8 are replaced.
    pub fn text(&self, url: &str, timeout_s: u32) -> Fetched<String> { self.get(url, timeout_s).map(|b| String::from_utf8_lossy(&b).into_owned()) }
    /// `_rsc_stream`: the data parts of a Next.js page joined into one text.
    pub fn rsc_stream(&self, url: &str, timeout_s: u32) -> Fetched<String> { Ok(rsc_parts(&self.text(url, timeout_s)?)) }

    pub fn now(&self) -> DateTime<Local> {
        self.replay.as_ref().and_then(|r| r.index["now"].as_i64()).and_then(|s| Local.timestamp_opt(s, 0).single()).unwrap_or_else(Local::now)
    }
    /// `time.strftime("%Y-%m-%d %H:%M:%S")`
    pub fn stamp(&self) -> String { self.now().format("%Y-%m-%d %H:%M:%S").to_string() }
    /// `time.strftime("%Y-%m-%d")`
    pub fn today(&self) -> String { self.now().format("%Y-%m-%d").to_string() }
    /// Waits between attempts; a replay does not wait.
    pub fn pause(&self, time: Duration) { if self.replay.is_none() { std::thread::sleep(time); } }
}

fn rsc_parts(html: &str) -> String {
    static PUSH: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r#"(?s)self\.__next_f\.push\((\[1,".*?"\])\)</script>"#).unwrap());
    PUSH.captures_iter(html).filter_map(|c| serde_json::from_str::<Value>(&c[1]).ok()?[1].as_str().map(str::to_owned)).collect()
}
/// `json.JSONDecoder().raw_decode(text, start)`: the value starting at `start` and the offset behind it.
pub fn json_at(text: &str, start: usize) -> Option<(Value, usize)> {
    let mut values = serde_json::Deserializer::from_str(text.get(start..)?).into_iter::<Value>();
    let value = values.next()?.ok()?;
    Some((value, start + values.byte_offset()))
}
/// `_rsc_arrays`: the longest array of objects whose first object has `key`; empty when there is none.
pub fn rsc_arrays(stream: &str, key: &str) -> Vec<Value> {
    let mut best = Vec::new();
    for (start, _) in stream.match_indices("[{\"") {
        if let Some((Value::Array(rows), _)) = json_at(stream, start) {
            if rows.len() > best.len() && rows[0].get(key).is_some() { best = rows; }
        }
    }
    best
}
/// `ThreadPoolExecutor(workers).map`: results in the order of the input.
pub fn parallel<T: Sync, R: Send>(items: &[T], workers: usize, run: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let (next, out) = (AtomicUsize::new(0), Mutex::new(Vec::with_capacity(items.len())));
    std::thread::scope(|s| for _ in 0..workers.min(items.len()) {
        s.spawn(|| while let Some((i, item)) = { let i = next.fetch_add(1, Ordering::Relaxed); items.get(i).map(|v| (i, v)) } {
            let result = run(item);
            out.lock().unwrap_or_else(|e| e.into_inner()).push((i, result));
        });
    });
    let mut out = out.into_inner().unwrap_or_else(|e| e.into_inner());
    out.sort_by_key(|(i, _)| *i);
    out.into_iter().map(|(_, r)| r).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test] fn next_pages() {
        let page = r#"<script>self.__next_f.push([1,"a:[{\"k\":1}]\n"])</script><script>self.__next_f.push([1,"b:[{\"k\":2},{\"k\":3}] [{\"x\":[{\"k\":9}]}]"])</script><script>self.__next_f.push([2,"no"])</script>"#;
        let stream = rsc_parts(page);
        assert_eq!(stream, "a:[{\"k\":1}]\nb:[{\"k\":2},{\"k\":3}] [{\"x\":[{\"k\":9}]}]");
        assert_eq!(rsc_arrays(&stream, "k"), [json!({"k": 2}), json!({"k": 3})]);
        assert!(rsc_arrays(&stream, "none").is_empty());
        assert_eq!(json_at("x{\"a\":1} tail", 1), Some((json!({"a": 1}), 8)));
    }
    #[test] fn parallel_keeps_order() {
        assert_eq!(parallel(&(0..50).collect::<Vec<i32>>(), 4, |n| n * 2), (0..50).map(|n| n * 2).collect::<Vec<_>>());
        assert!(parallel(&[] as &[i32], 4, |n| *n).is_empty());
    }
}
