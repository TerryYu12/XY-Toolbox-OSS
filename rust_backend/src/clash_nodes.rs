//! Clash Verge node IP quality audit: collects cached subscriptions, active profile, and
//! proxy-providers, probes unique nodes through temporary isolated Mihomo instances (controller
//! delay + IPPure -> ip-api -> Ping0 /geo fallback chain), maintains history snapshots, health
//! check, CSV/Markdown/YAML exports, and Merge.yaml managed writeback.

use crate::{common, https, py, yaml_lite};
use chrono::{DateTime, Local};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    fs::{self, OpenOptions},
    io::Write,
    net::TcpListener,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Condvar, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const IPPURE_URL_DEFAULT: &str = "https://my.ippure.com/v1/info";
const IPAPI_URL_DEFAULT: &str = "http://ip-api.com/json/?fields=status,message,country,countryCode,query,as,isp,proxy,hosting,mobile";
const PING0_GEO_URL_DEFAULT: &str = "https://ping0.cc/geo";
const GROUP: &str = "Audit";
const HISTORY_KEEP: usize = 60;
const REPORTS_KEEP: usize = 20;
const INV_TTL_SECS: u64 = 600;
const AUTO_GROUP_MAX: usize = 30;
const AUTO_GROUP_MAX_DELAY: i64 = 1500;

const AVOID_PORTS: &[u16] = &[
    8790, 8899, 15721, 57321,
];
const META_NAME_WORDS: &[&str] = &[
    "剩余流量", "下次重置", "套餐到期", "官网", "客服", "节点全部超时",
    "请重新获取订阅", "请更新软件", "流量重置", "立即下载", "新客户端",
];
const NON_PROXY_TYPES: &[&str] = &["direct", "reject", "selector", "url-test", "fallback", "load-balance"];

const RESULT_FIELDS: &[&str] = &[
    "probe_name", "display_name", "node_names", "sources", "expected_country",
    "checked_at", "ip_redacted", "ip_family", "country", "country_code",
    "fraud_score", "is_residential", "is_broadcast", "is_native",
    "ippure_status", "ippure_error", "label_mismatch",
    "cf_score", "cf_country_codes", "cf_status", "cf_error",
    "fingerprint", "source_used", "delay_ms", "delay_error",
    "ipapi_status", "ipapi_error", "ipapi_asn", "ipapi_isp", "ipapi_proxy", "ipapi_hosting",
    "ping0_status", "ping0_error", "ping0_asn", "ping0_org", "ping0_location",
];

const HISTORY_NODE_FIELDS: &[&str] = &[
    "fingerprint", "probe_name", "display_name", "sources", "checked_at",
    "ip_redacted", "ip_family", "country", "country_code", "fraud_score",
    "is_residential", "is_broadcast", "is_native",
    "ippure_status", "ippure_error", "label_mismatch",
    "source_used", "delay_ms", "delay_error",
];

const WB_GROUP_NAMES: &[&str] = &["合格节点", "观察节点", "不合格节点"];
const WB_BEGIN: &str = "# >>> 节点检测分级写回（小宇工具箱管理段；移除请用工具箱的「移除写回」按钮）";
const WB_END: &str = "# <<< 节点检测分级写回结束";
const WB_MERGE_NAME: &str = "Merge.yaml";

const COUNTRY_ALIASES: &[(&str, &[&str])] = &[
    ("JP", &["日本", "Japan", "🇯🇵"]),
    ("SG", &["新加坡", "Singapore", "🇸🇬"]),
    ("TW", &["台湾", "台灣", "Taiwan", "🇹🇼"]),
    ("HK", &["香港", "Hong Kong", "🇭🇰"]),
    ("US", &["美国", "美國", "United States", "USA", "🇺🇸"]),
    ("KR", &["韩国", "韓國", "Korea", "🇰🇷"]),
    ("MY", &["马来西亚", "馬來西亞", "Malaysia", "🇲🇾"]),
    ("TH", &["泰国", "泰國", "Thailand", "🇹🇭"]),
    ("ID", &["印度尼西亚", "印尼", "Indonesia", "🇮🇩"]),
    ("PH", &["菲律宾", "菲律賓", "Philippines", "🇵🇭"]),
    ("VN", &["越南", "Vietnam", "🇻🇳"]),
    ("IN", &["印度", "India", "🇮🇳"]),
    ("AU", &["澳大利亚", "澳洲", "Australia", "🇦🇺"]),
    ("CA", &["加拿大", "Canada", "🇨🇦"]),
    ("GB", &["英国", "英國", "United Kingdom", "UK", "🇬🇧"]),
    ("DE", &["德国", "德國", "Germany", "🇩🇪"]),
    ("FR", &["法国", "法國", "France", "🇫🇷"]),
    ("NL", &["荷兰", "荷蘭", "Netherlands", "🇳🇱"]),
    ("RU", &["俄罗斯", "俄羅斯", "Russia", "🇷🇺"]),
    ("AE", &["阿联酋", "阿聯酋", "迪拜", "UAE", "🇦🇪"]),
    ("BR", &["巴西", "Brazil", "🇧🇷"]),
    ("AR", &["阿根廷", "Argentina", "🇦🇷"]),
    ("CH", &["瑞士", "Switzerland", "🇨🇭"]),
    ("NO", &["挪威", "Norway", "🇳🇴"]),
    ("ES", &["西班牙", "Spain", "🇪🇸"]),
    ("IT", &["意大利", "意大利", "Italy", "🇮🇹"]),
    ("SE", &["瑞典", "Sweden", "🇸🇪"]),
    ("NZ", &["新西兰", "New Zealand", "🇳🇿"]),
    ("IE", &["爱尔兰", "Ireland", "🇮🇪"]),
    ("TR", &["土耳其", "Turkey", "🇹🇷"]),
    ("MX", &["墨西哥", "Mexico", "🇲🇽"]),
    ("CN", &["中国大陆", "中國大陸", "内地", "內地", "中國", "中国"]),
    ("CL", &["智利", "Chile", "🇨🇱"]),
    ("PE", &["秘鲁", "Peru", "🇵🇪"]),
    ("CO", &["哥伦比亚", "Colombia", "🇨🇴"]),
    ("EC", &["厄瓜多尔", "厄瓜多", "Ecuador", "🇪🇨"]),
    ("EG", &["埃及", "Egypt", "🇪🇬"]),
    ("ZA", &["南非", "South Africa", "🇿🇦"]),
    ("IL", &["以色列", "Israel", "🇮🇱"]),
    ("IQ", &["伊拉克", "Iraq", "🇮🇶"]),
    ("BH", &["巴林", "Bahrain", "🇧🇭"]),
    ("OM", &["阿曼", "Oman", "🇴🇲"]),
    ("QA", &["卡塔尔", "卡達爾", "Qatar", "🇶🇦"]),
    ("NP", &["尼泊尔", "尼泊爾", "Nepal", "🇳🇵"]),
    ("BD", &["孟加拉", "Bangladesh", "🇧🇩"]),
    ("PK", &["巴基斯坦", "Pakistan", "🇵🇰"]),
    ("RS", &["塞尔维亚", "塞爾維亞", "Serbia", "🇷🇸"]),
    ("BG", &["保加利亚", "保加利亞", "Bulgaria", "🇧🇬"]),
    ("GR", &["希腊", "希臘", "Greece", "🇬🇷"]),
    ("AT", &["奥地利", "奧地利", "Austria", "🇦🇹"]),
    ("RO", &["罗马尼亚", "羅馬尼亞", "Romania", "🇷🇴"]),
    ("BE", &["比利时", "比利時", "Belgium", "🇧🇪"]),
    ("CZ", &["捷克", "Czech", "🇨🇿"]),
    ("DK", &["丹麦", "丹麥", "Denmark", "🇩🇰"]),
    ("EE", &["爱沙尼亚", "愛沙尼亞", "Estonia", "🇪🇪"]),
    ("HU", &["匈牙利", "Hungary", "🇭🇺"]),
    ("IS", &["冰岛", "冰島", "Iceland", "🇮🇸"]),
    ("UA", &["乌克兰", "烏克蘭", "Ukraine", "🇺🇦"]),
    ("KZ", &["哈萨克斯坦", "哈薩克斯坦", "Kazakhstan", "🇰🇿"]),
    ("FI", &["芬兰", "芬蘭", "Finland", "🇫🇮"]),
    ("PL", &["波兰", "波蘭", "Poland", "🇵🇱"]),
    ("MM", &["缅甸", "緬甸", "Myanmar", "🇲🇲"]),
    ("KH", &["柬埔寨", "Cambodia", "🇰🇭"]),
    ("MO", &["澳门", "澳門", "Macao", "🇲🇴"]),
];

#[derive(Clone)]
struct CollectedNode {
    fingerprint: String,
    probe_name: String,
    display_name: String,
    expected_country: Option<String>,
    sources: Vec<String>,
    node_names: Vec<String>,
    proxy: Map<String, Value>,
}

#[derive(Clone)]
struct Inventory {
    current_profile: Option<String>,
    subscriptions: Vec<Value>,
    candidate_records: usize,
    unique_nodes: Vec<CollectedNode>,
    dedup: usize,
    collected_at: String,
}

#[derive(Clone)]
struct ScanState {
    running: bool,
    phase: String,
    done: usize,
    total: usize,
    current_display: Option<String>,
    started_at: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
    scope: Option<Vec<String>>,
    completed: bool,
    concurrency: Option<usize>,
}

impl Default for ScanState {
    fn default() -> Self {
        Self {
            running: false,
            phase: "idle".into(),
            done: 0,
            total: 0,
            current_display: None,
            started_at: None,
            finished_at: None,
            error: None,
            scope: None,
            completed: false,
            concurrency: None,
        }
    }
}

pub struct ClashNodes {
    data_dir: PathBuf,
    appdata: PathBuf,
    local_appdata: PathBuf,
    probe_dir: PathBuf,
    results: Arc<RwLock<Map<String, Value>>>,
    inv_cache: Mutex<Option<(Instant, Inventory)>>,
    state: Arc<Mutex<ScanState>>,
    scan_busy: Arc<AtomicBool>,
    stop_flag: Arc<AtomicBool>,
    stop_notify: Arc<(Mutex<bool>, Condvar)>,
    active_pids: Mutex<Vec<u32>>,
    iface_cache: Mutex<Option<(Instant, Option<String>, Option<String>)>>,
    dns_cache: Mutex<HashMap<String, String>>,
    cache_lock: Mutex<()>,
    log_lock: Mutex<()>,
}

impl ClashNodes {
    pub fn new(data_dir: &Path, appdata: &Path, local_appdata: &Path) -> Arc<Self> {
        let probe_dir = local_appdata.join("XiaoyuToolbox").join("node_probe");
        let this = Arc::new(Self {
            data_dir: data_dir.to_path_buf(),
            appdata: appdata.to_path_buf(),
            local_appdata: local_appdata.to_path_buf(),
            probe_dir,
            results: Arc::new(RwLock::new(Map::new())),
            inv_cache: Mutex::new(None),
            state: Arc::new(Mutex::new(ScanState::default())),
            scan_busy: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new((Mutex::new(false), Condvar::new())),
            active_pids: Mutex::new(Vec::new()),
            iface_cache: Mutex::new(None),
            dns_cache: Mutex::new(HashMap::new()),
            cache_lock: Mutex::new(()),
            log_lock: Mutex::new(()),
        });
        this.load_cache();
        this
    }

    fn config_file(&self) -> PathBuf { self.data_dir.join("clash_node_check.json") }
    fn cache_file(&self) -> PathBuf { self.data_dir.join("clash_node_audit_cache.json") }
    fn log_file(&self) -> PathBuf { self.data_dir.join("clash_node_check.log") }
    fn history_dir(&self) -> PathBuf { self.data_dir.join("clash_node_history") }
    fn reports_dir(&self) -> PathBuf { self.data_dir.join("clash_node_reports") }

    fn log(&self, msg: &str) {
        let _g = self.log_lock.lock().unwrap();
        if let Some(p) = self.log_file().parent() {
            let _ = fs::create_dir_all(p);
        }
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(self.log_file()) {
            let _ = writeln!(f, "{} {msg}", now_iso());
        }
    }

    fn default_config(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("verge_dir".into(), Value::String(self.appdata.join("io.github.clash-verge-rev.clash-verge-rev").to_string_lossy().into_owned()));
        m.insert("core_path".into(), "".into());
        m.insert("skip_subscription_words".into(), json!(["新谷歌"]));
        m.insert("ok_threshold".into(), 30.into());
        m.insert("bad_threshold".into(), 60.into());
        m.insert("dual_green_threshold".into(), 40.into());
        m.insert("cf_threshold".into(), 40.into());
        m.insert("throttle_seconds".into(), json!(1.3));
        m.insert("concurrency".into(), 4.into());
        m.insert("delay_test".into(), true.into());
        m.insert("delay_timeout_ms".into(), 5000.into());
        m.insert("delay_url".into(), "http://www.gstatic.com/generate_204".into());
        m.insert("interface_name".into(), "".into());
        m.insert("ipqs_api_key".into(), "".into());
        m.insert("ping0_api_key".into(), "".into());
        m.insert("ipapi_is_api_key".into(), "".into());
        m
    }

    fn load_config(&self) -> Map<String, Value> {
        let mut cfg = self.default_config();
        if let Ok(raw) = fs::read(self.config_file()) {
            if let Ok(Value::Object(map)) = serde_json::from_slice(&raw) {
                for (k, v) in map {
                    if cfg.contains_key(&k) {
                        cfg.insert(k, v);
                    }
                }
            }
        }
        cfg
    }

    pub fn save_config(&self, patch: &Value) -> Result<Value, String> {
        let Some(obj) = patch.as_object() else {
            return Err("请求格式错误".into());
        };
        let mut cfg = self.load_config();
        for key in ["verge_dir", "core_path"] {
            if let Some(raw) = obj.get(key) {
                let s = val_str_trimmed(raw);
                if s.is_empty() {
                    return Err(format!("{key} 不能为空"));
                }
                cfg.insert(key.into(), Value::String(s));
            }
        }
        for key in ["ok_threshold", "bad_threshold", "dual_green_threshold", "cf_threshold"] {
            if let Some(raw) = obj.get(key) {
                let v = parse_strict_i64(raw).ok_or_else(|| format!("{key} 必须是整数"))?;
                if !(0..=100).contains(&v) {
                    return Err(format!("{key} 必须在 0-100 之间"));
                }
                cfg.insert(key.into(), v.into());
            }
        }
        if let Some(raw) = obj.get("delay_test") {
            cfg.insert("delay_test".into(), py::truthy(raw).into());
        }
        if let Some(raw) = obj.get("delay_timeout_ms") {
            let v = parse_strict_i64(raw).ok_or_else(|| "delay_timeout_ms 必须是整数".to_owned())?;
            if !(1000..=15000).contains(&v) {
                return Err("delay_timeout_ms 必须在 1000-15000 之间".into());
            }
            cfg.insert("delay_timeout_ms".into(), v.into());
        }
        if let Some(raw) = obj.get("delay_url") {
            let s = val_str_trimmed(raw);
            if !s.starts_with("http://") && !s.starts_with("https://") {
                return Err("delay_url 必须是 http(s) 地址".into());
            }
            cfg.insert("delay_url".into(), Value::String(s));
        }
        if let Some(raw) = obj.get("throttle_seconds") {
            let v = parse_strict_f64(raw).ok_or_else(|| "throttle_seconds 必须是数字".to_owned())?;
            if !(0.2..=10.0).contains(&v) {
                return Err("throttle_seconds 必须在 0.2-10 之间".into());
            }
            cfg.insert("throttle_seconds".into(), json!(v));
        }
        if let Some(raw) = obj.get("concurrency") {
            let v = parse_strict_i64(raw).ok_or_else(|| "concurrency 必须是整数".to_owned())?;
            if !(1..=8).contains(&v) {
                return Err("concurrency 必须在 1-8 之间".into());
            }
            cfg.insert("concurrency".into(), v.into());
        }
        if let Some(raw) = obj.get("skip_subscription_words") {
            let Some(arr) = raw.as_array() else {
                return Err("skip_subscription_words 必须是字符串数组".into());
            };
            let mut words = Vec::new();
            for item in arr {
                let Some(s) = item.as_str() else {
                    return Err("skip_subscription_words 必须是字符串数组".into());
                };
                let t = s.trim();
                if !t.is_empty() {
                    words.push(Value::String(t.to_owned()));
                }
            }
            cfg.insert("skip_subscription_words".into(), Value::Array(words));
        }
        for key in ["ipqs_api_key", "ping0_api_key", "ipapi_is_api_key", "ipapi_key"] {
            if let Some(raw) = obj.get(key) {
                cfg.insert(key.into(), Value::String(val_str_trimmed(raw)));
            }
        }
        let ok_t = cfg.get("ok_threshold").and_then(Value::as_i64).unwrap_or(30);
        let bad_t = cfg.get("bad_threshold").and_then(Value::as_i64).unwrap_or(60);
        if ok_t > bad_t {
            return Err("合格阈值不能大于不合格阈值".into());
        }
        let bytes = serde_json::to_vec_pretty(&Value::Object(cfg.clone())).map_err(|e| e.to_string())?;
        py::replace_file(&self.config_file(), &bytes).map_err(|e| e.to_string())?;
        *self.inv_cache.lock().unwrap() = None;
        Ok(json!({"ok": true, "config": Value::Object(cfg)}))
    }

    fn collect_nodes(&self) -> Result<Inventory, String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        if !verge.is_dir() {
            return Err(format!("Clash Verge 数据目录不存在: {}", verge.display()));
        }
        let metadata = load_yaml_file(&verge.join("profiles.yaml"))?;
        let current = metadata.get("current").and_then(Value::as_str).map(str::to_owned);
        let active_path = current.as_deref().map(|c| verge.join("profiles").join(format!("{c}.yaml")));
        let skip_words: Vec<String> = cfg
            .get("skip_subscription_words")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();

