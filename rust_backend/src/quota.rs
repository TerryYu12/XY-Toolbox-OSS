//! Three-source subscription quota monitor: Codex, Claude Pro (incl. DPAPI/AES-256-GCM OSCrypt), and Antigravity (`quota_monitor.py`).
use crate::{antigravity_switcher, https, py};
use base64::Engine as _;
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{json, Map, Value};
use std::{
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    ptr::{null, null_mut},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows_sys::Win32::Security::Cryptography::*;

const KEYS: [&str; 2] = ["codex", "claude"];
const RATE_LIMIT_BACKOFF_SECS: f64 = 300.0;
const DEFAULT_CODEX_USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
const DEFAULT_CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";

#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        p_data_in: *const DataBlob,
        ppsz_data_descr: *mut *mut u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(hmem: *mut c_void) -> *mut c_void;
}

struct AlgHandle(BCRYPT_ALG_HANDLE);
impl Drop for AlgHandle {
    fn drop(&mut self) {
        unsafe {
            BCryptCloseAlgorithmProvider(self.0, 0);
        }
    }
}
struct KeyHandle(BCRYPT_KEY_HANDLE);
impl Drop for KeyHandle {
    fn drop(&mut self) {
        unsafe {
            BCryptDestroyKey(self.0);
        }
    }
}

pub struct Quota {
    cache: PathBuf,
    config: PathBuf,
    upstream: u16,
    user: PathBuf,
    local_appdata: PathBuf,
    appdata: PathBuf,
    native: bool,
}

