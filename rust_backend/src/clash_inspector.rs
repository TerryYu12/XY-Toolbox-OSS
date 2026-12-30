//! Clash real-time IP inspector, target domain route/DNS tracer, IPPure signed API client & CF score (`clash_inspector.py`).
use crate::{common, https, py};
use chrono::Local;
use regex::Regex;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::{c_char, c_int},
    fs::{self, OpenOptions},
    io::{Read, Write},
    net::IpAddr,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CACHE_TTL_SECS: u64 = 20;
const CF_SCORE_TTL_SECS: u64 = 30 * 60;
const CF_RUN_TIMEOUT_SECS: u64 = 120;

const IPPURE_URL_DEFAULT: &str = "https://my.ippure.com/v1/info";
const PING0_GEO_URL_DEFAULT: &str = "https://ping0.cc/geo";
const IPAPI_BASE_DEFAULT: &str = "http://ip-api.com/json";
const IPINFO_BASE_DEFAULT: &str = "https://ipinfo.io";
const IPSB_BASE_DEFAULT: &str = "https://api.ip.sb";
const IPWHO_BASE_DEFAULT: &str = "https://ipwho.is/";
const CF_TRACE_URLS_DEFAULT: [&str; 2] = [
    "https://1.1.1.1/cdn-cgi/trace",
    "https://www.cloudflare.com/cdn-cgi/trace",
];
const EDNS_LEAK_URL_DEFAULT: &str = "http://edns.ip-api.com/json";
const IPPURE_API_BASE_DEFAULT: &str = "https://api.ippure.com";
const IPPURE_API_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36";
const IPPURE_CF_PAGE_URL_DEFAULT: &str = "https://ippure.com/cloudflare";
const SCAMALYTICS_BASE_DEFAULT: &str = "https://scamalytics.com/ip/";
const IPQS_BASE_DEFAULT: &str = "https://www.ipqualityscore.com/api/json/ip/";
const PING0_BASE_DEFAULT: &str = "https://ping0.cc";
const IPAPI_IS_BASES_DEFAULT: [&str; 3] = [
    "https://sg.ipapi.is",
    "https://us.ipapi.is",
    "https://de.ipapi.is",
];
const CHROME_CANDIDATES: [&str; 2] = [
    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
    r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
];

#[derive(Default)]
struct InspectorCache {
    current_ip: Option<(Instant, Value)>,
    dns_status: Option<(Instant, Value)>,
}

pub struct ClashInspector {
    data_dir: PathBuf,
    appdata: PathBuf,
    cache: Mutex<InspectorCache>,
    cf_cache: Mutex<HashMap<String, (Instant, Value)>>,
    cf_proxy_lock: Mutex<()>,
    cf_direct_lock: Mutex<()>,
}

