//! Outgoing requests through WinHTTP: system proxy settings and the Windows certificate store, no TLS library of our own.
use std::{ffi::c_void, io, ptr::{null, null_mut}};
use windows_sys::Win32::Networking::WinHttp::*;

struct Handle(*mut c_void);
impl Drop for Handle { fn drop(&mut self) { unsafe { WinHttpCloseHandle(self.0); } } }
fn handle(h: *mut c_void) -> io::Result<Handle> { if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) } }
fn done(ok: i32) -> io::Result<()> { if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) } }
fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain([0]).collect() }
const LIMIT: usize = 8 << 20;

pub struct Request<'a> { pub url: &'a str, pub headers: &'a [(&'a str, &'a str)], pub body: Option<&'a [u8]>, pub timeout_ms: i32, pub proxy: bool }

/// Splits `http(s)://host[:port]/path` into scheme flag, host, port and path.
fn parts(url: &str) -> Option<(bool, &str, u16, &str)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") { (true, r) } else { (false, url.strip_prefix("http://")?) };
    let cut = rest.find(['/', '?']).unwrap_or(rest.len());
    let (host, path) = rest.split_at(cut);
    let (name, port) = match host.rsplit_once(':') { Some((n, p)) if !p.ends_with(']') => (n, p.parse().ok()?), _ => (host, if secure { 443 } else { 80 }) };
    (!name.is_empty() && !host.contains('@')).then_some((secure, name, port, path))
}