        let mut candidates: Vec<(String, Map<String, Value>)> = Vec::new();
        let mut subscriptions: Vec<Value> = Vec::new();

        fn push_source(candidates: &mut Vec<(String, Map<String, Value>)>, label: &str, item: &Value) {
            if is_node(item) {
                if let Some(obj) = item.as_object() {
                    candidates.push((label.to_owned(), obj.clone()));
                }
            }
        }

        for profile in metadata.get("items").and_then(Value::as_array).into_iter().flatten() {
            let Some(pobj) = profile.as_object() else { continue };
            if pobj.get("type").and_then(Value::as_str) != Some("remote") {
                continue;
            }
            let label = value_as_string(pobj.get("name"));
            let file_name = value_as_string(pobj.get("file"));
            let path = verge.join("profiles").join(&file_name);
            if skip_words.iter().any(|w| label.contains(w.as_str())) {
                let raw = if path.exists() {
                    load_yaml_file(&path).ok().and_then(|d| d.get("proxies").and_then(Value::as_array).map(Vec::len)).unwrap_or(0)
                } else { 0 };
                subscriptions.push(json!({"name": label, "raw": raw, "usable": 0, "skipped": true}));
                continue;
            }
            if !path.exists() {
                subscriptions.push(json!({"name": label, "raw": 0, "usable": 0, "skipped": false, "missing": true}));
                continue;
            }
            let data = load_yaml_file(&path)?;
            let raw_proxies = data.get("proxies").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let before = candidates.len();
            for proxy in raw_proxies {
                push_source(&mut candidates, &label, proxy);
            }
            subscriptions.push(json!({
                "name": label,
                "raw": raw_proxies.len(),
                "usable": candidates.len() - before,
                "skipped": false,
            }));
        }

        if let Some(ref ap) = active_path {
            if ap.exists() {
                let active_data = load_yaml_file(ap)?;
                let raw_proxies = active_data.get("proxies").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
                let before = candidates.len();
                for proxy in raw_proxies {
                    let pname = proxy.as_object().and_then(|m| m.get("name")).and_then(Value::as_str).unwrap_or("");
                    if !skip_words.iter().any(|w| pname.contains(w.as_str())) {
                        push_source(&mut candidates, "安全节点配置", proxy);
                    }
                }
                subscriptions.push(json!({
                    "name": "安全节点配置",
                    "raw": raw_proxies.len(),
                    "usable": candidates.len() - before,
                    "skipped": false,
                }));

                if let Some(providers) = active_data.get("proxy-providers").and_then(Value::as_object) {
                    for (provider_name, provider) in providers {
                        let raw_path = PathBuf::from(value_as_string(provider.get("path")));
                        let Some(cached) = resolve_provider_path(&verge, ap, &raw_path) else {
                            continue;
                        };
                        let Ok(pdata) = load_yaml_file(&cached) else { continue };
                        let p_proxies = pdata.get("proxies").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
                        let before = candidates.len();
                        let label = format!("provider:{provider_name}");
                        for proxy in p_proxies {
                            push_source(&mut candidates, &label, proxy);
                        }
                        subscriptions.push(json!({
                            "name": label,
                            "raw": p_proxies.len(),
                            "usable": candidates.len() - before,
                            "skipped": false,
                        }));
                    }
                }
            }
        }

        struct TempEntry {
            node: CollectedNode,
            display_from_provider: bool,
        }
        let mut order: Vec<String> = Vec::new();
        let mut by_fp: HashMap<String, TempEntry> = HashMap::new();
        for (source, proxy) in &candidates {
            let fp = fingerprint(proxy);
            let node_name = value_as_string(proxy.get("name"));
            if !by_fp.contains_key(&fp) {
                let probe_name = format!("probe-{:04}", order.len() + 1);
                order.push(fp.clone());
                by_fp.insert(fp.clone(), TempEntry {
                    node: CollectedNode {
                        fingerprint: fp.clone(),
                        probe_name,
                        display_name: node_name.clone(),
                        expected_country: country_hint(&node_name),
                        sources: Vec::new(),
                        node_names: Vec::new(),
                        proxy: proxy.clone(),
                    },
                    display_from_provider: source.starts_with("provider:"),
                });
            }
            let entry = by_fp.get_mut(&fp).unwrap();
            entry.node.sources.push(source.clone());
            if !node_name.is_empty() && !entry.node.node_names.contains(&node_name) {
                entry.node.node_names.push(node_name.clone());
            }
            if !source.starts_with("provider:") && entry.display_from_provider {
                entry.node.display_name = node_name;
                entry.display_from_provider = false;
            }
        }
        let unique_nodes: Vec<CollectedNode> = order.into_iter().filter_map(|fp| by_fp.remove(&fp).map(|e| e.node)).collect();
        let dedup = candidates.len().saturating_sub(unique_nodes.len());
        let current_profile = active_path.and_then(|p| p.file_name().map(|s| s.to_string_lossy().into_owned()));

        Ok(Inventory {
            current_profile,
            subscriptions,
            candidate_records: candidates.len(),
            unique_nodes,
            dedup,
            collected_at: now_iso(),
        })
    }

    fn get_inventory(&self, force: bool) -> Result<Inventory, String> {
        if !force {
            let guard = self.inv_cache.lock().unwrap();
            if let Some((ts, ref inv)) = *guard {
                if ts.elapsed() < Duration::from_secs(INV_TTL_SECS) {
                    return Ok(inv.clone());
                }
            }
        }
        let inv = self.collect_nodes()?;
        *self.inv_cache.lock().unwrap() = Some((Instant::now(), inv.clone()));
        Ok(inv)
    }

    fn default_core_candidates(&self) -> Vec<PathBuf> {
        let mut cands = Vec::new();
        if !self.local_appdata.as_os_str().is_empty() {
            cands.push(self.local_appdata.join("Programs").join("Clash Verge").join("verge-mihomo.exe"));
        }
        let pf = std::env::var_os("ProgramFiles").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        let pf86 = std::env::var_os("ProgramFiles(x86)").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
        cands.push(pf.join("Clash Verge").join("verge-mihomo.exe"));
        cands.push(pf86.join("Clash Verge").join("verge-mihomo.exe"));
        cands.push(PathBuf::from(r"C:\ProgramData\clash-verge-service\cores\verge-mihomo.exe"));
        cands
    }

    fn detect_verge_paths(&self) -> Option<PathBuf> {
        for exe in process_exes_named(&["verge-mihomo.exe"]) {
            let p = PathBuf::from(exe);
            if probe_file(&p) {
                return Some(p);
            }
        }
        for exe in process_exes_named(&["clash-verge.exe"]) {
            if let Some(parent) = Path::new(&exe).parent() {
                let sibling = parent.join("verge-mihomo.exe");
                if probe_file(&sibling) {
                    return Some(sibling);
                }
            }
        }
        for c in self.default_core_candidates() {
            if probe_file(&c) {
                return Some(c);
            }
        }
        None
    }

    fn find_core(&self) -> Option<PathBuf> {
        if let Ok(env_core) = std::env::var("XY_CLASHNODES_CORE_EXE") {
            let trimmed = env_core.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed);
                if probe_file(&p) {
                    return Some(p);
                }
            }
        }
        let cfg = self.load_config();
        let custom = cfg_str(&cfg, "core_path");
        let mut cands = Vec::new();
        if !custom.is_empty() {
            cands.push(PathBuf::from(custom));
        }
        if let Some(detected) = self.detect_verge_paths() {
            cands.push(detected);
        }
        cands.extend(self.default_core_candidates());
        cands.into_iter().find(|c| probe_file(c))
    }

    fn detect_physical_interface(&self, force: bool) -> (Option<String>, Option<String>) {
        if std::env::var("XY_CLASHNODES_SKIP_IFACE").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
            return (None, None);
        }
        {
            let guard = self.iface_cache.lock().unwrap();
            if !force {
                if let Some((ts, ref name, ref ip)) = *guard {
                    if ts.elapsed() < Duration::from_secs(120) && name.is_some() {
                        return (name.clone(), ip.clone());
                    }
                }
            }
        }
        let script = r#"
