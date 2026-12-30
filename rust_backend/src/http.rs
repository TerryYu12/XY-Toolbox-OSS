//! Minimal HTTP/1.1 front: one request per connection, like the Python service it replaces.
use crate::App;
use serde_json::{json, Value};
use std::{fs, io::{self, Read, Write}, net::{Ipv4Addr, Shutdown, TcpListener, TcpStream}, path::{Path, PathBuf}, sync::Arc, time::Duration};

const HEAD_LIMIT: usize = 64 * 1024;
pub enum Body { Empty, TooLarge, Data(Vec<u8>) }
impl Body {
    /// The JSON body; anything unreadable counts as an empty object.
    pub fn object(self) -> serde_json::Value { if let Body::Data(b) = self { serde_json::from_slice(&b).ok().filter(serde_json::Value::is_object).unwrap_or_else(|| serde_json::json!({})) } else { serde_json::json!({}) } }
}

pub fn serve(listener: TcpListener, app: Arc<App>) {
    for stream in listener.incoming().flatten() {
        let app = app.clone();
        // A failed spawn drops the stream, which closes that one connection only.
        let _ = std::thread::Builder::new().spawn(move || { let _ = handle(stream, &app); });
    }
}

/// First value per name, like `parse_qs(...)[name][0]`; blank values count as absent.
pub struct Query(Vec<(String, String)>);
impl Query {
    fn parse(target: &str) -> Self {
        let raw = target.split_once('?').map_or("", |(_, q)| q).split('#').next().unwrap_or("");
        Self(raw.split('&').filter_map(|p| p.split_once('=')).filter(|(_, v)| !v.is_empty())
            .map(|(k, v)| (percent_decode(&k.replace('+', " ")), percent_decode(&v.replace('+', " ")))).collect())
    }
    pub fn get(&self, name: &str) -> Option<&str> { self.0.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()) }
    pub fn to_map(&self) -> std::collections::HashMap<String, String> {
        let mut out = std::collections::HashMap::new();
        for (k, v) in &self.0 {
            out.entry(k.clone()).or_insert_with(|| v.clone());
        }
        out
    }
}
pub fn percent_decode(s: &str) -> String {
    let (raw, mut out, mut i) = (s.as_bytes(), Vec::new(), 0);
    while i < raw.len() {
        let hex = (raw[i] == b'%').then(|| raw.get(i + 1..i + 3)).flatten().filter(|h| h.iter().all(u8::is_ascii_hexdigit)).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(raw[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}
/// JSON from the Python service; `None` when disabled (`port == 0`), down, slow or answering with an error.
pub fn fetch(port: u16, target: &str, timeout: Duration) -> Option<Value> {
    if port == 0 { return None; }
    let mut s = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.write_all(format!("GET {target} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).ok()?;
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).ok()?;
    let end = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    raw[..end].split(|b| *b == b' ').nth(1).filter(|c| *c == b"200")?;
    serde_json::from_slice(&raw[end + 4..]).ok()
}

struct Head { method: String, target: String, headers: Vec<(String, String)> }
impl Head {
    fn parse(raw: &[u8]) -> Option<Self> {
        let text = raw.iter().map(|b| *b as char).collect::<String>(); // header bytes are Latin-1
        let mut lines = text.split("\r\n");
        let mut first = lines.next()?.split(' ');
        let (method, target, version) = (first.next()?, first.next()?, first.next()?);
        if first.next().is_some() || !version.starts_with("HTTP/1.") || !target.starts_with('/') { return None; }
        let headers = lines.filter(|l| !l.is_empty()).map(|l| l.split_once(':').filter(|(k, _)| !k.is_empty() && !k.contains([' ', '\t']))
            .map(|(k, v)| (k.to_owned(), v.trim().to_owned()))).collect::<Option<Vec<_>>>()?;
        Some(Self { method: method.into(), target: target.into(), headers })
    }
    fn get(&self, name: &str) -> Option<&str> { self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()) }
    fn path(&self) -> &str { self.target.split(['?', '#']).next().unwrap_or("/") }
    /// Conflicting or non-numeric lengths are refused: relaying them would let two parsers disagree.
    fn length(&self) -> Option<usize> {
        let mut all = self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).map(|(_, v)| v);
        let Some(first) = all.next() else { return Some(0) };
        if all.any(|v| v != first) || !first.bytes().all(|b| b.is_ascii_digit()) { return None; }
        first.parse().ok()
    }
}

/// Whether a request comes from the toolbox itself or a local program. Any page open in a browser can send requests to this
/// port: its origin, or the host name it had pointed here, gives it away. `Ok` holds the page's origin if there is one.
fn own_request(head: &Head, port: u16) -> Result<String, ()> {
    const NAMES: [&str; 3] = ["127.0.0.1", "localhost", "[::1]"];
    let own = |h: &str| NAMES.iter().any(|n| h.eq_ignore_ascii_case(&format!("{n}:{port}")));
    if head.get("host").is_some_and(|h| !own(h) && !NAMES.iter().any(|n| h.eq_ignore_ascii_case(n))) { return Err(()); }
    if head.path().starts_with("/api/") && head.get("sec-fetch-site").is_some_and(|s| s.eq_ignore_ascii_case("cross-site")) { return Err(()); }
    match head.get("origin") {
        None => Ok(String::new()),
        Some(o) if o.strip_prefix("http://").is_some_and(own) => Ok(o.to_owned()),
        Some(_) => Err(()),
    }
}

fn handle(mut client: TcpStream, app: &App) -> io::Result<()> {
    PAGE.with(|p| p.borrow_mut().clear());
    client.set_read_timeout(Some(Duration::from_secs(30)))?;
    let mut buffer = Vec::new();
    let end = loop {
        if let Some(i) = buffer.windows(4).position(|w| w == b"\r\n\r\n") { break i; }
        if buffer.len() > HEAD_LIMIT { return reply(&mut client, 431, &json!({"error": "请求头过大"})); }
        let mut chunk = [0u8; 8192];
        let n = client.read(&mut chunk)?;
        if n == 0 { return Ok(()); }
        buffer.extend_from_slice(&chunk[..n]);
    };
    let early = buffer.split_off(end + 4);
    let Some(head) = Head::parse(&buffer[..end]) else { return reply(&mut client, 400, &json!({"error": "请求格式无效"})) };
    let Some(length) = head.length().filter(|_| head.get("transfer-encoding").is_none()) else {
        return reply(&mut client, 400, &json!({"error": "请求长度无效"}));
    };
    match own_request(&head, client.local_addr()?.port()) {
        Ok(origin) => PAGE.with(|p| *p.borrow_mut() = origin),
        Err(()) => return reply(&mut client, 403, &json!({"error": "只接受工具箱自己的页面和本机程序"})),
    }
    if !app.migrated(&head.method, head.path()) {
        if app.upstream == 0 {
            if head.method == "OPTIONS" { return preflight(&mut client); }
            if head.method == "GET" && !head.path().starts_with("/api/") {
                return serve_webui(&mut client, &app.data_dir, head.path());
            }
            return reply(&mut client, 404, &json!({"error": "not found"}));
        }
        return relay(client, app.upstream, &head, early, length);
    }
    if head.method == "OPTIONS" { return preflight(&mut client); }
    if head.method=="POST" && (head.path().starts_with("/api/cleaner/")
    ) {
        let local_origin=head.get("origin").is_none_or(|o|{
            head.get("host").is_some_and(|h|h.starts_with("127.0.0.1:") && h[10..].parse::<u16>().ok()==client.local_addr().ok().map(|a|a.port()) && o==format!("http://{h}"))
        });
        if !local_origin || !head.get("content-type").is_some_and(|v|v.split(';').next().is_some_and(|t|t.trim().eq_ignore_ascii_case("application/json"))){
            return reply(&mut client,403,&json!({"error":"仅接受本机 JSON 操作"}));
        }
    }
    let body = if length == 0 { Body::Empty } else if length > App::body_limit(head.path()) { Body::TooLarge } else {
        let mut data = early;
        data.truncate(length);
        let missing = (length - data.len()) as u64;
        if (&mut client).take(missing).read_to_end(&mut data)? as u64 != missing { return Ok(()); }
        Body::Data(data)
    };
    if head.path() == "/api/ai/image" {
        return match app.picture(&Query::parse(&head.target)) {
            Ok((kind, data)) => {
                client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: public, max-age=86400\r\nConnection: close\r\n\r\n", data.len()).as_bytes())?;
                client.write_all(&data)?;
                finish(&mut client)
            }
            Err((code, value)) => reply(&mut client, code, &value),
        };
    }
    if head.method == "GET" && matches!(head.path(), "/api/clashnodes/export" | "/api/clashnodes/report" | "/api/clashnodes/export-config") {
        if let Some(dl) = app.clashnodes_download(head.path(), &Query::parse(&head.target)) {
            return match dl {
                Ok((ct, filename, content)) => {
                    let safe_name = filename.replace(['"', '\r', '\n'], "");
                    client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nContent-Disposition: attachment; filename=\"{safe_name}\"\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n", content.len()).as_bytes())?;
                    client.write_all(&content)?;
                    finish(&mut client)
                }
                Err((code, value)) => reply(&mut client, code, &value),
            };
        }
    }
    let (code, value) = app.answer(&head.method, head.path(), &Query::parse(&head.target), body);
    reply(&mut client, code, &value)
}