impl ClashInspector {
    pub fn new(data_dir: &Path, appdata: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            appdata: appdata.to_path_buf(),
            cache: Mutex::new(InspectorCache::default()),
            cf_cache: Mutex::new(HashMap::new()),
            cf_proxy_lock: Mutex::new(()),
            cf_direct_lock: Mutex::new(()),
        }
    }

    fn get_verge_paths(&self) -> (Option<String>, String, u16) {
        let mut pipe_path = None;
        let mut secret = String::new();
        let mut mixed_port = 7890u16;

        let verge_yaml = self
            .appdata
            .join("io.github.clash-verge-rev.clash-verge-rev")
            .join("clash-verge.yaml");
        if let Ok(content) = fs::read_to_string(&verge_yaml) {
            if let Some(p) = find_yaml_scalar(&content, "mixed-port").and_then(|s| s.parse::<u16>().ok()) {
                mixed_port = p;
            }
            if let Some(sec) = find_yaml_scalar(&content, "secret") {
                let s = sec.trim().trim_matches(|c| c == '\'' || c == '"').to_owned();
                if s != "null" && s != "~" {
                    secret = s;
                }
            }
            if let Some(pipe_line) = find_yaml_scalar(&content, "external-controller-pipe") {
                let re_hex = Regex::new(r"[a-f0-9]{64}").unwrap();
                if let Some(m) = re_hex.find(&pipe_line) {
                    let hash = m.as_str();
                    if let Ok(entries) = fs::read_dir(r"\\.\pipe\") {
                        for ent in entries.flatten() {
                            let name = ent.file_name().to_string_lossy().into_owned();
                            if name.contains(hash) {
                                pipe_path = Some(format!(r"\\.\pipe\{name}"));
                                break;
                            }
                        }
                    }
                    if pipe_path.is_none() {
                        pipe_path = Some(r"\\.\pipe\verge-mihomo".into());
                    }
                }
            }
        }
        if let Some(p) = common::env_non_empty("XY_INSPECTOR_MIXED_PORT").and_then(|s| s.parse::<u16>().ok()) {
            mixed_port = p;
        }
        (pipe_path, secret, mixed_port)
    }

    fn mihomo_api_call(&self, endpoint: &str) -> (u16, Value) {
        if let Some(ctrl) = common::env_non_empty("XY_MIHOMO_CONTROLLER_URL") {
            if ctrl.eq_ignore_ascii_case("off") || ctrl.eq_ignore_ascii_case("none") {
                return (503, json!({"error": "未检测到活跃的 Clash Verge Mihomo 命名管道，请确认 Clash 正在运行"}));
            }
            let url = format!("{}{}", ctrl.trim_end_matches('/'), endpoint);
            return match https::send(&https::Request {
                url: &url,
                headers: &[("Accept", "application/json")],
                body: None,
                timeout_ms: 4000,
                proxy: false,
            }) {
                Ok((st, raw)) => {
                    let val = serde_json::from_slice(&raw)
                        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&raw).into_owned()));
                    (st as u16, val)
                }
                Err(e) => (500, json!({"error": format!("控制器调用失败: {e}")})),
            };
        }

        let (pipe_opt, secret, _) = self.get_verge_paths();
        let Some(pipe_path) = pipe_opt else {
            return (503, json!({"error": "未检测到活跃的 Clash Verge Mihomo 命名管道，请确认 Clash 正在运行"}));
        };
        let Ok(mut f) = OpenOptions::new().read(true).write(true).open(&pipe_path) else {
            return (503, json!({"error": "未检测到活跃的 Clash Verge Mihomo 命名管道，请确认 Clash 正在运行"}));
        };
        let auth_hdr = if secret.is_empty() {
            String::new()
        } else {
            format!("Authorization: Bearer {secret}\r\n")
        };
        let req = format!("GET {endpoint} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth_hdr}Connection: close\r\n\r\n");
        if f.write_all(req.as_bytes()).is_err() {
            return (500, json!({"error": "管道写入失败"}));
        }
        let mut resp = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match f.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    resp.extend_from_slice(&chunk[..n]);
                    if resp.len() > 8 << 20 {
                        break;
                    }
                }
                Err(e) if e.raw_os_error() == Some(109) => break,
                Err(e) => return (500, json!({"error": format!("管道读取失败: {e}")})),
            }
        }
        let Some(split_pos) = resp.windows(4).position(|w| w == b"\r\n\r\n") else {
            return (500, json!({"error": "管道响应格式异常"}));
        };
        let head_str = String::from_utf8_lossy(&resp[..split_pos]);
        let mut body = resp[split_pos + 4..].to_vec();
        let status = head_str
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse::<u16>().ok())
            .unwrap_or(200);
        if head_str.to_ascii_lowercase().contains("transfer-encoding: chunked") {
            body = unchunk(&body);
        }
        let val = serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()));
        (status, val)
    }

    fn get_api_keys(&self) -> (String, String, String) {
        let mut ipqs = common::env_non_empty("IPQS_API_KEY").unwrap_or_default();
        let mut ping0 = common::env_non_empty("PING0_API_KEY").unwrap_or_default();
        let mut ipapi_is = common::env_non_empty("IPAPI_IS_API_KEY")
            .or_else(|| common::env_non_empty("IPAPI_API_KEY"))
            .unwrap_or_default();

        if let Ok(raw) = fs::read_to_string(self.data_dir.join("clash_node_check.json")) {
            if let Ok(data) = serde_json::from_str::<Value>(&raw) {
                if ipqs.is_empty() {
                    ipqs = data["ipqs_api_key"].as_str().unwrap_or("").trim().to_owned();
                }
                if ping0.is_empty() {
                    ping0 = data["ping0_api_key"].as_str().unwrap_or("").trim().to_owned();
                }
                if ipapi_is.is_empty() {
                    ipapi_is = data["ipapi_is_api_key"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| data["ipapi_key"].as_str())
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                }
            }
        }
        (ipqs, ping0, ipapi_is)
    }

    pub fn probe_current_ip(&self, force: bool) -> Value {
        if !force {
            let g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, ref val)) = g.current_ip {
                if at.elapsed().as_secs() < CACHE_TTL_SECS {
                    return val.clone();
                }
            }
        }

        let (_, _, port) = self.get_verge_paths();
        let proxy_arg = named_proxy_arg(port);
        let p_ref = proxy_arg.as_deref();

        let ippure_url = env_or("XY_INSPECTOR_IPPURE_URL", IPPURE_URL_DEFAULT);
        let ping0_geo_url = env_or("XY_INSPECTOR_PING0_GEO_URL", PING0_GEO_URL_DEFAULT);
        let ipapi_full_url = format!(
            "{}/?fields=status,message,country,countryCode,regionName,city,query,as,asname,isp,org,mobile,proxy,hosting",
            env_or("XY_INSPECTOR_IPAPI_URL", IPAPI_BASE_DEFAULT).trim_end_matches('/')
        );
        let ipinfo_url = format!("{}/json", env_or("XY_INSPECTOR_IPINFO_URL", IPINFO_BASE_DEFAULT).trim_end_matches('/'));
        let ipsb_url = format!("{}/geoip", env_or("XY_INSPECTOR_IPSB_URL", IPSB_BASE_DEFAULT).trim_end_matches('/'));
        let ipwho_url = env_or("XY_INSPECTOR_IPWHO_BASE", IPWHO_BASE_DEFAULT);

        let mut proxy_egress = json!({
            "status": "pending", "ip": Value::Null, "country": Value::Null, "city": Value::Null,
            "asn": Value::Null, "org": Value::Null, "fraud_score": Value::Null,
            "is_residential": Value::Null, "is_broadcast": Value::Null, "raw_ippure": Value::Null,
            "ping0": Value::Null, "scamalytics": Value::Null, "ipqualityscore": Value::Null, "error": Value::Null,
            "ippure_api": {"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": Value::Null},
        });
        let mut direct_egress = json!({
            "status": "pending", "ip": Value::Null, "country": Value::Null, "region": Value::Null,
            "city": Value::Null, "isp": Value::Null, "asn": Value::Null,
            "ping0": Value::Null, "scamalytics": Value::Null, "ipqualityscore": Value::Null, "error": Value::Null,
            "ippure_api": {"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": Value::Null},
        });
        for (k, v) in new_ext_blocks() {
            proxy_egress[&k] = v.clone();
            direct_egress[&k] = v;
        }

        // 0. Concurrent external probes
        let (r_ipp_p, r_p0_p, r_cf_p, r_ipa_p, r_ipi_p, r_ipsb_p, r_ipw_p, r_cf_d, r_ipa_d, r_ipi_d, r_ipsb_d, r_ipw_d) =
            std::thread::scope(|s| {
                let h_ipp_p = s.spawn(|| retry_once(|| fetch_url(&ippure_url, p_ref, 6000)));
                let h_p0_p = s.spawn(|| retry_once(|| fetch_url(&ping0_geo_url, p_ref, 6000)));
                let h_cf_p = s.spawn(|| fetch_cf_trace(p_ref));
                let h_ipa_p = s.spawn(|| retry_once(|| fetch_url(&ipapi_full_url, p_ref, 6000)));
                let h_ipi_p = s.spawn(|| retry_once(|| fetch_url(&ipinfo_url, p_ref, 6000)));
                let h_ipsb_p = s.spawn(|| retry_once(|| fetch_url(&ipsb_url, p_ref, 6000)));
                let h_ipw_p = s.spawn(|| retry_once(|| fetch_url(&ipwho_url, p_ref, 6000)));

                let h_cf_d = s.spawn(|| fetch_cf_trace(None));
                let h_ipa_d = s.spawn(|| retry_once(|| fetch_url(&ipapi_full_url, None, 5000)));
                let h_ipi_d = s.spawn(|| retry_once(|| fetch_url(&ipinfo_url, None, 5000)));
                let h_ipsb_d = s.spawn(|| retry_once(|| fetch_url(&ipsb_url, None, 5000)));
                let h_ipw_d = s.spawn(|| retry_once(|| fetch_url(&ipwho_url, None, 5000)));

                (
                    h_ipp_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_p0_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_cf_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipa_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipi_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipsb_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipw_p.join().unwrap_or_else(|_| Err("join error".into())),
                    h_cf_d.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipa_d.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipi_d.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipsb_d.join().unwrap_or_else(|_| Err("join error".into())),
                    h_ipw_d.join().unwrap_or_else(|_| Err("join error".into())),
                )
            });

        // 1. Proxy egress: IPPure primary
        match r_ipp_p {
            Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
                Ok(pd) => {
                    proxy_egress["status"] = json!("ok");
                    proxy_egress["ip"] = pd.get("ip").cloned().unwrap_or(Value::Null);
                    proxy_egress["country"] = pd.get("country").cloned().unwrap_or(Value::Null);
                    proxy_egress["city"] = pd.get("city").cloned().unwrap_or(Value::Null);
                    proxy_egress["asn"] = pd.get("asn").cloned().unwrap_or(Value::Null);
                    proxy_egress["org"] = pd.get("asOrganization").cloned().unwrap_or(Value::Null);
                    proxy_egress["fraud_score"] = pd.get("fraudScore").cloned().unwrap_or(Value::Null);
                    proxy_egress["is_residential"] = pd.get("isResidential").cloned().unwrap_or(Value::Null);
                    proxy_egress["is_broadcast"] = pd.get("isBroadcast").cloned().unwrap_or(Value::Null);
                    proxy_egress["raw_ippure"] = pd;
                }
                Err(e) => proxy_egress["error"] = json!(format!("解析 IPPure 失败: {e}")),
            },
            Err(e) => proxy_egress["error"] = json!(format!("请求 IPPure 失败: {e}")),
        }

        // 2. Proxy egress: Ping0 /geo fallback
        if let Ok(raw) = r_p0_p {
            let text = String::from_utf8_lossy(&raw);
            let lines: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            if lines.len() >= 3 {
                proxy_egress["ping0"] = json!({
                    "ip": lines[0],
                    "location": lines.get(1).copied().unwrap_or(""),
                    "asn": lines.get(2).copied().unwrap_or(""),
                    "isp": lines.get(3).copied().unwrap_or(""),
                });
                if !py::truthy(&proxy_egress["ip"]) {
                    proxy_egress["ip"] = json!(lines[0]);
                    proxy_egress["country"] = json!(lines.get(1).copied().unwrap_or(""));
                    proxy_egress["org"] = json!(lines.get(3).or(lines.get(2)).copied().unwrap_or(""));
                    proxy_egress["status"] = json!("ok_ping0_fallback");
                }
            }
        }

        // 3. Proxy ext sources
        let _ = apply_ipapi_block(&mut proxy_egress, r_ipa_p);
        apply_ext_sources(&mut proxy_egress, r_cf_p, r_ipi_p, r_ipsb_p, r_ipw_p);

        // 4. Direct egress: ip-api primary
        match apply_ipapi_block(&mut direct_egress, r_ipa_d) {
            Ok(d) => {
                direct_egress["status"] = json!("ok");
                direct_egress["ip"] = d["ip"].clone();
                direct_egress["country"] = d["country"].clone();
                direct_egress["region"] = d["region"].clone();
                direct_egress["city"] = d["city"].clone();
                direct_egress["isp"] = d["isp"].clone();
                direct_egress["asn"] = d["asn"].clone();
            }
            Err(e) => {
                direct_egress["error"] = json!(format!("获取直连 IP 失败: {e}"));
            }
        }

        // 5. Direct ext sources & fallback fill
        apply_ext_sources(&mut direct_egress, r_cf_d, r_ipi_d, r_ipsb_d, r_ipw_d);
        if !py::truthy(&direct_egress["ip"]) {
            for src_key in ["ipsb", "ipwho", "ipinfo", "cloudflare"] {
                if direct_egress[src_key]["status"] == "ok" && py::truthy(&direct_egress[src_key]["ip"]) {
                    let blk = direct_egress[src_key].clone();
                    direct_egress["ip"] = blk["ip"].clone();
                    direct_egress["country"] = if !blk["country"].is_null() { blk["country"].clone() } else { blk["loc"].clone() };
                    direct_egress["region"] = blk["region"].clone();
                    direct_egress["city"] = blk["city"].clone();
                    direct_egress["isp"] = if !blk["isp"].is_null() { blk["isp"].clone() } else { blk["org"].clone() };
                    direct_egress["asn"] = blk["asn"].clone();
                    direct_egress["status"] = json!(format!("ok_{src_key}_fallback"));
                    direct_egress["error"] = Value::Null;
                    break;
                }
            }
        }

        // 6. IPPure official keep-alive reports
        let p_ip = proxy_egress["ip"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let d_ip = direct_egress["ip"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        let mut target_ips = Vec::new();
        if let Some(ref ip) = p_ip {
            target_ips.push(ip.clone());
        }
        if let Some(ref ip) = d_ip {
            if !target_ips.contains(ip) {
                target_ips.push(ip.clone());
            }
        }
        let ippure_map = if target_ips.is_empty() {
            HashMap::new()
        } else {
            ippure_reports(&target_ips, p_ref)
        };
        for (side, ip_opt) in [(&mut proxy_egress, &p_ip), (&mut direct_egress, &d_ip)] {
            side["ippure_api"] = match ip_opt {
                Some(ip) => ippure_map.get(ip).cloned().unwrap_or_else(|| {
                    json!({"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": "IPPure 查询未返回"})
                }),
                None => json!({"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": "无出口 IP"}),
            };
        }

        // 6.5 Deep security sources
        let (ipqs_key, ping0_key, ipapi_is_key) = self.get_api_keys();
        std::thread::scope(|s| {
            let hp_scam = p_ip.as_deref().map(|ip| s.spawn(move || fetch_scamalytics(ip, p_ref)));
            let hp_ipqs = p_ip.as_deref().map(|ip| s.spawn({ let k = &ipqs_key; move || fetch_ipqs(ip, k, p_ref) }));
            let hp_p0 = p_ip.as_deref().map(|ip| s.spawn({ let k = &ping0_key; move || fetch_ping0(ip, k, p_ref) }));
            let hp_is = p_ip.as_deref().map(|ip| s.spawn({ let k = &ipapi_is_key; move || fetch_ipapi_is(ip, k, p_ref) }));

            let hd_scam = d_ip.as_deref().map(|ip| s.spawn(move || fetch_scamalytics(ip, p_ref)));
            let hd_ipqs = d_ip.as_deref().map(|ip| s.spawn({ let k = &ipqs_key; move || fetch_ipqs(ip, k, p_ref) }));
            let hd_p0 = d_ip.as_deref().map(|ip| s.spawn({ let k = &ping0_key; move || fetch_ping0(ip, k, p_ref) }));
            let hd_is = d_ip.as_deref().map(|ip| s.spawn({ let k = &ipapi_is_key; move || fetch_ipapi_is(ip, k, p_ref) }));

            if let Some(h) = hp_scam { if let Ok(v) = h.join() { proxy_egress["scamalytics"] = v; } }
            if let Some(h) = hp_ipqs { if let Ok(v) = h.join() { proxy_egress["ipqualityscore"] = v; } }
            if let Some(h) = hp_p0 {
                if let Ok(mut v) = h.join() {
                    if let Some(old) = proxy_egress["ping0"].as_object() {
                        for (ok, ov) in old {
                            if py::truthy(ov) && !py::truthy(&v[ok]) {
                                v[ok] = ov.clone();
                            }
                        }
                    }
                    proxy_egress["ping0"] = v;
                }
            }
            if let Some(h) = hp_is { if let Ok(v) = h.join() { proxy_egress["ipapi_is"] = v; } }

            if let Some(h) = hd_scam { if let Ok(v) = h.join() { direct_egress["scamalytics"] = v; } }
            if let Some(h) = hd_ipqs { if let Ok(v) = h.join() { direct_egress["ipqualityscore"] = v; } }
            if let Some(h) = hd_p0 { if let Ok(v) = h.join() { direct_egress["ping0"] = v; } }
            if let Some(h) = hd_is { if let Ok(v) = h.join() { direct_egress["ipapi_is"] = v; } }
        });

        // 7. Active Mihomo policy groups
        let mut active_summary = serde_json::Map::new();
        let (st, proxies_data) = self.mihomo_api_call("/proxies");
        if st == 200 {
            if let Some(pmap) = proxies_data["proxies"].as_object() {
                for gname in [
                    "GLOBAL", "🚀 节点选择", "🛡️ 日常组", "🎯 敏感组",
                    "🟢 双绿IP组", "🌍 小众地区组", "⚡ 住宅中转", "🔒 DNS固定通道",
                    "⚡ 自动选择", "🇸🇬 新加坡组", "🇺🇸 美国组", "🇯🇵 日本组",
                ] {
                    if let Some(info) = pmap.get(gname) {
                        active_summary.insert(
                            gname.into(),
                            json!({"type": info["type"], "now": info["now"]}),
                        );
                    }
                }
            }
        }

        let res = json!({
            "ok": true,
            "timestamp": now_str(),
            "mixed_port": port,
            "proxy_egress": proxy_egress,
            "direct_egress": direct_egress,
            "active_proxies": Value::Object(active_summary),
        });
        {
            let mut g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            g.current_ip = Some((Instant::now(), res.clone()));
        }
        res
    }

    pub fn trace_target_website(&self, target_domain: &str) -> Value {
        let mut domain = target_domain.trim().to_ascii_lowercase();
        if let Some(rest) = domain.strip_prefix("https://").or_else(|| domain.strip_prefix("http://")) {
            domain = rest.to_owned();
        }
        domain = domain.split('/').next().unwrap_or("").split(':').next().unwrap_or("").to_owned();
        if domain.is_empty() {
            return json!({"ok": false, "error": "域名不能为空"});
        }

        let mut dns_resolution = json!({"status": "pending", "answers": [], "raw": Value::Null});
        let (st_dns, dns_res) = self.mihomo_api_call(&format!("/dns/query?name={}&type=A", https::quote(&domain)));
        if st_dns == 200 && dns_res.is_object() {
            dns_resolution["status"] = json!("ok");
            let mut answers = Vec::new();
            for ans in dns_res["Answer"].as_array().into_iter().flatten() {
                if py::truthy(&ans["data"]) {
                    answers.push(json!({"ip": ans["data"], "ttl": ans["TTL"], "type": ans["type"]}));
                }
            }
            dns_resolution["answers"] = json!(answers);
            dns_resolution["raw"] = dns_res;
        } else {
            dns_resolution["status"] = json!("failed");
        }

        let (st_rules, rules_res) = self.mihomo_api_call("/rules");
        let mut matched: Option<&Value> = None;
        if st_rules == 200 {
            if let Some(rules) = rules_res["rules"].as_array() {
                for r in rules {
                    let rtype = r["type"].as_str().unwrap_or("");
                    let payload = r["payload"].as_str().unwrap_or("").to_ascii_lowercase();
                    let hit = match rtype {
                        "Domain" => domain == payload,
                        "DomainSuffix" => domain == payload || domain.ends_with(&format!(".{payload}")),
                        "DomainKeyword" => !payload.is_empty() && domain.contains(&payload),
                        "Match" => true,
                        _ => false,
                    };
                    if hit {
                        matched = Some(r);
                        break;
                    }
                }
            }
        }

        let mut rule_match = json!({
            "matched": false, "type": Value::Null, "payload": Value::Null, "target_proxy": Value::Null, "rule_index": -1
        });
        let mut outbound_chain = Vec::new();
        let mut estimated_egress = json!({"type": "UNKNOWN", "desc": ""});

        if let Some(m) = matched {
            let target_group = m["proxy"].as_str().unwrap_or("").to_owned();
            rule_match = json!({
                "matched": true,
                "type": m["type"],
                "payload": m["payload"],
                "target_proxy": target_group,
                "rule_index": m.get("index").cloned().unwrap_or(json!(-1)),
            });
            outbound_chain.push(target_group.clone());
            let (st_p, proxies_res) = self.mihomo_api_call("/proxies");
            if st_p == 200 {
                if let Some(pmap) = proxies_res["proxies"].as_object() {
                    let mut curr = target_group.clone();
                    let mut visited = HashSet::new();
                    while let Some(node_info) = pmap.get(&curr) {
                        if !visited.insert(curr.clone()) {
                            break;
                        }
                        if let Some(now_node) = node_info["now"].as_str().filter(|s| !s.is_empty() && *s != curr) {
                            outbound_chain.push(now_node.to_owned());
                            curr = now_node.to_owned();
                        } else {
                            break;
                        }
                    }
                }
            }
            let final_node = outbound_chain.last().cloned().unwrap_or_else(|| target_group.clone());
            estimated_egress = if final_node.eq_ignore_ascii_case("DIRECT") {
                json!({"type": "DIRECT", "desc": "直连模式：该网站流量直连本机真实宽带，不经过任何代理。"})
            } else if final_node.eq_ignore_ascii_case("REJECT") {
                json!({"type": "REJECT", "desc": "拦截模式：该网站流量被 Clash 规则主动阻断 (REJECT)。"})
            } else if final_node.contains("住宅") || target_group.contains("住宅") {
                json!({"type": "RESIDENTIAL", "desc": format!("住宅策略路由：走 [{target_group}] 专用通道出口，隔离纯净度高。")})
            } else {
                json!({"type": "PROXY", "desc": format!("常规代理出站：流量流向 [{final_node}] 节点出口。")})
            };
        }

        json!({
            "ok": true,
            "target": domain,
            "dns_resolution": dns_resolution,
            "rule_match": rule_match,
            "outbound_chain": outbound_chain,
            "estimated_egress": estimated_egress,
        })
    }

    pub fn probe_dns_diagnostics(&self) -> Value {
        {
            let g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, ref val)) = g.dns_status {
                if at.elapsed().as_secs() < CACHE_TTL_SECS {
                    return val.clone();
                }
            }
        }
        let (_, _, port) = self.get_verge_paths();
        let proxy_arg = named_proxy_arg(port);
        let edns_url = env_or("XY_INSPECTOR_EDNS_URL", EDNS_LEAK_URL_DEFAULT);
        let mut diag = json!({
            "ok": true,
            "timestamp": now_str(),
            "leak_detected": false,
            "upstream_resolver": {"status": "pending", "ip": Value::Null, "geo": Value::Null, "asn": Value::Null},
            "fake_ip_mode": {"enabled": true, "probe_domain": "clash-probe-test.internal", "fake_ip": Value::Null, "is_fake_ip_range": false},
            "doh_status": "active",
        });

        match fetch_url(&edns_url, proxy_arg.as_deref(), 6000) {
            Ok(raw) => match serde_json::from_slice::<Value>(&raw) {
                Ok(edns) => {
                    let info = &edns["dns"];
                    let r_ip = info["ip"].clone();
                    let r_geo = info["geo"].as_str().unwrap_or("");
                    diag["upstream_resolver"]["status"] = json!("ok");
                    diag["upstream_resolver"]["ip"] = r_ip;
                    diag["upstream_resolver"]["geo"] = json!(r_geo);
                    let lg = r_geo.to_ascii_lowercase();
                    if ["china", "telecom", "unicom", "mobile", "114", "alidns", "tencent"]
                        .iter()
                        .any(|t| lg.contains(t))
                    {
                        diag["leak_detected"] = json!(true);
                        diag["leak_reason"] = json!(format!("检测到国内上游 DNS 服务器 ({r_geo})，可能存在 DNS 泄露！"));
                    } else {
                        diag["leak_detected"] = json!(false);
                        diag["leak_reason"] = json!(format!("上游 DNS 服务器归属境外安全节点 ({r_geo})，未发生泄漏。"));
                    }
                }
                Err(e) => {
                    diag["upstream_resolver"]["status"] = json!("parse_error");
                    diag["upstream_resolver"]["error"] = json!(e.to_string());
                }
            },
            Err(e) => {
                diag["upstream_resolver"]["status"] = json!("network_error");
                diag["upstream_resolver"]["error"] = json!(e);
            }
        }

        let (st, q_res) = self.mihomo_api_call("/dns/query?name=clash-probe-test.internal&type=A");
        if st == 200 {
            if let Some(ip_str) = q_res["Answer"].as_array().and_then(|a| a.first()).and_then(|x| x["data"].as_str()) {
                diag["fake_ip_mode"]["fake_ip"] = json!(ip_str);
                if ip_str.starts_with("198.18.") || ip_str.starts_with("198.19.") {
                    diag["fake_ip_mode"]["is_fake_ip_range"] = json!(true);
                }
            }
        }

        {
            let mut g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            g.dns_status = Some((Instant::now(), diag.clone()));
        }
        diag
    }

    pub fn probe_ip_info(&self, target_ip: &str) -> Value {
        let Ok(parsed) = target_ip.trim().parse::<IpAddr>() else {
            return json!({"ok": false, "error": "IP 格式无效（支持 IPv4 / IPv6）"});
        };
        let ip = parsed.to_string();
        let (_, _, port) = self.get_verge_paths();
        let proxy_arg = named_proxy_arg(port);
        let p_ref = proxy_arg.as_deref();
        let (ipqs_key, ping0_key, ipapi_is_key) = self.get_api_keys();

        let ipapi_url = format!(
            "{}/{ip}?fields=status,message,country,countryCode,regionName,city,query,as,asname,isp,org,mobile,proxy,hosting",
            env_or("XY_INSPECTOR_IPAPI_URL", IPAPI_BASE_DEFAULT).trim_end_matches('/')
        );
        let ipinfo_url = format!("{}/{ip}/json", env_or("XY_INSPECTOR_IPINFO_URL", IPINFO_BASE_DEFAULT).trim_end_matches('/'));
        let ipsb_url = format!("{}/geoip/{ip}", env_or("XY_INSPECTOR_IPSB_URL", IPSB_BASE_DEFAULT).trim_end_matches('/'));
        let ipwho_url = format!("{}{ip}", env_or("XY_INSPECTOR_IPWHO_BASE", IPWHO_BASE_DEFAULT));

        let (r_ipapi, r_ipinfo, r_ipsb, r_ipwho, r_ippure, r_rdns, r_scam, r_ipqs, r_ping0, r_ipis) =
            std::thread::scope(|s| {
                let h1 = s.spawn(|| retry_once(|| fetch_url(&ipapi_url, p_ref, 6000)));
                let h2 = s.spawn(|| retry_once(|| fetch_url(&ipinfo_url, p_ref, 6000)));
                let h3 = s.spawn(|| retry_once(|| fetch_url(&ipsb_url, p_ref, 6000)));
                let h4 = s.spawn(|| retry_once(|| fetch_url(&ipwho_url, p_ref, 6000)));
                let h5 = s.spawn(|| ippure_reports(&[ip.clone()], p_ref));
                let h6 = s.spawn(|| reverse_dns(&ip));
                let h7 = s.spawn(|| fetch_scamalytics(&ip, p_ref));
                let h8 = s.spawn(|| fetch_ipqs(&ip, &ipqs_key, p_ref));
                let h9 = s.spawn(|| fetch_ping0(&ip, &ping0_key, p_ref));
                let h10 = s.spawn(|| fetch_ipapi_is(&ip, &ipapi_is_key, p_ref));
                (
                    h1.join().unwrap_or_else(|_| Err("join".into())),
                    h2.join().unwrap_or_else(|_| Err("join".into())),
                    h3.join().unwrap_or_else(|_| Err("join".into())),
                    h4.join().unwrap_or_else(|_| Err("join".into())),
                    h5.join().unwrap_or_default(),
                    h6.join().unwrap_or_else(|_| json!({"status": "failed", "hostname": Value::Null, "error": "join"})),
                    h7.join().unwrap_or_else(|_| json!({"status": "failed", "error": "查询未返回"})),
                    h8.join().unwrap_or_else(|_| json!({"status": "failed", "error": "查询未返回"})),
                    h9.join().unwrap_or_else(|_| json!({"status": "failed", "error": "查询未返回"})),
                    h10.join().unwrap_or_else(|_| json!({"status": "failed", "error": "查询未返回"})),
                )
            });

        let mut ipapi_blk = json!({"status": "pending", "error": Value::Null});
        match r_ipapi {
            Ok(raw) => match parse_ipapi(&raw) {
                Ok(parsed_d) => {
                    if let (Some(dst), Some(src)) = (ipapi_blk.as_object_mut(), parsed_d.as_object()) {
                        for (k, v) in src { dst.insert(k.clone(), v.clone()); }
                        dst.insert("status".into(), json!("ok"));
                    }
                }
                Err(e) => {
                    ipapi_blk["status"] = json!("failed");
                    ipapi_blk["error"] = json!(e);
                }
            },
            Err(e) => {
                ipapi_blk["status"] = json!("failed");
                ipapi_blk["error"] = json!(e);
            }
        }
        let mut ipinfo_blk = json!({"status": "pending", "error": Value::Null});
        apply_mapped_json(&mut ipinfo_blk, r_ipinfo, map_ipinfo_block);
        let mut ipsb_blk = json!({"status": "pending", "error": Value::Null});
        apply_mapped_json(&mut ipsb_blk, r_ipsb, map_ipsb_block);
        let mut ipwho_blk = json!({"status": "pending", "error": Value::Null});
        apply_mapped_json(&mut ipwho_blk, r_ipwho, map_ipwho_block);

        let ippure_blk = r_ippure.get(&ip).cloned().unwrap_or_else(|| {
            json!({"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": "未返回数据"})
        });

        let mut result = json!({
            "ok": true,
            "ip": ip,
            "ip_version": format!("IPv{}", if parsed.is_ipv4() { 4 } else { 6 }),
            "timestamp": now_str(),
            "ippure": ippure_blk,
            "ipapi": ipapi_blk,
            "ipinfo": ipinfo_blk,
            "ipsb": ipsb_blk,
            "ipwho": ipwho_blk,
            "scamalytics": r_scam,
            "ipqualityscore": r_ipqs,
            "ping0": r_ping0,
            "ipapi_is": r_ipis,
            "rdns": r_rdns,
        });
        result["quality_judge"] = judge_ip_quality(&result);
        result
    }

    pub fn probe_neighbors(&self) -> Value {
        let (_, _, port) = self.get_verge_paths();
        let proxy_arg = named_proxy_arg(port);
        let p_ref = proxy_arg.as_deref();
        let (_, ping0_key, _) = self.get_api_keys();

        let (mut cur_ip, mut ping0_share) = {
            let g = self.cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, ref cached)) = g.current_ip {
                let pe = &cached["proxy_egress"];
                (
                    pe["ip"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
                    pe["ping0"]["usecount"].clone().into_option(),
                )
            } else {
                (None, None)
            }
        };

        if cur_ip.is_none() {
            let c = self.probe_current_ip(false);
            let pe = &c["proxy_egress"];
            cur_ip = pe["ip"].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
            ping0_share = pe["ping0"]["usecount"].clone().into_option();
        }
        if ping0_share.is_none() {
            if let Some(ref ip) = cur_ip {
                let p0 = fetch_ping0(ip, &ping0_key, p_ref);
                if p0["status"] == "ok" && !p0["usecount"].is_null() {
                    ping0_share = Some(p0["usecount"].clone());
                }
            }
        }
        let share_val = ping0_share.unwrap_or(Value::Null);
        let mut last_err = "查询失败".to_owned();
        let routes: Vec<Option<&str>> = if p_ref.is_some() { vec![None, p_ref] } else { vec![None] };

        for route in routes {
            match IppureApiClient::connect(route) {
                Ok(mut client) => match client.bootstrap().and_then(|_| client.get_json("/api/message/list")) {
                    Ok(data) if data["ok"] == true => {
                        let items = data["data"].as_array().cloned().unwrap_or_default();
                        let mut users: Vec<String> = Vec::new();
                        let mut msgs: Vec<Value> = Vec::new();
                        for it in items {
                            if !it.is_object() {
                                continue;
                            }
                            let u = ["username", "user", "name"]
                                .iter()
                                .find_map(|k| it[*k].as_str())
                                .map(str::trim)
                                .unwrap_or("")
                                .to_owned();
                            let txt = ["content", "message", "text"]
                                .iter()
                                .find_map(|k| it[*k].as_str())
                                .map(str::trim)
                                .unwrap_or("");
                            let ts = ["createdAt", "created_at", "time"]
                                .iter()
                                .find_map(|k| it[*k].as_str())
                                .map(str::trim)
                                .unwrap_or("");
                            if !u.is_empty() && !users.contains(&u) {
                                users.push(u.clone());
                            }
                            msgs.push(json!({
                                "user": if u.is_empty() { "匿名" } else { &u },
                                "text": py::head(txt, 120),
                                "time": py::head(ts, 32),
                            }));
                        }
                        let msg_count = msgs.len();
                        msgs.truncate(5);
                        return json!({
                            "ok": true,
                            "count_users": users.len(),
                            "count_messages": msg_count,
                            "messages": msgs,
                            "ping0_usecount": share_val,
                            "error": Value::Null,
                        });
                    }
                    Ok(data) => {
                        last_err = data["message"]
                            .as_str()
                            .or_else(|| data["error"].as_str())
                            .unwrap_or("接口返回异常")
                            .to_owned();
                    }
                    Err(e) => last_err = e,
                },
                Err(e) => last_err = e,
            }
        }

        json!({
            "ok": false,
            "count_users": 0,
            "count_messages": 0,
            "messages": [],
            "ping0_usecount": share_val,
            "error": last_err,
        })
    }

    pub fn probe_cf_score(&self, side: &str, force: bool) -> Value {
        let key = if side == "proxy" { "proxy" } else { "direct" };
        if !force {
            let g = self.cf_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((at, ref cached)) = g.get(key) {
                if at.elapsed().as_secs() < CF_SCORE_TTL_SECS {
                    let mut out = cached.clone();
                    out["cached"] = json!(true);
                    return out;
                }
            }
            return json!({"ok": false, "side": key, "not_cached": true, "error": "尚未检测（点「运行检测」触发）"});
        }

        let lock = if key == "proxy" { &self.cf_proxy_lock } else { &self.cf_direct_lock };
        let Ok(_guard) = lock.try_lock() else {
            return json!({"ok": false, "side": key, "error": "已有检测在进行中，请稍候重试"});
        };

        let Some(chrome) = find_chrome() else {
            return json!({"ok": false, "side": key, "error": "未找到本机 Chrome（Program Files）"});
        };
        let (_, _, port) = self.get_verge_paths();
        let profile = std::env::temp_dir().join(format!(
            "xy-cf-{}-{}",
            std::process::id(),
            Local::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::create_dir_all(&profile);
        let page_url = env_or("XY_INSPECTOR_CF_PAGE_URL", IPPURE_CF_PAGE_URL_DEFAULT);
        let mut args = vec![
            "--headless=new".to_owned(),
            "--disable-gpu".to_owned(),
            "--no-sandbox".to_owned(),
            "--disable-extensions".to_owned(),
            "--no-first-run".to_owned(),
            "--no-default-browser-check".to_owned(),
            "--hide-scrollbars".to_owned(),
            format!("--user-data-dir={}", profile.display()),
        ];
        if key == "proxy" && port > 0 {
            args.push(format!("--proxy-server=http://127.0.0.1:{port}"));
        }
        args.push("--virtual-time-budget=70000".into());
        args.push("--dump-dom".into());
        args.push(page_url);

        let t0 = Instant::now();
        let run_res = run_with_timeout(&chrome, &args, Duration::from_secs(CF_RUN_TIMEOUT_SECS));
        let _ = fs::remove_dir_all(&profile);

        let elapsed = (t0.elapsed().as_secs_f64() * 10.0).round() / 10.0;
        let dom = match run_res {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) => return json!({"ok": false, "side": key, "error": e}),
        };
        let mut parsed = parse_cf_page(&dom);
        if parsed["ok"] != true {
            return json!({
                "ok": false,
                "side": key,
                "error": parsed["error"].as_str().unwrap_or("页面解析失败"),
                "elapsed": elapsed,
            });
        }
        parsed["ok"] = json!(true);
        parsed["side"] = json!(key);
        parsed["elapsed"] = json!(elapsed);
        parsed["ts"] = json!(now_str());
        parsed["cached"] = json!(false);
        {
            let mut g = self.cf_cache.lock().unwrap_or_else(|e| e.into_inner());
            g.insert(key.to_owned(), (Instant::now(), parsed.clone()));
        }
        parsed
    }
}