$ErrorActionPreference='SilentlyContinue'
Get-NetIPAddress -AddressFamily IPv4 | Where-Object {
  $_.IPAddress -notmatch '^(127\.|169\.254\.|198\.18\.|198\.19\.)' -and
  $_.InterfaceAlias -notmatch '(?i)(mihomo|clash|tailscale|loopback|pseudo|tap|wsl)'
} | ForEach-Object {
  "$($_.InterfaceAlias)|$($_.IPAddress)"
}
"#;
        let Ok(out) = Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        else {
            return (None, None);
        };
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            let Some((name, ip)) = line.trim().split_once('|') else { continue };
            let name = name.trim();
            let ip = ip.trim();
            if name.is_empty() || ip.is_empty() {
                continue;
            }
            for target in [("223.5.5.5", 443u16), ("119.29.29.29", 443u16)] {
                if tcp_bind_connect(ip, target.0, target.1, Duration::from_millis(1500)) {
                    let res = (Some(name.to_owned()), Some(ip.to_owned()));
                    *self.iface_cache.lock().unwrap() = Some((Instant::now(), res.0.clone(), res.1.clone()));
                    return res;
                }
            }
        }
        (None, None)
    }

    fn get_clash_mixed_port(&self) -> Option<u16> {
        let cfg = self.load_config();
        let verge_yaml = PathBuf::from(cfg_str(&cfg, "verge_dir")).join("clash-verge.yaml");
        let text = fs::read_to_string(verge_yaml).ok()?;
        let re = Regex::new(r"mixed-port:\s*(\d+)").ok()?;
        re.captures(&text)?.get(1)?.as_str().parse::<u16>().ok()
    }

    fn resolve_domain_doh(&self, domain: &str, clash_mixed_port: Option<u16>) -> Option<String> {
        if domain.parse::<std::net::IpAddr>().is_ok() {
            return Some(domain.to_owned());
        }
        {
            let guard = self.dns_cache.lock().unwrap();
            if let Some(ip) = guard.get(domain) {
                return Some(ip.clone());
            }
        }
        if std::env::var("XY_CLASHNODES_SKIP_DOH").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
            return None;
        }
        let encoded = https::quote(domain);
        let mut resolved = doh_query(&format!("https://223.5.5.5/resolve?name={encoded}&type=A"), &[("User-Agent", "curl/8")], None);
        if resolved.is_none() {
            resolved = doh_query(&format!("https://1.1.1.1/dns-query?name={encoded}&type=A"), &[("Accept", "application/dns-json"), ("User-Agent", "curl/8")], None);
        }
        if resolved.is_none() {
            if let Some(port) = clash_mixed_port {
                let p = format!("http=127.0.0.1:{port};https=127.0.0.1:{port}");
                resolved = doh_query(&format!("https://1.1.1.1/dns-query?name={encoded}&type=A"), &[("Accept", "application/dns-json"), ("User-Agent", "curl/8")], Some(&p));
            }
        }
        if let Some(ref ip) = resolved {
            self.dns_cache.lock().unwrap().insert(domain.to_owned(), ip.clone());
        }
        resolved
    }

    fn resolve_node_servers(&self, nodes: &[CollectedNode], clash_mixed_port: Option<u16>) -> HashMap<String, String> {
        if std::env::var("XY_CLASHNODES_SKIP_DOH").is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true")) {
            return HashMap::new();
        }
        let mut domains: Vec<String> = Vec::new();
        let mut seen = HashSet::new();
        for n in nodes {
            let srv = n.proxy.get("server").and_then(Value::as_str).unwrap_or("").trim();
            if !srv.is_empty() && srv.parse::<std::net::IpAddr>().is_err() && seen.insert(srv.to_owned()) {
                domains.push(srv.to_owned());
            }
        }
        if domains.is_empty() {
            return HashMap::new();
        }
        let workers = domains.len().min(16).max(1);
        let chunk_size = domains.len().div_ceil(workers);
        let mut out = HashMap::new();
        std::thread::scope(|s| {
            let mut handles = Vec::new();
            for chunk in domains.chunks(chunk_size) {
                let list: Vec<String> = chunk.to_vec();
                handles.push(s.spawn(move || {
                    let mut pairs = Vec::new();
                    for d in list {
                        if let Some(ip) = self.resolve_domain_doh(&d, clash_mixed_port) {
                            pairs.push((d, ip));
                        }
                    }
                    pairs
                }));
            }
            for h in handles {
                if let Ok(pairs) = h.join() {
                    for (k, v) in pairs {
                        out.insert(k, v);
                    }
                }
            }
        });
        out
    }

    fn runtime_write_config(
        &self,
        nodes: &[CollectedNode],
        tag: &str,
        server_ips: &HashMap<String, String>,
        iface_name: Option<&str>,
        taken: &HashSet<u16>,
    ) -> Result<RuntimeInfo, String> {
        fs::create_dir_all(&self.probe_dir).map_err(|e| e.to_string())?;
        let mixed_port = free_port(taken)?;
        let mut taken2 = taken.clone();
        taken2.insert(mixed_port);
        let controller_port = free_port(&taken2)?;
        let secret = random_urlsafe_token(24);

        let mut used = HashSet::new();
        let mut proxies = Vec::with_capacity(nodes.len());
        let mut probe_names = Vec::with_capacity(nodes.len());
        for node in nodes {
            let mut proxy = node.proxy.clone();
            proxy.insert("name".into(), Value::String(node.probe_name.clone()));
            if !used.insert(node.probe_name.clone()) {
                return Err("节点内部重名".into());
            }
            let orig_server = proxy.get("server").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            if let Some(resolved_ip) = server_ips.get(&orig_server) {
                proxy.insert("server".into(), Value::String(resolved_ip.clone()));
                let ptype = proxy.get("type").and_then(Value::as_str).unwrap_or("");
                if matches!(ptype, "anytls" | "trojan" | "hysteria2" | "tuic") {
                    if !py::truthy(proxy.get("sni").unwrap_or(&Value::Null)) {
                        proxy.insert("sni".into(), Value::String(orig_server.clone()));
                    }
                } else if matches!(ptype, "vless" | "vmess") {
                    let has_tls = py::truthy(proxy.get("tls").unwrap_or(&Value::Null));
                    let has_srv = py::truthy(proxy.get("servername").unwrap_or(&Value::Null));
                    let has_sni = py::truthy(proxy.get("sni").unwrap_or(&Value::Null));
                    if has_tls && !has_srv && !has_sni {
                        proxy.insert("servername".into(), Value::String(orig_server.clone()));
                    }
                } else if ptype == "ss" {
                    if let Some(Value::Object(opts)) = proxy.get_mut("plugin-opts") {
                        if !py::truthy(opts.get("host").unwrap_or(&Value::Null)) {
                            opts.insert("host".into(), Value::String(orig_server.clone()));
                        }
                    }
                }
            }
            probe_names.push(Value::String(node.probe_name.clone()));
            proxies.push(Value::Object(proxy));
        }

        let mut cfg = Map::new();
        cfg.insert("mixed-port".into(), (mixed_port as i64).into());
        cfg.insert("allow-lan".into(), false.into());
        cfg.insert("bind-address".into(), "127.0.0.1".into());
        cfg.insert("mode".into(), "rule".into());
        cfg.insert("log-level".into(), "warning".into());
        cfg.insert("ipv6".into(), false.into());
        cfg.insert("external-controller".into(), Value::String(format!("127.0.0.1:{controller_port}")));
        cfg.insert("secret".into(), Value::String(secret.clone()));
        cfg.insert("dns".into(), json!({"enable": false, "ipv6": false}));
        cfg.insert("proxies".into(), Value::Array(proxies));
        cfg.insert("proxy-groups".into(), json!([{"name": GROUP, "type": "select", "proxies": probe_names}]));
        cfg.insert("rules".into(), json!([format!("MATCH,{GROUP}")]));
        if let Some(ifc) = iface_name.filter(|s| !s.is_empty()) {
            cfg.insert("interface-name".into(), Value::String(ifc.to_owned()));
        }

        let suffix = if tag.is_empty() { String::new() } else { format!("-{}-{tag}", std::process::id()) };
        let cfg_path = self.probe_dir.join(format!("probe{suffix}.yaml"));
        let log_path = self.probe_dir.join(format!("mihomo{suffix}.log"));
        fs::write(&cfg_path, yaml_lite::dump_yaml(&Value::Object(cfg)).as_bytes()).map_err(|e| e.to_string())?;

        Ok(RuntimeInfo {
            mixed_port,
            controller_port,
            secret,
            config_path: cfg_path,
            log_path,
            child: None,
            pid: None,
            job: None,
        })
    }

    fn runtime_write_marker(&self) {
        let mut pids = self.active_pids.lock().unwrap();
        pids.retain(|&p| p != 0 && pid_alive(p));
        if pids.is_empty() {
            return;
        }
        let payload = json!({"pids": *pids, "owner_pid": std::process::id()});
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = py::replace_file(&self.probe_dir.join("runtime.json"), &bytes);
        }
    }

    fn runtime_start(
        &self,
        nodes: &[CollectedNode],
        tag: &str,
        server_ips: &HashMap<String, String>,
        iface_name: Option<&str>,
        taken: &HashSet<u16>,
        core: &Path,
    ) -> Result<RuntimeInfo, String> {
        let mut info = self.runtime_write_config(nodes, tag, server_ips, iface_name, taken)?;
        let test = Command::new(core)
            .arg("-t")
            .arg("-d")
            .arg(&self.probe_dir)
            .arg("-f")
            .arg(&info.config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("启动隔离内核校验失败: {e}"))?;
        if !test.status.success() {
            return Err("隔离内核拒绝该配置（解析失败），请检查订阅缓存后重试".into());
        }
        let log_file = fs::File::create(&info.log_path).map_err(|e| e.to_string())?;
        let err_file = log_file.try_clone().map_err(|e| e.to_string())?;
        let mut child = Command::new(core)
            .arg("-d")
            .arg(&self.probe_dir)
            .arg("-f")
            .arg(&info.config_path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log_file))
            .stderr(Stdio::from(err_file))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动隔离内核失败: {e}"))?;
        let pid = child.id();
        info.job = assign_kill_on_close_job(pid);
        info.pid = Some(pid);
        {
            self.active_pids.lock().unwrap().push(pid);
        }
        self.runtime_write_marker();

        let deadline = Instant::now() + Duration::from_secs(25);
        while Instant::now() < deadline {
            if let Ok(Some(_)) = child.try_wait() {
                drop(info.job.take());
                return Err("隔离内核启动即退出，请检查内核版本或重试".into());
            }
            if controller_call(&info, "/version", "GET", None).is_ok() {
                info.child = Some(child);
                return Ok(info);
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let _ = child.kill();
        let _ = child.wait();
        drop(info.job.take());
        kill_pid(pid);
        Err("隔离内核控制器未就绪（25 秒超时）".into())
    }

    fn runtime_start_multi(&self, pending: &[CollectedNode], concurrency: usize) -> Result<Vec<(RuntimeInfo, Vec<CollectedNode>)>, String> {
        let core = self.find_core().ok_or_else(|| "找不到 Mihomo 内核（verge-mihomo.exe），请在设置里确认路径".to_owned())?;
        let cfg = self.load_config();
        let custom_iface = cfg_str(&cfg, "interface_name");
        let iface_name = if custom_iface.is_empty() {
            self.detect_physical_interface(false).0
        } else {
            Some(custom_iface)
        };
        let server_ips = self.resolve_node_servers(pending, self.get_clash_mixed_port());
        let mut shards: Vec<Vec<CollectedNode>> = vec![Vec::new(); concurrency];
        for (i, n) in pending.iter().enumerate() {
            shards[i % concurrency].push(n.clone());
        }
        shards.retain(|s| !s.is_empty());

        let mut taken = HashSet::new();
        let mut started: Vec<(RuntimeInfo, Vec<CollectedNode>)> = Vec::new();
        for (idx, shard) in shards.into_iter().enumerate() {
            let tag = (idx + 1).to_string();
            match self.runtime_start(&shard, &tag, &server_ips, iface_name.as_deref(), &taken, &core) {
                Ok(info) => {
                    taken.insert(info.mixed_port);
                    taken.insert(info.controller_port);
                    started.push((info, shard));
                }
                Err(e) => {
                    for (mut item, _) in started {
                        self.runtime_stop(&mut item, false);
                    }
                    self.runtime_cleanup_files();
                    return Err(e);
                }
            }
        }
        Ok(started)
    }

    fn runtime_cleanup_files(&self) {
        let _ = fs::remove_dir_all(&self.probe_dir);
    }

    fn runtime_stop(&self, info: &mut RuntimeInfo, cleanup: bool) {
        if let Some(ref mut child) = info.child {
            let _ = child.kill();
            let _ = child.wait();
        }
        if let Some(pid) = info.pid {
            kill_pid(pid);
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && pid_alive(pid) {
                std::thread::sleep(Duration::from_millis(200));
            }
        }
        drop(info.job.take());
        let mut live = Vec::new();
        for port in [info.mixed_port, info.controller_port] {
            if std::net::TcpStream::connect_timeout(&std::net::SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(200)).is_ok() {
                live.push(port);
            }
        }
        if cleanup {
            self.runtime_cleanup_files();
        }
        if !live.is_empty() {
            self.log(&format!("runtime stop 警告: 端口未释放 {live:?}"));
        }
    }

    fn cleanup_orphan(&self) {
        let marker = self.probe_dir.join("runtime.json");
        if !marker.exists() {
            return;
        }
        let Ok(raw) = fs::read(&marker) else { return };
        let Ok(info) = serde_json::from_slice::<Value>(&raw) else { return };
        let owner_pid = info.get("owner_pid").and_then(Value::as_u64).unwrap_or(0) as u32;
        if owner_pid != 0 && owner_pid != std::process::id() && pid_alive(owner_pid) {
            self.log(&format!("残留清扫跳过: 所属扫描进程 PID={owner_pid} 仍存活"));
            return;
        }
        let pids: Vec<u32> = if let Some(arr) = info.get("pids").and_then(Value::as_array) {
            arr.iter().filter_map(Value::as_u64).map(|p| p as u32).collect()
        } else if let Some(p) = info.get("pid").and_then(Value::as_u64) {
            vec![p as u32]
        } else {
            vec![]
        };
        for pid in pids {
            if pid == 0 || !pid_alive(pid) {
                continue;
            }
            let image = pid_image_name(pid).rsplit('\\').next().unwrap_or("").to_ascii_lowercase();
            if image.contains("mihomo") {
                kill_pid(pid);
                std::thread::sleep(Duration::from_millis(300));
            } else {
                let shown = if image.is_empty() { "未知进程" } else { image.as_str() };
                self.log(&format!("残留 PID {pid} 已被复用为 {shown}，不终止，只清目录"));
            }
        }
        self.runtime_cleanup_files();
        self.log("清扫了上次的残留运行时目录");
    }

    fn load_cache(&self) {
        let Ok(raw) = fs::read(self.cache_file()) else { return };
        let Ok(Value::Object(map)) = serde_json::from_slice(&raw) else { return };
        let mut results = self.results.write().unwrap();
        results.clear();
        for (k, v) in map {
            if v.is_object() {
                let fp = v.get("fingerprint").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&k).to_owned();
                results.insert(fp, v);
            }
        }
    }

    fn save_cache(&self) {
        let _g = self.cache_lock.lock().unwrap();
        let mut snapshot = Map::new();
        {
            let guard = self.results.read().unwrap();
            for (k, v) in guard.iter() {
                let mut rec = Map::new();
                for &f in RESULT_FIELDS {
                    rec.insert(f.into(), v.get(f).cloned().unwrap_or(Value::Null));
                }
                snapshot.insert(k.clone(), Value::Object(rec));
            }
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&Value::Object(snapshot)) {
            if let Err(e) = py::replace_file(&self.cache_file(), &bytes) {
                self.log(&format!("结果缓存写盘失败: {e}"));
            }
        }
    }

    fn counts_with_cfg(&self, cfg: &Map<String, Value>) -> Value {
        let mut c_ok = 0usize;
        let mut c_watch = 0usize;
        let mut c_bad = 0usize;
        let mut c_fail = 0usize;
        let mut ippure_ok = 0usize;
        let mut ippure_error = 0usize;
        let mut cf_ok = 0usize;
        let mut cf_error = 0usize;
        let mut delay_ok = 0usize;
        let mut dual_green = 0usize;
        let mut four_green = 0usize;
        let mut mismatch = 0usize;

        let guard = self.results.read().unwrap();
        for row in guard.values() {
            let pub_row = public_row(row, cfg);
            if str_field(row, "ippure_status").starts_with("ok") {
                ippure_ok += 1;
            } else {
                ippure_error += 1;
            }
            let cf_status = str_field(row, "cf_status");
            if cf_status == "ok" {
                cf_ok += 1;
            } else if !cf_status.is_empty() && cf_status != "pending" && !cf_status.starts_with("not_needed") {
                cf_error += 1;
            }
            if row.get("delay_ms").is_some_and(Value::is_i64) {
                delay_ok += 1;
            }
            if pub_row["dual_green"] == true {
                dual_green += 1;
            }
            if pub_row["four_green"] == true {
                four_green += 1;
            }
            if row.get("label_mismatch") == Some(&Value::Bool(true)) {
                mismatch += 1;
            }
            match pub_row["classification"].as_str().unwrap_or("") {
                "合格" => c_ok += 1,
                "观察" => c_watch += 1,
                "不合格" => c_bad += 1,
                _ => c_fail += 1,
            }
        }
        json!({
            "ippure_ok": ippure_ok,
            "ippure_error": ippure_error,
            "cf_ok": cf_ok,
            "cf_error": cf_error,
            "delay_ok": delay_ok,
            "dual_green": dual_green,
            "four_green": four_green,
            "mismatch": mismatch,
            "classification": {"合格": c_ok, "观察": c_watch, "不合格": c_bad, "查询失败": c_fail}
        })
    }

    fn save_history_snapshot(&self, trigger: &str, probed_new: usize) -> Option<String> {
        if probed_new == 0 {
            return None;
        }
        let cfg = self.load_config();
        let mut nodes = Vec::new();
        {
            let guard = self.results.read().unwrap();
            for row in guard.values() {
                if !py::truthy(row.get("checked_at").unwrap_or(&Value::Null)) {
                    continue;
                }
                let pub_row = public_row(row, &cfg);
                let mut rec = Map::new();
                for &f in HISTORY_NODE_FIELDS {
                    rec.insert(f.into(), row.get(f).cloned().unwrap_or(Value::Null));
                }
                rec.insert("classification".into(), pub_row["classification"].clone());
                rec.insert("dual_green".into(), pub_row["dual_green"].clone());
                nodes.push(Value::Object(rec));
            }
        }
        if nodes.is_empty() {
            return None;
        }
        let hdir = self.history_dir();
        if fs::create_dir_all(&hdir).is_err() {
            return None;
        }
        let name = format!("scan-{}.json", Local::now().format("%Y%m%d-%H%M%S"));
        let payload = json!({
            "scanned_at": now_iso(),
            "trigger": trigger,
            "node_count": nodes.len(),
            "counts": self.counts_with_cfg(&cfg),
            "nodes": nodes,
        });
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = py::replace_file(&hdir.join(&name), &bytes);
        }
        if let Ok(entries) = fs::read_dir(&hdir) {
            let mut files: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.starts_with("scan-") && n.ends_with(".json")))
                .collect();
            files.sort();
            if files.len() > HISTORY_KEEP {
                for old in &files[..files.len() - HISTORY_KEEP] {
                    let _ = fs::remove_file(old);
                }
            }
        }
        self.log(&format!("历史快照落盘: {name} nodes={}", nodes.len()));
        Some(name)
    }

    pub fn history_rounds(&self, limit: i64) -> Value {
        let cap = limit.clamp(1, 200) as usize;
        let mut files: Vec<PathBuf> = fs::read_dir(self.history_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.starts_with("scan-") && n.ends_with(".json")))
            .collect();
        files.sort();
        let skip = files.len().saturating_sub(cap);
        let mut rounds = Vec::new();
        for p in files.into_iter().skip(skip) {
            let Ok(raw) = fs::read(&p) else { continue };
            let Ok(data) = serde_json::from_slice::<Value>(&raw) else { continue };
            if !data.is_object() {
                continue;
            }
            let counts = if data.get("counts").is_some_and(Value::is_object) {
                data["counts"].clone()
            } else {
                json!({})
            };
            rounds.push(json!({
                "file": p.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                "scanned_at": data.get("scanned_at").cloned().unwrap_or(Value::Null),
                "trigger": data.get("trigger").cloned().unwrap_or(Value::Null),
                "node_count": data.get("node_count").cloned().unwrap_or(Value::Null),
                "counts": counts,
            }));
        }
        json!({"rounds": rounds, "kept_rounds": rounds.len()})
    }

    pub fn history_node(&self, node_ref: &str, limit: usize) -> Result<Value, String> {
        let nref = node_ref.trim();
        if nref.is_empty() {
            return Err("node 必填（probe 编号 / 显示名 / 节点名 / 指纹）".into());
        }
        let mut fp: Option<String> = None;
        let mut display = nref.to_owned();
        if nref.len() == 64 && nref.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()) {
            fp = Some(nref.to_owned());
        } else {
            {
                let guard = self.results.read().unwrap();
                for row in guard.values() {
                    let hit = str_field(row, "probe_name") == nref
                        || str_field(row, "display_name") == nref
                        || row.get("node_names").and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.as_str() == Some(nref)));
                    if hit {
                        fp = row.get("fingerprint").and_then(Value::as_str).map(str::to_owned);
                        display = row.get("display_name").and_then(Value::as_str).unwrap_or(nref).to_owned();
                        break;
                    }
                }
            }
            if fp.is_none() {
                if let Ok(inv) = self.get_inventory(false) {
                    for node in inv.unique_nodes {
                        if node.probe_name == nref || node.display_name == nref || node.node_names.iter().any(|x| x == nref) {
                            fp = Some(node.fingerprint);
                            display = node.display_name;
                            break;
                        }
                    }
                }
            }
        }

        let cap = limit.clamp(1, 200);
        let mut files: Vec<PathBuf> = fs::read_dir(self.history_dir())
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.file_name().and_then(|s| s.to_str()).is_some_and(|n| n.starts_with("scan-") && n.ends_with(".json")))
            .collect();
        files.sort();
        let skip = files.len().saturating_sub(cap);
        let mut series = Vec::new();
        for p in files.into_iter().skip(skip) {
            let Ok(raw) = fs::read(&p) else { continue };
            let Ok(data) = serde_json::from_slice::<Value>(&raw) else { continue };
            for rec in data.get("nodes").and_then(Value::as_array).into_iter().flatten() {
                let hit = match &fp {
                    Some(f) => rec.get("fingerprint").and_then(Value::as_str) == Some(f.as_str()),
                    None => rec.get("display_name").and_then(Value::as_str) == Some(nref),
                };
                if !hit {
                    continue;
                }
                series.push(json!({
                    "scanned_at": data.get("scanned_at").cloned().unwrap_or(Value::Null),
                    "checked_at": rec.get("checked_at").cloned().unwrap_or(Value::Null),
                    "classification": rec.get("classification").cloned().unwrap_or(Value::Null),
                    "fraud_score": rec.get("fraud_score").cloned().unwrap_or(Value::Null),
                    "country_code": rec.get("country_code").cloned().unwrap_or(Value::Null),
                    "ip_redacted": rec.get("ip_redacted").cloned().unwrap_or(Value::Null),
                    "dual_green": rec.get("dual_green").cloned().unwrap_or(Value::Null),
                }));
                break;
            }
        }
        Ok(json!({"node": {"display_name": display, "fingerprint": fp}, "series": series}))
    }

    pub fn start_scan(self: &Arc<Self>, subscriptions: Option<&Value>) -> Result<bool, String> {
        let scope: Option<Vec<String>> = match subscriptions {
            None | Some(Value::Null) => None,
            Some(Value::Array(arr)) => {
                let mut out = Vec::with_capacity(arr.len());
                for item in arr {
                    let Some(s) = item.as_str() else {
                        return Err("subscriptions 必须是非空字符串数组".into());
                    };
                    let t = s.trim();
                    if t.is_empty() {
                        return Err("subscriptions 必须是非空字符串数组".into());
                    }
                    out.push(t.to_owned());
                }
                if out.is_empty() { None } else { Some(out) }
            }
            Some(_) => return Err("subscriptions 必须是非空字符串数组".into()),
        };

        if self.scan_busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err("正在检测，请先停止".into());
        }
        self.stop_flag.store(false, Ordering::SeqCst);
        *self.stop_notify.0.lock().unwrap() = false;
        {
            let mut st = self.state.lock().unwrap();
            *st = ScanState {
                running: true,
                phase: "collecting".into(),
                done: 0,
                total: 0,
                current_display: None,
                started_at: Some(now_iso()),
                finished_at: None,
                error: None,
                scope,
                completed: false,
                concurrency: None,
            };
        }
        let me = Arc::clone(self);
        std::thread::spawn(move || me.scan_work());
        Ok(true)
    }

    pub fn stop_scan(&self) -> Value {
        let running = self.state.lock().unwrap().running;
        if !running {
            return json!({"ok": true, "note": "当前没有进行中的检测"});
        }
        self.stop_flag.store(true, Ordering::SeqCst);
        {
            let mut f = self.stop_notify.0.lock().unwrap();
            *f = true;
            self.stop_notify.1.notify_all();
        }
        json!({"ok": true, "note": "已请求停止，正在收尾（清理隔离内核与临时文件）"})
    }

    /// Stops any active scan and drops cached node results/inventory/DNS entries from RAM.
    pub fn release_memory(&self) {
        let _ = self.stop_scan();
        if let Ok(mut res) = self.results.write() {
            res.clear();
        }
        *self.inv_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.iface_cache.lock().unwrap_or_else(|e| e.into_inner()) = None;
        let mut dns = self.dns_cache.lock().unwrap_or_else(|e| e.into_inner());
        dns.clear();
        dns.shrink_to_fit();
    }

    pub fn reset_results(&self) -> Result<Value, String> {
        if self.state.lock().unwrap().running {
            return Err("检测进行中，不能清空结果".into());
        }
        self.results.write().unwrap().clear();
        let _ = fs::remove_file(self.cache_file());
        Ok(json!({"ok": true}))
    }

    fn set_phase(&self, phase: &str) {
        self.state.lock().unwrap().phase = phase.to_owned();
    }

    fn set_progress(&self, done: usize, total: usize, current: Option<&str>) {
        let mut st = self.state.lock().unwrap();
        st.done = done;
        st.total = total;
        st.current_display = current.map(str::to_owned);
    }

    fn wait_throttle(&self, secs: f64) {
        if secs <= 0.0 || self.stop_flag.load(Ordering::SeqCst) {
            return;
        }
        let dur = Duration::from_secs_f64(secs);
        let guard = self.stop_notify.0.lock().unwrap();
        if !*guard {
            let _ = self.stop_notify.1.wait_timeout(guard, dur);
        }
    }

    fn scan_work(self: Arc<Self>) {
        let mut infos: Vec<(RuntimeInfo, Vec<CollectedNode>)> = Vec::new();
        let mut probed_new: usize = 0;

        struct GateGuard(Arc<AtomicBool>);
        impl Drop for GateGuard {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _gate = GateGuard(self.scan_busy.clone());

        self.log("扫描启动: 开始收集节点");
        self.cleanup_orphan();

        let outcome: Result<(), String> = (|| {
            let inv = self.get_inventory(true)?;
            let mut nodes = inv.unique_nodes;
            if nodes.is_empty() {
                return Err("没有收集到任何节点，请检查 Clash Verge 缓存订阅".into());
            }
            let scope = self.state.lock().unwrap().scope.clone();
            if let Some(scope_list) = scope {
                let wanted: HashSet<String> = scope_list.into_iter().collect();
                nodes.retain(|n| n.sources.iter().any(|s| wanted.contains(s)));
                if nodes.is_empty() {
                    return Err("所选订阅范围内没有可用节点".into());
                }
            }
            let cfg = self.load_config();
            let concurrency = cfg.get("concurrency").and_then(Value::as_i64).unwrap_or(1).clamp(1, 8) as usize;
            let throttle_sec = cfg.get("throttle_seconds").and_then(Value::as_f64).unwrap_or(1.3);

            let mut pending = Vec::new();
            let mut done0 = 0usize;
            for node in &nodes {
                let fp = &node.fingerprint;
                let existing = { self.results.read().unwrap().get(fp).cloned() };
                if let Some(mut ex) = existing {
                    let same_fp = ex.get("fingerprint").and_then(Value::as_str) == Some(fp.as_str());
                    let has_ok = str_field(&ex, "ippure_status").starts_with("ok")
                        || py::truthy(ex.get("source_used").unwrap_or(&Value::Null));
                    if same_fp && has_ok {
                        if let Some(obj) = ex.as_object_mut() {
                            obj.insert("probe_name".into(), Value::String(node.probe_name.clone()));
                        }
                        self.results.write().unwrap().insert(fp.clone(), ex);
                        done0 += 1;
                        continue;
                    }
                    if let Some(obj) = ex.as_object_mut() {
                        obj.insert("probe_name".into(), Value::String(node.probe_name.clone()));
                    }
                    self.results.write().unwrap().insert(fp.clone(), ex);
                } else {
                    self.results.write().unwrap().insert(fp.clone(), make_row(node));
                }
                pending.push(node.clone());
            }
            self.set_progress(done0, nodes.len(), None);

            if pending.is_empty() {
                self.set_phase("scanning");
                {
                    let mut st = self.state.lock().unwrap();
                    st.completed = true;
                    st.concurrency = Some(concurrency);
                }
                self.log(&format!("扫描完成: 全部命中断点缓存 {done0}/{}（无新探测）", nodes.len()));
            } else {
                let actual = concurrency.min(pending.len());
                self.state.lock().unwrap().concurrency = Some(actual);
                self.set_phase("starting");
                self.log(&format!("扫描启动: 唯一节点 {} 个，待测 {} 个，并发 {actual} 路，正在拉起隔离内核", nodes.len(), pending.len()));
                infos = self.runtime_start_multi(&pending, concurrency)?;
                let ready_desc: Vec<String> = infos
                    .iter()
                    .enumerate()
                    .map(|(i, (inf, sh))| format!("#{}(pid={:?} mixed={} 节点数={})", i + 1, inf.pid, inf.mixed_port, sh.len()))
                    .collect();
                self.log(&format!("隔离内核就绪: {}", ready_desc.join(", ")));
                self.set_phase("scanning");

                let done_counter = Arc::new(Mutex::new((done0, 0usize)));
                let outcomes = std::thread::scope(|s| {
                    let mut handles = Vec::with_capacity(infos.len());
                    for (inst_info, batch) in &infos {
                        let me = &self;
                        let dc = &done_counter;
                        let cfg_ref = &cfg;
                        handles.push(s.spawn(move || -> bool {
                            let mut exhausted = true;
                            for node in batch {
                                if me.stop_flag.load(Ordering::SeqCst) {
                                    exhausted = false;
                                    break;
                                }
                                let fp = &node.fingerprint;
                                let mut row = {
                                    let mut guard = me.results.write().unwrap();
                                    let mut r = guard.get(fp).cloned().unwrap_or_else(|| make_row(node));
                                    if let Some(obj) = r.as_object_mut() {
                                        obj.insert("probe_name".into(), Value::String(node.probe_name.clone()));
                                    }
                                    guard.insert(fp.clone(), r.clone());
                                    r
                                };
                                me.state.lock().unwrap().current_display = Some(node.display_name.clone());
                                probe_one(inst_info, &mut row, cfg_ref);
                                me.results.write().unwrap().insert(fp.clone(), row);
                                me.save_cache();
                                {
                                    let mut c = dc.lock().unwrap();
                                    c.0 += 1;
                                    c.1 += 1;
                                    me.state.lock().unwrap().done = c.0;
                                }
                                me.wait_throttle(throttle_sec);
                            }
                            exhausted
                        }));
                    }
                    handles.into_iter().map(|h| h.join().unwrap_or(false)).collect::<Vec<bool>>()
                });
                let (d_final, p_new) = *done_counter.lock().unwrap();
                probed_new = p_new;
                if !outcomes.is_empty() && outcomes.into_iter().all(|x| x) {
                    self.state.lock().unwrap().completed = true;
                    self.log(&format!("扫描完成: {d_final}/{}（新测 {probed_new}）", nodes.len()));
                } else {
                    self.log(&format!("扫描被用户停止: 已完成 {d_final}/{}", nodes.len()));
                }
            }
            Ok(())
        })();

        if let Err(err) = outcome {
            self.state.lock().unwrap().error = Some(py::head(&err, 200).to_owned());
            self.log(&format!("扫描失败: {err}"));
        }

        self.set_phase("stopping");
        for (mut info, _) in infos {
            self.runtime_stop(&mut info, false);
        }
        self.runtime_cleanup_files();
        let completed = {
            let mut st = self.state.lock().unwrap();
            let c = st.completed;
            st.running = false;
            st.phase = "idle".into();
            st.finished_at = Some(now_iso());
            st.current_display = None;
            c
        };
        let _ = self.save_history_snapshot(if completed { "scan" } else { "scan_stopped" }, probed_new);
        if completed {
            if let Err(e) = self.build_report() {
                self.log(&format!("自动报告生成失败: {e}"));
            }
        }
        let counts = self.counts_with_cfg(&self.load_config());
        self.log(&format!("扫描收尾: counts={counts}"));
    }

    pub fn retest(&self, node_ref: &str) -> Result<Value, String> {
        if self.state.lock().unwrap().running {
            return Err("检测进行中，不能单节点重测".into());
        }
        if self.scan_busy.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
            return Err("另一个检测/重测任务正在进行".into());
        }
        struct GateGuard<'a>(&'a AtomicBool, &'a ClashNodes, Option<RuntimeInfo>);
        impl Drop for GateGuard<'_> {
            fn drop(&mut self) {
                if let Some(ref mut inf) = self.2 {
                    self.1.runtime_stop(inf, true);
                } else {
                    self.1.runtime_cleanup_files();
                }
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let mut guard = GateGuard(&self.scan_busy, self, None);

        let inv = self.get_inventory(false)?;
        let target = inv
            .unique_nodes
            .into_iter()
            .find(|n| {
                n.probe_name == node_ref
                    || n.display_name == node_ref
                    || n.fingerprint == node_ref
                    || n.node_names.iter().any(|x| x == node_ref)
            })
            .ok_or_else(|| format!("找不到节点: {node_ref}"))?;

        self.cleanup_orphan();
        let core = self.find_core().ok_or_else(|| "找不到 Mihomo 内核（verge-mihomo.exe），请在设置里确认路径".to_owned())?;
        let cfg = self.load_config();
        let custom_iface = cfg_str(&cfg, "interface_name");
        let iface_name = if custom_iface.is_empty() {
            self.detect_physical_interface(false).0
        } else {
            Some(custom_iface)
        };
        let server_ips = self.resolve_node_servers(std::slice::from_ref(&target), self.get_clash_mixed_port());
        let info = self.runtime_start(std::slice::from_ref(&target), "", &server_ips, iface_name.as_deref(), &HashSet::new(), &core)?;
        guard.2 = Some(info);

        let fp = &target.fingerprint;
        let mut row = {
            let mut w = self.results.write().unwrap();
            let mut r = w.get(fp).cloned().unwrap_or_else(|| make_row(&target));
            if let Some(obj) = r.as_object_mut() {
                obj.insert("probe_name".into(), Value::String(target.probe_name.clone()));
                for k in ["ippure_status", "ipapi_status", "ping0_status"] {
                    obj.insert(k.into(), "pending".into());
                }
                for k in ["ippure_error", "ipapi_error", "ping0_error", "label_mismatch", "source_used", "delay_ms", "delay_error"] {
                    obj.insert(k.into(), Value::Null);
                }
            }
            w.insert(fp.clone(), r.clone());
            r
        };

        probe_one(guard.2.as_ref().unwrap(), &mut row, &cfg);
        self.results.write().unwrap().insert(fp.clone(), row.clone());
        self.save_cache();
        drop(guard);
        Ok(public_row(&row, &cfg))
    }

    pub fn status(&self) -> Value {
        let cfg = self.load_config();
        let st = self.state.lock().unwrap().clone();
        json!({
            "running": st.running,
            "phase": st.phase,
            "progress": {
                "done": st.done,
                "total": st.total,
                "current_display": st.current_display,
            },
            "started_at": st.started_at,
            "finished_at": st.finished_at,
            "error": st.error,
            "scope": st.scope,
            "completed": st.completed,
            "concurrency": st.concurrency,
            "counts": self.counts_with_cfg(&cfg),
        })
    }

    pub fn results(&self, filter_key: &str, query: &str) -> Value {
        let cfg = self.load_config();
        let q = query.trim().to_lowercase();
        let counts = self.counts_with_cfg(&cfg);
        let rows: Vec<Value> = self.results.read().unwrap().values().cloned().collect();
        let mut items = Vec::new();
        for row in rows {
            let pub_row = public_row(&row, &cfg);
            let cls = pub_row["classification"].as_str().unwrap_or("");
            let dual = pub_row["dual_green"] == true;
            let quad = pub_row["four_green"] == true;
            let mismatch = row.get("label_mismatch") == Some(&Value::Bool(true));
            let matches = match filter_key {
                "ok" => cls == "合格",
                "watch" => cls == "观察",
                "bad" => cls == "不合格",
                "fail" => cls == "查询失败",
                "dual" => dual,
                "quad" => quad,
                "mismatch" => mismatch,
                _ => true,
            };
            if !matches {
                continue;
            }
            if !q.is_empty() {
                let sources = pub_row["sources"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" ");
                let hay = format!(
                    "{} {} {} {}",
                    str_field(&pub_row, "display_name"),
                    sources,
                    str_field(&pub_row, "country"),
                    str_field(&pub_row, "country_code"),
                ).to_lowercase();
                if !hay.contains(&q) {
                    continue;
                }
            }
            items.push(pub_row);
        }
        json!({"items": items, "total": items.len(), "counts": counts})
    }

    pub fn export_csv(&self, filter_key: &str, query: &str) -> (String, Vec<u8>) {
        let data = self.results(filter_key, query);
        let mut out = String::from("\u{feff}");
        let header = [
            "node", "sources", "expected_country", "exit_country", "exit_country_code",
            "exit_ip_redacted", "ippure_score", "residential", "native", "cloudflare_risk",
            "cloudflare_status", "ippure_status", "classification", "delay_ms", "source_used",
        ];
        push_csv_row(&mut out, &header);

        let yn = |v: &Value| -> &'static str {
            match v {
                Value::Bool(true) => "是",
                Value::Bool(false) => "否",
                _ => "未知",
            }
        };
        let opt_num = |v: &Value| -> String {
            match v {
                Value::Null => String::new(),
                Value::Number(n) => n.to_string(),
                _ => value_as_string(Some(v)),
            }
        };
        for item in data["items"].as_array().into_iter().flatten() {
            let sources = item["sources"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(";");
            let cols = [
                str_field(item, "display_name").to_owned(),
                sources,
                str_field(item, "expected_country").to_owned(),
                str_field(item, "country").to_owned(),
                str_field(item, "country_code").to_owned(),
                str_field(item, "ip_redacted").to_owned(),
                opt_num(&item["fraud_score"]),
                yn(&item["is_residential"]).to_owned(),
                yn(&item["is_native"]).to_owned(),
                opt_num(&item["cf_score"]),
                str_field(item, "cf_status").to_owned(),
                str_field(item, "ippure_status").to_owned(),
                str_field(item, "classification").to_owned(),
                opt_num(&item["delay_ms"]),
                str_field(item, "source_used").to_owned(),
            ];
            let refs: Vec<&str> = cols.iter().map(String::as_str).collect();
            push_csv_row(&mut out, &refs);
        }
        let filename = format!("clash-node-audit-{}.csv", Local::now().format("%Y%m%d"));
        (filename, out.into_bytes())
    }

    pub fn env_status(&self) -> Result<Value, String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        let core = self.find_core();
        let mut core_version: Option<String> = None;
        if let Some(ref c) = core {
            if let Ok(out) = Command::new(c).arg("-v").creation_flags(CREATE_NO_WINDOW).output() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some(re) = Regex::new(r"v[\d.]+").ok() {
                    if let Some(m) = re.find(&s) {
                        core_version = Some(m.as_str().to_owned());
                    }
                }
            }
        }
        let mut collections = json!({
            "subscriptions": [],
            "unique_nodes": 0,
            "candidate_records": 0,
            "dedup": 0,
            "collected_at": Value::Null,
            "error": Value::Null,
        });
        let mut current_profile: Option<String> = None;
        if verge.is_dir() {
            match self.get_inventory(false) {
                Ok(inv) => {
                    current_profile = inv.current_profile;
                    collections = json!({
                        "subscriptions": inv.subscriptions,
                        "unique_nodes": inv.unique_nodes.len(),
                        "candidate_records": inv.candidate_records,
                        "dedup": inv.dedup,
                        "collected_at": inv.collected_at,
                        "error": Value::Null,
                    });
                }
                Err(e) => {
                    collections["error"] = Value::String(py::head(&e, 200).to_owned());
                }
            }
        }
        let st = self.state.lock().unwrap().clone();
        let last_run = st.started_at.as_ref().map(|sa| {
            json!({
                "started_at": sa,
                "finished_at": st.finished_at,
                "counts": if st.finished_at.is_some() { self.counts_with_cfg(&cfg) } else { Value::Null },
            })
        });
        let cache_updated_at = fs::metadata(self.cache_file())
            .ok()
            .and_then(|m| m.modified().ok())
            .map(|t| {
                let dt: DateTime<Local> = t.into();
                dt.format("%Y-%m-%dT%H:%M:%S%:z").to_string()
            });

        Ok(json!({
            "config": Value::Object(cfg.clone()),
            "env": {
                "verge_dir_exists": verge.is_dir(),
                "core_found": core.is_some(),
                "core_path_effective": core.as_ref().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|| cfg_str(&cfg, "core_path")),
                "core_version": core_version,
                "current_profile": current_profile,
                "collections": collections,
                "last_run": last_run,
                "cache_updated_at": cache_updated_at,
            }
        }))
    }

    pub fn health_check(&self, include_online: bool) -> Result<Value, String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        if !verge.is_dir() {
            return Ok(json!({
                "items": [],
                "error": format!("Clash Verge 数据目录不存在: {}", verge.display()),
                "checked_at": now_iso(),
            }));
        }
        let metadata = match load_yaml_file(&verge.join("profiles.yaml")) {
            Ok(m) => m,
            Err(_) => {
                return Ok(json!({
                    "items": [],
                    "error": "profiles.yaml 解析失败: YamlError",
                    "checked_at": now_iso(),
                }));
            }
        };
        let mut items = Vec::new();
        for profile in metadata.get("items").and_then(Value::as_array).into_iter().flatten() {
            let Some(pobj) = profile.as_object() else { continue };
            let kind = pobj.get("type").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "remote" | "local") {
                continue;
            }
            let file_name = value_as_string(pobj.get("file"));
            let name = pobj
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .or_else(|| if !file_name.is_empty() { Some(file_name.as_str()) } else { None })
                .unwrap_or("(未命名)")
                .to_owned();
            let path = verge.join("profiles").join(&file_name);
            let mut entry = Map::new();
            entry.insert("name".into(), Value::String(name));
            entry.insert("kind".into(), Value::String(kind.to_owned()));
            entry.insert("file_exists".into(), path.exists().into());
            if path.exists() {
                match load_yaml_file(&path) {
                    Ok(data) => {
                        let proxies: Vec<&Map<String, Value>> = data
                            .get("proxies")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_object)
                            .collect();
                        let fps: Vec<String> = proxies.iter().map(|p| fingerprint(p)).collect();
                        let uniq: HashSet<&String> = fps.iter().collect();
                        entry.insert("yaml_ok".into(), true.into());
                        entry.insert("proxy_count".into(), (proxies.len() as i64).into());
                        entry.insert("unique_count".into(), (uniq.len() as i64).into());
                        entry.insert("duplicate_count".into(), ((fps.len() - uniq.len()) as i64).into());
                        entry.insert("group_count".into(), (data.get("proxy-groups").and_then(Value::as_array).map_or(0, Vec::len) as i64).into());
                        entry.insert("rule_count".into(), (data.get("rules").and_then(Value::as_array).map_or(0, Vec::len) as i64).into());
                        entry.insert("provider_count".into(), (data.get("proxy-providers").and_then(Value::as_object).map_or(0, Map::len) as i64).into());
                    }
                    Err(_) => {
                        entry.insert("yaml_ok".into(), false.into());
                        entry.insert("parse_error".into(), "YamlError".into());
                    }
                }
            }
            let url = value_as_string(pobj.get("url"));
            if !url.is_empty() {
                if let Some(host) = extract_url_host(&url) {
                    entry.insert("host".into(), Value::String(host));
                }
            }
            if include_online && !url.is_empty() {
                if let Some(info) = subscription_userinfo(&url) {
                    let used = info.get("upload").copied().unwrap_or(0) + info.get("download").copied().unwrap_or(0);
                    let total = info.get("total").copied().unwrap_or(0);
                    let expire = info.get("expire").copied();
                    entry.insert("traffic_used_gb".into(), if used > 0 { json!(py::round(used as f64 / (1u64 << 30) as f64, 2)) } else { Value::Null });
                    entry.insert("traffic_total_gb".into(), if total > 0 { json!(py::round(total as f64 / (1u64 << 30) as f64, 2)) } else { Value::Null });
                    let expire_at = expire.and_then(|ts| DateTime::from_timestamp(ts, 0)).map(|dt| dt.with_timezone(&Local).format("%Y-%m-%dT%H:%M:%S%:z").to_string());
                    entry.insert("expire_at".into(), expire_at.map(Value::String).unwrap_or(Value::Null));
                }
            }
            items.push(Value::Object(entry));
        }
        Ok(json!({"items": items, "include_online": include_online, "checked_at": now_iso()}))
    }

    fn wb_active_node_names(&self, verge: &Path, current: &str) -> HashSet<String> {
        let mut names = HashSet::new();
        let active = verge.join("profiles").join(format!("{current}.yaml"));
        if !active.exists() {
            return names;
        }
        let Ok(data) = load_yaml_file(&active) else { return names; };
        for proxy in data.get("proxies").and_then(Value::as_array).into_iter().flatten() {
            if let Some(n) = proxy.as_object().and_then(|m| m.get("name")).and_then(Value::as_str) {
                if !n.is_empty() {
                    names.insert(n.to_owned());
                }
            }
        }
        for provider in data.get("proxy-providers").and_then(Value::as_object).into_iter().flatten().map(|(_, v)| v) {
            let raw = PathBuf::from(value_as_string(provider.get("path")));
            let Some(cached) = resolve_provider_path(verge, &active, &raw) else { continue; };
            let Ok(pdata) = load_yaml_file(&cached) else { continue; };
            for proxy in pdata.get("proxies").and_then(Value::as_array).into_iter().flatten() {
                if let Some(n) = proxy.as_object().and_then(|m| m.get("name")).and_then(Value::as_str) {
                    if !n.is_empty() {
                        names.insert(n.to_owned());
                    }
                }
            }
        }
        names
    }

    fn wb_build_groups(&self, verge: &Path, current: &str) -> (Vec<(String, Vec<String>)>, usize) {
        let cfg = self.load_config();
        let names = self.wb_active_node_names(verge, current);
        let mut groups: Vec<(String, Vec<String>)> = WB_GROUP_NAMES.iter().map(|&g| (g.to_owned(), Vec::new())).collect();
        let rows: Vec<Value> = self.results.read().unwrap().values().cloned().collect();
        let mut checked = 0usize;
        for row in rows {
            if !py::truthy(row.get("checked_at").unwrap_or(&Value::Null)) {
                continue;
            }
            checked += 1;
            let mut candidates: Vec<String> = Vec::new();
            if let Some(dn) = row.get("display_name").and_then(Value::as_str) {
                if !dn.is_empty() {
                    candidates.push(dn.to_owned());
                }
            }
            for nn in row.get("node_names").and_then(Value::as_array).into_iter().flatten() {
                if let Some(s) = nn.as_str() {
                    if !s.is_empty() {
                        candidates.push(s.to_owned());
                    }
                }
            }
            let Some(found) = candidates.into_iter().find(|c| names.contains(c)) else { continue; };
            let cls = classify(&row, &cfg);
            let target_idx = match cls {
                "合格" => Some(0),
                "观察" => Some(1),
                "不合格" => Some(2),
                _ => None,
            };
            if let Some(idx) = target_idx {
                if !groups[idx].1.contains(&found) {
                    groups[idx].1.push(found);
                }
            }
        }
        (groups, checked)
    }

    fn wb_merge_path(&self, cfg: &Map<String, Value>) -> PathBuf {
        PathBuf::from(cfg_str(cfg, "verge_dir")).join("profiles").join(WB_MERGE_NAME)
    }

    pub fn writeback_preview(&self) -> Result<Value, String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        if !verge.is_dir() {
            return Err(format!("Clash Verge 数据目录不存在: {}", verge.display()));
        }
        let metadata = load_yaml_file(&verge.join("profiles.yaml"))?;
        let current = metadata.get("current").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| "profiles.yaml 缺少 current（激活配置）".to_owned())?;
        let (groups, checked) = self.wb_build_groups(&verge, current);
        let merge_path = self.wb_merge_path(&cfg);
        let original_text = fs::read_to_string(&merge_path).unwrap_or_default();
        let existing = if original_text.trim().is_empty() {
            json!({})
        } else {
            yaml_lite::parse_yaml(&original_text).map_err(|_| "Merge.yaml 不是有效 YAML（YamlError），拒绝写回，请先在 Verge 里修复".to_owned())?
        };
        let (ours, others) = wb_split_managed(&existing);
        if !others.is_empty() {
            return Err("Merge.yaml 已存在别人配置的 append-proxy-groups，工具箱不做文本补丁，请先人工合并后再用".into());
        }
        let mut gmap = Map::new();
        let mut included = 0usize;
        for (name, members) in &groups {
            included += members.len();
            let preview: Vec<Value> = members.iter().take(12).map(|s| Value::String(s.clone())).collect();
            gmap.insert(name.clone(), json!({
                "count": members.len(),
                "members": preview,
                "truncated": members.len().saturating_sub(12),
            }));
        }
        Ok(json!({
            "merge_path": merge_path.to_string_lossy().into_owned(),
            "active_profile": format!("{current}.yaml"),
            "checked_nodes": checked,
            "included_nodes": included,
            "groups": gmap,
            "existing_managed_groups": ours.len(),
            "preview_yaml": wb_groups_block(&groups),
            "notes": [
                "组员只引用当前激活配置里真实存在的节点名；切换激活配置或订阅更新后节点可能缺失，需重新生成写回。",
                "生效：写回成功后到 Clash Verge 对当前订阅点「重新激活」（或重启 Verge）。",
                "三个组都是 select 组，默认不参与分流规则，只在 Verge 面板手动切换时用。",
                "写回流程：先备份 Merge.yaml（同目录时间戳副本）→ 组合配置过 mihomo -t → 通过才落盘。",
            ]
        }))
    }

    pub fn writeback_apply(&self) -> Result<Value, String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        if !verge.is_dir() {
            return Err(format!("Clash Verge 数据目录不存在: {}", verge.display()));
        }
        let metadata = load_yaml_file(&verge.join("profiles.yaml"))?;
        let current = metadata.get("current").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| "profiles.yaml 缺少 current（激活配置）".to_owned())?;
        let (groups, _checked) = self.wb_build_groups(&verge, current);
        if !groups.iter().any(|(_, m)| !m.is_empty()) {
            return Err("没有可写回的分组（还没有检测结果，或激活配置里没有命中节点名）".into());
        }
        let merge_path = self.wb_merge_path(&cfg);
        let original_text = fs::read_to_string(&merge_path).unwrap_or_default();
        let existing = if original_text.trim().is_empty() {
            json!({})
        } else {
            yaml_lite::parse_yaml(&original_text).map_err(|_| "Merge.yaml 不是有效 YAML（YamlError），拒绝写回".to_owned())?
        };
        let (_ours, others) = wb_split_managed(&existing);
        if !others.is_empty() {
            return Err("Merge.yaml 已存在别人配置的 append-proxy-groups，拒绝写回".into());
        }
        let final_text = wb_compose_text(&original_text, &groups);
        let merge_content = yaml_lite::parse_yaml(&final_text).map_err(|_| "补丁后 Merge 内容解析失败（YamlError），未写入".to_owned())?;
        let core = self.find_core().ok_or_else(|| "找不到 Mihomo 内核，无法做写前校验".to_owned())?;
        let combined = wb_combined_config(&verge, current, &merge_content)?;
        fs::create_dir_all(&self.probe_dir).map_err(|e| e.to_string())?;
        let test_path = self.probe_dir.join("wb-test.yaml");
        fs::write(&test_path, yaml_lite::dump_yaml(&combined).as_bytes()).map_err(|e| e.to_string())?;
        let test_res = Command::new(&core)
            .arg("-t")
            .arg("-d")
            .arg(&verge)
            .arg("-f")
            .arg(&test_path)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        let _ = fs::remove_file(&test_path);
        let test = test_res.map_err(|e| format!("写前校验启动失败: {e}"))?;
        if !test.status.success() {
            return Err("写前校验未通过（内核拒绝组合配置），未写入任何文件；常见原因是激活配置里有节点参数不合法，可先跑一轮配置体检".into());
        }
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let backup_name = format!("Merge.yaml.bak-cn-audit-{stamp}");
        let backup_path = merge_path.with_file_name(&backup_name);
        if !original_text.is_empty() {
            fs::copy(&merge_path, &backup_path).map_err(|e| format!("备份失败: {e}"))?;
        }
        py::replace_file(&merge_path, final_text.as_bytes()).map_err(|e| e.to_string())?;
        let summary_desc: Vec<String> = groups.iter().map(|(k, v)| format!("{k}:{}", v.len())).collect();
        self.log(&format!("分级写回落盘: groups={{{}}} backup={backup_name}", summary_desc.join(", ")));
        let gmap: Map<String, Value> = groups.into_iter().map(|(k, v)| (k, (v.len() as i64).into())).collect();
        Ok(json!({
            "ok": true,
            "backup": if original_text.is_empty() { Value::Null } else { Value::String(backup_path.to_string_lossy().into_owned()) },
            "groups": gmap,
            "hint": "已写入 Merge.yaml。到 Clash Verge 对当前订阅点「重新激活」后生效。",
        }))
    }

    pub fn writeback_remove(&self) -> Result<Value, String> {
        let cfg = self.load_config();
        let merge_path = self.wb_merge_path(&cfg);
        let original_text = fs::read_to_string(&merge_path).unwrap_or_default();
        if !original_text.contains(WB_BEGIN) {
            return Ok(json!({"ok": true, "note": "Merge.yaml 里没有工具箱的写回段"}));
        }
        let stamp = Local::now().format("%Y%m%d-%H%M%S");
        let backup_name = format!("Merge.yaml.bak-cn-audit-{stamp}");
        let backup_path = merge_path.with_file_name(&backup_name);
        fs::copy(&merge_path, &backup_path).map_err(|e| format!("备份失败: {e}"))?;
        let pat = format!(r"(?s)\n?{}\n?.*?{}\n?", regex::escape(WB_BEGIN), regex::escape(WB_END));
        let re = Regex::new(&pat).map_err(|e| e.to_string())?;
        let new_text = re.replace(&original_text, "\n").into_owned();
        py::replace_file(&merge_path, new_text.as_bytes()).map_err(|e| e.to_string())?;
        self.log(&format!("分级写回移除: backup={backup_name}"));
        Ok(json!({
            "ok": true,
            "backup": backup_path.to_string_lossy().into_owned(),
            "hint": "已从 Merge.yaml 摘除管理段。到 Clash Verge 点「重新激活」后生效。",
        }))
    }

    fn active_profile(&self) -> Result<(PathBuf, Value), String> {
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        if !verge.is_dir() {
            return Err(format!("Clash Verge 数据目录不存在: {}", verge.display()));
        }
        let metadata = load_yaml_file(&verge.join("profiles.yaml"))?;
        let current = metadata.get("current").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(|| "profiles.yaml 缺少 current（激活配置）".to_owned())?;
        let path = verge.join("profiles").join(format!("{current}.yaml"));
        if !path.exists() {
            return Err(format!("激活配置不存在: {}.yaml", current));
        }
        Ok((path.clone(), load_yaml_file(&path)?))
    }

    fn active_display_name(&self, path: &Path) -> String {
        let fallback = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let cfg = self.load_config();
        let verge = PathBuf::from(cfg_str(&cfg, "verge_dir"));
        let Ok(metadata) = load_yaml_file(&verge.join("profiles.yaml")) else { return fallback; };
        for item in metadata.get("items").and_then(Value::as_array).into_iter().flatten() {
            if item.get("file").and_then(Value::as_str) == Some(fallback.as_str()) {
                return item.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&fallback).to_owned();
            }
        }
        fallback
    }

    fn report_rows(&self) -> (Vec<Value>, Value) {
        let cfg = self.load_config();
        let mut seen = HashSet::new();
        let mut pubs = Vec::new();
        {
            let guard = self.results.read().unwrap();
            for row in guard.values() {
                if !py::truthy(row.get("checked_at").unwrap_or(&Value::Null)) {
                    continue;
                }
                let pub_row = public_row(row, &cfg);
                let name = str_field(&pub_row, "display_name").to_owned();
                if !name.is_empty() && seen.insert(name) {
                    pubs.push(pub_row);
                }
            }
        }
        (pubs, self.counts_with_cfg(&cfg))
    }

    fn reports_cleanup(&self) {
        let Ok(entries) = fs::read_dir(self.reports_dir()) else { return; };
        let mut files: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        if files.len() > REPORTS_KEEP {
            for old in &files[..files.len() - REPORTS_KEEP] {
                let _ = fs::remove_file(old);
            }
        }
    }

    pub fn build_report(&self) -> Result<(String, String), String> {
        let cfg = self.load_config();
        let (active_path, active) = self.active_profile()?;
        let (pubs, counts) = self.report_rows();
        if pubs.is_empty() {
            return Err("还没有检测结果，请先跑一轮检测".into());
        }
        let suggestions = suggested_groups(&active, &pubs);
        let provider_ok = provider_ok_nodes(&pubs);
        let core = self.find_core();
        let verge_dir = cfg_str(&cfg, "verge_dir");
        let ok_t = cfg.get("ok_threshold").and_then(Value::as_i64).unwrap_or(30);
        let bad_t = cfg.get("bad_threshold").and_then(Value::as_i64).unwrap_or(60);
        let dual_t = cfg.get("dual_green_threshold").and_then(Value::as_i64).unwrap_or(40);
        let cf_t = cfg.get("cf_threshold").and_then(Value::as_i64).unwrap_or(40);

        let mut lines: Vec<String> = Vec::new();
        lines.push("# Clash 节点检测报告".into());
        lines.push(String::new());
        lines.push(format!("- 报告生成：{}", now_iso()));
        lines.push(format!("- 当前激活配置：{}（`{}`）", self.active_display_name(&active_path), active_path.display()));
        lines.push(format!("- 已检测节点：{} 个（检测范围与订阅清单见工具箱节点检测页）", pubs.len()));
        lines.push(format!(
            "- 分级口径：fraudScore ≤ {ok_t} 且非广播且名实相符 → 合格；fraudScore > {bad_t} / 广播出口 / 名实不符 → 不合格；其余 → 观察。双绿 = 住宅 + 原生；四绿 = 双绿 + IPPure < {dual_t} + CF < {cf_t}（CF 检查未实现，四绿当前恒不可达）。"
        ));
        lines.push("- 建议名单排序：合格（风险分低在前）→ 观察 → 未检测保留；不合格剔除。".into());
        lines.push(String::new());
        lines.push("## 总览".into());
        lines.push(String::new());
        let (mut s_ok, mut s_watch, mut s_bad, mut s_fail) = (0usize, 0usize, 0usize, 0usize);
        for p in &pubs {
            match p["classification"].as_str().unwrap_or("") {
                "合格" => s_ok += 1,
                "观察" => s_watch += 1,
                "不合格" => s_bad += 1,
                _ => s_fail += 1,
            }
        }
        lines.push("| 合格 | 观察 | 不合格 | 查询失败 | 双绿 | 名实不符 |".into());
        lines.push("|---|---|---|---|---|---|".into());
        lines.push(format!(
            "| {s_ok} | {s_watch} | {s_bad} | {s_fail} | {} | {} |",
            counts["dual_green"].as_u64().unwrap_or(0),
            counts["mismatch"].as_u64().unwrap_or(0)
        ));
        lines.push(String::new());

        lines.push("## 分组建议（按当前激活配置的分组体系）".into());
        lines.push(String::new());
        lines.push("> 节点名必须**原样**使用（含 emoji、空格、前后缀）。未检测/查询失败的现有组员保留原位，不做臆断。".into());
        lines.push(String::new());
        for sug in &suggestions {
            if sug.role == "other" && sug.removed.is_empty() {
                continue;
            }
            let title = match sug.role {
                "dual" => "（住宅+原生）",
                "quad" => "（四绿）",
                "auto" => "（url-test 自动测速）",
                "sensitive" => "（住宅/原生优先）",
                "country" => "（同国合格自动补位）",
                _ => "",
            };
            lines.push(format!("### {} {}", sug.name, title).trim_end().to_owned());
            lines.push(String::new());
            if sug.members.is_empty() {
                lines.push("（建议清空，无保留组员）".into());
            } else {
                let joined: Vec<String> = sug
                    .members
                    .iter()
                    .map(|m| if sug.appended.contains(m) { format!("**{m}**") } else { m.clone() })
                    .collect();
                lines.push(joined.join("、"));
            }
            if !sug.appended.is_empty() {
                lines.push(String::new());
                lines.push(format!("- 加粗为建议新增（合格且漏在组外的静态节点，共 {} 个）。", sug.appended.len()));
            }
            lines.push(String::new());
        }

        let removed_all: Vec<&SuggestedGroup> = suggestions.iter().filter(|s| !s.removed.is_empty()).collect();
        if !removed_all.is_empty() {
            lines.push("### 建议剔除（现役组员中被判不合格）".into());
            lines.push(String::new());
            lines.push("| 组 | 节点 | 原因 |".into());
            lines.push("|---|---|---|".into());
            for sug in removed_all {
                for member in &sug.removed {
                    let pub_opt = pubs.iter().find(|p| str_field(p, "display_name") == member);
                    let reason = pub_opt
                        .map(|p| {
                            let r = bad_reasons(p, bad_t);
                            if r.is_empty() { "—".into() } else { r.join("；") }
                        })
                        .unwrap_or_else(|| "—".into());
                    lines.push(format!("| {} | {} | {} |", md_cell(&sug.name), md_cell(member), md_cell(&reason)));
                }
            }
            lines.push(String::new());
        }

        if !provider_ok.is_empty() {
            lines.push("### provider 节点准入（静态名单之外，靠 filter 正则）".into());
            lines.push(String::new());
            lines.push("以下 provider 来源节点判为合格，但组里静态引用会失效（节点定义在 provider 缓存），调整各组 `use` 对应 provider 的 `filter` 正则来放行：".into());
            lines.push(String::new());
            lines.push("| provider | 合格节点名 |".into());
            lines.push("|---|---|".into());
            for (pname, names) in provider_ok {
                lines.push(format!("| {} | {} |", md_cell(&pname), md_cell(&names.join("、"))));
            }
            lines.push(String::new());
        }

        let mut bads: Vec<&Value> = pubs.iter().filter(|p| p["classification"] == "不合格").collect();
        bads.sort_by_key(|p| pub_rank(p));
        lines.push("## 不合格明细".into());
        lines.push(String::new());
        if !bads.is_empty() {
            lines.push("| 节点 | 出口 | 风险分 | 脱敏 IP | 延迟 | 原因 |".into());
            lines.push("|---|---|---|---|---|---|".into());
            for pub_row in bads {
                let cc = pub_row.get("country_code").and_then(Value::as_str).unwrap_or("—");
                let fraud = match &pub_row["fraud_score"] {
                    Value::Number(n) => n.to_string(),
                    _ => "—".into(),
                };
                let ipr = pub_row.get("ip_redacted").and_then(Value::as_str).unwrap_or("—");
                let delay = match &pub_row["delay_ms"] {
                    Value::Number(n) => n.to_string(),
                    _ => "—".into(),
                };
                let reasons = bad_reasons(pub_row, bad_t);
                let reason = if reasons.is_empty() { "—".into() } else { reasons.join("；") };
                lines.push(format!(
                    "| {} | {cc} | {fraud} | {ipr} | {delay} | {} |",
                    md_cell(str_field(pub_row, "display_name")),
                    md_cell(&reason)
                ));
            }
        } else {
            lines.push("（无）".into());
        }
        lines.push(String::new());

        let mut watch: Vec<&Value> = pubs.iter().filter(|p| p["classification"] == "观察").collect();
        watch.sort_by_key(|p| pub_rank(p));
        lines.push("## 观察名单".into());
        lines.push(String::new());
        if !watch.is_empty() {
            let mut order: Vec<String> = Vec::new();
            let mut by_cc: HashMap<String, Vec<String>> = HashMap::new();
            for p in watch {
                let cc = p.get("country_code").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("未知").to_owned();
                if !by_cc.contains_key(&cc) {
                    order.push(cc.clone());
                }
                by_cc.entry(cc).or_default().push(str_field(p, "display_name").to_owned());
            }
            for cc in order {
                let names = by_cc.get(&cc).map(|v| v.join("、")).unwrap_or_default();
                lines.push(format!("- **{cc}**：{}", md_cell(&names)));
            }
        } else {
            lines.push("（无）".into());
        }
        lines.push(String::new());

        let mut fails: Vec<&Value> = pubs.iter().filter(|p| p["classification"] == "查询失败").collect();
        fails.sort_by_key(|p| str_field(p, "display_name"));
        lines.push("## 查询失败名单".into());
        lines.push(String::new());
        if !fails.is_empty() {
            let mut order: Vec<String> = Vec::new();
            let mut by_err: HashMap<String, Vec<String>> = HashMap::new();
            for p in fails {
                let err = ["ippure_error", "ipapi_error", "ping0_error"]
                    .iter()
                    .find_map(|k| p.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()))
                    .unwrap_or("未知")
                    .to_owned();
                if !by_err.contains_key(&err) {
                    order.push(err.clone());
                }
                by_err.entry(err).or_default().push(str_field(p, "display_name").to_owned());
            }
            for err in order {
                let names = &by_err[&err];
                lines.push(format!("- **{err}**（{} 个）：{}", names.len(), md_cell(&names.join("、"))));
            }
            lines.push(String::new());
            lines.push("查询失败不参与分级，不剔除、不重排；下次检测会自动重试。".into());
        } else {
            lines.push("（无）".into());
        }
        lines.push(String::new());

        let core_disp = core
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| cfg_str(&cfg, "core_path"));
        lines.push("## AI 执行指引".into());
        lines.push(String::new());
        lines.push("拿本报告执行节点配置更新时，按以下规则操作：".into());
        lines.push(String::new());
        lines.push(format!("1. 目标文件：`{}`（Verge 当前激活配置）。先在同目录做时间戳备份，绝不覆盖前无备份。", active_path.display()));
        lines.push("2. 只修改 `proxy-groups` 里上文的组员名单（`proxies:` 列表）；组里的 `use`、`filter`、`exclude-filter`、`url`、`interval` 等字段保留不动。".into());
        lines.push("3. 顶层 `proxies:` 凭据段与 `proxy-providers:` 禁止改动；节点名原样引用。".into());
        lines.push("4. 组员名单来源：本文「分组建议」各节；不在建议名单里的现有组员不要自行增删。".into());
        lines.push("5. 改完用内核校验（PowerShell，路径照实际安装位置）：".into());
        lines.push(format!("   `& \"{core_disp}\" -t -d \"{verge_dir}\" -f \"{}\"`，退出码 0 才算通过。", active_path.display()));
        lines.push("6. 校验通过后在 Clash Verge 对该配置点「重新激活」（或重启 Verge）生效。".into());
        lines.push("7. provider 来源节点的放行不进静态名单，只调整对应 provider 的 `filter` 正则，节点名参照上文 provider 表（注意正则转义 `.`、`|` 等）。".into());
        lines.push("8. 本报告已脱敏（无凭据、无完整 IP），可整份交给 AI；但生成的配置导出文件（clash_node_reports/ 下的 *.yaml）含节点凭据，**不要**把那个文件发给 AI 或上传。".into());
        lines.push(String::new());
        lines.push("### 组员名单补丁（供直接替换对应组的 proxies 列表）".into());
        lines.push(String::new());
        lines.push("```yaml".into());
        for sug in &suggestions {
            if sug.role == "other" && sug.removed.is_empty() {
                continue;
            }
            lines.push(format!("# ===== 组：{} =====", sug.name));
            lines.push(format!("- name: {}", sug.name));
            if sug.members.is_empty() {
                lines.push("  proxies: []".into());
            } else {
                lines.push("  proxies:".into());
                for m in &sug.members {
                    lines.push(format!("  - {m}"));
                }
            }
        }
        lines.push("```".into());
        lines.push(String::new());
        lines.push("---".into());
        lines.push("报告由小宇工具箱节点检测自动生成；分级阈值可在节点检测页「设置」调整后重新导出。".into());

        let text = lines.join("\n") + "\n";
        let rdir = self.reports_dir();
        fs::create_dir_all(&rdir).map_err(|e| e.to_string())?;
        let filename = format!("clash-node-report-{}.md", Local::now().format("%Y%m%d-%H%M"));
        py::replace_file(&rdir.join(&filename), text.as_bytes()).map_err(|e| e.to_string())?;
        self.reports_cleanup();
        self.log(&format!("检测报告落盘: {filename} nodes={}", pubs.len()));
        Ok((filename, text))
    }

    pub fn export_config(&self) -> Result<(String, String), String> {
        let (_active_path, active) = self.active_profile()?;
        let (pubs, _) = self.report_rows();
        let suggestions = suggested_groups(&active, &pubs);
        if !suggestions.iter().any(|s| !s.removed.is_empty() || !s.appended.is_empty()) {
            return Err("激活配置的各组组员按当前检测结果没有需要变动的地方（组员里没有不合格节点，也没有漏在组外的合格静态节点），无需导出；可先看「导出报告」里的 provider filter 建议".into());
        }
        let mut out = active.as_object().cloned().unwrap_or_default();
        let mut new_groups = Vec::new();
        let mut changed = Map::new();
        for group in active.get("proxy-groups").and_then(Value::as_array).into_iter().flatten() {
            let Some(gobj) = group.as_object() else {
                new_groups.push(group.clone());
                continue;
            };
            let gname = value_as_string(gobj.get("name"));
            let mut g2 = gobj.clone();
            if let Some(sug) = suggestions.iter().find(|s| s.name == gname) {
                if gobj.get("proxies").is_some_and(Value::is_array) && (!sug.removed.is_empty() || !sug.appended.is_empty()) {
                    let members: Vec<Value> = sug.members.iter().map(|s| Value::String(s.clone())).collect();
                    g2.insert("proxies".into(), Value::Array(members));
                    changed.insert(gname, json!({"removed": sug.removed.len(), "appended": sug.appended.len()}));
                }
            }
            new_groups.push(Value::Object(g2));
        }
        out.insert("proxy-groups".into(), Value::Array(new_groups));
        let text = yaml_lite::dump_yaml(&Value::Object(out));
        let rdir = self.reports_dir();
        fs::create_dir_all(&rdir).map_err(|e| e.to_string())?;
        let filename = format!("clash-config-{}.yaml", Local::now().format("%Y%m%d-%H%M"));
        py::replace_file(&rdir.join(&filename), text.as_bytes()).map_err(|e| e.to_string())?;
        self.reports_cleanup();
        self.log(&format!("配置导出落盘: {filename} groups={}", Value::Object(changed)));
        Ok((filename, text))
    }
}