fn read_json_file(path: &Path) -> Option<Value> {
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn clean(v: &Value) -> String {
    py::head(v.as_str().unwrap_or("").trim().trim_matches('"').trim_matches('\'').trim(), 520).into()
}

fn paths(raw: &Value) -> Map<String, Value> {
    KEYS.iter().map(|k| (k.to_string(), clean(&raw[*k]).into())).collect()
}

impl Quota {
    pub fn new(upstream: u16, data: &Path, user: &Path, local_appdata: &Path, appdata: &Path, native: bool) -> Self {
        Self {
            cache: data.join("_quota_cache.json"),
            config: data.join("_quota_config.json"),
            upstream,
            user: user.to_path_buf(),
            local_appdata: local_appdata.to_path_buf(),
            appdata: appdata.to_path_buf(),
            native,
        }
    }

    pub fn overview(&self) -> (u16, Value) {
        let cached = read_json_file(&self.cache)
            .filter(|c| c.get("ts").is_none_or(|t| t.is_number() || t.is_boolean()))
            .map(|c| c["data"].clone())
            .filter(py::truthy);
        if let Some(v) = cached {
            return (200, v);
        }
        if self.native {
            let fresh = self.fetch_all(false);
            self.save_cache(&fresh);
            return (200, fresh);
        }
        match crate::http::fetch(self.upstream, "/api/quota/overview", Duration::from_secs(40)) {
            Some(v) => (200, v),
            None => (502, json!({"error": "Python 后台未连接"})),
        }
    }

    pub fn refresh(&self) -> Value {
        let data = self.fetch_all(false);
        self.save_cache(&data);
        data
    }

    pub fn config(&self) -> Value {
        json!({"ok": true, "paths": paths(&read_json_file(&self.config).unwrap_or(Value::Null)["paths"]), "detected": self.detected()})
    }

    pub fn save(&self, body: &Value) -> (u16, Value) {
        if !body["paths"].is_object() {
            return (400, json!({"ok": false, "error": "paths 需为对象"}));
        }
        let clean = paths(&body["paths"]);
        let stored = clean
            .iter()
            .filter(|(_, v)| py::truthy(v))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<Map<_, _>>();
        match py::replace_file(&self.config, format!("{:#}", json!({"paths": stored})).as_bytes()) {
            Ok(()) => (200, json!({"ok": true, "paths": clean, "detected": self.detected()})),
            Err(e) => (500, json!({"ok": false, "error": format!("保存失败: {e}")})),
        }
    }

    fn load_path_map(&self) -> Map<String, Value> {
        paths(&read_json_file(&self.config).unwrap_or(Value::Null)["paths"])
    }

    fn save_cache(&self, data: &Value) {
        let wrapped = json!({"ts": unix_now_f64(), "data": data});
        if let Ok(bytes) = serde_json::to_vec(&wrapped) {
            let _ = py::replace_file(&self.cache, &bytes);
        }
    }

    pub fn fetch_all(&self, skip_backoff: bool) -> Value {
        let old_cache = read_json_file(&self.cache)
            .filter(|c| c.get("ts").is_none_or(|t| t.is_number() || t.is_boolean()))
            .and_then(|c| c.get("data").filter(|d| d.is_object()).cloned());

        let sources = std::thread::scope(|s| {
            let j_codex = s.spawn(|| self.fetch_one("codex", "Codex (ChatGPT)", skip_backoff, old_cache.as_ref(), || self.fetch_codex_quota()));
            let j_claude = s.spawn(|| self.fetch_one("claude", "Claude Pro", skip_backoff, old_cache.as_ref(), || self.fetch_claude_quota()));
            let j_ag = s.spawn(|| self.fetch_one("antigravity", "Antigravity (Google AI)", skip_backoff, old_cache.as_ref(), || fetch_antigravity_quota(&self.local_appdata)));
            let old = old_cache.as_ref();
            let more: Vec<_> = crate::quota_more::signed_in(&self.user).into_iter().map(|(id, name, ask)| s.spawn(move || self.fetch_one(id, name, skip_backoff, old, ask))).collect();
            let mut out = vec![
                j_codex.join().unwrap_or_else(|_| json!({"id": "codex", "name": "Codex (ChatGPT)", "status": "error", "note": "采集线程异常"})),
                j_claude.join().unwrap_or_else(|_| json!({"id": "claude", "name": "Claude Pro", "status": "error", "note": "采集线程异常"})),
                j_ag.join().unwrap_or_else(|_| json!({"id": "antigravity", "name": "Antigravity (Google AI)", "status": "error", "note": "采集线程异常"})),
            ];
            out.extend(more.into_iter().filter_map(|j| j.join().ok()).filter(|v| v["status"] != "no_plan"));
            out
        });

        let now = unix_now_f64();
        let mut retry_times = old_cache
            .as_ref()
            .and_then(|c| c.get("retry_times").and_then(Value::as_object))
            .cloned()
            .unwrap_or_default();
        for src in &sources {
            if src["status"].as_str() == Some("rate_limited") {
                if let Some(id) = src["id"].as_str() {
                    retry_times.insert(id.to_owned(), json!(now + RATE_LIMIT_BACKOFF_SECS));
                }
            }
        }

        json!({
            "ok": true,
            "generated_at": Utc::now().to_rfc3339(),
            "sources": sources,
            "retry_times": retry_times,
        })
    }

    fn fetch_one<F>(&self, id: &str, name: &str, skip_backoff: bool, old_cache: Option<&Value>, f: F) -> Value
    where
        F: FnOnce() -> Value,
    {
        if !skip_backoff && !should_retry_source(id, old_cache) {
            if let Some(arr) = old_cache.and_then(|c| c["sources"].as_array()) {
                if let Some(old_src) = arr.iter().find(|s| s["id"].as_str() == Some(id)) {
                    let mut cloned = old_src.clone();
                    let note = cloned["note"].as_str().unwrap_or("");
                    let next_note = format!("{note} (退避中，返回旧数据)").trim().to_owned();
                    cloned["note"] = Value::String(next_note);
                    return cloned;
                }
            }
            return json!({
                "id": id,
                "name": name,
                "status": "rate_limited",
                "note": "退避期内",
            });
        }
        let mut data = f();
        data["id"] = Value::String(id.to_owned());
        data["name"] = Value::String(name.to_owned());
        data
    }

    fn codex_auth_path(&self) -> PathBuf {
        let custom = self.load_path_map()["codex"].as_str().unwrap_or("").to_owned();
        let expanded = expand_custom_path(&custom, &self.user);
        if let Some(p) = expanded {
            let low = p.to_string_lossy().to_lowercase();
            if p.is_dir() || !low.ends_with(".json") {
                return p.join("auth.json");
            }
            return p;
        }
        self.found_codex().unwrap_or_else(|| crate::homes::codex(&self.user).swap_remove(0).join("auth.json"))
    }

    /// Sign-in files found without a custom path. Codex's own home wins, then other accounts' homes.
    fn found_codex(&self) -> Option<PathBuf> {
        crate::homes::codex(&self.user).into_iter().map(|d| d.join("auth.json")).find(|p| p.is_file())
    }

    /// Paths only: tells the settings page what is used while its fields are empty.
    fn detected(&self) -> Value {
        let claude = crate::homes::claude(&self.user).into_iter().map(|d| d.join(".credentials.json")).find(|p| p.is_file())
            .or_else(|| claude_electron_cache_dirs(&self.local_appdata, &self.appdata).into_iter().next());
        let show = |p: Option<PathBuf>| p.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        json!({"codex": show(self.found_codex()), "claude": show(claude)})
    }

    fn fetch_codex_quota(&self) -> Value {
        let custom_set = !self.load_path_map()["codex"].as_str().unwrap_or("").is_empty();
        let auth_path = self.codex_auth_path();
        if !auth_path.exists() {
            return json!({
                "status": "no_credential",
                "note": if custom_set { "自定义 Codex 凭据路径不存在" } else { "未找到 Codex 凭据文件" },
            });
        }
        let raw_str = match fs::read_to_string(&auth_path) {
            Ok(s) => s,
            Err(e) => return json!({"status": "error", "note": format!("读取凭据失败: {e}")}),
        };
        let auth: Value = match serde_json::from_str(&raw_str) {
            Ok(v) => v,
            Err(e) => return json!({"status": "error", "note": format!("读取凭据失败: {e}")}),
        };
        let token = auth["tokens"]["access_token"].as_str().unwrap_or("");
        let account_id = auth["tokens"]["account_id"].as_str().unwrap_or("");
        if token.is_empty() {
            return json!({"status": "no_credential", "note": "Codex 凭据缺少 access_token"});
        }

        let url = env_non_empty("XY_QUOTA_CODEX_URL").unwrap_or_else(|| DEFAULT_CODEX_USAGE_URL.to_owned());
        let bearer = format!("Bearer {token}");
        let mut headers = vec![
            ("Authorization", bearer.as_str()),
            ("Accept", "application/json"),
            ("originator", "Codex Desktop"),
            ("OAI-Product-Sku", "CODEX"),
        ];
        if !account_id.is_empty() {
            headers.push(("ChatGPT-Account-Id", account_id));
        }

        let data = match http_get_json(&url, &headers, "Codex", 12_000) {
            Ok(v) => v,
            Err(err_val) => return err_val,
        };

        let plan = data["plan_type"].as_str().unwrap_or("");
        let rl = &data["rate_limit"];
        let five_h = &rl["primary_window"];
        let weekly = &rl["secondary_window"];

        let mut windows = Map::new();
        if five_h["limit_window_seconds"].as_i64() == Some(18000) {
            let used = five_h["used_percent"].as_f64().unwrap_or(0.0);
            let reset_at = five_h["reset_at"].as_i64();
            windows.insert(
                "five_hour".into(),
                json!({
                    "remaining_percent": (100.0 - used).max(0.0),
                    "used_percent": used,
                    "resets_at": reset_at.and_then(epoch_iso),
                    "resets_at_epoch": reset_at,
                }),
            );
        }
        if weekly["limit_window_seconds"].as_i64() == Some(604800) {
            let used = weekly["used_percent"].as_f64().unwrap_or(0.0);
            let reset_at = weekly["reset_at"].as_i64();
            windows.insert(
                "weekly".into(),
                json!({
                    "remaining_percent": (100.0 - used).max(0.0),
                    "used_percent": used,
                    "resets_at": reset_at.and_then(epoch_iso),
                    "resets_at_epoch": reset_at,
                }),
            );
        }

        let rc = &data["rate_limit_reset_credits"];
        let reset_credits = if !rc["available_count"].is_null() {
            let expires = if rc["expires_at"].is_array() { rc["expires_at"].clone() } else { json!([]) };
            json!({"count": rc["available_count"], "expires_at": expires})
        } else {
            Value::Null
        };

        json!({
            "status": "ok",
            "plan": plan,
            "windows": if windows.is_empty() { Value::Null } else { Value::Object(windows) },
            "reset_credits": reset_credits,
            "updated_at": Utc::now().to_rfc3339(),
        })
    }

    /// Every sign-in found, those not past their end first. One client renews only its own, so an old file of Claude
    /// Code must not hide the sign-in Claude Desktop keeps fresh.
    fn claude_credentials(&self) -> Vec<SignIn> {
        let custom_raw = self.load_path_map()["claude"].as_str().unwrap_or("").to_owned();
        let mut out: Vec<SignIn> = if let Some(custom) = expand_custom_path(&custom_raw, &self.user) {
            claude_credential_from_custom(&custom).into_iter().collect()
        } else {
            let files = crate::homes::claude(&self.user).into_iter().filter_map(|h| read_claude_credentials_file(&h.join(".credentials.json")));
            files.chain(claude_electron_cache_dirs(&self.local_appdata, &self.appdata).iter().filter_map(|d| read_claude_electron_cache(d))).collect()
        };
        let mut seen = std::collections::HashSet::new();
        out.retain(|s| seen.insert(s.token.clone()));
        out.sort_by_key(|s| s.expired);
        out
    }

    fn fetch_claude_quota(&self) -> Value {
        let custom_set = !self.load_path_map()["claude"].as_str().unwrap_or("").is_empty();
        let found = self.claude_credentials();
        if found.is_empty() {
            return json!({
                "status": "no_credential",
                "note": if custom_set { "自定义 Claude 凭据路径未找到有效登录态" } else { "未找到 Claude 凭据" },
            });
        }
        let url = env_non_empty("XY_QUOTA_CLAUDE_URL").unwrap_or_else(|| DEFAULT_CLAUDE_USAGE_URL.to_owned());
        let mut answer = Err(json!({"status": "signed_out", "note": "Claude 登录已过期，打开 Claude 后会自动续期"}));
        let mut plan = String::new();
        // An expired token is not worth a request; one that is refused gives way to the next sign-in.
        for s in found.iter().filter(|s| !s.expired).take(4) {
            let bearer = format!("Bearer {}", s.token);
            let headers = [
                ("Authorization", bearer.as_str()),
                ("anthropic-beta", "oauth-2025-04-20"),
                ("User-Agent", "claude-code/2.1.286"),
            ];
            answer = http_get_json(&url, &headers, "Claude", 12_000);
            plan = s.plan.clone();
            if !matches!(&answer, Err(e) if e["status"] == "signed_out") {
                break;
            }
        }
        let data = match answer {
            Ok(v) => v,
            Err(e) => return e,
        };

        let mut windows = Map::new();
        for (src_key, dst_key) in [("five_hour", "five_hour"), ("seven_day", "weekly")] {
            let src = &data[src_key];
            if py::truthy(src) && src.is_object() {
                let util = src["utilization"].as_f64().unwrap_or(0.0);
                let reset_str = src["resets_at"].as_str();
                let epoch = reset_str.and_then(|s| DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp()));
                windows.insert(
                    dst_key.into(),
                    json!({
                        "remaining_percent": (100.0 - util).max(0.0),
                        "used_percent": util,
                        "resets_at": reset_str,
                        "resets_at_epoch": epoch,
                    }),
                );
            }
        }

        json!({
            "status": "ok",
            "plan": plan,
            "windows": if windows.is_empty() { Value::Null } else { Value::Object(windows) },
            "updated_at": Utc::now().to_rfc3339(),
        })
    }
}