fn safe_webui_path(data_dir: &Path, raw_path: &str) -> Option<PathBuf> {
    let clean = raw_path.trim_start_matches('/');
    let rel = if clean.is_empty() { "index.html".to_owned() } else { percent_decode(clean) };
    if rel.is_empty() || rel.contains("..") || rel.contains(['\\', ':', '\0']) { return None; }
    let mut path = data_dir.join("webui");
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." { return None; }
        path.push(seg);
    }
    path.is_file().then_some(path)
}

fn webui_mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "ttf" => "font/ttf",
        "txt" | "md" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

fn serve_webui(client: &mut TcpStream, data_dir: &Path, raw_path: &str) -> io::Result<()> {
    let Some(path) = safe_webui_path(data_dir, raw_path) else {
        return reply(client, 404, &json!({"error": "not found"}));
    };
    let Ok(bytes) = fs::read(&path) else {
        return reply(client, 404, &json!({"error": "not found"}));
    };
    let mime = webui_mime(&path);
    client.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n", bytes.len()).as_bytes())?;
    client.write_all(&bytes)?;
    finish(client)
}

thread_local! {
    /// Origin of the toolbox page being answered; each connection has its own thread.
    static PAGE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}
/// Only the toolbox's own page may read answers: opened as `localhost` it calls `127.0.0.1`, which is another origin.
fn cors() -> String {
    PAGE.with(|p| if p.borrow().is_empty() { String::new() } else { format!("Access-Control-Allow-Origin: {}\r\nVary: Origin\r\nAccess-Control-Allow-Methods: GET, POST, OPTIONS, DELETE\r\nAccess-Control-Allow-Headers: Content-Type, Authorization\r\n", p.borrow()) })
}
fn preflight(client: &mut TcpStream) -> io::Result<()> {
    client.write_all(format!("HTTP/1.1 200 OK\r\n{}Content-Length: 0\r\nConnection: close\r\n\r\n", cors()).as_bytes())?;
    finish(client)
}
fn reply(client: &mut TcpStream, code: u16, value: &Value) -> io::Result<()> {
    let reason = match code { 200 => "OK", 400 => "Bad Request", 401 => "Unauthorized", 403 => "Forbidden", 404 => "Not Found", 409 => "Conflict", 413 => "Content Too Large", 429 => "Too Many Requests", 431 => "Request Header Fields Too Large", 502 => "Bad Gateway", 503 => "Service Unavailable", _ => "Internal Server Error" };
    let body = value.to_string();
    client.write_all(format!("HTTP/1.1 {code} {reason}\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n{}Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}", body.len(), cors()).as_bytes())?;
    finish(client)
}
/// Closing with unread input makes Windows reset the connection and lose the reply, so drain a little first.
fn finish(client: &mut TcpStream) -> io::Result<()> {
    client.shutdown(Shutdown::Write)?;
    client.set_read_timeout(Some(Duration::from_millis(500)))?;
    let _ = io::copy(&mut client.take(32_000_000), &mut io::sink());
    Ok(())
}