struct RuntimeInfo {
    mixed_port: u16,
    controller_port: u16,
    secret: String,
    config_path: PathBuf,
    log_path: PathBuf,
    child: Option<Child>,
    pid: Option<u32>,
    job: Option<JobGuard>,
}

struct SuggestedGroup {
    name: String,
    role: &'static str,
    members: Vec<String>,
    removed: Vec<String>,
    appended: Vec<String>,
}

fn now_iso() -> String {
    Local::now().format("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

fn cfg_str(cfg: &Map<String, Value>, key: &str) -> String {
    cfg.get(key).and_then(Value::as_str).unwrap_or("").trim().to_owned()
}

fn str_field<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn value_as_string(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    }
}

fn val_str_trimmed(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.trim().to_owned(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        other => other.to_string().trim().to_owned(),
    }
}

fn parse_strict_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => s.trim().parse::<i64>().ok(),
        _ => None,
    }
}

fn parse_strict_f64(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn normalize_bool(v: Option<&Value>) -> Value {
    match v {
        Some(Value::Bool(b)) => Value::Bool(*b),
        Some(Value::Number(n)) => match n.as_f64() {
            Some(x) if x == 0.0 => Value::Bool(false),
            Some(x) if x == 1.0 => Value::Bool(true),
            _ => Value::Null,
        },
        Some(Value::String(s)) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" => Value::Bool(true),
            "false" | "0" | "no" => Value::Bool(false),
            _ => Value::Null,
        },
        _ => Value::Null,
    }
}