fn fetch_antigravity_quota(local_appdata: &Path) -> Value {
    if let Some(payload) = antigravity_switcher::get_ls_quota_summary(5_000) {
        if let Some(groups) = parse_ag_groups(&payload["groups"]) {
            if let Some(gemini_windows) = groups.get("gemini") {
                return json!({
                    "status": "ok",
                    "plan": "Google AI Pro",
                    "windows": gemini_windows,
                    "groups": groups,
                    "updated_at": Utc::now().to_rfc3339(),
                });
            }
        }
    }

    let Some(mut raw_cred) = antigravity_switcher::read_raw_credential() else {
        return json!({"status": "not_running", "note": "IDE 未运行且缓存 token 不可用"});
    };
    let is_uni = antigravity_switcher::is_unified_cred(&raw_cred);

    let mut bundle = if is_uni && antigravity_switcher::find_agy_bin(local_appdata).is_some() {
        antigravity_switcher::fetch_quota_via_agy_cli(local_appdata, &raw_cred, "active").0
    } else {
        None
    };

    if bundle.is_none() {
        if !is_uni {
            if let Some(refreshed) = antigravity_switcher::refresh_credential_if_needed(&raw_cred, 5) {
                raw_cred = refreshed;
                let _ = antigravity_switcher::write_raw_credential(&raw_cred);
            }
        }

        let mut access_token = raw_cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
        let refresh_token = raw_cred["token"]["refresh_token"].as_str().unwrap_or("").to_owned();

        if access_token.is_empty() && !refresh_token.is_empty() {
            let ex = antigravity_switcher::exchange_rt_for_tokens_mode(&refresh_token, is_uni);
            if ex["ok"].as_bool() == Some(true) && ex["credential"].is_object() {
                raw_cred = ex["credential"].clone();
                if !is_uni {
                    let _ = antigravity_switcher::write_raw_credential(&raw_cred);
                }
                access_token = raw_cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
            }
        }

        if access_token.is_empty() {
            return json!({"status": "not_running", "note": "IDE 未运行且缓存 token 不可用"});
        }

        bundle = antigravity_switcher::fetch_remote_quota_for_token(&access_token, 1);
        if bundle.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(401) && !refresh_token.is_empty() {
            let ex = antigravity_switcher::exchange_rt_for_tokens_mode(&refresh_token, is_uni);
            if ex["ok"].as_bool() == Some(true) && ex["credential"].is_object() {
                raw_cred = ex["credential"].clone();
                if !is_uni {
                    let _ = antigravity_switcher::write_raw_credential(&raw_cred);
                }
                access_token = raw_cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
                bundle = antigravity_switcher::fetch_remote_quota_for_token(&access_token, 1);
            }
        }
    }

    if let Some(ref b) = bundle {
        if let Some(code) = b["_error_code"].as_i64() {
            if matches!(code, 401 | 403) {
                return json!({"status": "signed_out", "note": format!("Antigravity 授权受限 (HTTP {code})")});
            }
            return json!({"status": "error", "note": format!("HTTP {code}")});
        }
        let parsed = antigravity_switcher::parse_quota_summary(b);
        let mut gemini_windows = Map::new();
        for (src_key, dst_key) in [("gemini_5h", "five_hour"), ("gemini_weekly", "weekly")] {
            if let Some(pct) = parsed[format!("{src_key}_pct")].as_f64() {
                gemini_windows.insert(
                    dst_key.into(),
                    json!({
                        "remaining_percent": pct,
                        "used_percent": py::round((100.0 - pct).max(0.0), 1),
                        "resets_at": parsed[format!("{src_key}_reset")],
                        "resets_at_epoch": parsed[format!("{src_key}_reset_epoch")],
                    }),
                );
            }
        }
        if !gemini_windows.is_empty() {
            let tier_id = parsed["tier"].as_str().unwrap_or("").to_lowercase();
            let plan_name = if tier_id.contains("free") {
                "Free"
            } else if tier_id.contains("ultra") {
                "Google AI Ultra"
            } else {
                "Google AI Pro"
            };
            return json!({
                "status": "ok",
                "plan": plan_name,
                "windows": gemini_windows,
                "groups": {"gemini": gemini_windows},
                "updated_at": Utc::now().to_rfc3339(),
            });
        }
        return json!({"status": "error", "note": "上游未下发 Gemini 额度窗口"});
    }

    json!({"status": "error", "note": "远程接口均失败"})
}