/// Status and body of the answer, whatever the status. The URL must already be percent encoded; the timeout applies to
/// each step (connect, send, receive). POST when there is a body.
pub fn send(r: &Request) -> io::Result<(u32, Vec<u8>)> { send_typed(r).map(|(status, _, body)| (status, body)) }
/// Sends a request with an explicit HTTP method (`GET`, `POST`, `DELETE`, ...).
pub fn send_method(r: &Request, method: &str) -> io::Result<(u32, Vec<u8>)> {
    let ans = send_full_method(r, method, LIMIT)?;
    Ok((ans.status, ans.body))
}
/// Like `send`, with the `Content-Type` of the answer (empty when it has none).
pub fn send_typed(r: &Request) -> io::Result<(u32, String, Vec<u8>)> { send_full(r, LIMIT).map(|a| (a.status, a.kind, a.body)) }
pub struct Answer {
    pub status: u32,
    pub kind: String,
    pub retry_after: Option<String>,
    pub disposition: Option<String>,
    pub set_cookies: Vec<String>,
    pub body: Vec<u8>,
}
/// Everything callers need of an answer; a body of more than `limit` bytes is an error.
pub fn send_full(r: &Request, limit: usize) -> io::Result<Answer> {
    send_full_method(r, if r.body.is_some() { "POST" } else { "GET" }, limit)
}
/// Full response (headers + body) with an explicit HTTP method.
pub fn send_full_method(r: &Request, method: &str, limit: usize) -> io::Result<Answer> {
    send_full_via(r, method, None, limit)
}
/// Full response with optional explicit WinHTTP named proxy (e.g. `"http=127.0.0.1:7890;https=127.0.0.1:7890"`).
pub fn send_full_via(r: &Request, method: &str, named_proxy: Option<&str>, limit: usize) -> io::Result<Answer> {
    let mut stream = open_method_via(r, method, named_proxy)?;
    let (mut out, mut part) = (Vec::new(), vec![0u8; 1 << 16]);
    loop {
        let read = stream.read(&mut part)?;
        if read == 0 {
            return Ok(Answer {
                status: stream.status,
                kind: stream.header(WINHTTP_QUERY_CONTENT_TYPE).unwrap_or_default(),
                retry_after: stream.header(WINHTTP_QUERY_RETRY_AFTER),
                disposition: stream.header(WINHTTP_QUERY_CONTENT_DISPOSITION),
                set_cookies: stream.headers(WINHTTP_QUERY_SET_COOKIE),
                body: out,
            });
        }
        out.extend_from_slice(&part[..read]);
        if out.len() > limit { return Err(io::Error::other("response too large")); }
    }
}
/// An answer whose body is still to be read. The handles close in this order.
pub struct Stream { request: Handle, _connection: Option<Handle>, _session: Option<Handle>, pub status: u32 }
impl Stream {
    fn query_raw(&self, which: u32, name: *const u16, index: &mut u32) -> Option<String> {
        let mut size = 512u32;
        let mut buf = vec![0u16; size as usize / 2];
        let mut ok = unsafe { WinHttpQueryHeaders(self.request.0, which, name, buf.as_mut_ptr().cast(), &mut size, index) };
        if ok == 0 && unsafe { windows_sys::Win32::Foundation::GetLastError() } == windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER && size > 0 && size <= 65536 {
            buf.resize((size as usize).div_ceil(2), 0);
            ok = unsafe { WinHttpQueryHeaders(self.request.0, which, name, buf.as_mut_ptr().cast(), &mut size, index) };
        }
        (ok != 0).then(|| String::from_utf16_lossy(&buf[..size as usize / 2]).trim_end_matches('\0').to_owned())
    }
    fn header_at(&self, which: u32, index: &mut u32) -> Option<String> {
        self.query_raw(which, null(), index)
    }
    fn header(&self, which: u32) -> Option<String> {
        let mut idx = 0u32;
        self.header_at(which, &mut idx)
    }
    pub fn custom_header(&self, name: &str) -> Option<String> {
        if name.contains(['\r', '\n', '\0']) { return None; }
        let wide_name = wide(name);
        let mut idx = 0u32;
        self.query_raw(WINHTTP_QUERY_CUSTOM, wide_name.as_ptr(), &mut idx)
    }
    fn headers(&self, which: u32) -> Vec<String> {
        let (mut out, mut idx) = (Vec::new(), 0u32);
        while let Some(v) = self.header_at(which, &mut idx) {
            out.push(v);
            if out.len() >= 64 { break; }
        }
        out
    }
    pub fn length(&self) -> u64 { self.header(WINHTTP_QUERY_CONTENT_LENGTH).and_then(|t| t.trim().parse().ok()).unwrap_or(0) }
    /// The size of the whole file from `Content-Range: bytes a-b/size`.
    pub fn whole(&self) -> u64 { self.header(WINHTTP_QUERY_CONTENT_RANGE).and_then(|t| t.rsplit('/').next()?.trim().parse().ok()).unwrap_or(0) }
    /// 0 at the end of the body.
    pub fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut read = 0;
        // SAFETY: at most `buffer.len()` bytes are written into `buffer`.
        done(unsafe { WinHttpReadData(self.request.0, buffer.as_mut_ptr().cast(), buffer.len() as u32, &mut read) })?;
        Ok(read as usize)
    }
}
/// Sends the request and waits for the status and headers.
pub fn open(r: &Request) -> io::Result<Stream> {
    open_method(r, if r.body.is_some() { "POST" } else { "GET" })
}
/// Sends the request with a specific HTTP verb and waits for status and headers.
pub fn open_method(r: &Request, method: &str) -> io::Result<Stream> {
    open_method_via(r, method, None)
}
/// Sends the request with optional explicit WinHTTP named proxy.
pub fn open_method_via(r: &Request, method: &str, named_proxy: Option<&str>) -> io::Result<Stream> {
    let (secure, host, port, path) = parts(r.url).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid address"))?;
    let line_break = |s: &str| s.contains(['\r', '\n', '\0']);
    if line_break(r.url) || line_break(method) || named_proxy.is_some_and(line_break) || r.headers.iter().any(|(k, v)| line_break(k) || line_break(v)) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid request"));
    }
    let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
    let (agent, host, path, verb) = (wide("XiaoyuToolbox"), wide(host), wide(&path), wide(method));
    let proxy_w = named_proxy.map(wide);
    let headers = wide(&r.headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect::<String>());
    // SAFETY: every string is NUL terminated and outlives the calls.
    unsafe {
        let (access, proxy_ptr) = match &proxy_w {
            Some(p) => (WINHTTP_ACCESS_TYPE_NAMED_PROXY, p.as_ptr()),
            None if r.proxy => (WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, null()),
            None => (WINHTTP_ACCESS_TYPE_NO_PROXY, null()),
        };
        let session = handle(WinHttpOpen(agent.as_ptr(), access, proxy_ptr, null(), 0))?;
        done(WinHttpSetTimeouts(session.0, r.timeout_ms, r.timeout_ms, r.timeout_ms, r.timeout_ms))?;
        let connection = handle(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
        let request = handle(WinHttpOpenRequest(connection.0, verb.as_ptr(), path.as_ptr(), null(), null(), null(), if secure { WINHTTP_FLAG_SECURE } else { 0 }))?;
        if headers.len() > 1 { done(WinHttpAddRequestHeaders(request.0, headers.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE))?; }
        let body = r.body.unwrap_or(&[]);
        done(WinHttpSendRequest(request.0, null(), 0, if body.is_empty() { null() } else { body.as_ptr().cast() }, body.len() as u32, body.len() as u32, 0))?;
        done(WinHttpReceiveResponse(request.0, null_mut()))?;
        let (mut status, mut size) = (0u32, 4u32);
        done(WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut size, null_mut()))?;
        Ok(Stream { request, _connection: Some(connection), _session: Some(session), status })
    }
}
/// Persistent WinHTTP session + connection so multiple GET requests reuse the same TCP/TLS socket.
pub struct KeepAliveClient {
    _session: Handle,
    connection: Handle,
    secure: bool,
}
impl KeepAliveClient {
    pub fn connect(base_url: &str, named_proxy: Option<&str>, timeout_ms: i32) -> io::Result<Self> {
        let (secure, host, port, _) = parts(base_url).ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid address"))?;
        let line_break = |s: &str| s.contains(['\r', '\n', '\0']);
        if line_break(base_url) || named_proxy.is_some_and(line_break) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid request"));
        }
        let (agent, host) = (wide("XiaoyuToolbox"), wide(host));
        let proxy_w = named_proxy.map(wide);
        unsafe {
            let (access, proxy_ptr) = match &proxy_w {
                Some(p) => (WINHTTP_ACCESS_TYPE_NAMED_PROXY, p.as_ptr()),
                None => (WINHTTP_ACCESS_TYPE_NO_PROXY, null()),
            };
            let session = handle(WinHttpOpen(agent.as_ptr(), access, proxy_ptr, null(), 0))?;
            done(WinHttpSetTimeouts(session.0, timeout_ms, timeout_ms, timeout_ms, timeout_ms))?;
            let connection = handle(WinHttpConnect(session.0, host.as_ptr(), port, 0))?;
            Ok(Self { _session: session, connection, secure })
        }
    }
    pub fn get(&self, path: &str, headers: &[(&str, &str)], want_headers: &[&str], limit: usize) -> io::Result<(u32, Vec<(String, String)>, Vec<u8>)> {
        let line_break = |s: &str| s.contains(['\r', '\n', '\0']);
        if line_break(path) || headers.iter().any(|(k, v)| line_break(k) || line_break(v)) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid request"));
        }
        let path = if path.starts_with('/') { path.to_owned() } else { format!("/{path}") };
        let (verb, path_w) = (wide("GET"), wide(&path));
        let hdrs_w = wide(&headers.iter().map(|(k, v)| format!("{k}: {v}\r\n")).collect::<String>());
        let mut stream = unsafe {
            let request = handle(WinHttpOpenRequest(self.connection.0, verb.as_ptr(), path_w.as_ptr(), null(), null(), null(), if self.secure { WINHTTP_FLAG_SECURE } else { 0 }))?;
            if hdrs_w.len() > 1 { done(WinHttpAddRequestHeaders(request.0, hdrs_w.as_ptr(), u32::MAX, WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE))?; }
            done(WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0))?;
            done(WinHttpReceiveResponse(request.0, null_mut()))?;
            let (mut status, mut size) = (0u32, 4u32);
            done(WinHttpQueryHeaders(request.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, null(), (&raw mut status).cast(), &mut size, null_mut()))?;
            Stream { request, _connection: None, _session: None, status }
        };
        let hdrs = want_headers.iter().filter_map(|&k| stream.custom_header(k).map(|v| (k.to_owned(), v))).collect();
        let (mut out, mut part) = (Vec::new(), vec![0u8; 1 << 16]);
        loop {
            let read = stream.read(&mut part)?;
            if read == 0 { return Ok((stream.status, hdrs, out)); }
            out.extend_from_slice(&part[..read]);
            if out.len() > limit { return Err(io::Error::other("response too large")); }
        }
    }
}
/// Like `send`, but anything except status 200 is an error.
pub fn fetch(r: &Request) -> io::Result<Vec<u8>> {
    match send(r)? { (200, body) => Ok(body), (status, _) => Err(io::Error::other(format!("HTTP Error {status}"))) }
}
pub fn get(host: &str, path: &str, timeout_ms: i32) -> io::Result<Vec<u8>> {
    fetch(&Request { url: &format!("https://{host}{path}"), headers: &[], body: None, timeout_ms, proxy: true })
}
/// `urllib.parse.quote`
pub fn quote(s: &str) -> String { s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect() }

#[test]
fn addresses() {
    assert_eq!(parts("http://127.0.0.1:8080/v1?x=1"), Some((false, "127.0.0.1", 8080, "/v1?x=1")));
    assert_eq!(parts("https://a.b"), Some((true, "a.b", 443, "")));
    assert_eq!(parts("http://[::1]/x"), Some((false, "[::1]", 80, "/x")));
    for bad in ["ftp://a", "a.b/c", "http://", "http://a:x/", "https://user@host/"] { assert_eq!(parts(bad), None, "{bad}"); }
}