fn safe_ip(ip: &str) -> (Option<String>, Option<&'static str>) {
    if ip.contains(':') {
        let head: Vec<&str> = ip.split(':').take(2).collect();
        return (Some(format!("{}:…", head.join(":"))), Some("IPv6"));
    }
    let pieces: Vec<&str> = ip.split('.').collect();
    if pieces.len() == 4 && pieces.iter().all(|x| !x.is_empty() && x.bytes().all(|b| b.is_ascii_digit())) {
        return (Some(format!("{}.{}.x.x", pieces[0], pieces[1])), Some("IPv4"));
    }
    (None, None)
}

fn load_yaml_file(path: &Path) -> Result<Value, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("读取失败 {}: {e}", path.display()))?;
    let val = yaml_lite::parse_yaml(&text)?;
    Ok(if val.is_null() { json!({}) } else { val })
}

fn resolve_provider_path(verge: &Path, active: &Path, raw: &Path) -> Option<PathBuf> {
    if raw.as_os_str().is_empty() {
        return None;
    }
    if raw.is_absolute() {
        return raw.exists().then(|| raw.to_path_buf());
    }
    let mut cands = vec![verge.join(raw)];
    if let Some(p) = active.parent() {
        cands.push(p.join(raw));
    }
    if let Some(name) = raw.file_name() {
        cands.push(verge.join("providers").join(name));
    }
    cands.into_iter().find(|p| p.exists())
}