fn parse_ag_groups(groups: &Value) -> Option<Map<String, Value>> {
    let arr = groups.as_array()?;
    let mut result = Map::new();
    for g in arr {
        let name = g["displayName"].as_str().unwrap_or("");
        if !name.to_lowercase().contains("gemini") {
            continue;
        }
        let mut windows = Map::new();
        if let Some(buckets) = g["buckets"].as_array() {
            for b in buckets {
                let Some(frac) = b["remainingFraction"].as_f64() else { continue };
                let wval = b["window"].as_str().unwrap_or("");
                let dname = b["displayName"].as_str().unwrap_or("").to_lowercase();
                let wkey = if wval.contains("FIVE_HOUR") || dname.contains("five") || dname.contains("5h") || dname.contains("session") {
                    Some("five_hour")
                } else if wval.contains("WEEKLY") || dname.contains("week") {
                    Some("weekly")
                } else {
                    None
                };
                if let Some(k) = wkey {
                    let (iso, epoch) = parse_ag_reset_time(&b["resetTime"]);
                    windows.insert(
                        k.into(),
                        json!({
                            "remaining_percent": frac * 100.0,
                            "used_percent": (1.0 - frac) * 100.0,
                            "resets_at": iso,
                            "resets_at_epoch": epoch,
                        }),
                    );
                }
            }
        }
        if !windows.is_empty() {
            result.insert("gemini".into(), Value::Object(windows));
        }
    }
    (!result.is_empty()).then_some(result)
}