trait NullOptExt {
    fn into_option(self) -> Option<Value>;
}
impl NullOptExt for Value {
    fn into_option(self) -> Option<Value> {
        (!self.is_null()).then_some(self)
    }
}

// -----------------------------------------------------------------------------
// IPPure Keep-Alive HMAC Client
// -----------------------------------------------------------------------------

struct IppureApiClient {
    base_url: String,
    client: https::KeepAliveClient,
    xk: Option<String>,
    delta_ms: i64,
}

impl IppureApiClient {
    fn connect(named_proxy: Option<&str>) -> Result<Self, String> {
        let base_url = env_or("XY_INSPECTOR_IPPURE_API_BASE", IPPURE_API_BASE_DEFAULT)
            .trim_end_matches('/')
            .to_owned();
        let client = https::KeepAliveClient::connect(&base_url, named_proxy, 8000)
            .map_err(|e| format!("IPPure 连接失败: {e}"))?;
        Ok(Self { base_url, client, xk: None, delta_ms: 0 })
    }

    fn req(&self, path: &str, extra: &[(&str, &str)]) -> Result<(Vec<(String, String)>, Vec<u8>), String> {
        let mut hdrs = vec![
            ("User-Agent", IPPURE_API_UA),
            ("Origin", "https://ippure.com"),
            ("Referer", "https://ippure.com/"),
            ("Accept", "*/*"),
        ];
        hdrs.extend_from_slice(extra);
        let (_, resp_hdrs, body) = self
            .client
            .get(path, &hdrs, &["x-k", "x-t"], 4 << 20)
            .map_err(|e| format!("IPPure 请求失败: {e}"))?;
        Ok((resp_hdrs, body))
    }