fn is_node(item: &Value) -> bool {
    let Some(obj) = item.as_object() else { return false };
    let name = value_as_string(obj.get("name"));
    if name.is_empty() || META_NAME_WORDS.iter().any(|w| name.contains(w)) {
        return false;
    }
    if obj.get("server").and_then(Value::as_str).unwrap_or("").is_empty() {
        return false;
    }
    if !py::truthy(obj.get("port").unwrap_or(&Value::Null)) {
        return false;
    }
    let ptype = value_as_string(obj.get("type")).to_ascii_lowercase();
    if NON_PROXY_TYPES.contains(&ptype.as_str()) {
        return false;
    }
    true
}

fn canonical_json(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", serde_json::to_string(k).unwrap_or_default(), canonical_json(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(arr) => {
            let parts: Vec<String> = arr.iter().map(canonical_json).collect();
            format!("[{}]", parts.join(","))
        }
        Value::String(s) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
        _ => v.to_string(),
    }
}

fn fingerprint(proxy: &Map<String, Value>) -> String {
    let mut stable = Map::new();
    for (k, v) in proxy {
        if k != "name" {
            stable.insert(k.clone(), v.clone());
        }
    }
    let encoded = canonical_json(&Value::Object(stable));
    let digest = common::sha256(encoded.as_bytes()).unwrap_or([0u8; 32]);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn contains_ascii_word(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    if n.is_empty() || h.len() < n.len() {
        return false;
    }
    for i in 0..=h.len() - n.len() {
        if h[i..i + n.len()].eq_ignore_ascii_case(n) {
            let before_ok = i == 0 || !h[i - 1].is_ascii_alphabetic();
            let after_ok = i + n.len() == h.len() || !h[i + n.len()].is_ascii_alphabetic();
            if before_ok && after_ok {
                return true;
            }
        }
    }
    false
}

fn country_hint(name: &str) -> Option<String> {
    let mut hits: Vec<&'static str> = Vec::new();
    for &(code, terms) in COUNTRY_ALIASES {
        for &term in terms {
            let matched = if term.is_ascii() {
                name.contains(term) || contains_ascii_word(name, term)
            } else {
                name.contains(term)
            };
            if matched {
                if !hits.contains(&code) {
                    hits.push(code);
                }
                break;
            }
        }
    }
    if hits.len() == 1 { Some(hits[0].to_owned()) } else { None }
}

fn country_from_location(location: &str) -> Option<String> {
    let mut zh_terms: Vec<(&'static str, &'static str)> = Vec::new();
    for &(code, terms) in COUNTRY_ALIASES {
        for &t in terms {
            if !t.is_ascii() && t.chars().count() >= 2 {
                zh_terms.push((t, code));
            }
        }
    }
    zh_terms.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));

    let mut matched_cn = false;
    for part in location.trim().split(|c: char| c.is_whitespace() || matches!(c, '—' | '-' | '·' | '、')) {
        if part.is_empty() {
            continue;
        }
        for &(term, code) in &zh_terms {
            if part.starts_with(term) {
                if code == "CN" {
                    matched_cn = true;
                    break;
                }
                return Some(code.to_owned());
            }
        }
    }
    if matched_cn { Some("CN".into()) } else { None }
}

fn probe_file(p: &Path) -> bool {
    fs::metadata(p).is_ok_and(|m| m.is_file())
}

fn free_port(taken: &HashSet<u16>) -> Result<u16, String> {
    for _ in 0..50 {
        if let Ok(l) = TcpListener::bind(("127.0.0.1", 0)) {
            if let Ok(addr) = l.local_addr() {
                let port = addr.port();
                if !AVOID_PORTS.contains(&port) && !taken.contains(&port) {
                    return Ok(port);
                }
            }
        }
    }
    Err("找不到可用端口".into())
}

fn random_urlsafe_token(nbytes: usize) -> String {
    use base64::Engine;
    let mut buf = vec![0u8; nbytes];
    if !fill_random(&mut buf) {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        for (i, b) in buf.iter_mut().enumerate() {
            *b = ((nanos >> ((i % 16) * 8)) ^ (std::process::id() as u128).wrapping_mul(i as u128 + 31)) as u8;
        }
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(buf)
}

#[cfg(windows)]
fn fill_random(buf: &mut [u8]) -> bool {
    #[link(name = "bcrypt")]
    extern "system" {
        fn BCryptGenRandom(alg: *mut c_void, pb: *mut u8, cb: u32, flags: u32) -> i32;
    }
    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
    unsafe { BCryptGenRandom(std::ptr::null_mut(), buf.as_mut_ptr(), buf.len() as u32, BCRYPT_USE_SYSTEM_PREFERRED_RNG) == 0 }
}

#[cfg(not(windows))]
fn fill_random(_buf: &mut [u8]) -> bool { false }

#[cfg(windows)]
struct JobGuard(*mut c_void);
#[cfg(windows)]
unsafe impl Send for JobGuard {}
#[cfg(windows)]
unsafe impl Sync for JobGuard {}

#[cfg(windows)]
impl Drop for JobGuard {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(h: *mut c_void) -> i32;
        }
        if !self.0.is_null() {
            unsafe { CloseHandle(self.0); }
        }
    }
}