fn parse_ag_reset_time(rt: &Value) -> (Value, Value) {
    if let Some(s) = rt.as_str() {
        if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
            return (Value::String(s.to_owned()), json!(dt.timestamp()));
        }
        return (Value::Null, Value::Null);
    }
    if let Some(secs) = rt.get("seconds").and_then(|v| v.as_i64().or_else(|| v.as_str()?.parse().ok())) {
        return (epoch_iso(secs).map(Value::String).unwrap_or(Value::Null), json!(secs));
    }
    (Value::Null, Value::Null)
}

#[derive(Clone, Debug, PartialEq)]
pub struct SignIn { token: String, plan: String, expired: bool }

/// Milliseconds as a number or text; without a time the sign-in counts as valid.
fn is_past(v: &Value) -> bool {
    v.as_f64().or_else(|| v.as_str()?.parse().ok()).is_some_and(|n| n > 0.0 && n <= unix_now_f64() * 1000.0)
}

fn read_claude_credentials_file(path: &Path) -> Option<SignIn> {
    let raw = fs::read_to_string(path).ok()?;
    let creds: Value = serde_json::from_str(&raw).ok()?;
    let oauth = creds.get("claudeAiOauth").filter(|v| v.is_object())?;
    let token = oauth["accessToken"].as_str().filter(|s| !s.is_empty())?;
    let plan = oauth["subscriptionType"].as_str().filter(|s| !s.is_empty()).unwrap_or("pro");
    Some(SignIn { token: token.to_owned(), plan: plan.to_owned(), expired: is_past(&oauth["expiresAt"]) })
}

fn claude_credential_from_custom(custom: &Path) -> Option<SignIn> {
    if custom.is_dir() {
        if let Some(r) = read_claude_credentials_file(&custom.join(".credentials.json")) {
            return Some(r);
        }
        let nested = custom.join(".claude");
        if nested.is_dir() {
            if let Some(r) = read_claude_credentials_file(&nested.join(".credentials.json")) {
                return Some(r);
            }
        }
        if let Some(r) = read_claude_electron_cache(custom) {
            return Some(r);
        }
        let mut children: Vec<(i64, PathBuf)> = fs::read_dir(custom)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_dir() && p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("claude_")))
            .map(|p| (mtime_nanos(&p.join("config.json")), p))
            .collect();
        children.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, child) in children {
            if let Some(r) = read_claude_electron_cache(&child) {
                return Some(r);
            }
        }
        return None;
    }
    if custom.is_file() {
        if let Some(r) = read_claude_credentials_file(custom) {
            return Some(r);
        }
        let name = custom.file_name().and_then(|n| n.to_str()).unwrap_or("").to_lowercase();
        if matches!(name.as_str(), "config.json" | "local state") {
            return custom.parent().and_then(read_claude_electron_cache);
        }
    }
    None
}