    fn bootstrap(&mut self) -> Result<(), String> {
        let (hdrs, _) = self.req("/api/info/ip-risk/8.8.8.8", &[])?;
        let xk = hdrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("x-k")).map(|(_, v)| v.trim().to_owned());
        let xt = hdrs.iter().find(|(k, _)| k.eq_ignore_ascii_case("x-t")).and_then(|(_, v)| v.trim().parse::<i64>().ok());
        let (Some(xk), Some(server_t)) = (xk.filter(|s| !s.is_empty()), xt) else {
            return Err("ippure bootstrap 失败：响应缺少 x-k/x-t".into());
        };
        self.xk = Some(xk);
        self.delta_ms = server_t - (py::now() * 1000.0) as i64;
        Ok(())
    }

    fn signed(&self, path: &str) -> Result<(Vec<(String, String)>, Vec<u8>), String> {
        let Some(ref xk) = self.xk else {
            return Err("missing x-k".into());
        };
        let t = (py::now() * 1000.0) as i64 + self.delta_ms;
        let msg = format!("GET-{}{path}--{t}", self.base_url);
        let sig = hmac_sha256_hex(xk.as_bytes(), msg.as_bytes());
        let xt = format!("{t}-{sig}");
        self.req(path, &[("x-k", xk.as_str()), ("x-t", xt.as_str())])
    }

    fn get_json(&mut self, path: &str) -> Result<Value, String> {
        if self.xk.is_none() {
            self.bootstrap()?;
        }
        let (hdrs, body) = self.signed(path)?;
        let refreshed = hdrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-k") && !v.trim().is_empty());
        let body = if refreshed {
            self.bootstrap()?;
            self.signed(path)?.1
        } else {
            body
        };
        let Ok(v) = serde_json::from_slice::<Value>(&body) else {
            return Ok(json!({"ok": false, "error": format!("响应解析失败: {}", py::head(&String::from_utf8_lossy(&body), 60))}));
        };
        if v.is_object() {
            Ok(v)
        } else {
            Ok(json!({"ok": false, "error": "响应格式异常"}))
        }
    }
}