#[cfg(not(windows))]
struct JobGuard;

#[cfg(windows)]
fn assign_kill_on_close_job(pid: u32) -> Option<JobGuard> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct IoCounters {
        ReadOperationCount: u64,
        WriteOperationCount: u64,
        OtherOperationCount: u64,
        ReadTransferCount: u64,
        WriteTransferCount: u64,
        OtherTransferCount: u64,
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct BasicLimitInfo {
        PerProcessUserTimeLimit: i64,
        PerJobUserTimeLimit: i64,
        LimitFlags: u32,
        MinimumWorkingSetSize: usize,
        MaximumWorkingSetSize: usize,
        ActiveProcessLimit: u32,
        Affinity: usize,
        PriorityClass: u32,
        SchedulingClass: u32,
    }
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ExtendedLimitInfo {
        BasicLimitInformation: BasicLimitInfo,
        IoInfo: IoCounters,
        ProcessMemoryLimit: usize,
        JobMemoryLimit: usize,
        PeakProcessMemoryUsed: usize,
        PeakJobMemoryUsed: usize,
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateJobObjectW(attrs: *const c_void, name: *const u16) -> *mut c_void;
        fn SetInformationJobObject(job: *mut c_void, class: u32, info: *const c_void, len: u32) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn AssignProcessToJobObject(job: *mut c_void, proc: *mut c_void) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION: u32 = 9;
    const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const PROCESS_SET_QUOTA: u32 = 0x0100;
    const PROCESS_TERMINATE: u32 = 0x0001;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: ExtendedLimitInfo = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok1 = SetInformationJobObject(
            job,
            JOB_OBJECT_EXTENDED_LIMIT_INFORMATION,
            (&raw const info).cast(),
            std::mem::size_of::<ExtendedLimitInfo>() as u32,
        );
        if ok1 == 0 {
            CloseHandle(job);
            return None;
        }
        let hproc = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
        if hproc.is_null() {
            CloseHandle(job);
            return None;
        }
        let ok2 = AssignProcessToJobObject(job, hproc);
        CloseHandle(hproc);
        if ok2 == 0 {
            CloseHandle(job);
            return None;
        }
        Some(JobGuard(job))
    }
}

#[cfg(not(windows))]
fn assign_kill_on_close_job(_pid: u32) -> Option<JobGuard> { None }

#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn GetExitCodeProcess(h: *mut c_void, code: *mut u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &raw mut code);
        CloseHandle(h);
        ok != 0 && code == STILL_ACTIVE
    }
}

#[cfg(not(windows))]
fn pid_alive(_pid: u32) -> bool { false }

#[cfg(windows)]
fn pid_image_name(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn QueryFullProcessImageNameW(h: *mut c_void, flags: u32, buf: *mut u16, len: *mut u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &raw mut size);
        CloseHandle(h);
        if ok != 0 && size > 0 {
            String::from_utf16_lossy(&buf[..size as usize])
        } else {
            String::new()
        }
    }
}

#[cfg(not(windows))]
fn pid_image_name(_pid: u32) -> String { String::new() }

#[cfg(windows)]
fn kill_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn TerminateProcess(h: *mut c_void, code: u32) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const PROCESS_TERMINATE: u32 = 0x0001;
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if !h.is_null() {
            TerminateProcess(h, 1);
            CloseHandle(h);
        }
    }
}

#[cfg(not(windows))]
fn kill_pid(_pid: u32) {}

#[cfg(windows)]
fn process_exes_named(names: &[&str]) -> Vec<String> {
    #[repr(C)]
    #[allow(non_snake_case)]
    struct ProcessEntry32W {
        dwSize: u32,
        cntUsage: u32,
        th32ProcessID: u32,
        th32DefaultHeapID: usize,
        th32ModuleID: u32,
        cntThreads: u32,
        th32ParentProcessID: u32,
        pcPriClassBase: i32,
        dwFlags: u32,
        szExeFile: [u16; 260],
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn CreateToolhelp32Snapshot(flags: u32, pid: u32) -> isize;
        fn Process32FirstW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn Process32NextW(snap: isize, entry: *mut ProcessEntry32W) -> i32;
        fn CloseHandle(h: *mut c_void) -> i32;
    }
    const TH32CS_SNAPPROCESS: u32 = 2;
    let mut exes = Vec::new();
    let snap = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snap == 0 || snap == -1 {
        return exes;
    }
    unsafe {
        let mut entry: ProcessEntry32W = std::mem::zeroed();
        entry.dwSize = std::mem::size_of::<ProcessEntry32W>() as u32;
        let mut ok = Process32FirstW(snap, &raw mut entry);
        while ok != 0 {
            let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let ename = String::from_utf16_lossy(&entry.szExeFile[..len]).to_ascii_lowercase();
            if names.iter().any(|n| ename == *n) {
                let path = pid_image_name(entry.th32ProcessID);
                if !path.is_empty() {
                    exes.push(path);
                }
            }
            ok = Process32NextW(snap, &raw mut entry);
        }
        CloseHandle(snap as *mut c_void);
    }
    exes
}

#[cfg(not(windows))]
fn process_exes_named(_names: &[&str]) -> Vec<String> { Vec::new() }

fn tcp_bind_connect(local_ip: &str, remote_ip: &str, port: u16, timeout: Duration) -> bool {
    let Ok(raddr) = format!("{remote_ip}:{port}").parse::<std::net::SocketAddr>() else { return false };
    // Best-effort check without SO_BINDTODEVICE: verify IPv4 target is reachable; local_ip presence was checked by Get-NetIPAddress.
    let _ = local_ip;
    std::net::TcpStream::connect_timeout(&raddr, timeout).is_ok()
}

fn doh_query(url: &str, headers: &[(&str, &str)], proxy: Option<&str>) -> Option<String> {
    let ans = https::send_full_via(
        &https::Request { url, headers, body: None, timeout_ms: 3500, proxy: false },
        "GET",
        proxy,
        256 * 1024,
    ).ok()?;
    if ans.status != 200 {
        return None;
    }
    let data: Value = serde_json::from_slice(&ans.body).ok()?;
    for item in data.get("Answer").and_then(Value::as_array).into_iter().flatten() {
        if item.get("type").and_then(Value::as_i64) == Some(1) {
            if let Some(d) = item.get("data").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                return Some(d.to_owned());
            }
        }
    }
    None
}

fn controller_call(info: &RuntimeInfo, path: &str, method: &str, payload: Option<&Value>) -> Result<(u32, Vec<u8>), String> {
    let url = format!("http://127.0.0.1:{}{path}", info.controller_port);
    let body_bytes = payload.map(|v| serde_json::to_vec(v).unwrap_or_default());
    let auth = format!("Bearer {}", info.secret);
    let headers = [("Authorization", auth.as_str()), ("Content-Type", "application/json")];
    let ans = https::send_full_method(
        &https::Request {
            url: &url,
            headers: &headers,
            body: body_bytes.as_deref(),
            timeout_ms: 4000,
            proxy: false,
        },
        method,
        4 << 20,
    ).map_err(|e| format!("ControllerError: {e}"))?;
    Ok((ans.status, ans.body))
}

fn select_node(info: &RuntimeInfo, probe_name: &str) -> bool {
    let group = https::quote(GROUP);
    let path = format!("/proxies/{group}");
    let Ok((status, _)) = controller_call(info, &path, "PUT", Some(&json!({"name": probe_name}))) else { return false };
    if status != 204 {
        return false;
    }
    let Ok((get_st, body)) = controller_call(info, &path, "GET", None) else { return false };
    if get_st != 200 {
        return false;
    }
    serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("now").and_then(Value::as_str).map(|s| s == probe_name))
        .unwrap_or(false)
}

fn delay_test(info: &RuntimeInfo, probe_name: &str, cfg: &Map<String, Value>) -> (Option<i64>, Option<String>) {
    if !py::truthy(cfg.get("delay_test").unwrap_or(&Value::Bool(true))) {
        return (None, None);
    }
    let timeout_ms = cfg.get("delay_timeout_ms").and_then(Value::as_i64).unwrap_or(5000);
    let delay_url = cfg.get("delay_url").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("http://www.gstatic.com/generate_204");
    let pname = https::quote(probe_name);
    let qurl = https::quote(delay_url);
    let path = format!("/proxies/{pname}/delay?timeout={timeout_ms}&url={qurl}");
    let (status, body) = match controller_call(info, &path, "GET", None) {
        Ok(res) => res,
        Err(e) => return (None, Some(e)),
    };
    if status != 200 {
        return (None, Some(format!("HTTP{status}")));
    }
    let Ok(data) = serde_json::from_slice::<Value>(&body) else {
        return (None, Some("invalid_json".into()));
    };
    if let Some(d) = data.get("delay").and_then(|v| v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))) {
        return (Some(d), None);
    }
    (None, Some("no_delay_field".into()))
}

fn proxied_get(port: u16, url: &str, timeout_ms: i32) -> Result<Vec<u8>, String> {
    let proxy = format!("http=127.0.0.1:{port};https=127.0.0.1:{port}");
    let headers = [
        ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64)"),
        ("Accept", "application/json, text/plain, */*"),
        ("Connection", "close"),
    ];
    for attempt in 0..2 {
        match https::send_full_via(
            &https::Request { url, headers: &headers, body: None, timeout_ms, proxy: false },
            "GET",
            Some(&proxy),
            4 << 20,
        ) {
            Ok(ans) if ans.status == 200 => return Ok(ans.body),
            Ok(ans) => return Err(format!("HTTP{}", ans.status)),
            Err(e) => {
                if attempt == 0 {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
                return Err(format!("NetworkError: {e}"));
            }
        }
    }
    Err("network_error".into())
}

fn env_url(var: &str, default_url: &str) -> String {
    std::env::var(var)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| default_url.to_owned())
}

fn ippure_info(port: u16) -> Result<Value, String> {
    let url = env_url("XY_CLASHNODES_IPPURE_URL", IPPURE_URL_DEFAULT);
    let data = proxied_get(port, &url, 12_000)?;
    serde_json::from_slice::<Value>(&data).map_err(|_| "invalid_json".into())
}

fn ipapi_info(port: u16) -> Result<Value, String> {
    let url = env_url("XY_CLASHNODES_IPAPI_URL", IPAPI_URL_DEFAULT);
    let data = proxied_get(port, &url, 10_000)?;
    let payload = serde_json::from_slice::<Value>(&data).map_err(|_| "invalid_json".to_owned())?;
    if !payload.is_object() || payload.get("status").and_then(Value::as_str) != Some("success") {
        let msg = payload.get("message").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("failed");
        return Err(py::head(&format!("ipapi_{msg}"), 60).to_owned());
    }
    Ok(payload)
}

fn ping0_info(port: u16) -> Result<(String, String, String, String), String> {
    let url = env_url("XY_CLASHNODES_PING0_GEO_URL", PING0_GEO_URL_DEFAULT);
    let data = proxied_get(port, &url, 10_000)?;
    let text = String::from_utf8(data).map_err(|_| "invalid_json".to_owned())?;
    let lines: Vec<String> = text.trim().lines().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
    if lines.len() < 3 {
        return Err("ping0_unexpected".into());
    }
    Ok((lines[0].clone(), lines[1].clone(), lines[2].clone(), lines[3..].join(" ")))
}

fn probe_one(info: &RuntimeInfo, row: &mut Value, cfg: &Map<String, Value>) {
    let Some(obj) = row.as_object_mut() else { return };
    let probe_name = value_as_string(obj.get("probe_name"));
    if !select_node(info, &probe_name) {
        obj.insert("ippure_status".into(), "selection_error".into());
        obj.insert("ippure_error".into(), "selector_readback_mismatch".into());
    } else {
        std::thread::sleep(Duration::from_millis(300));
        let (delay_ms, delay_err) = delay_test(info, &probe_name, cfg);
        obj.insert("delay_ms".into(), delay_ms.map(Value::from).unwrap_or(Value::Null));
        obj.insert("delay_error".into(), delay_err.map(Value::String).unwrap_or(Value::Null));

        let port = info.mixed_port;
        match ippure_info(port) {
            Ok(payload) => {
                let ip = value_as_string(payload.get("ip"));
                let (redacted, family) = safe_ip(&ip);
                let is_residential = normalize_bool(payload.get("isResidential"));
                let is_broadcast = normalize_bool(payload.get("isBroadcast"));
                let fraud = payload.get("fraudScore").filter(|v| v.is_number()).cloned().unwrap_or(Value::Null);
                let is_native = match is_broadcast {
                    Value::Bool(b) => Value::Bool(!b),
                    _ => Value::Null,
                };
                let status = if family == Some("IPv6") && fraud.is_null() { "ok_ipv6_no_score" } else { "ok" };
                obj.insert("source_used".into(), "ippure".into());
                obj.insert("ip_redacted".into(), redacted.map(Value::String).unwrap_or(Value::Null));
                obj.insert("ip_family".into(), family.map(|s| Value::String(s.into())).unwrap_or(Value::Null));
                obj.insert("country".into(), payload.get("country").cloned().unwrap_or(Value::Null));
                obj.insert("country_code".into(), payload.get("countryCode").cloned().unwrap_or(Value::Null));
                obj.insert("fraud_score".into(), fraud);
                obj.insert("is_residential".into(), is_residential);
                obj.insert("is_broadcast".into(), is_broadcast);
                obj.insert("is_native".into(), is_native);
                obj.insert("ippure_status".into(), status.into());
                obj.insert("ippure_error".into(), Value::Null);
            }
            Err(error) => {
                obj.insert("ippure_status".into(), "network_error".into());
                obj.insert("ippure_error".into(), Value::String(error));
                match ipapi_info(port) {
                    Ok(fb) => {
                        let ip = value_as_string(fb.get("query"));
                        let (redacted, family) = safe_ip(&ip);
                        obj.insert("source_used".into(), "ipapi".into());
                        obj.insert("ip_redacted".into(), redacted.map(Value::String).unwrap_or(Value::Null));
                        obj.insert("ip_family".into(), family.map(|s| Value::String(s.into())).unwrap_or(Value::Null));
                        obj.insert("country".into(), fb.get("country").cloned().unwrap_or(Value::Null));
                        obj.insert("country_code".into(), fb.get("countryCode").cloned().unwrap_or(Value::Null));
                        obj.insert("ipapi_status".into(), "ok".into());
                        obj.insert("ipapi_error".into(), Value::Null);
                        obj.insert("ipapi_asn".into(), fb.get("as").cloned().unwrap_or(Value::Null));
                        obj.insert("ipapi_isp".into(), fb.get("isp").cloned().unwrap_or(Value::Null));
                        obj.insert("ipapi_proxy".into(), normalize_bool(fb.get("proxy")));
                        obj.insert("ipapi_hosting".into(), normalize_bool(fb.get("hosting")));
                    }
                    Err(fb_error) => {
                        obj.insert("ipapi_status".into(), "error".into());
                        obj.insert("ipapi_error".into(), Value::String(fb_error));
                        match ping0_info(port) {
                            Ok((ip, loc, asn, org)) => {
                                let (redacted, family) = safe_ip(&ip);
                                let cc = country_from_location(&loc);
                                obj.insert("source_used".into(), "ping0".into());
                                obj.insert("ip_redacted".into(), redacted.map(Value::String).unwrap_or(Value::Null));
                                obj.insert("ip_family".into(), family.map(|s| Value::String(s.into())).unwrap_or(Value::Null));
                                obj.insert("country".into(), Value::Null);
                                obj.insert("country_code".into(), cc.map(Value::String).unwrap_or(Value::Null));
                                obj.insert("ping0_status".into(), "ok".into());
                                obj.insert("ping0_error".into(), Value::Null);
                                obj.insert("ping0_asn".into(), Value::String(asn));
                                obj.insert("ping0_org".into(), Value::String(org));
                                obj.insert("ping0_location".into(), Value::String(loc));
                            }
                            Err(geo_error) => {
                                obj.insert("ping0_status".into(), "error".into());
                                obj.insert("ping0_error".into(), Value::String(geo_error));
                            }
                        }
                    }
                }
            }
        }
        let exp = obj.get("expected_country").and_then(Value::as_str);
        let cc = obj.get("country_code").and_then(Value::as_str);
        if let (Some(e), Some(c)) = (exp.filter(|s| !s.is_empty()), cc.filter(|s| !s.is_empty())) {
            obj.insert("label_mismatch".into(), Value::Bool(e != c));
        }
    }
    obj.insert("checked_at".into(), Value::String(now_iso()));
}

fn make_row(node: &CollectedNode) -> Value {
    json!({
        "probe_name": node.probe_name,
        "display_name": node.display_name,
        "node_names": node.node_names,
        "sources": node.sources,
        "expected_country": node.expected_country,
        "checked_at": Value::Null,
        "ip_redacted": Value::Null,
        "ip_family": Value::Null,
        "country": Value::Null,
        "country_code": Value::Null,
        "fraud_score": Value::Null,
        "is_residential": Value::Null,
        "is_broadcast": Value::Null,
        "is_native": Value::Null,
        "ippure_status": "pending",
        "ippure_error": Value::Null,
        "cf_score": Value::Null,
        "cf_country_codes": [],
        "cf_status": "pending",
        "cf_error": Value::Null,
        "label_mismatch": Value::Null,
        "fingerprint": node.fingerprint,
        "source_used": Value::Null,
        "delay_ms": Value::Null,
        "delay_error": Value::Null,
        "ipapi_status": "pending",
        "ipapi_error": Value::Null,
        "ipapi_asn": Value::Null,
        "ipapi_isp": Value::Null,
        "ipapi_proxy": Value::Null,
        "ipapi_hosting": Value::Null,
        "ping0_status": "pending",
        "ping0_error": Value::Null,
        "ping0_asn": Value::Null,
        "ping0_org": Value::Null,
        "ping0_location": Value::Null,
    })
}