fn claude_electron_cache_dirs(local_appdata: &Path, appdata: &Path) -> Vec<PathBuf> {
    let mut cands = Vec::new();
    let claude_data = local_appdata.join("Claude-Data");
    if let Ok(rd) = fs::read_dir(&claude_data) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("claude_") {
                cands.push(e.path());
            }
        }
    }
    let packages = local_appdata.join("Packages");
    if let Ok(rd) = fs::read_dir(&packages) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with("Claude_") {
                cands.push(e.path().join("LocalCache").join("Roaming").join("Claude"));
            }
        }
    }
    cands.push(appdata.join("Claude"));

    let mut valid: Vec<(i64, PathBuf)> = Vec::new();
    let mut seen = Vec::<String>::new();
    for d in cands {
        let key = d.to_string_lossy().to_lowercase();
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        let ls = d.join("Local State");
        let cfg = d.join("config.json");
        if ls.exists() && cfg.exists() {
            valid.push((mtime_nanos(&cfg), d));
        }
    }
    valid.sort_by(|a, b| b.0.cmp(&a.0));
    valid.into_iter().map(|(_, d)| d).collect()
}

fn read_claude_electron_cache(cache_dir: &Path) -> Option<SignIn> {
    let ls_raw = fs::read_to_string(cache_dir.join("Local State")).ok()?;
    let ls: Value = serde_json::from_str(&ls_raw).ok()?;
    let enc_b64 = ls["os_crypt"]["encrypted_key"].as_str().filter(|s| !s.is_empty())?;
    let enc_key = base64::engine::general_purpose::STANDARD.decode(enc_b64).ok()?;
    let dpapi_blob = enc_key.strip_prefix(b"DPAPI")?;
    let aes_key = dpapi_unprotect(dpapi_blob)?;

    let cfg_raw = fs::read_to_string(cache_dir.join("config.json")).ok()?;
    let cfg: Value = serde_json::from_str(&cfg_raw).ok()?;
    let tok_b64 = cfg["oauth:tokenCacheV2"].as_str().filter(|s| !s.is_empty())?;
    let raw_blob = base64::engine::general_purpose::STANDARD.decode(tok_b64).ok()?;
    let v10 = raw_blob.strip_prefix(b"v10")?;
    if v10.len() < 12 + 16 {
        return None;
    }
    let (nonce, rest) = v10.split_at(12);
    let (ct, tag) = rest.split_at(rest.len() - 16);
    let plaintext = aes_gcm_decrypt(&aes_key, nonce, ct, tag)?;
    let tokens: Value = serde_json::from_slice(&plaintext).ok()?;
    pick_claude_oauth_entry(&tokens)
}

pub fn pick_claude_oauth_entry(tokens: &Value) -> Option<SignIn> {
    let obj = tokens.as_object()?;
    for scope in ["claude_code", "profile"] {
        let mut fallback = None;
        for (cache_key, entry) in obj {
            if !entry.is_object() || !cache_key.contains(scope) {
                continue;
            }
            let Some(token) = entry["token"].as_str().filter(|s| !s.is_empty()) else { continue };
            let plan = entry["subscriptionType"].as_str().filter(|s| !s.is_empty()).unwrap_or("pro");
            let found = SignIn { token: token.to_owned(), plan: plan.to_owned(), expired: is_past(&entry["expiresAt"]) };
            if !found.expired {
                return Some(found);
            }
            fallback.get_or_insert(found);
        }
        if fallback.is_some() {
            return fallback;
        }
    }
    None
}