fn ippure_reports(target_ips: &[String], named_proxy: Option<&str>) -> HashMap<String, Value> {
    let mut out = HashMap::new();
    let ips: Vec<&String> = target_ips.iter().collect();
    if ips.is_empty() {
        return out;
    }
    let attempts: Vec<Option<&str>> = if named_proxy.is_some() {
        vec![None, named_proxy]
    } else {
        vec![None]
    };
    let mut last_err = "查询失败".to_owned();
    for route in attempts {
        match IppureApiClient::connect(route).and_then(|mut c| {
            c.bootstrap()?;
            let mut filled = HashMap::new();
            for ip in &ips {
                let mut rep = json!({"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": Value::Null});
                let basic = c.get_json(&format!("/api/info/ip-basic/{ip}"))?;
                if basic["ok"] == true {
                    rep["basic"] = basic["data"].clone();
                } else {
                    rep["error"] = json!(basic["error"].as_str().unwrap_or("ip-basic 查询失败"));
                }
                if let Ok(risk) = c.get_json(&format!("/api/info/ip-risk/{ip}")) {
                    if risk["ok"] == true {
                        rep["risk_score"] = risk["data"]["risk_score"].clone();
                    }
                }
                let asn = py::int(&rep["basic"]["asn"]["number"]);
                if asn > 0 {
                    if let Ok(bc) = c.get_json(&format!("/api/info/asn/botclass/{asn}")) {
                        if bc["ok"] == true {
                            rep["botclass"] = bc["data"].clone();
                        }
                    }
                }
                filled.insert((*ip).clone(), rep);
            }
            Ok(filled)
        }) {
            Ok(map) => return map,
            Err(e) => last_err = e,
        }
    }
    for ip in target_ips {
        out.insert(
            ip.clone(),
            json!({"basic": Value::Null, "risk_score": Value::Null, "botclass": Value::Null, "error": last_err}),
        );
    }
    out
}