/// Byte-for-byte relay, so server-sent events and downloads stream through unchanged.
fn relay(mut client: TcpStream, upstream: u16, head: &Head, mut early: Vec<u8>, length: usize) -> io::Result<()> {
    let address = (Ipv4Addr::LOCALHOST, upstream).into();
    let Ok(mut server) = TcpStream::connect_timeout(&address, Duration::from_secs(3)) else {
        return reply(&mut client, 502, &json!({"error": "Python 后台未连接"}));
    };
    let mut request = format!("{} {} HTTP/1.1\r\n", head.method, head.target);
    for (k, v) in head.headers.iter().filter(|(k, _)| !["connection", "keep-alive", "proxy-connection", "expect"].iter().any(|h| k.eq_ignore_ascii_case(h))) {
        request.push_str(&format!("{k}: {v}\r\n"));
    }
    request.push_str("Connection: close\r\n\r\n");
    server.write_all(&request.chars().map(|c| c as u8).collect::<Vec<_>>())?;
    if head.get("expect").is_some_and(|v| v.eq_ignore_ascii_case("100-continue")) { client.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?; }
    early.truncate(length);
    // The service may refuse a large upload early; its answer still has to reach the client.
    if server.write_all(&early).is_ok() { let _ = io::copy(&mut (&mut client).take((length - early.len()) as u64), &mut server); }
    let sent = io::copy(&mut server, &mut client);
    if matches!(sent, Ok(0)) { return reply(&mut client, 502, &json!({"error": "Python 后台没有返回内容"})); }
    sent?;
    finish(&mut client)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn pages_of_other_sites_are_refused() {
        let ask = |lines: &str| own_request(&Head::parse(format!("GET /api/x HTTP/1.1{lines}").as_bytes()).unwrap(), 8790);
        assert_eq!(ask("\r\nHost: 127.0.0.1:8790"), Ok(String::new()));
        assert_eq!(ask("\r\nHost: 127.0.0.1:8790\r\nOrigin: http://localhost:8790"), Ok("http://localhost:8790".into()));
        for bad in ["Origin: https://evil.example", "Origin: null", "Origin: http://127.0.0.1:4000", "Origin: http://localhost:8790.evil.example", "Sec-Fetch-Site: cross-site"] {
            assert!(ask(&format!("\r\nHost: 127.0.0.1:8790\r\n{bad}")).is_err(), "{bad}");
        }
        assert!(ask("\r\nHost: evil.example:8790").is_err()); // a name that was pointed at this computer
    }
    #[test] fn head_parsing_refuses_ambiguous_requests() {
        let h = Head::parse(b"POST /api/x?a=/b HTTP/1.1\r\nHost: a\r\ncontent-length: 12").unwrap();
        assert_eq!((h.path(), h.length(), h.get("HOST")), ("/api/x", Some(12), Some("a")));
        for bad in ["Content-Length: 1\r\nContent-Length: 2", "Content-Length: +5", "Content-Length: -1"] {
            assert_eq!(Head::parse(format!("GET / HTTP/1.1\r\n{bad}").as_bytes()).unwrap().length(), None, "{bad}");
        }
        for bad in ["GET http://x/ HTTP/1.1", "GET /", "GET / HTTP/2", "GET / HTTP/1.1\r\nBad Name: x", "GET / HTTP/1.1\r\n: x"] {
            assert!(Head::parse(bad.as_bytes()).is_none(), "{bad}");
        }
    }
    #[test] fn queries_decode_like_parse_qs() {
        let q = Query::parse("/x?a=1&a=2&b=&c=%E4%B8%AD+x%zz#f");
        assert_eq!((q.get("a"), q.get("b"), q.get("c")), (Some("1"), None, Some("中 x%zz")));
    }
    #[test] fn relay_streams_before_the_upstream_finishes() {
        let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = upstream.local_addr().unwrap().port();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut s, _) = upstream.accept().unwrap();
            let mut seen = Vec::new(); let mut b = [0u8; 512];
            while !seen.ends_with(b"hello") { let n = s.read(&mut b).unwrap(); seen.extend_from_slice(&b[..n]); }
            assert!(String::from_utf8_lossy(&seen).contains("Connection: close") && !String::from_utf8_lossy(&seen).contains("keep-alive"));
            s.write_all(b"HTTP/1.0 200 OK\r\n\r\ndata: 1\n\n").unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap(); // only released once the client saw event 1
            s.write_all(b"data: 2\n\n").unwrap();
        });
        let front = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = front.local_addr().unwrap();
        let app = Arc::new(App { 
codex: None, antigravity_sw: None, clash_inspector: None, clash_nodes: None, tools:None, data_dir: std::path::PathBuf::from("unused"), local_appdata: std::path::PathBuf::from("unused"), listen_port: 0, sysmon: crate::sysmon::Sysmon::new(std::path::Path::new("unused")), toolbox: crate::toolbox::Toolbox::new(std::path::Path::new("unused")), hotkeys: crate::hotkeys::Hotkeys::new(std::path::Path::new("unused")), desktop: None, translate: Arc::new(crate::translate::Translator::new(std::path::Path::new("unused"), std::path::Path::new("unused"))), local: Arc::new(crate::local::Local::new(Arc::new(crate::translate::Translator::new(std::path::Path::new("unused"), std::path::Path::new("unused"))))), refresh: None, epic: None, ai: crate::ai::Library::new(std::path::Path::new("unused")), clipboard: None, appearance: crate::appearance::Store::new("unused".into()), monitor: crate::monitor::Monitor::new(port, "unused".as_ref(), None, None), quota: crate::quota::Quota::new(port, "unused".as_ref(), "unused".as_ref(), "unused".as_ref(), "unused".as_ref(), false), stats: crate::stats::Stats::new("unused".as_ref()), sources: Arc::new(crate::sources::Sources::new("unused".as_ref(), "unused".as_ref())), insight: crate::insight::Insight::new("unused".as_ref(), "unused".as_ref()), pulse: crate::pulse::Pulse::new("unused".as_ref(), "unused".as_ref()), weather: Default::default(), upstream: port });
        std::thread::spawn(move || serve(front, app));
        let mut c = TcpStream::connect(at).unwrap();
        c.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        c.write_all(b"POST /sse HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: keep-alive\r\nContent-Length: 5\r\n\r\nhello").unwrap();
        let mut got = Vec::new(); let mut b = [0u8; 512];
        while !got.ends_with(b"data: 1\n\n") { let n = c.read(&mut b).unwrap(); assert!(n > 0); got.extend_from_slice(&b[..n]); }
        go.send(()).unwrap();
        c.read_to_end(&mut got).unwrap();
        assert!(got.ends_with(b"data: 2\n\n"));
    }
    #[test] fn standalone_serves_webui_and_blocks_traversal() {
        let dir = std::env::temp_dir().join(format!("xy-webui-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("webui")).unwrap();
        fs::write(dir.join("secret.txt"), "topsecret").unwrap();
        fs::write(dir.join("webui/index.html"), "<h1>ok</h1>").unwrap();
        fs::write(dir.join("webui/app.js"), "console.log(1)").unwrap();
        assert!(safe_webui_path(&dir, "/../secret.txt").is_none());
        assert!(safe_webui_path(&dir, "/%2e%2e/secret.txt").is_none());
        assert_eq!(webui_mime(Path::new("x.js")), "application/javascript; charset=utf-8");

        let front = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let at = front.local_addr().unwrap();
        let app = Arc::new(App { 
codex: None, antigravity_sw: None, clash_inspector: None, clash_nodes: None, tools:None, data_dir: dir.clone(), local_appdata: dir.clone(), listen_port: 0, sysmon: crate::sysmon::Sysmon::new(&dir), toolbox: crate::toolbox::Toolbox::new(&dir), hotkeys: crate::hotkeys::Hotkeys::new(&dir), desktop: None, translate: Arc::new(crate::translate::Translator::new(&dir, &dir)), local: Arc::new(crate::local::Local::new(Arc::new(crate::translate::Translator::new(&dir, &dir)))), refresh: None, epic: None, ai: crate::ai::Library::new(&dir), clipboard: None, appearance: crate::appearance::Store::new(dir.join("appearance.json")), monitor: crate::monitor::Monitor::new(0, &dir, None, None), quota: crate::quota::Quota::new(0, &dir, &dir, &dir, &dir, false), stats: crate::stats::Stats::new(&dir), sources: Arc::new(crate::sources::Sources::new(&dir, &dir)), insight: crate::insight::Insight::new(&dir, &dir), pulse: crate::pulse::Pulse::new(&dir, &dir), weather: Default::default(), upstream: 0 });
        std::thread::spawn(move || serve(front, app));

        let ask = |req: &str| {
            let mut c = TcpStream::connect(at).unwrap();
            c.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            c.write_all(req.as_bytes()).unwrap();
            let mut buf = String::new();
            let _ = c.read_to_string(&mut buf);
            buf
        };
        let r_root = ask("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r_root.starts_with("HTTP/1.1 200 OK") && r_root.contains("text/html") && r_root.ends_with("<h1>ok</h1>"));
        let r_js = ask("GET /app.js HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r_js.starts_with("HTTP/1.1 200 OK") && r_js.contains("application/javascript") && r_js.ends_with("console.log(1)"));
        assert!(ask("GET /../secret.txt HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").starts_with("HTTP/1.1 404 Not Found"));
        let r_api = ask("GET /api/ag-glass/status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
        assert!(r_api.starts_with("HTTP/1.1 404 Not Found") && r_api.contains("not found"));
        let _ = fs::remove_dir_all(&dir);
    }
}