pub(crate) fn dpapi_protect(input: &[u8], desc: &str) -> Option<Vec<u8>> {
    let in_blob = DataBlob {
        cb_data: input.len() as u32,
        pb_data: input.as_ptr().cast_mut(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: null_mut(),
    };
    let desc_wide: Vec<u16> = desc.encode_utf16().chain([0]).collect();
    unsafe {
        if CryptProtectData(
            &in_blob,
            desc_wide.as_ptr(),
            null(),
            null_mut(),
            null_mut(),
            0,
            &mut out_blob,
        ) == 0
        {
            return None;
        }
        let res = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec();
        LocalFree(out_blob.pb_data.cast());
        Some(res)
    }
}

pub(crate) fn dpapi_unprotect(input: &[u8]) -> Option<Vec<u8>> {
    if input.is_empty() {
        return None;
    }
    let in_blob = DataBlob {
        cb_data: input.len() as u32,
        pb_data: input.as_ptr().cast_mut(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: null_mut(),
    };
    unsafe {
        if CryptUnprotectData(&in_blob, null_mut(), null(), null_mut(), null_mut(), 0, &mut out_blob) == 0 {
            return None;
        }
        let res = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec();
        LocalFree(out_blob.pb_data.cast());
        Some(res)
    }
}

pub(crate) fn aes_gcm_decrypt(key: &[u8], nonce: &[u8], ciphertext: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    unsafe {
        let mut alg: BCRYPT_ALG_HANDLE = null_mut();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, null(), 0) != 0 {
            return None;
        }
        let alg = AlgHandle(alg);

        let gcm_wide: Vec<u16> = "ChainingModeGCM\0".encode_utf16().collect();
        if BCryptSetProperty(alg.0, BCRYPT_CHAINING_MODE, gcm_wide.as_ptr().cast(), (gcm_wide.len() * 2) as u32, 0) != 0 {
            return None;
        }

        let mut obj_len = 0u32;
        let mut got = 0u32;
        if BCryptGetProperty(alg.0, BCRYPT_OBJECT_LENGTH, (&raw mut obj_len).cast(), 4, &mut got, 0) != 0 {
            return None;
        }
        let mut key_obj = vec![0u8; obj_len as usize];
        let mut key_h: BCRYPT_KEY_HANDLE = null_mut();
        if BCryptGenerateSymmetricKey(alg.0, &mut key_h, key_obj.as_mut_ptr(), obj_len, key.as_ptr(), key.len() as u32, 0) != 0 {
            return None;
        }
        let key_h = KeyHandle(key_h);

        let mut auth_info: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO = std::mem::zeroed();
        auth_info.cbSize = std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
        auth_info.dwInfoVersion = 1;
        auth_info.pbNonce = nonce.as_ptr().cast_mut();
        auth_info.cbNonce = nonce.len() as u32;
        auth_info.pbTag = tag.as_ptr().cast_mut();
        auth_info.cbTag = tag.len() as u32;

        let mut out = vec![0u8; ciphertext.len()];
        let mut written = 0u32;
        let st = BCryptDecrypt(
            key_h.0,
            ciphertext.as_ptr(),
            ciphertext.len() as u32,
            (&raw const auth_info).cast(),
            null_mut(),
            0,
            out.as_mut_ptr(),
            out.len() as u32,
            &mut written,
            0,
        );
        if st != 0 {
            return None;
        }
        out.truncate(written as usize);
        Some(out)
    }
}

pub(crate) fn aes_gcm_encrypt(key: &[u8], nonce: &[u8], pt: &[u8]) -> Option<(Vec<u8>, [u8; 16])> {
    unsafe {
        let mut alg: BCRYPT_ALG_HANDLE = null_mut();
        if BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_AES_ALGORITHM, null(), 0) != 0 {
            return None;
        }
        let alg = AlgHandle(alg);

        let gcm_wide: Vec<u16> = "ChainingModeGCM\0".encode_utf16().collect();
        if BCryptSetProperty(alg.0, BCRYPT_CHAINING_MODE, gcm_wide.as_ptr().cast(), (gcm_wide.len() * 2) as u32, 0) != 0 {
            return None;
        }

        let mut obj_len = 0u32;
        let mut got = 0u32;
        if BCryptGetProperty(alg.0, BCRYPT_OBJECT_LENGTH, (&raw mut obj_len).cast(), 4, &mut got, 0) != 0 {
            return None;
        }
        let mut key_obj = vec![0u8; obj_len as usize];
        let mut key_h: BCRYPT_KEY_HANDLE = null_mut();
        if BCryptGenerateSymmetricKey(alg.0, &mut key_h, key_obj.as_mut_ptr(), obj_len, key.as_ptr(), key.len() as u32, 0) != 0 {
            return None;
        }
        let key_h = KeyHandle(key_h);

        let mut tag = [0u8; 16];
        let mut auth_info: BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO = std::mem::zeroed();
        auth_info.cbSize = std::mem::size_of::<BCRYPT_AUTHENTICATED_CIPHER_MODE_INFO>() as u32;
        auth_info.dwInfoVersion = 1;
        auth_info.pbNonce = nonce.as_ptr().cast_mut();
        auth_info.cbNonce = nonce.len() as u32;
        auth_info.pbTag = tag.as_mut_ptr();
        auth_info.cbTag = tag.len() as u32;

        let mut ct = vec![0u8; pt.len()];
        let mut written = 0u32;
        let st = BCryptEncrypt(
            key_h.0,
            pt.as_ptr(),
            pt.len() as u32,
            (&raw const auth_info).cast(),
            null_mut(),
            0,
            ct.as_mut_ptr(),
            ct.len() as u32,
            &mut written,
            0,
        );
        if st != 0 {
            return None;
        }
        ct.truncate(written as usize);
        Some((ct, tag))
    }
}