fn classify(row: &Value, cfg: &Map<String, Value>) -> &'static str {
    let country = !str_field(row, "country_code").is_empty();
    let mismatch = row.get("label_mismatch") == Some(&Value::Bool(true));
    if !str_field(row, "ippure_status").starts_with("ok") {
        return if !country {
            "查询失败"
        } else if mismatch {
            "不合格"
        } else {
            "观察"
        };
    }
    let bad_t = cfg.get("bad_threshold").and_then(Value::as_f64).unwrap_or(60.0);
    let ok_t = cfg.get("ok_threshold").and_then(Value::as_f64).unwrap_or(30.0);
    let score = row.get("fraud_score").and_then(Value::as_f64);
    if mismatch || row.get("is_broadcast") == Some(&Value::Bool(true)) || score.is_some_and(|s| s > bad_t) {
        "不合格"
    } else if country && row.get("is_broadcast") == Some(&Value::Bool(false)) && score.is_some_and(|s| s <= ok_t) {
        "合格"
    } else {
        "观察"
    }
}

fn public_row(row: &Value, cfg: &Map<String, Value>) -> Value {
    let mut out = Map::new();
    for &k in RESULT_FIELDS {
        out.insert(k.into(), row.get(k).cloned().unwrap_or(Value::Null));
    }
    let cls = classify(row, cfg);
    let dual = row.get("is_residential") == Some(&Value::Bool(true)) && row.get("is_native") == Some(&Value::Bool(true));
    let dual_t = cfg.get("dual_green_threshold").and_then(Value::as_f64).unwrap_or(40.0);
    let cf_t = cfg.get("cf_threshold").and_then(Value::as_f64).unwrap_or(40.0);
    let quad = dual
        && row.get("fraud_score").and_then(Value::as_f64).is_some_and(|s| s < dual_t)
        && row.get("cf_score").and_then(Value::as_f64).is_some_and(|s| s < cf_t);
    out.insert("classification".into(), cls.into());
    out.insert("dual_green".into(), dual.into());
    out.insert("four_green".into(), quad.into());
    Value::Object(out)
}

fn push_csv_row(out: &mut String, cols: &[&str]) {
    for (i, &col) in cols.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        if col.contains([',', '"', '\n', '\r']) {
            out.push('"');
            out.push_str(&col.replace('"', "\"\""));
            out.push('"');
        } else {
            out.push_str(col);
        }
    }
    out.push_str("\r\n");
}

fn extract_url_host(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let host_part = rest.split(['/', '?', '#']).next()?;
    let host = host_part.rsplit_once('@').map_or(host_part, |(_, h)| h);
    if host.is_empty() { None } else { Some(host.to_owned()) }
}

fn subscription_userinfo(url: &str) -> Option<HashMap<String, i64>> {
    let stream = https::open_method_via(
        &https::Request {
            url,
            headers: &[("User-Agent", "clash-verge/1.7.2"), ("Connection", "close")],
            body: None,
            timeout_ms: 12_000,
            proxy: false,
        },
        "GET",
        None,
    ).ok()?;
    let raw = stream.custom_header("subscription-userinfo")?;
    let mut info = HashMap::new();
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if let Ok(num) = v.trim().parse::<i64>() {
                info.insert(k.trim().to_owned(), num);
            }
        }
    }
    if info.is_empty() { None } else { Some(info) }
}

fn wb_split_managed(existing: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut ours = Vec::new();
    let mut others = Vec::new();
    for group in existing.get("append-proxy-groups").and_then(Value::as_array).into_iter().flatten() {
        let name = group.get("name").and_then(Value::as_str).unwrap_or("");
        if group.is_object() && WB_GROUP_NAMES.contains(&name) {
            ours.push(group.clone());
        } else {
            others.push(group.clone());
        }
    }
    (ours, others)
}

fn wb_groups_block(groups: &[(String, Vec<String>)]) -> String {
    let mut lines = vec![WB_BEGIN.to_owned(), "append-proxy-groups:".to_owned()];
    for (name, members) in groups {
        lines.push(format!("  - name: {name}"));
        lines.push("    type: select".to_owned());
        lines.push("    proxies:".to_owned());
        for member in members {
            lines.push(format!("      - {}", wb_scalar(member)));
        }
        lines.push("      - DIRECT".to_owned());
    }
    lines.push(WB_END.to_owned());
    lines.join("\n")
}

fn wb_scalar(s: &str) -> String {
    if s.is_empty()
        || s.trim() != s
        || s.contains('\n')
        || s.contains('\r')
        || s.contains(": ")
        || s.ends_with(':')
        || s.contains(" #")
        || matches!(s.chars().next(), Some('-' | '?' | ':' | ',' | '[' | ']' | '{' | '}' | '#' | '&' | '*' | '!' | '|' | '>' | '\'' | '"' | '%' | '@' | '`'))
    {
        format!("'{}'", s.replace('\'', "''"))
    } else {
        s.to_owned()
    }
}

fn wb_compose_text(original: &str, groups: &[(String, Vec<String>)]) -> String {
    let block = wb_groups_block(groups);
    let pat = format!(r"(?s){}.*?{}", regex::escape(WB_BEGIN), regex::escape(WB_END));
    if let Ok(re) = Regex::new(&pat) {
        if re.is_match(original) {
            return re.replace(original, |_caps: &regex::Captures| block.clone()).into_owned();
        }
    }
    format!("{}\n\n{block}\n", original.trim_end_matches('\n'))
}

fn wb_combined_config(verge: &Path, current: &str, merge_content: &Value) -> Result<Value, String> {
    let active = verge.join("profiles").join(format!("{current}.yaml"));
    let mut data = load_yaml_file(&active)?;
    let obj = data.as_object_mut().ok_or_else(|| "激活配置不是对象".to_owned())?;
    if let Some(Value::Object(providers)) = obj.get_mut("proxy-providers") {
        for provider in providers.values_mut() {
            if let Some(pobj) = provider.as_object_mut() {
                let raw = PathBuf::from(value_as_string(pobj.get("path")));
                if !raw.is_absolute() {
                    if let Some(cached) = resolve_provider_path(verge, &active, &raw) {
                        pobj.insert("path".into(), Value::String(cached.to_string_lossy().into_owned()));
                    }
                }
            }
        }
    }
    let groups = obj.get("proxy-groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let merge_obj = merge_content.as_object().cloned().unwrap_or_default();
    for (key, pre) in [
        ("prepend-proxy-groups", true), ("append-proxy-groups", false),
        ("prepend-proxies", true), ("append-proxies", false),
        ("prepend-rules", true), ("append-rules", false),
    ] {
        let Some(extra) = merge_obj.get(key).and_then(Value::as_array) else { continue; };
        if extra.is_empty() {
            continue;
        }
        let base_key = key.trim_start_matches("prepend-").trim_start_matches("append-");
        let existing = obj.get(base_key).and_then(Value::as_array).cloned().unwrap_or_default();
        let mut combined_arr = Vec::with_capacity(existing.len() + extra.len());
        if pre {
            combined_arr.extend(extra.iter().cloned());
            combined_arr.extend(existing);
        } else {
            combined_arr.extend(existing);
            combined_arr.extend(extra.iter().cloned());
        }
        obj.insert(base_key.to_owned(), Value::Array(combined_arr));
    }
    for (key, value) in &merge_obj {
        if !key.starts_with("prepend-") && !key.starts_with("append-") {
            obj.insert(key.clone(), value.clone());
        }
    }
    let app_g = merge_obj.get("append-proxy-groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let pre_g = merge_obj.get("prepend-proxy-groups").and_then(Value::as_array).cloned().unwrap_or_default();
    if !app_g.is_empty() || !pre_g.is_empty() {
        let mut combined_groups = groups;
        combined_groups.extend(app_g);
        combined_groups.extend(pre_g);
        obj.insert("proxy-groups".into(), Value::Array(combined_groups));
    }
    Ok(Value::Object(obj.clone()))
}

fn group_role(name: &str) -> (&'static str, Option<&'static str>) {
    if name.contains("双绿") {
        return ("dual", None);
    }
    if name.contains("四绿") {
        return ("quad", None);
    }
    if name.contains("自动") {
        return ("auto", None);
    }
    if name.contains("敏感") {
        return ("sensitive", None);
    }
    let mut hits: Vec<&'static str> = Vec::new();
    for &(code, terms) in COUNTRY_ALIASES {
        if terms.iter().any(|t| name.contains(t)) && !hits.contains(&code) {
            hits.push(code);
        }
    }
    if hits.len() == 1 { ("country", Some(hits[0])) } else { ("other", None) }
}

fn pub_rank(pub_row: &Value) -> (u8, i64, i64) {
    let order = match pub_row["classification"].as_str().unwrap_or("") {
        "合格" => 0,
        "观察" => 1,
        _ => 2,
    };
    let fraud = pub_row["fraud_score"].as_f64().map(|f| (f * 1000.0) as i64).unwrap_or(999_000);
    let delay = pub_row["delay_ms"].as_i64().unwrap_or(99_999);
    (order, fraud, delay)
}

fn bad_reasons(pub_row: &Value, bad_t: i64) -> Vec<String> {
    let mut reasons = Vec::new();
    if let Some(f) = pub_row.get("fraud_score").and_then(Value::as_f64) {
        if f > bad_t as f64 {
            let f_disp = if f.fract() == 0.0 { format!("{}", f as i64) } else { f.to_string() };
            reasons.push(format!("风险分 {f_disp} > {bad_t}"));
        }
    }
    if pub_row.get("is_broadcast") == Some(&Value::Bool(true)) {
        reasons.push("广播 IP".into());
    }
    if pub_row.get("label_mismatch") == Some(&Value::Bool(true)) {
        let exp = pub_row.get("expected_country").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("未知");
        let cc = pub_row.get("country_code").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("未知");
        reasons.push(format!("标称 {exp} 实为 {cc}"));
    }
    reasons
}

fn md_cell(s: &str) -> String {
    s.replace('|', "\\|")
}

fn suggested_groups(active: &Value, pubs: &[Value]) -> Vec<SuggestedGroup> {
    let mut by_name: HashMap<&str, &Value> = HashMap::new();
    for p in pubs {
        if let Some(dn) = p.get("display_name").and_then(Value::as_str) {
            by_name.insert(dn, p);
        }
    }
    let mut static_names = HashSet::new();
    for proxy in active.get("proxies").and_then(Value::as_array).into_iter().flatten() {
        if let Some(n) = proxy.get("name").and_then(Value::as_str) {
            if !n.is_empty() {
                static_names.insert(n.to_owned());
            }
        }
    }
    let mut sorted_pubs: Vec<&Value> = pubs.iter().collect();
    sorted_pubs.sort_by_key(|p| pub_rank(p));

    let mut suggestions = Vec::new();
    for group in active.get("proxy-groups").and_then(Value::as_array).into_iter().flatten() {
        let Some(gobj) = group.as_object() else { continue };
        let Some(gname) = gobj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
        let Some(gproxies) = gobj.get("proxies").and_then(Value::as_array) else { continue };
        let (role, country) = group_role(gname);
        let mut ok_bucket: Vec<&Value> = Vec::new();
        let mut watch_bucket: Vec<&Value> = Vec::new();
        let mut keep_original: Vec<String> = Vec::new();
        let mut removed: Vec<String> = Vec::new();

        for item in gproxies {
            let Some(member) = item.as_str() else { continue };
            match by_name.get(member) {
                None => keep_original.push(member.to_owned()),
                Some(pub_row) => match pub_row["classification"].as_str().unwrap_or("") {
                    "合格" => ok_bucket.push(pub_row),
                    "观察" => watch_bucket.push(pub_row),
                    "不合格" => removed.push(member.to_owned()),
                    _ => keep_original.push(member.to_owned()),
                },
            }
        }
        ok_bucket.sort_by_key(|p| pub_rank(p));
        watch_bucket.sort_by_key(|p| pub_rank(p));

        let mut members: Vec<String> = ok_bucket.into_iter().map(|p| str_field(p, "display_name").to_owned()).collect();
        members.extend(watch_bucket.into_iter().map(|p| str_field(p, "display_name").to_owned()));
        members.extend(keep_original);

        let mut appended = Vec::new();
        if role != "other" {
            for pub_row in &sorted_pubs {
                if pub_row["classification"] != "合格" {
                    continue;
                }
                let dn = str_field(pub_row, "display_name");
                if members.iter().any(|m| m == dn) || !static_names.contains(dn) {
                    continue;
                }
                if role == "dual" && pub_row["dual_green"] != true {
                    continue;
                }
                if role == "quad" && pub_row["four_green"] != true {
                    continue;
                }
                if role == "sensitive" && pub_row["is_residential"] != true && pub_row["is_native"] != true {
                    continue;
                }
                if role == "country" && pub_row["country_code"].as_str() != country {
                    continue;
                }
                if role == "auto" {
                    let Some(delay) = pub_row.get("delay_ms").and_then(Value::as_i64) else { continue; };
                    if delay > AUTO_GROUP_MAX_DELAY || members.len() >= AUTO_GROUP_MAX {
                        continue;
                    }
                }
                members.push(dn.to_owned());
                appended.push(dn.to_owned());
            }
        }
        suggestions.push(SuggestedGroup {
            name: gname.to_owned(),
            role,
            members,
            removed,
            appended,
        });
    }
    suggestions
}

fn provider_ok_nodes(pubs: &[Value]) -> Vec<(String, Vec<String>)> {
    let mut sorted: Vec<&Value> = pubs.iter().collect();
    sorted.sort_by_key(|p| pub_rank(p));
    let mut order: Vec<String> = Vec::new();
    let mut by_provider: HashMap<String, Vec<String>> = HashMap::new();
    for p in sorted {
        if p["classification"] != "合格" {
            continue;
        }
        for src in p.get("sources").and_then(Value::as_array).into_iter().flatten() {
            if let Some(pname) = src.as_str().and_then(|s| s.strip_prefix("provider:")) {
                if !by_provider.contains_key(pname) {
                    order.push(pname.to_owned());
                }
                by_provider.entry(pname.to_owned()).or_default().push(str_field(p, "display_name").to_owned());
                break;
            }
        }
    }
    order.into_iter().map(|k| { let v = by_provider.remove(&k).unwrap_or_default(); (k, v) }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thresholds_are_strict_and_missing_scores_stay_unknown() {
        let cfg = Map::new();
        let mut row = json!({"ippure_status": "ok_cached", "country_code": "JP", "is_broadcast": false});
        for (score, expected) in [
            (json!(30), "合格"),
            (json!(60), "观察"),
            (json!(61), "不合格"),
            (Value::Null, "观察"),
            (json!(false), "观察"),
        ] {
            row["fraud_score"] = score;
            assert_eq!(classify(&row, &cfg), expected);
        }
        row["label_mismatch"] = true.into();
        assert_eq!(classify(&row, &cfg), "不合格");
        assert_eq!(classify(&json!({}), &cfg), "查询失败");
    }

    #[test]
    fn filters_preserve_global_counts_and_never_forward_secrets() {
        let tmp = std::env::temp_dir().join(format!("xy-cn-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let cn = ClashNodes::new(&tmp, &tmp, &tmp);
        {
            let mut w = cn.results.write().unwrap();
            w.insert("fp1".into(), json!({"display_name": "Demo", "server": "excluded", "is_native": true, "is_residential": true, "cf_score": 39, "fraud_score": 39, "country_code": "JP", "is_broadcast": false, "ippure_status": "ok"}));
            w.insert("fp2".into(), json!({}));
        }
        let v = cn.results("quad", "dem");
        assert_eq!(v["total"], 1);
        assert_eq!(v["counts"]["classification"]["查询失败"], 1);
        assert_eq!(v["counts"]["classification"]["观察"], 1);
        assert!(!v.to_string().contains("excluded"));
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ping0_location_prefers_non_cn_and_safe_ip_redacts() {
        assert_eq!(country_from_location("中国 香港 香港").as_deref(), Some("HK"));
        assert_eq!(country_from_location("日本 东京").as_deref(), Some("JP"));
        assert_eq!(country_from_location("印度尼西亚 雅加达").as_deref(), Some("ID"));
        assert_eq!(country_from_location("中国 广东 深圳").as_deref(), Some("CN"));
        assert_eq!(safe_ip("157.254.12.34"), (Some("157.254.x.x".into()), Some("IPv4")));
        assert_eq!(safe_ip("2001:4860:4860::8888"), (Some("2001:4860:…".into()), Some("IPv6")));
    }

    #[test]
    fn country_hint_and_fingerprint_match_python() {
        assert_eq!(country_hint("🇭🇰 香港-IPLC-01").as_deref(), Some("HK"));
        assert_eq!(country_hint("中转-Japan-Tokyo").as_deref(), Some("JP"));
        assert_eq!(country_hint("香港->日本中转"), None);

        let mut p1 = Map::new();
        p1.insert("name".into(), "A".into());
        p1.insert("server".into(), "1.2.3.4".into());
        p1.insert("port".into(), 443.into());
        p1.insert("type".into(), "ss".into());
        let mut p2 = Map::new();
        p2.insert("type".into(), "ss".into());
        p2.insert("port".into(), 443.into());
        p2.insert("server".into(), "1.2.3.4".into());
        p2.insert("name".into(), "B".into());
        assert_eq!(fingerprint(&p1), fingerprint(&p2));
        assert_eq!(fingerprint(&p1).len(), 64);
    }
}