pub(crate) fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let h = common::sha256(key).unwrap_or([0u8; 32]);
        k_block[..32].copy_from_slice(&h);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut i_pad = Vec::with_capacity(64 + msg.len());
    let mut o_pad = Vec::with_capacity(64 + 32);
    for b in k_block {
        i_pad.push(b ^ 0x36);
        o_pad.push(b ^ 0x5c);
    }
    i_pad.extend_from_slice(msg);
    let inner = common::sha256(&i_pad).unwrap_or([0u8; 32]);
    o_pad.extend_from_slice(&inner);
    let outer = common::sha256(&o_pad).unwrap_or([0u8; 32]);
    let mut hex = String::with_capacity(64);
    for b in outer {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

// -----------------------------------------------------------------------------
// External Probe Helpers & Parsers
// -----------------------------------------------------------------------------

fn env_or(key: &str, default: &str) -> String {
    common::env_non_empty(key).unwrap_or_else(|| default.to_owned())
}

fn named_proxy_arg(port: u16) -> Option<String> {
    (port > 0).then(|| format!("http=127.0.0.1:{port};https=127.0.0.1:{port}"))
}

fn fetch_url(url: &str, named_proxy: Option<&str>, timeout_ms: i32) -> Result<Vec<u8>, String> {
    let headers = [("User-Agent", "curl/8.0"), ("Connection", "close")];
    let ans = https::send_full_via(
        &https::Request {
            url,
            headers: &headers,
            body: None,
            timeout_ms,
            proxy: false,
        },
        "GET",
        named_proxy,
        8 << 20,
    )
    .map_err(|e| e.to_string())?;
    if (200..300).contains(&ans.status) {
        Ok(ans.body)
    } else {
        Err(format!("HTTP {}", ans.status))
    }
}

fn fetch_url_headers(url: &str, headers: &[(&str, &str)], named_proxy: Option<&str>, timeout_ms: i32) -> Result<Vec<u8>, String> {
    let ans = https::send_full_via(
        &https::Request { url, headers, body: None, timeout_ms, proxy: false },
        "GET",
        named_proxy,
        8 << 20,
    )
    .map_err(|e| e.to_string())?;
    if (200..300).contains(&ans.status) {
        Ok(ans.body)
    } else {
        Err(format!("HTTP {}", ans.status))
    }
}

fn retry_once<F>(f: F) -> Result<Vec<u8>, String>
where
    F: Fn() -> Result<Vec<u8>, String>,
{
    match f() {
        Ok(b) => Ok(b),
        Err(_) => f(),
    }
}

fn fetch_cf_trace(named_proxy: Option<&str>) -> Result<Value, String> {
    let urls: Vec<String> = match common::env_non_empty("XY_INSPECTOR_CF_TRACE_URLS") {
        Some(s) => s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect(),
        None => {
            if named_proxy.is_some() {
                vec![CF_TRACE_URLS_DEFAULT[0].into(), CF_TRACE_URLS_DEFAULT[1].into()]
            } else {
                vec![CF_TRACE_URLS_DEFAULT[1].into(), CF_TRACE_URLS_DEFAULT[0].into()]
            }
        }
    };
    let mut last_err = "empty_trace".to_owned();
    for url in urls {
        match fetch_url(&url, named_proxy, 5000) {
            Ok(raw) => {
                let trace = parse_cf_trace(&raw);
                if trace["ip"].as_str().is_some_and(|s| !s.is_empty()) {
                    return Ok(trace);
                }
                last_err = "empty_trace".into();
            }
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

fn parse_cf_trace(raw: &[u8]) -> Value {
    let mut map = serde_json::Map::new();
    for line in String::from_utf8_lossy(raw).lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().into(), json!(v.trim()));
        }
    }
    Value::Object(map)
}

fn parse_ipapi(raw: &[u8]) -> Result<Value, String> {
    let d: Value = serde_json::from_slice(raw).map_err(|e| format!("parse: {e}"))?;
    if d["status"] != "success" {
        return Err(d["message"].as_str().unwrap_or("query_failed").to_owned());
    }
    Ok(json!({
        "ip": d["query"],
        "country": d["country"],
        "country_code": d["countryCode"],
        "region": d["regionName"],
        "city": d["city"],
        "isp": d["isp"],
        "org": d["org"],
        "asn": d["as"],
        "asname": d["asname"],
        "mobile": d["mobile"],
        "proxy": d["proxy"],
        "hosting": d["hosting"],
    }))
}

fn new_ext_blocks() -> [(&'static str, Value); 5] {
    [
        ("cloudflare", json!({"status": "pending", "ip": Value::Null, "loc": Value::Null, "colo": Value::Null, "warp": Value::Null, "http": Value::Null, "tls": Value::Null, "error": Value::Null})),
        ("ipapi", json!({"status": "pending", "ip": Value::Null, "country": Value::Null, "country_code": Value::Null, "region": Value::Null, "city": Value::Null, "isp": Value::Null, "org": Value::Null, "asn": Value::Null, "asname": Value::Null, "mobile": Value::Null, "proxy": Value::Null, "hosting": Value::Null, "error": Value::Null})),
        ("ipinfo", json!({"status": "pending", "ip": Value::Null, "city": Value::Null, "region": Value::Null, "country": Value::Null, "org": Value::Null, "timezone": Value::Null, "error": Value::Null})),
        ("ipsb", json!({"status": "pending", "ip": Value::Null, "isp": Value::Null, "org": Value::Null, "asn": Value::Null, "country": Value::Null, "country_code": Value::Null, "city": Value::Null, "error": Value::Null})),
        ("ipwho", json!({"status": "pending", "ip": Value::Null, "country": Value::Null, "country_code": Value::Null, "region": Value::Null, "city": Value::Null, "isp": Value::Null, "org": Value::Null, "asn": Value::Null, "error": Value::Null})),
    ]
}

fn apply_ipapi_block(side: &mut Value, res: Result<Vec<u8>, String>) -> Result<Value, String> {
    let raw = match res {
        Ok(b) => b,
        Err(e) => {
            side["ipapi"]["status"] = json!("failed");
            side["ipapi"]["error"] = json!(e);
            return Err(e);
        }
    };
    match parse_ipapi(&raw) {
        Ok(d) => {
            if let (Some(dst), Some(src)) = (side["ipapi"].as_object_mut(), d.as_object()) {
                for (k, v) in src { dst.insert(k.clone(), v.clone()); }
                dst.insert("status".into(), json!("ok"));
            }
            Ok(d)
        }
        Err(e) => {
            side["ipapi"]["status"] = json!("failed");
            side["ipapi"]["error"] = json!(e);
            Err(e)
        }
    }
}

fn map_ipinfo_block(d: &Value) -> Result<Value, String> {
    Ok(json!({
        "ip": d["ip"], "hostname": d["hostname"], "city": d["city"], "region": d["region"],
        "country": d["country"], "org": d["org"], "timezone": d["timezone"],
    }))
}

fn map_ipsb_block(d: &Value) -> Result<Value, String> {
    Ok(json!({
        "ip": d["ip"], "isp": d["isp"], "org": d["organization"], "asn": d["asn"],
        "country": d["country"], "country_code": d["country_code"], "city": d["city"],
    }))
}

fn map_ipwho_block(d: &Value) -> Result<Value, String> {
    if d["success"] == false {
        return Err(d["message"].as_str().unwrap_or("query_failed").to_owned());
    }
    let conn = &d["connection"];
    Ok(json!({
        "ip": d["ip"], "country": d["country"], "country_code": d["country_code"],
        "region": d["region"], "city": d["city"], "isp": conn["isp"], "org": conn["org"], "asn": conn["asn"],
    }))
}

fn apply_mapped_json<F>(block: &mut Value, res: Result<Vec<u8>, String>, mapper: F)
where
    F: FnOnce(&Value) -> Result<Value, String>,
{
    match res {
        Ok(raw) => match serde_json::from_slice::<Value>(&raw).map_err(|e| format!("parse: {e}")).and_then(|v| mapper(&v)) {
            Ok(mapped) => {
                if let (Some(dst), Some(src)) = (block.as_object_mut(), mapped.as_object()) {
                    for (k, v) in src { dst.insert(k.clone(), v.clone()); }
                    dst.insert("status".into(), json!("ok"));
                    dst.insert("error".into(), Value::Null);
                }
            }
            Err(e) => {
                block["status"] = json!("failed");
                block["error"] = json!(e);
            }
        },
        Err(e) => {
            block["status"] = json!("failed");
            block["error"] = json!(e);
        }
    }
}

fn apply_ext_sources(
    side: &mut Value,
    cf_res: Result<Value, String>,
    ipinfo_res: Result<Vec<u8>, String>,
    ipsb_res: Result<Vec<u8>, String>,
    ipwho_res: Result<Vec<u8>, String>,
) {
    match cf_res {
        Ok(cf) => {
            side["cloudflare"] = json!({
                "status": "ok", "ip": cf["ip"], "loc": cf["loc"], "colo": cf["colo"],
                "warp": cf["warp"], "http": cf["http"], "tls": cf["tls"], "error": Value::Null,
            });
        }
        Err(e) => {
            side["cloudflare"]["status"] = json!("failed");
            side["cloudflare"]["error"] = json!(e);
        }
    }
    apply_mapped_json(&mut side["ipinfo"], ipinfo_res, map_ipinfo_block);
    apply_mapped_json(&mut side["ipsb"], ipsb_res, map_ipsb_block);
    apply_mapped_json(&mut side["ipwho"], ipwho_res, map_ipwho_block);
}

fn fetch_scamalytics(ip: &str, named_proxy: Option<&str>) -> Value {
    let mut res = json!({
        "status": "pending", "score": Value::Null, "risk": Value::Null,
        "datacenter": Value::Null, "server": Value::Null, "residential": Value::Null,
        "tor": Value::Null, "vpn": Value::Null, "country": Value::Null,
        "country_code": Value::Null, "city": Value::Null, "error": Value::Null,
    });
    let base = env_or("XY_INSPECTOR_SCAMALYTICS_BASE", SCAMALYTICS_BASE_DEFAULT);
    let url = format!("{base}{ip}");
    let raw = match named_proxy {
        Some(_) => fetch_url(&url, named_proxy, 6500).or_else(|_| fetch_url(&url, None, 6500)),
        None => fetch_url(&url, None, 6500),
    };
    let bytes = match raw {
        Ok(b) => b,
        Err(e) => {
            res["status"] = json!("failed");
            res["error"] = json!(e);
            return res;
        }
    };
    parse_scamalytics_html(&String::from_utf8_lossy(&bytes))
}

fn parse_scamalytics_html(html: &str) -> Value {
    let mut res = json!({
        "status": "pending", "score": Value::Null, "risk": Value::Null,
        "datacenter": Value::Null, "server": Value::Null, "residential": Value::Null,
        "tor": Value::Null, "vpn": Value::Null, "country": Value::Null,
        "country_code": Value::Null, "city": Value::Null, "error": Value::Null,
    });
    let re_score1 = Regex::new(r"Fraud Score:\s*(\d+)").unwrap();
    let re_score2 = Regex::new(r#""score"\s*:\s*"(\d+)""#).unwrap();
    let score = re_score1
        .captures(html)
        .or_else(|| re_score2.captures(html))
        .and_then(|c| c[1].parse::<i64>().ok());
    let Some(score) = score else {
        res["status"] = json!("failed");
        res["error"] = json!("未能解析到欺诈分");
        return res;
    };
    res["status"] = json!("ok");
    res["score"] = json!(score);
    let re_risk = Regex::new(r"(?i)(low|medium|high|very high)\s+risk").unwrap();
    if let Some(cap) = re_risk.captures(html) {
        let mut s = cap[1].to_ascii_lowercase();
        if let Some(r) = s.get_mut(0..1) {
            r.make_ascii_uppercase();
        }
        res["risk"] = json!(s);
    }
    let re_kv = Regex::new(r"<th>([^<]+)</th>\s*<td[^>]*>(?:<[^>]+>)*([^<]*)").unwrap();
    let mut kv: HashMap<String, String> = HashMap::new();
    for cap in re_kv.captures_iter(html) {
        let k = cap[1].trim().to_owned();
        let v = cap[2].trim().to_owned();
        if !v.is_empty() || !kv.contains_key(&k) {
            kv.insert(k, v);
        }
    }
    let bkv = |k: &str| -> Value {
        match kv.get(k).map(|s| s.to_ascii_lowercase()).as_deref() {
            Some("yes") => json!(true),
            Some("no") => json!(false),
            _ => Value::Null,
        }
    };
    res["datacenter"] = bkv("Datacenter");
    res["server"] = bkv("Server");
    res["residential"] = bkv("Residential Proxy");
    res["tor"] = bkv("Tor Exit Node");
    res["vpn"] = bkv("Anonymizing VPN");
    if let Some(v) = kv.get("Country Name") { res["country"] = json!(v); }
    if let Some(v) = kv.get("Country Code") { res["country_code"] = json!(v); }
    if let Some(v) = kv.get("City") { res["city"] = json!(v); }
    res
}

fn fetch_ipqs(ip: &str, api_key: &str, named_proxy: Option<&str>) -> Value {
    let mut res = json!({
        "status": "pending", "fraud_score": Value::Null, "proxy": Value::Null, "vpn": Value::Null,
        "tor": Value::Null, "recent_abuse": Value::Null, "bot_status": Value::Null,
        "country_code": Value::Null, "isp": Value::Null, "error": Value::Null,
    });
    if api_key.is_empty() {
        res["status"] = json!("no_key");
        res["error"] = json!("选填：未配置 IPQualityScore Key（可在设置中配置）");
        return res;
    }
    let base = env_or("XY_INSPECTOR_IPQS_BASE", IPQS_BASE_DEFAULT);
    let url = format!("{base}{api_key}/{ip}?strictness=1");
    let raw = match named_proxy {
        Some(_) => fetch_url(&url, named_proxy, 6000).or_else(|_| fetch_url(&url, None, 6000)),
        None => fetch_url(&url, None, 6000),
    };
    let bytes = match raw {
        Ok(b) => b,
        Err(e) => {
            res["status"] = json!("failed");
            res["error"] = json!(e);
            return res;
        }
    };
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(d) if d["success"] == true => {
            res["status"] = json!("ok");
            res["fraud_score"] = json!(py::int(&d["fraud_score"]));
            res["proxy"] = json!(py::truthy(&d["proxy"]));
            res["vpn"] = json!(py::truthy(&d["vpn"]));
            res["tor"] = json!(py::truthy(&d["tor"]));
            res["recent_abuse"] = json!(py::truthy(&d["recent_abuse"]));
            res["bot_status"] = json!(py::truthy(&d["bot_status"]));
            res["country_code"] = d["country_code"].clone();
            res["isp"] = d["ISP"].clone();
        }
        Ok(d) => {
            res["status"] = json!("failed");
            res["error"] = json!(d["message"].as_str().unwrap_or("API 请求未成功"));
        }
        Err(e) => {
            res["status"] = json!("failed");
            res["error"] = json!(format!("parse: {e}"));
        }
    }
    res
}

fn ping0_risk_level(score: i64) -> &'static str {
    if score < 15 { "极低风险" }
    else if score < 25 { "较低风险" }
    else if score < 40 { "一般风险" }
    else if score < 50 { "轻微风险" }
    else if score < 70 { "稍高风险" }
    else { "极度风险" }
}

fn fetch_ping0(ip: &str, api_key: &str, named_proxy: Option<&str>) -> Value {
    let mut res = json!({
        "status": "pending", "score": Value::Null, "risk_level": Value::Null, "type": Value::Null,
        "native": Value::Null, "location": Value::Null, "usecount": Value::Null,
        "asn": Value::Null, "isp": Value::Null, "asndomain": Value::Null, "orgdomain": Value::Null, "error": Value::Null,
    });
    let base = env_or("XY_INSPECTOR_PING0_BASE", PING0_BASE_DEFAULT).trim_end_matches('/').to_owned();
    if !api_key.is_empty() {
        let url = format!("{base}/apiloc/apikey({api_key})/ip({ip})");
        let raw = match named_proxy {
            Some(_) => fetch_url(&url, named_proxy, 6000).or_else(|_| fetch_url(&url, None, 6000)),
            None => fetch_url(&url, None, 6000),
        };
        if let Ok(bytes) = raw {
            if let Ok(d) = serde_json::from_slice::<Value>(&bytes) {
                if d.is_object() && py::truthy(&d["ip"]) {
                    res["status"] = json!("ok");
                    if !d["iprisk"].is_null() {
                        let sc = py::int(&d["iprisk"]);
                        res["score"] = json!(sc);
                        res["risk_level"] = json!(ping0_risk_level(sc));
                    }
                    res["location"] = d["location"].clone();
                    res["asn"] = d["asn"].clone();
                    res["isp"] = if !d["org"].is_null() { d["org"].clone() } else { d["asnname"].clone() };
                    if !d["isnative"].is_null() {
                        res["native"] = json!(py::truthy(&d["isnative"]));
                    }
                    res["type"] = json!(if py::truthy(&d["isidc"]) { "IDC机房" } else { "家庭宽带" });
                    res["usecount"] = ["usecount", "usershare", "sharecount"]
                        .iter()
                        .find_map(|k| (!d[*k].is_null()).then(|| d[*k].clone()))
                        .unwrap_or(Value::Null);
                    return res;
                }
            }
        }
    }

    let url = format!("{base}/ip/{ip}");
    let hdrs = [
        ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0.0.0 Safari/537.36"),
        ("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8"),
        ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8"),
        ("Referer", "https://ping0.cc/"),
        ("Connection", "close"),
    ];
    let routes: Vec<Option<&str>> = if named_proxy.is_some() { vec![named_proxy, None] } else { vec![None] };
    let mut html: Option<String> = None;
    let mut last_err = "请求失败".to_owned();
    for route in routes {
        match fetch_url_headers(&url, &hdrs, route, 6000) {
            Ok(bytes) => {
                let txt = String::from_utf8_lossy(&bytes).into_owned();
                let no_cap = !txt.contains("AliyunCaptcha") && txt.len() > 5000;
                html = Some(txt);
                if no_cap {
                    break;
                }
            }
            Err(e) => last_err = e,
        }
    }
    let Some(html) = html else {
        res["status"] = json!("failed");
        res["error"] = json!(last_err);
        return res;
    };
    if html.contains("AliyunCaptcha") {
        res["status"] = json!("captcha");
        res["error"] = json!("Ping0 网页端触发人机验证（免Key受限，可在设置中配置 API Key）");
        return res;
    }
    parse_ping0_html(&html, res)
}

fn parse_ping0_html(html: &str, mut res: Value) -> Value {
    let re_risk = Regex::new(r#"(?s)class="riskitem riskcurrent"[^>]*title="([^"]*)"[^>]*>.*?<span class="value">([^<]+)</span>"#).unwrap();
    if let Some(cap) = re_risk.captures(html) {
        res["risk_level"] = json!(cap[1].trim());
        if let Ok(v) = cap[2].replace('%', "").trim().parse::<i64>() {
            res["score"] = json!(v);
        }
    }
    let re_tag = Regex::new(r"<[^>]+>").unwrap();
    let re_label = Regex::new(r#"<span class="label[^"]*"[^>]*>(.*?)</span>"#).unwrap();
    let labels: Vec<String> = re_label
        .captures_iter(html)
        .map(|c| re_tag.replace_all(&c[1], "").trim().to_owned())
        .collect();
    if labels.iter().any(|l| l.contains("原生")) {
        res["native"] = json!(true);
    } else if labels.iter().any(|l| l.contains("广播")) {
        res["native"] = json!(false);
    }
    if labels.iter().any(|l| l.contains("IDC")) {
        res["type"] = json!("IDC机房");
    } else if labels.iter().any(|l| l.contains("家庭") || l.contains("住宅")) {
        res["type"] = json!("家庭宽带");
    }
    let re_loc = Regex::new(r#"(?s)window\.loc\s*=\s*[`'"](.*?)[`'"]"#).unwrap();
    if let Some(cap) = re_loc.captures(html) {
        let s = cap[1].replace("&mdash;", "—").replace("&nbsp;", " ");
        res["location"] = json!(re_tag.replace_all(&s, "").trim());
    }
    let re_asn = Regex::new(r#"window\.asndomain\s*=\s*[`'"](.*?)[`'"]"#).unwrap();
    if let Some(cap) = re_asn.captures(html) { res["asndomain"] = json!(cap[1].trim()); }
    let re_org = Regex::new(r#"window\.orgdomain\s*=\s*[`'"](.*?)[`'"]"#).unwrap();
    if let Some(cap) = re_org.captures(html) { res["orgdomain"] = json!(cap[1].trim()); }

    let re_use1 = Regex::new(r#"class=['"]usecountbar['"][^>]*usecount=['"]([^'"]+)['"]"#).unwrap();
    let re_use2 = Regex::new(r#"(?s)class=['"]usecountbar['"][^>]*>(.*?)</div>"#).unwrap();
    if let Some(cap) = re_use1.captures(html).or_else(|| re_use2.captures(html)) {
        let txt = re_tag.replace_all(&cap[1], "").trim().to_owned();
        if !txt.is_empty() {
            res["usecount"] = json!(txt);
        }
    }
    res["status"] = json!("ok");
    res
}

fn fetch_ipapi_is(ip: &str, api_key: &str, named_proxy: Option<&str>) -> Value {
    let mut res = json!({
        "status": "pending", "is_datacenter": Value::Null, "is_vpn": Value::Null,
        "is_proxy": Value::Null, "is_tor": Value::Null, "is_abuser": Value::Null,
        "is_bogon": Value::Null, "abuser_score": Value::Null, "company": Value::Null,
        "company_type": Value::Null, "datacenter": Value::Null, "asn": Value::Null,
        "location": Value::Null, "has_key": !api_key.is_empty(), "error": Value::Null,
    });
    let key_param = if api_key.is_empty() { String::new() } else { format!("&key={api_key}") };
    let bases: Vec<String> = match common::env_non_empty("XY_INSPECTOR_IPAPI_IS_BASES") {
        Some(s) => s.split(',').map(str::trim).filter(|x| !x.is_empty()).map(str::to_owned).collect(),
        None => IPAPI_IS_BASES_DEFAULT.iter().map(|s| (*s).to_owned()).collect(),
    };
    let mut got: Option<Vec<u8>> = None;
    let mut last_err = "请求失败".to_owned();
    for b in bases {
        let url = format!("{}/?q={ip}{key_param}", b.trim_end_matches('/'));
        let r = match named_proxy {
            Some(_) => fetch_url(&url, named_proxy, 5000).or_else(|_| fetch_url(&url, None, 5000)),
            None => fetch_url(&url, None, 5000),
        };
        match r {
            Ok(bytes) => { got = Some(bytes); break; }
            Err(e) => last_err = e,
        }
    }
    let Some(bytes) = got else {
        res["status"] = json!("failed");
        res["error"] = json!(last_err);
        return res;
    };
    let Ok(d) = serde_json::from_slice::<Value>(&bytes) else {
        res["status"] = json!("failed");
        res["error"] = json!("非有效 JSON 格式");
        return res;
    };
    if !d.is_object() {
        res["status"] = json!("failed");
        res["error"] = json!("非有效 JSON 格式");
        return res;
    }
    if py::truthy(&d["error"]) {
        res["status"] = json!("failed");
        res["error"] = json!(py::text(&d["error"]));
        return res;
    }
    res["status"] = json!("ok");
    for k in ["is_bogon", "is_datacenter", "is_vpn", "is_proxy", "is_tor", "is_abuser"] {
        if !d[k].is_null() {
            res[k] = json!(py::truthy(&d[k]));
        }
    }
    res["abuser_score"] = d["abuser_score"].clone();
    if let Some(comp) = d["company"].as_object() {
        res["company"] = comp.get("name").or_else(|| comp.get("domain")).cloned().unwrap_or(Value::Null);
        res["company_type"] = comp.get("type").cloned().unwrap_or(Value::Null);
    } else if let Some(s) = d["company"].as_str() {
        res["company"] = json!(s);
    }
    if let Some(dc) = d["datacenter"].as_object() {
        res["datacenter"] = dc.get("datacenter").or_else(|| dc.get("network_name")).cloned().unwrap_or(Value::Null);
        if res["is_datacenter"].is_null() {
            res["is_datacenter"] = json!(true);
        }
    }
    if let Some(asn) = d["asn"].as_object() {
        res["asn"] = asn.get("asn").or_else(|| asn.get("descr")).cloned().unwrap_or(Value::Null);
    } else if !d["asn"].is_null() {
        res["asn"] = json!(py::text(&d["asn"]));
    }
    let loc: Vec<&str> = ["city", "region", "country"]
        .iter()
        .filter_map(|k| d[*k].as_str().filter(|s| !s.is_empty()))
        .collect();
    if !loc.is_empty() {
        res["location"] = json!(loc.join(", "));
    }
    res
}

fn judge_ip_quality(res: &Value) -> Value {
    let ipap = &res["ipapi"];
    let scam = &res["scamalytics"];
    let ipqs = &res["ipqualityscore"];
    let p0 = &res["ping0"];
    let ipis = &res["ipapi_is"];

    // 1. Proxy mode
    let mut proxy_reasons: Vec<String> = Vec::new();
    let mut proxy_level = "PERFECT";
    let mut proxy_cls = "ok";

    if ipis["is_abuser"] == true {
        proxy_level = "REJECT";
        proxy_cls = "err";
        proxy_reasons.push("命中 ipapi.is 滥用者黑名单库 (Abuser)".into());
    }
    if ipqs["recent_abuse"] == true {
        proxy_level = "REJECT";
        proxy_cls = "err";
        proxy_reasons.push("命中 IPQualityScore 近期滥用黑名单 (Recent Abuse)".into());
    }
    if ipqs["bot_status"] == true {
        if proxy_level != "REJECT" {
            proxy_level = "WARNING";
            proxy_cls = "warn";
        }
        proxy_reasons.push("命中恶意 Bot 自动化流量行为库".into());
    }

    let scam_score = scam["score"].as_i64();
    let ipqs_score = ipqs["fraud_score"].as_i64();
    let p0_score = p0["score"].as_i64();

    let mut high_scores = Vec::new();
    if let Some(s) = scam_score.filter(|s| *s >= 60) { high_scores.push(format!("Scamalytics {s}分")); }
    if let Some(s) = ipqs_score.filter(|s| *s >= 75) { high_scores.push(format!("IPQS {s}分")); }
    if let Some(s) = p0_score.filter(|s| *s >= 60) { high_scores.push(format!("Ping0 {s}分")); }

    if !high_scores.is_empty() {
        proxy_level = "REJECT";
        proxy_cls = "err";
        proxy_reasons.push(format!("多源欺诈分过高（{}），极易触发人机拦截/阻断", high_scores.join(", ")));
    } else {
        let mut warn_scores = Vec::new();
        if let Some(s) = scam_score.filter(|s| (30..60).contains(s)) { warn_scores.push(format!("Scamalytics {s}分")); }
        if let Some(s) = ipqs_score.filter(|s| (40..75).contains(s)) { warn_scores.push(format!("IPQS {s}分")); }
        if let Some(s) = p0_score.filter(|s| (35..60).contains(s)) { warn_scores.push(format!("Ping0 {s}分")); }
        if !warn_scores.is_empty() && proxy_level != "REJECT" {
            proxy_level = "WARNING";
            proxy_cls = "warn";
            proxy_reasons.push(format!("欺诈分偏高（{}），敏感平台建议谨慎", warn_scores.join(", ")));
        }
    }

    let p0_use = py::text(&p0["usecount"]);
    if !p0_use.is_empty() && ["差", "危", "1000", "10000"].iter().any(|k| p0_use.contains(k)) {
        if proxy_level != "REJECT" {
            proxy_level = "WARNING";
            proxy_cls = "warn";
        }
        proxy_reasons.push(format!("Ping0 标记全网独立共享人数偏高 ({p0_use})"));
    }

    let proxy_summary = if proxy_reasons.is_empty() {
        proxy_reasons.push("多源交叉核验未发现滥用、恶意 Bot 或高危欺诈标记".into());
        "极佳节点：信誉优良，无滥用与黑名单记录，欺诈分在安全绿区，推荐作为主力节点"
    } else if proxy_level == "WARNING" {
        "可用但有瑕疵：存在轻微风控系数或邻居共享痕迹，用于常规网页浏览无碍，关键业务建议备用"
    } else {
        "高危警告：命中黑名单滥用记录或重度欺诈，极易吃验证码、封禁或直接被阻断"
    };

    // 2. Residential mode
    let mut res_reasons: Vec<String> = Vec::new();
    let mut res_level = "PERFECT";
    let mut res_cls = "ok";

    let mut dc_flags = Vec::new();
    if ipap["hosting"] == true { dc_flags.push("ip-api hosting"); }
    if ipis["is_datacenter"] == true { dc_flags.push("ipapi.is datacenter"); }
    if scam["datacenter"] == true { dc_flags.push("Scamalytics datacenter"); }
    if p0["type"] == "IDC机房" { dc_flags.push("Ping0 IDC机房"); }
    if !dc_flags.is_empty() {
        res_level = "REJECT";
        res_cls = "err";
        res_reasons.push(format!("已被识别为数据中心/机房IP（{}）", dc_flags.join(", ")));
    }

    let mut proxy_flags = Vec::new();
    if ipap["proxy"] == true { proxy_flags.push("ip-api proxy"); }
    if ipis["is_proxy"] == true || ipis["is_vpn"] == true || ipis["is_tor"] == true {
        proxy_flags.push("ipapi.is 代理/VPN");
    }
    if scam["vpn"] == true || scam["tor"] == true { proxy_flags.push("Scamalytics 代理/VPN"); }
    if ipqs["proxy"] == true || ipqs["vpn"] == true || ipqs["tor"] == true {
        proxy_flags.push("IPQS 代理/VPN");
    }
    if !proxy_flags.is_empty() {
        res_level = "REJECT";
        res_cls = "err";
        res_reasons.push(format!("命中代理/VPN公共跳板（{}）", proxy_flags.join(", ")));
    }

    if ipis["is_abuser"] == true || ipqs["recent_abuse"] == true {
        res_level = "REJECT";
        res_cls = "err";
        res_reasons.push("命中黑名单滥用记录 (Abuser)".into());
    }

    if let Some(s) = scam_score.filter(|s| *s >= 20) {
        if res_level != "REJECT" {
            res_level = "WARNING";
            res_cls = "warn";
        }
        res_reasons.push(format!("Scamalytics 欺诈分 {s} 超出养号安全区 (<20)"));
    }

    if p0["native"] == false {
        if res_level != "REJECT" {
            res_level = "WARNING";
            res_cls = "warn";
        }
        res_reasons.push("属于广播 IP 非原生本地住宅分配".into());
    }

    let res_summary = if res_reasons.is_empty() {
        res_reasons.push("未检出任何 Hosting/机房/代理跳板标记，欺诈分全绿".into());
        "完美纯净家宽：真实原生住宅血统，零机房与代理标记，低欺诈分，极度适宜海外养号与深度风控穿透"
    } else if res_level == "WARNING" {
        "疑似商宽或有瑕疵住宅：未检出纯机房，但欺诈分偏高或为广播IP，做养号主力存在风控风险"
    } else {
        "不适宜住宅养号：已被识别为机房商宽、代理跳板或黑名单，用于海外养号极易触发风控封号"
    };

    json!({
        "proxy_mode": {
            "level": proxy_level,
            "badge": if proxy_level == "PERFECT" { "优秀可用" } else if proxy_level == "WARNING" { "风险预警" } else { "不建议使用" },
            "cls": proxy_cls,
            "summary": proxy_summary,
            "reasons": proxy_reasons,
        },
        "residential_mode": {
            "level": res_level,
            "badge": if res_level == "PERFECT" { "纯净家宽" } else if res_level == "WARNING" { "存疑/商宽" } else { "非住宅(拒用)" },
            "cls": res_cls,
            "summary": res_summary,
            "reasons": res_reasons,
        }
    })
}

fn parse_cf_page(dom: &str) -> Value {
    let re_scr = Regex::new(r"(?s)<script[^>]*>.*?</script>").unwrap();
    let re_sty = Regex::new(r"(?s)<style[^>]*>.*?</style>").unwrap();
    let re_tag = Regex::new(r"<[^>]+>").unwrap();
    let re_ws = Regex::new(r"\s+").unwrap();

    let s1 = re_scr.replace_all(dom, " ");
    let s2 = re_sty.replace_all(&s1, " ");
    let s3 = re_tag.replace_all(&s2, " ");
    let text = re_ws.replace_all(&s3, " ");

    let re_score = Regex::new(r"风险指数[:：]?\s*(\d+)\s*/\s*100").unwrap();
    let Some(score) = re_score.captures(&text).and_then(|c| c[1].parse::<i64>().ok()) else {
        return json!({"ok": false, "error": "页面未返回风险指数（可能未加载完成）"});
    };
    let re_loc = Regex::new(r"地理位置定位\s+(.+?)\s*风险用途检测").unwrap();
    let loc = re_loc
        .captures(&text)
        .map(|c| c[1].trim().to_owned())
        .unwrap_or_default();

    let labels = ["公开代理", "住宅代理", "企业代理"];
    let mut flags = serde_json::Map::new();
    for (name, key) in [
        ("公开代理", "open_proxy"),
        ("住宅代理", "residential"),
        ("企业代理", "corporate"),
    ] {
        let v = if let Some(idx) = text.find(name) {
            let after = &text[idx + name.len()..];
            let cut = labels
                .iter()
                .filter(|&&other| other != name)
                .filter_map(|other| after.find(other))
                .min()
                .unwrap_or(after.len());
            let seg: String = after[..cut].chars().take(40).collect();
            if seg.contains("未检测到") {
                json!(false)
            } else if seg.contains("检测到") {
                json!(true)
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
        flags.insert(key.into(), v);
    }
    json!({"ok": true, "score": score, "loc": loc, "flags": Value::Object(flags)})
}

fn find_chrome() -> Option<String> {
    if let Some(p) = common::env_non_empty("XY_INSPECTOR_CHROME_EXE") {
        if Path::new(&p).is_file() {
            return Some(p);
        }
        return None;
    }
    CHROME_CANDIDATES
        .iter()
        .find(|p| Path::new(p).is_file())
        .map(|p| (*p).to_owned())
}

fn run_with_timeout(exe: &str, args: &[String], timeout: Duration) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = cmd.spawn().map_err(|e| format!("启动浏览器失败: {e}"))?;
    let stdout = child.stdout.take();
    let out_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            let _ = s.read_to_end(&mut buf);
        }
        buf
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let bytes = out_handle.join().unwrap_or_default();
                return Ok(bytes);
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_handle.join();
                return Err(format!("检测超时（>{}s）", timeout.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => {
                let _ = out_handle.join();
                return Err(format!("进程等待失败: {e}"));
            }
        }
    }
}

// -----------------------------------------------------------------------------
// Reverse DNS via ws2_32 getnameinfo
// -----------------------------------------------------------------------------

#[repr(C)]
struct SockAddrIn {
    sin_family: u16,
    sin_port: u16,
    sin_addr: [u8; 4],
    sin_zero: [u8; 8],
}

#[repr(C)]
struct SockAddrIn6 {
    sin6_family: u16,
    sin6_port: u16,
    sin6_flowinfo: u32,
    sin6_addr: [u8; 16],
    sin6_scope_id: u32,
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(w_version_requested: u16, lp_wsa_data: *mut u8) -> c_int;
    fn getnameinfo(
        p_sockaddr: *const u8,
        sockaddr_length: c_int,
        p_node_buffer: *mut c_char,
        node_buffer_size: u32,
        p_service_buffer: *mut c_char,
        service_buffer_size: u32,
        flags: c_int,
    ) -> c_int;
}

fn ensure_wsa() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let mut wsa_data = [0u8; 512];
        unsafe {
            WSAStartup(0x0202, wsa_data.as_mut_ptr());
        }
    });
}

fn reverse_dns(ip: &str) -> Value {
    if env_skip_rdns() {
        return json!({"status": "failed", "hostname": Value::Null, "error": "skipped"});
    }
    let Ok(addr) = ip.parse::<IpAddr>() else {
        return json!({"status": "failed", "hostname": Value::Null, "error": "ValueError"});
    };
    ensure_wsa();
    let mut host_buf = [0i8; 1025];
    let rc = unsafe {
        match addr {
            IpAddr::V4(v4) => {
                let sa = SockAddrIn { sin_family: 2, sin_port: 0, sin_addr: v4.octets(), sin_zero: [0; 8] };
                getnameinfo((&raw const sa).cast(), std::mem::size_of::<SockAddrIn>() as c_int, host_buf.as_mut_ptr(), host_buf.len() as u32, std::ptr::null_mut(), 0, 4)
            }
            IpAddr::V6(v6) => {
                let sa = SockAddrIn6 { sin6_family: 23, sin6_port: 0, sin6_flowinfo: 0, sin6_addr: v6.octets(), sin6_scope_id: 0 };
                getnameinfo((&raw const sa).cast(), std::mem::size_of::<SockAddrIn6>() as c_int, host_buf.as_mut_ptr(), host_buf.len() as u32, std::ptr::null_mut(), 0, 4)
            }
        }
    };
    if rc == 0 {
        let end = host_buf.iter().position(|&b| b == 0).unwrap_or(host_buf.len());
        let bytes: Vec<u8> = host_buf[..end].iter().map(|&b| b as u8).collect();
        let host = String::from_utf8_lossy(&bytes).into_owned();
        json!({"status": "ok", "hostname": host, "error": Value::Null})
    } else {
        json!({"status": "failed", "hostname": Value::Null, "error": "herror"})
    }
}

// -----------------------------------------------------------------------------
// Misc Helpers
// -----------------------------------------------------------------------------

fn now_str() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn find_yaml_scalar(content: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}:");
    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(&prefix) {
            return Some(rest.trim().to_owned());
        }
    }
    None
}

fn unchunk(mut data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while !data.is_empty() {
        let Some(pos) = data.windows(2).position(|w| w == b"\r\n") else { break };
        let size_line = String::from_utf8_lossy(&data[..pos]);
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        if hex_part.is_empty() {
            data = &data[pos + 2..];
            continue;
        }
        let Ok(sz) = usize::from_str_radix(hex_part, 16) else { break };
        if sz == 0 {
            break;
        }
        let rest = &data[pos + 2..];
        if rest.len() < sz {
            out.extend_from_slice(rest);
            break;
        }
        out.extend_from_slice(&rest[..sz]);
        data = if rest.len() >= sz + 2 { &rest[sz + 2..] } else { &[] };
    }
    out
}

fn env_skip_rdns() -> bool {
    matches!(
        common::env_non_empty("XY_INSPECTOR_SKIP_RDNS").as_deref(),
        Some("1" | "true" | "TRUE" | "yes")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_rfc4231_and_unchunk_work() {
        // RFC 4231 Test Case 2: Key = "Jefe", Data = "what do ya want for nothing?"
        let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(mac, "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        assert_eq!(unchunk(b"5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"), b"hello world");
    }

    #[test]
    fn parsers_and_quality_judge_match_python() {
        let trace = parse_cf_trace(b"ip=1.2.3.4\nloc=JP\ncolo=NRT\nwarp=off\ntls=TLSv1.3\n");
        assert_eq!((trace["ip"].as_str(), trace["loc"].as_str(), trace["colo"].as_str()), (Some("1.2.3.4"), Some("JP"), Some("NRT")));

        let cf = parse_cf_page("<div>风险指数: 18 / 100 地理位置定位 US 风险用途检测 公开代理 未检测到 住宅代理 检测到 企业代理 未检测到</div>");
        assert_eq!((cf["ok"].as_bool(), cf["score"].as_i64(), cf["flags"]["open_proxy"].as_bool(), cf["flags"]["residential"].as_bool()), (Some(true), Some(18), Some(false), Some(true)));

        let scam = parse_scamalytics_html("Fraud Score: 12 Low Risk <th>Datacenter</th><td>No</td><th>VPN</th><td>No</td>");
        assert_eq!((scam["status"].as_str(), scam["score"].as_i64(), scam["datacenter"].as_bool()), (Some("ok"), Some(12), Some(false)));

        let p0 = parse_ping0_html(r#"<div class="riskitem riskcurrent" title="极低风险"><span class="value">10%</span></div><span class="label">原生IP</span><span class="label">家庭宽带</span><div class="usecountbar" usecount="100人"></div>"#, json!({}));
        assert_eq!((p0["status"].as_str(), p0["score"].as_i64(), p0["native"].as_bool(), p0["usecount"].as_str()), (Some("ok"), Some(10), Some(true), Some("100人")));

        let perf = judge_ip_quality(&json!({
            "ipapi": {"hosting": false, "proxy": false},
            "scamalytics": {"score": 5, "datacenter": false, "vpn": false, "tor": false},
            "ipqualityscore": {"fraud_score": 5, "recent_abuse": false, "bot_status": false},
            "ping0": {"score": 10, "native": true, "type": "家庭宽带", "usecount": "50"},
            "ipapi_is": {"is_abuser": false, "is_datacenter": false, "is_proxy": false, "is_vpn": false, "is_tor": false},
        }));
        assert_eq!((perf["proxy_mode"]["level"].as_str(), perf["residential_mode"]["level"].as_str()), (Some("PERFECT"), Some("PERFECT")));

        let rej = judge_ip_quality(&json!({
            "ipapi": {"hosting": true, "proxy": true},
            "scamalytics": {"score": 80, "datacenter": true},
            "ipqualityscore": {"recent_abuse": true},
            "ping0": {"type": "IDC机房", "native": false},
            "ipapi_is": {"is_abuser": true},
        }));
        assert_eq!((rej["proxy_mode"]["level"].as_str(), rej["residential_mode"]["level"].as_str()), (Some("REJECT"), Some("REJECT")));
    }
}