pub(crate) fn random_bytes(buf: &mut [u8]) -> Result<(), String> {
    if buf.is_empty() {
        return Ok(());
    }
    let st = unsafe {
        BCryptGenRandom(
            null_mut(),
            buf.as_mut_ptr(),
            buf.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if st != 0 {
        Err(format!("BCryptGenRandom failed: 0x{st:08x}"))
    } else {
        Ok(())
    }
}

pub(crate) fn http_get_json(url: &str, headers: &[(&str, &str)], label: &str, timeout_ms: i32) -> Result<Value, Value> {
    let mut last_err = String::new();
    for attempt in 0..=1 {
        let req = https::Request {
            url,
            headers,
            body: None,
            timeout_ms,
            proxy: !is_loopback_url(url),
        };
        match https::send_full(&req, 4 << 20) {
            Ok(ans) if ans.status == 200 => {
                return serde_json::from_slice::<Value>(&ans.body)
                    .map_err(|e| json!({"status": "error", "note": py::head(&e.to_string(), 120)}));
            }
            Ok(ans) if matches!(ans.status, 401 | 403) => {
                return Err(json!({"status": "signed_out", "note": format!("{label} 授权失败 (HTTP {})", ans.status)}));
            }
            Ok(ans) if ans.status == 429 => {
                return Err(json!({"status": "rate_limited", "note": format!("{label} 请求受限 (HTTP 429)")}));
            }
            Ok(ans) => {
                return Err(json!({"status": "error", "note": format!("HTTP {}", ans.status)}));
            }
            Err(e) => {
                last_err = e.to_string();
                if attempt == 0 {
                    std::thread::sleep(Duration::from_millis(300));
                }
            }
        }
    }
    Err(json!({"status": "error", "note": py::head(&last_err, 120)}))
}

fn should_retry_source(id: &str, old_cache: Option<&Value>) -> bool {
    let Some(c) = old_cache else { return true };
    let next_retry = c["retry_times"][id].as_f64().unwrap_or(0.0);
    unix_now_f64() >= next_retry
}

fn expand_home(raw: &str, user: &Path) -> PathBuf {
    let s = raw.trim();
    if s == "~" {
        return user.to_path_buf();
    }
    if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        return user.join(rest);
    }
    PathBuf::from(s)
}

fn expand_custom_path(raw: &str, user: &Path) -> Option<PathBuf> {
    let s = raw.trim().trim_matches('"').trim_matches('\'').trim();
    if s.is_empty() {
        return None;
    }
    let mut expanded = String::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '%' {
            if let Some(end_rel) = chars[i + 1..].iter().position(|c| *c == '%') {
                let var: String = chars[i + 1..i + 1 + end_rel].iter().collect();
                if let Ok(val) = std::env::var(&var) {
                    expanded.push_str(&val);
                } else {
                    expanded.push('%');
                    expanded.push_str(&var);
                    expanded.push('%');
                }
                i = i + 1 + end_rel + 1;
                continue;
            }
        }
        expanded.push(chars[i]);
        i += 1;
    }
    Some(expand_home(&expanded, user))
}

fn epoch_iso(epoch: i64) -> Option<String> {
    Utc.timestamp_opt(epoch, 0).single().map(|d| d.to_rfc3339())
}

fn mtime_nanos(path: &Path) -> i64 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64 * 1_000_000_000 + d.subsec_nanos() as i64)
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn is_loopback_url(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let name = match host.rsplit_once(':') { Some((n, _)) if !n.ends_with(']') => n, _ => host };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

fn unix_now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_256_gcm_roundtrip_and_oauth_entry_pick() {
        let key = [0x42u8; 32];
        let nonce = [0x11u8; 12];
        let msg = br#"{"acct:1:claude_code":{"token":"sk-ant-ok","expiresAt":9999999999999,"subscriptionType":"max"}}"#;
        let (ct, tag) = aes_gcm_encrypt(&key, &nonce, msg).expect("gcm encrypt");
        let pt = aes_gcm_decrypt(&key, &nonce, &ct, &tag).expect("gcm decrypt");
        assert_eq!(pt, msg);
        // Tampered tag fails authentication cleanly.
        let mut bad_tag = tag;
        bad_tag[0] ^= 0xff;
        assert!(aes_gcm_decrypt(&key, &nonce, &ct, &bad_tag).is_none());

        let parsed: Value = serde_json::from_slice(&pt).unwrap();
        assert_eq!(pick_claude_oauth_entry(&parsed), Some(SignIn { token: "sk-ant-ok".into(), plan: "max".into(), expired: false }));
    }

    #[test]
    fn backoff_and_ag_group_parsing() {
        let now = unix_now_f64();
        let cache = json!({
            "retry_times": {"codex": now + 200.0, "claude": now - 10.0}
        });
        assert!(!should_retry_source("codex", Some(&cache)));
        assert!(should_retry_source("claude", Some(&cache)));

        let groups = json!([{
            "displayName": "Gemini Models",
            "buckets": [
                {"window": "FIVE_HOUR", "remainingFraction": 0.75, "resetTime": "2026-12-25T10:00:00Z"},
                {"displayName": "weekly", "remainingFraction": 0.5, "resetTime": {"seconds": 1798675200}}
            ]
        }, {
            "displayName": "Claude and GPT models",
            "buckets": [{"window": "FIVE_HOUR", "remainingFraction": 0.2}]
        }]);
        let parsed = parse_ag_groups(&groups).unwrap();
        assert!(parsed.get("gemini").is_some());
        assert_eq!(parsed["gemini"]["five_hour"]["remaining_percent"], 75.0);
        assert_eq!(parsed["gemini"]["weekly"]["resets_at_epoch"], 1798675200);
    }

    #[test]
    fn dpapi_protect_unprotect_roundtrip() {
        let msg = b"a6sk_test_secret_1234567890";
        let enc = dpapi_protect(msg, "XiaoyuToolbox A6").expect("dpapi protect");
        let dec = dpapi_unprotect(&enc).expect("dpapi unprotect");
        assert_eq!(dec, msg);
    }
}
