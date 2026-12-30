//! Antigravity multi-account matrix, Windows Credential Manager store, OAuth refresh, and anti-risk quota engine (`antigravity_switcher.py`).
use crate::{common, https, py};
use base64::Engine as _;
use chrono::{DateTime, Local, SecondsFormat, TimeDelta, Utc};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    ffi::c_void,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    ptr::null_mut,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const DETACHED_PROCESS: u32 = 0x0000_0008;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

const TARGET_CREDENTIAL: &str = "gemini:antigravity";
const CRED_USER: &str = "antigravity";
const TARGET_CREDENTIAL_UNIFIED: &str = "gemini:antigravity-unified";
const CRED_USER_UNIFIED: &str = "antigravity-unified";
const CRED_TYPE_GENERIC: u32 = 1;
const CRED_PERSIST_LOCAL_MACHINE: u32 = 2;

const CLIENT_ID_HEX: &str = "6b6a6d6b6a6a6c6a6c6a6f636b772e3732292933346832686b3639283f68696f2c2e35363530326e3d6e6a693f2a743b2a2a29743d35353d363f2f293f283935342e3f342e74393537";
const CLIENT_SECRET_HEX: &str = "1d1519090a0277116f621c0d086e626c163e16106b371618622902196e206c2b1e1b3c";
const DEFAULT_TOKEN_ENDPOINT: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_USERINFO_ENDPOINT: &str = "https://www.googleapis.com/oauth2/v2/userinfo";
const DEFAULT_CLOUDCODE_BASES: [&str; 1] = [
    "https://daily-cloudcode-pa.googleapis.com",
];

const AG_USER_AGENT: &str = "antigravity/2.36.0";
const QUOTA_CACHE_TTL: f64 = 300.0;
const BREAKER_403_TTL: f64 = 1800.0;
const QUOTA_SCHEMA: i64 = 2;

#[repr(C)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[repr(C)]
struct CredentialW {
    flags: u32,
    cred_type: u32,
    target_name: *mut u16,
    comment: *mut u16,
    last_written: FileTime,
    credential_blob_size: u32,
    credential_blob: *mut u8,
    persist: u32,
    attribute_count: u32,
    attributes: *mut c_void,
    target_alias: *mut u16,
    user_name: *mut u16,
}

#[link(name = "advapi32")]
extern "system" {
    fn CredReadW(target_name: *const u16, cred_type: u32, flags: u32, credential: *mut *mut CredentialW) -> i32;
    fn CredWriteW(credential: *const CredentialW, flags: u32) -> i32;
    fn CredDeleteW(target_name: *const u16, cred_type: u32, flags: u32) -> i32;
    fn CredFree(buffer: *mut c_void);
}

#[derive(Default)]
struct QuotaState {
    loaded: bool,
    quotas: HashMap<String, (f64, Value)>,
    blocked: HashMap<String, (f64, String)>,
}

pub struct Antigravity {
    data_dir: PathBuf,
    user: PathBuf,
    local_appdata: PathBuf,
    io_lock: Mutex<()>,
    quota_lock: Mutex<QuotaState>,
    userinfo_cache: Mutex<HashMap<String, (f64, String)>>,
}

impl Antigravity {
    pub fn new(data_dir: &Path, user: &Path, local_appdata: &Path) -> Self {
        Self {
            data_dir: data_dir.to_path_buf(),
            user: user.to_path_buf(),
            local_appdata: local_appdata.to_path_buf(),
            io_lock: Mutex::new(()),
            quota_lock: Mutex::new(QuotaState::default()),
            userinfo_cache: Mutex::new(HashMap::new()),
        }
    }

    pub fn answer(&self, method: &str, path: &str, query_id: Option<&str>, force: bool, body: Value) -> (u16, Value) {
        let payload = match (method, path) {
            ("GET", "/api/antigravity/status") => self.status(true, force),
            ("GET", "/api/antigravity/quota") => self.quota(query_id.filter(|s| !s.is_empty()), force, true),
            ("GET", "/api/antigravity/quotas") => self.all_quotas(force, None),
            ("POST", "/api/antigravity/switch") => {
                let target = body["target"].as_str().unwrap_or("");
                let restart = body.get("restart").and_then(Value::as_bool).unwrap_or(true);
                self.switch_account(target, restart)
            }
            ("POST", "/api/antigravity/save_current") => {
                let name = body["name"].as_str().unwrap_or("");
                let pid = non_empty_str(&body["id"]);
                let notes = body["notes"].as_str().unwrap_or("");
                self.save_current_as_profile(name, pid, notes)
            }
            ("POST", "/api/antigravity/exchange_rt") => exchange_rt_for_tokens(body["rt"].as_str().unwrap_or("")),
            ("POST", "/api/antigravity/profile/save") => {
                let name = body["name"].as_str().unwrap_or("");
                let cred_val = if !body["credential"].is_null() {
                    &body["credential"]
                } else {
                    &body["auth_content"]
                };
                let pid = non_empty_str(&body["id"]);
                let notes = body["notes"].as_str().unwrap_or("");
                self.add_or_update_profile(name, cred_val, pid, notes)
            }
            ("POST", "/api/antigravity/profile/delete") => self.delete_profile(body["id"].as_str().unwrap_or("")),
            ("POST", "/api/antigravity/reorder") => self.reorder_profiles(&body["order"]),
            ("POST", "/api/antigravity/profile/move") => {
                let pid = body["id"].as_str().unwrap_or("");
                let dir = non_empty_str(&body["direction"]).unwrap_or("up");
                self.move_profile(pid, dir)
            }
            ("POST", "/api/antigravity/restart") => {
                kill_antigravity_clients();
                let launched = launch_antigravity_desktop(&self.local_appdata, &self.user);
                json!({
                    "ok": true,
                    "launched": launched,
                    "message": if launched { "Antigravity 客户端已重新启动" } else { "已停止进程" },
                })
            }
            _ => return (404, json!({"error": "not found"})),
        };
        // Sign-ins stay here; only what was just made from the user's own token goes back to be saved.
        (200, if path == "/api/antigravity/exchange_rt" { payload } else { py::without_secrets(payload) })
    }

    fn resolve_email_if_missing(&self, cred: &Value, info: &mut Value) {
        let cur = info["email"].as_str().unwrap_or("");
        if !is_placeholder_email(cur) {
            return;
        }
        if matches!(env_non_empty("XY_AG_NO_USERINFO").as_deref(), Some("1" | "true")) {
            return;
        }
        let access_token = non_empty_str(&cred["token"]["access_token"]).unwrap_or("");
        if access_token.is_empty()
            || access_token.starts_with("mock")
            || access_token.starts_with("tok_")
            || access_token == "acc_tok"
        {
            return;
        }
        let key = token_cache_key(access_token);
        let now = unix_now_f64();
        {
            let guard = self.userinfo_cache.lock().unwrap();
            if let Some((ts, email)) = guard.get(&key) {
                if now - *ts < 1800.0 && !is_placeholder_email(email) {
                    info["email"] = Value::String(email.clone());
                    return;
                }
            }
        }
        let url = userinfo_endpoint();
        let bearer = format!("Bearer {access_token}");
        let req = https::Request {
            url: &url,
            headers: &[("Authorization", &bearer)],
            body: None,
            timeout_ms: 5_000,
            proxy: !is_loopback_url(&url),
        };
        if let Ok(ans) = https::send_full(&req, 256 * 1024) {
            if ans.status == 200 {
                if let Ok(v) = serde_json::from_slice::<Value>(&ans.body) {
                    if let Some(email) = non_empty_str(&v["email"]).filter(|e| !is_placeholder_email(e)) {
                        self.userinfo_cache.lock().unwrap().insert(key, (now, email.to_owned()));
                        info["email"] = Value::String(email.to_owned());
                    }
                }
            }
        }
    }

    fn accounts_file(&self) -> PathBuf { self.data_dir.join("antigravity_accounts.json") }
    fn quota_cache_file(&self) -> PathBuf { self.data_dir.join("antigravity_quota_cache.json") }
    fn legacy_profiles_dir(&self) -> PathBuf { self.user.join(".gemini").join("antigravity_accounts").join("profiles") }

    fn load_profiles_data(&self) -> Value {
        let _g = self.io_lock.lock().unwrap();
        self.load_profiles_unlocked()
    }

    fn load_profiles_unlocked(&self) -> Value {
        if let Ok(raw) = fs::read_to_string(self.accounts_file()) {
            if let Ok(data) = serde_json::from_str::<Value>(&raw) {
                if data.is_object() && data.get("profiles").is_some_and(Value::is_array) {
                    return data;
                }
            }
        }

        let mut initial_profiles = Vec::new();
        let legacy = self.legacy_profiles_dir();
        if legacy.exists() {
            if let Ok(rd) = fs::read_dir(&legacy) {
                let mut files: Vec<PathBuf> = rd
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("json"))
                    .collect();
                files.sort();
                let now_iso = now_local_iso();
                for pfile in files {
                    if let Ok(raw) = fs::read_to_string(&pfile) {
                        if let Ok(pdata) = serde_json::from_str::<Value>(&raw) {
                            let stem = pfile.file_stem().and_then(|s| s.to_str()).unwrap_or("acc");
                            let pid = pdata["id"].as_str().filter(|s| !s.is_empty()).unwrap_or(stem);
                            let name = non_empty_str(&pdata["alias"])
                                .or_else(|| non_empty_str(&pdata["email"]))
                                .unwrap_or(pid);
                            let cred = if pdata["credential"].is_object() { pdata["credential"].clone() } else { json!({}) };
                            initial_profiles.push(json!({
                                "id": pid,
                                "name": name,
                                "email": pdata["email"].as_str().unwrap_or(""),
                                "notes": pdata["notes"].as_str().unwrap_or(""),
                                "credential": cred,
                                "added_at": pdata["addedAt"].as_str().filter(|s| !s.is_empty()).unwrap_or(&now_iso),
                                "last_used_at": pdata["lastUsedAt"].as_str().filter(|s| !s.is_empty()).unwrap_or(&now_iso),
                            }));
                        }
                    }
                }
            }
        }

        let res = json!({
            "active_profile_id": Value::Null,
            "profiles": initial_profiles,
        });
        self.save_profiles_unlocked(&res);
        res
    }

    fn save_profiles_unlocked(&self, data: &Value) -> bool {
        let Ok(bytes) = serde_json::to_vec_pretty(data) else { return false };
        py::replace_file(&self.accounts_file(), &bytes).is_ok()
    }

    fn ensure_disk_cache_loaded(&self) {
        let mut st = self.quota_lock.lock().unwrap();
        if st.loaded {
            return;
        }
        st.loaded = true;
        let Ok(raw_str) = fs::read_to_string(self.quota_cache_file()) else { return };
        let Ok(raw) = serde_json::from_str::<Value>(&raw_str) else { return };
        if !raw.is_object() {
            return;
        }
        if let Some(quotas) = raw["quotas"].as_object() {
            for (pid, entry) in quotas {
                if !entry["data"].is_object() {
                    continue;
                }
                let mut data = entry["data"].clone();
                if data["quota_schema"].as_i64() != Some(QUOTA_SCHEMA) {
                    let Some(raw_groups) = data.get("raw_groups").filter(|v| v.is_array()).cloned() else { continue };
                    let tier_id = data["tier"]
                        .as_str()
                        .or_else(|| data["summary"]["tier"].as_str())
                        .map(str::to_owned);
                    let mut synth = json!({"groups": raw_groups});
                    if let Some(t) = tier_id {
                        synth["tier_id"] = Value::String(t);
                    }
                    data["summary"] = parse_quota_summary(&synth);
                    data["quota_schema"] = json!(QUOTA_SCHEMA);
                }
                let summary = &data["summary"];
                if summary["gemini_5h_pct"].is_null() && summary["gemini_weekly_pct"].is_null() {
                    continue;
                }
                let ts = entry["ts"].as_f64().unwrap_or(0.0);
                st.quotas.entry(pid.clone()).or_insert((ts, data));
            }
        }
        let now = unix_now_f64();
        if let Some(blocked) = raw["blocked"].as_object() {
            for (pid, entry) in blocked {
                let until = entry["until"].as_f64().unwrap_or(0.0);
                if until > now {
                    let reason = entry["reason"].as_str().unwrap_or("HTTP 403").to_owned();
                    st.blocked.entry(pid.clone()).or_insert((until, reason));
                }
            }
        }
    }

    fn save_disk_cache(&self) {
        let payload = {
            let st = self.quota_lock.lock().unwrap();
            let now = unix_now_f64();
            let mut quotas = serde_json::Map::new();
            for (pid, (ts, data)) in &st.quotas {
                quotas.insert(pid.clone(), json!({"ts": ts, "data": data}));
            }
            let mut blocked = serde_json::Map::new();
            for (pid, (until, reason)) in &st.blocked {
                if *until > now {
                    blocked.insert(pid.clone(), json!({"until": until, "reason": reason}));
                }
            }
            json!({"quotas": quotas, "blocked": blocked})
        };
        if let Ok(bytes) = serde_json::to_vec(&payload) {
            let _ = py::replace_file(&self.quota_cache_file(), &bytes);
        }
    }

    fn clear_403_breaker(&self, pid: &str) {
        let existed = self.quota_lock.lock().unwrap().blocked.remove(pid).is_some();
        if existed {
            self.save_disk_cache();
        }
    }

    pub fn quota(&self, profile_id: Option<&str>, force: bool, allow_remote: bool) -> Value {
        self.ensure_disk_cache_loaded();
        let mut matrix = self.load_profiles_data();
        let mut target_idx: Option<usize> = None;
        let mut fallback_profile: Option<Value> = None;

        {
            let arr = matrix["profiles"].as_array().cloned().unwrap_or_default();
            if let Some(pid_q) = profile_id {
                let target_clean = pid_q.trim();
                let target_low = target_clean.to_lowercase();
                target_idx = arr.iter().position(|p| {
                    p["id"].as_str() == Some(target_clean)
                        || p["name"].as_str() == Some(target_clean)
                        || p["email"].as_str().unwrap_or("").to_lowercase() == target_low
                });
            } else {
                if let Some(aid) = matrix["active_profile_id"].as_str().filter(|s| !s.is_empty()) {
                    target_idx = arr.iter().position(|p| p["id"].as_str() == Some(aid));
                }
                if target_idx.is_none() {
                    if let Some((raw_cred, _)) = read_raw_credential_with_source(&self.user) {
                        let mut cinfo = parse_cred_info(&raw_cred);
                        self.resolve_email_if_missing(&raw_cred, &mut cinfo);
                        let email = cinfo["email"]
                            .as_str()
                            .filter(|s| !is_placeholder_email(s))
                            .unwrap_or("active")
                            .to_owned();
                        fallback_profile = Some(json!({
                            "id": "current_active",
                            "name": "当前活跃客户端",
                            "email": email,
                            "credential": raw_cred,
                        }));
                    }
                }
            }
        }

        let Some(mut target_profile) = target_idx
            .and_then(|i| matrix["profiles"].as_array().and_then(|a| a.get(i).cloned()))
            .or(fallback_profile)
            .filter(|p| p["credential"].is_object())
        else {
            return json!({"ok": false, "id": profile_id, "error": "未找到有效账号或凭据为空"});
        };

        let pid = target_profile["id"].as_str().unwrap_or("unknown").to_owned();
        let pname = target_profile["name"].clone();
        let pemail = target_profile["email"].clone();
        let now = unix_now_f64();

        let cached_entry: Option<(f64, Value)>;
        {
            let st = self.quota_lock.lock().unwrap();
            if let Some((until, reason)) = st.blocked.get(&pid) {
                if now < *until {
                    let remain_min = ((*until - now) / 60.0).floor().max(1.0) as i64;
                    return json!({
                        "ok": false,
                        "id": pid,
                        "name": pname,
                        "email": pemail,
                        "blocked": true,
                        "error": format!("403 熔断冷却中（剩 {remain_min}m）：{}", py::head(reason, 80)),
                        "updated_at_local": now_hms(),
                    });
                }
            }
            cached_entry = st.quotas.get(&pid).cloned();
        }

        if !force {
            if let Some((ts, ref res)) = cached_entry {
                if now - ts < QUOTA_CACHE_TTL {
                    return res.clone();
                }
            }
        }

        if !allow_remote {
            if let Some((_, mut stale_res)) = cached_entry {
                stale_res["stale"] = Value::Bool(true);
                return stale_res;
            }
            return json!({
                "ok": false,
                "id": pid,
                "name": pname,
                "email": pemail,
                "not_fetched": true,
                "error": "备用号未主动拉取（点击刷新可查询）",
            });
        }

        let mut cred = target_profile["credential"].clone();
        let mut matrix_dirty = false;
        let is_unified_cred = is_unified_cred(&cred);
        let has_agy_cli = find_agy_bin(&self.local_appdata).is_some() && env_non_empty("XY_AG_CLOUDCODE_BASE").is_none();
        let mut unified_refresh_err: Option<String> = None;
        let mut raw_data: Option<Value> = None;

        // 1.5 Unified accounts prefer isolated `agy usage --json` sandbox (never touches Windows Credential Manager).
        if is_unified_cred && has_agy_cli {
            let (agy_res, updated_cred) = fetch_quota_via_agy_cli(&self.local_appdata, &cred, &pid);
            if let Some(uc) = updated_cred {
                cred = uc;
                matrix_dirty = true;
            }
            if agy_res.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(403) {
                let reason = agy_res
                    .as_ref()
                    .and_then(|v| v["_error_msg"].as_str())
                    .unwrap_or("HTTP 403")
                    .to_owned();
                self.quota_lock
                    .lock()
                    .unwrap()
                    .blocked
                    .insert(pid.clone(), (now + BREAKER_403_TTL, reason.clone()));
                self.save_disk_cache();
                if matrix_dirty {
                    self.persist_updated_cred(target_idx, &mut matrix, &cred);
                }
                return json!({
                    "ok": false,
                    "id": pid,
                    "name": pname,
                    "email": pemail,
                    "blocked": true,
                    "error": format!("上游返回 403，已自动熔断冷却 30 分钟：{}", py::head(&reason, 80)),
                    "updated_at_local": now_hms(),
                });
            }
            if agy_res.as_ref().is_some_and(|v| v["groups"].is_array()) {
                raw_data = agy_res;
            }
        }

        if raw_data.is_none() {
            if !(is_unified_cred && has_agy_cli) {
                match refresh_credential_if_needed_detailed(&cred, 5) {
                    (Some(new_cred), _) => {
                        cred = new_cred;
                        matrix_dirty = true;
                    }
                    (None, err) => unified_refresh_err = err,
                }
            }

            let mut access_token = cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
            let refresh_token = cred["token"]["refresh_token"].as_str().unwrap_or("").to_owned();

            if access_token.is_empty() && !refresh_token.is_empty() {
                let ex = exchange_rt_for_tokens_mode(&refresh_token, is_unified_cred);
                if ex["ok"].as_bool() == Some(true) && ex["credential"].is_object() {
                    cred = ex["credential"].clone();
                    access_token = cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
                    matrix_dirty = true;
                } else if is_unified_cred {
                    unified_refresh_err = ex["error"].as_str().map(str::to_owned);
                }
            }

            if access_token.is_empty()
                || access_token.starts_with("mock")
                || access_token.starts_with("tok_")
                || access_token == "acc_tok"
            {
                return json!({"ok": false, "id": pid, "error": "模拟测试令牌"});
            }

            raw_data = fetch_remote_quota_for_token(&access_token, 1);
            if raw_data.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(403) {
                let reason = raw_data
                    .as_ref()
                    .and_then(|v| v["_error_msg"].as_str())
                    .unwrap_or("HTTP 403")
                    .to_owned();
                self.quota_lock
                    .lock()
                    .unwrap()
                    .blocked
                    .insert(pid.clone(), (now + BREAKER_403_TTL, reason.clone()));
                self.save_disk_cache();
                if matrix_dirty {
                    self.persist_updated_cred(target_idx, &mut matrix, &cred);
                }
                return json!({
                    "ok": false,
                    "id": pid,
                    "name": pname,
                    "email": pemail,
                    "blocked": true,
                    "error": format!("上游返回 403，已自动熔断冷却 30 分钟：{}", py::head(&reason, 80)),
                    "updated_at_local": now_hms(),
                });
            }

            let is_401 = raw_data.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(401);
            if (raw_data.is_none() || is_401) && !refresh_token.is_empty() {
                let ex = exchange_rt_for_tokens_mode(&refresh_token, is_unified_cred);
                if ex["ok"].as_bool() == Some(true) && ex["credential"].is_object() {
                    let fresh = &ex["credential"];
                    let mut merged = cred.clone();
                    if let (Some(dst_tok), Some(src_tok)) = (merged.get_mut("token").and_then(Value::as_object_mut), fresh["token"].as_object()) {
                        for (k, v) in src_tok {
                            dst_tok.insert(k.clone(), v.clone());
                        }
                    } else {
                        merged["token"] = fresh["token"].clone();
                    }
                    if let Some(idt) = non_empty_str(&fresh["id_token"]) {
                        merged["id_token"] = Value::String(idt.to_owned());
                    }
                    if let Some(em) = non_empty_str(&fresh["id_token_email"]).filter(|s| *s != "unknown@google.com") {
                        merged["id_token_email"] = Value::String(em.to_owned());
                    }
                    cred = merged;
                    access_token = cred["token"]["access_token"].as_str().unwrap_or("").to_owned();
                    matrix_dirty = true;
                    raw_data = fetch_remote_quota_for_token(&access_token, 1);
                    if raw_data.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(403) {
                        let reason = raw_data
                            .as_ref()
                            .and_then(|v| v["_error_msg"].as_str())
                            .unwrap_or("HTTP 403")
                            .to_owned();
                        self.quota_lock
                            .lock()
                            .unwrap()
                            .blocked
                            .insert(pid.clone(), (now + BREAKER_403_TTL, reason.clone()));
                        self.save_disk_cache();
                        self.persist_updated_cred(target_idx, &mut matrix, &cred);
                        return json!({
                            "ok": false,
                            "id": pid,
                            "name": pname,
                            "email": pemail,
                            "blocked": true,
                            "error": format!("上游返回 403，已自动熔断冷却 30 分钟：{}", py::head(&reason, 80)),
                            "updated_at_local": now_hms(),
                        });
                    }
                } else if is_unified_cred && is_401 {
                    unified_refresh_err = ex["error"].as_str().map(str::to_owned);
                }
            }

            if !is_unified_cred && has_agy_cli {
                let need_agy_fb = match &raw_data {
                    None => true,
                    Some(rd) if !rd["_error_code"].is_null() => true,
                    Some(rd) => {
                        let tmp_p = parse_quota_summary(rd);
                        tmp_p["gemini_5h_pct"].is_null() && tmp_p["gemini_weekly_pct"].is_null()
                    }
                };
                if need_agy_fb {
                    let (agy_res, updated_cred) = fetch_quota_via_agy_cli(&self.local_appdata, &cred, &pid);
                    if let Some(uc) = updated_cred {
                        cred = uc;
                        matrix_dirty = true;
                    }
                    if agy_res.as_ref().and_then(|v| v["_error_code"].as_i64()) == Some(403) {
                        let reason = agy_res
                            .as_ref()
                            .and_then(|v| v["_error_msg"].as_str())
                            .unwrap_or("HTTP 403")
                            .to_owned();
                        self.quota_lock
                            .lock()
                            .unwrap()
                            .blocked
                            .insert(pid.clone(), (now + BREAKER_403_TTL, reason.clone()));
                        self.save_disk_cache();
                        if matrix_dirty {
                            self.persist_updated_cred(target_idx, &mut matrix, &cred);
                        }
                        return json!({
                            "ok": false,
                            "id": pid,
                            "name": pname,
                            "email": pemail,
                            "blocked": true,
                            "error": format!("上游返回 403，已自动熔断冷却 30 分钟：{}", py::head(&reason, 80)),
                            "updated_at_local": now_hms(),
                        });
                    }
                    if agy_res.as_ref().is_some_and(|v| v["groups"].is_array()) {
                        raw_data = agy_res;
                    }
                }
            }
        }

        if matrix_dirty {
            self.persist_updated_cred(target_idx, &mut matrix, &cred);
            if !is_unified_cred && target_profile["is_active"].as_bool() == Some(true) {
                let _ = write_raw_credential_for(&self.user, &cred);
            }
        }

        if let Some(ref rd) = raw_data {
            if rd["_error_code"].is_null() {
                let parsed = parse_quota_summary(rd);
                let email_out = pemail
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| parse_cred_info(&cred)["email"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                let res = json!({
                    "ok": true,
                    "id": pid,
                    "name": pname,
                    "email": email_out,
                    "tier": parsed.get("tier").cloned().unwrap_or(Value::Null),
                    "summary": parsed,
                    "raw_groups": rd.get("groups").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])),
                    "quota_schema": QUOTA_SCHEMA,
                    "updated_at": Utc::now().to_rfc3339(),
                    "updated_at_local": now_hms(),
                });
                let has_gemini = !parsed["gemini_5h_pct"].is_null() || !parsed["gemini_weekly_pct"].is_null();
                if has_gemini || !rd["models"].is_null() {
                    self.quota_lock.lock().unwrap().quotas.insert(pid, (now, res.clone()));
                    self.save_disk_cache();
                }
                return res;
            }
        }

        if let Some((_, mut cached_res)) = cached_entry {
            cached_res["stale"] = Value::Bool(true);
            return cached_res;
        }
        let mut err_detail = raw_data
            .as_ref()
            .and_then(|v| v["_error_msg"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("获取官方配额失败（网络超时或账号未授权）")
            .to_owned();
        if is_unified_cred && unified_refresh_err.as_deref().is_some_and(|e| e.contains("unauthorized_client")) {
            err_detail = "Unified 令牌由 Antigravity 客户端自管续期，当前访问令牌已过期；请在客户端激活/刷新后再查配额".into();
        }
        target_profile["credential"] = cred;
        json!({
            "ok": false,
            "id": pid,
            "name": pname,
            "email": pemail,
            "error": err_detail,
            "updated_at_local": now_hms(),
        })
    }

    fn persist_updated_cred(&self, target_idx: Option<usize>, matrix: &mut Value, cred: &Value) {
        if let Some(idx) = target_idx {
            let _g = self.io_lock.lock().unwrap();
            let mut latest = self.load_profiles_unlocked();
            if let Some(pid) = matrix["profiles"][idx]["id"].as_str().map(str::to_owned) {
                if let Some(arr) = latest["profiles"].as_array_mut() {
                    if let Some(item) = arr.iter_mut().find(|p| p["id"].as_str() == Some(&pid)) {
                        item["credential"] = cred.clone();
                    }
                }
                self.save_profiles_unlocked(&latest);
            }
        }
    }

    pub fn all_quotas(&self, force: bool, active_id: Option<&str>) -> Value {
        let matrix = self.load_profiles_data();
        let profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();
        if profiles.is_empty() {
            return json!({"ok": true, "quotas": {}});
        }
        let effective_active = active_id
            .map(str::to_owned)
            .or_else(|| matrix["active_profile_id"].as_str().map(str::to_owned))
            .unwrap_or_default();

        let mut quotas = serde_json::Map::new();
        let mut remote_queries = 0usize;
        for p in profiles {
            let pid = p["id"].as_str().unwrap_or("").to_owned();
            let is_act = !effective_active.is_empty() && pid == effective_active;
            let allow_remote = force || is_act;
            if remote_queries > 0 && force {
                std::thread::sleep(Duration::from_millis(800));
            }
            let qres = self.quota(Some(&pid), force, allow_remote);
            if allow_remote && qres["not_fetched"].as_bool() != Some(true) && qres["blocked"].as_bool() != Some(true) {
                remote_queries += 1;
            }
            quotas.insert(pid, qres);
        }
        json!({"ok": true, "quotas": quotas})
    }

    pub fn status(&self, include_quotas: bool, force_quota: bool) -> Value {
        let (mut raw_cred, cred_source) = match read_raw_credential_with_source(&self.user) {
            Some((c, src)) => (Some(c), src),
            None => (None, "none"),
        };
        let mut refreshed_active = false;
        if let Some(ref c) = raw_cred {
            if let Some(refreshed) = refresh_credential_if_needed(c, 5) {
                let _ = write_raw_credential_for(&self.user, &refreshed);
                raw_cred = Some(refreshed);
                refreshed_active = true;
            }
        }
        let mut current_active = raw_cred
            .as_ref()
            .map(parse_cred_info)
            .unwrap_or_else(|| parse_cred_info(&Value::Null));
        if let Some(ref rc) = raw_cred {
            self.resolve_email_if_missing(rc, &mut current_active);
        }
        current_active["cred_source"] = Value::String(cred_source.to_owned());
        let proc_info = get_process_status();
        let is_running = proc_info["isRunning"].as_bool().unwrap_or(false);
        current_active["process_running"] = Value::Bool(is_running);
        current_active["process_count"] = proc_info["count"].clone();

        let curr_email_low = current_active["email"].as_str().unwrap_or("").to_lowercase();
        let (mut matrix, mut profiles, active_pid) = {
            let _g = self.io_lock.lock().unwrap();
            let mut m = self.load_profiles_unlocked();
            let mut arr = m["profiles"].as_array().cloned().unwrap_or_default();
            let matched_idx = raw_cred
                .as_ref()
                .and_then(|rc| find_matching_profile_index(&arr, rc, &curr_email_low));
            let mut apid: Option<String> = None;
            let mut dirty = false;

            for (i, p) in arr.iter_mut().enumerate() {
                let p_cred = &p["credential"];
                let mut p_info = parse_cred_info(p_cred);
                if matched_idx == Some(i) {
                    apid = p["id"].as_str().map(str::to_owned);
                    p["is_active"] = Value::Bool(true);
                    if !is_placeholder_email(&curr_email_low) && is_placeholder_email(p["email"].as_str().unwrap_or("")) {
                        p["email"] = current_active["email"].clone();
                        dirty = true;
                    }
                    if refreshed_active {
                        if let Some(ref rc) = raw_cred {
                            p["credential"] = rc.clone();
                            p_info = current_active.clone();
                            dirty = true;
                        }
                    } else if !current_active["exp_minutes"].is_null() {
                        p_info = current_active.clone();
                    }
                } else {
                    p["is_active"] = Value::Bool(false);
                }
                p["info"] = p_info;
            }
            m["active_profile_id"] = apid.as_ref().map(|s| Value::String(s.clone())).unwrap_or(Value::Null);
            if dirty {
                m["profiles"] = Value::Array(arr.clone());
                self.save_profiles_unlocked(&m);
            }
            (m, arr, apid)
        };

        if include_quotas && !profiles.is_empty() {
            let all_q = self.all_quotas(force_quota, active_pid.as_deref());
            for p in &mut profiles {
                let pid = p["id"].as_str().unwrap_or("");
                p["quota"] = all_q["quotas"].get(pid).cloned().unwrap_or(Value::Null);
            }
        }
        matrix["profiles"] = Value::Array(profiles.clone());

        let mut active_quota = Value::Null;
        if let Some(ref aid) = active_pid {
            for p in &profiles {
                if p["id"].as_str() == Some(aid) && p["quota"]["ok"].as_bool() == Some(true) {
                    active_quota = p["quota"].clone();
                    break;
                }
            }
        }

        if active_quota.is_null() && is_running {
            if let Some(ls_q) = get_ls_quota_summary(2_000) {
                let ls_parsed = parse_quota_summary(&ls_q);
                if !ls_parsed["gemini_5h_pct"].is_null() || !ls_parsed["gemini_weekly_pct"].is_null() {
                    active_quota = json!({
                        "ok": true,
                        "summary": ls_parsed,
                        "raw_groups": ls_q.get("groups").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])),
                    });
                }
            }
        }

        if active_quota.is_null() && active_pid.is_none() && raw_cred.is_some() {
            let cur_q = self.quota(None, force_quota, true);
            if cur_q["ok"].as_bool() == Some(true) {
                active_quota = cur_q;
            }
        }

        let legacy_quota = if !active_quota.is_null() {
            active_quota.get("raw_groups").cloned().unwrap_or(Value::Null)
        } else {
            Value::Null
        };

        json!({
            "ok": true,
            "active_profile_id": active_pid,
            "current_active": current_active,
            "profiles": profiles,
            "quota": legacy_quota,
            "active_quota": active_quota,
        })
    }

    pub fn switch_account(&self, target: &str, restart: bool) -> Value {
        let _g = self.io_lock.lock().unwrap();
        let mut matrix = self.load_profiles_unlocked();
        let mut profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();
        if profiles.is_empty() {
            return json!({"ok": false, "error": "预设矩阵为空，请先添加账号"});
        }

        if let Some((curr_cred, _)) = read_raw_credential_with_source(&self.user) {
            let mut curr_info = parse_cred_info(&curr_cred);
            self.resolve_email_if_missing(&curr_cred, &mut curr_info);
            let curr_email = curr_info["email"].as_str().unwrap_or("").to_lowercase();
            if let Some(mi) = find_matching_profile_index(&profiles, &curr_cred, &curr_email) {
                profiles[mi]["credential"] = curr_cred;
                profiles[mi]["last_used_at"] = Value::String(now_local_iso());
            }
        }

        let target_clean = target.trim();
        let target_low = target_clean.to_lowercase();
        let Some(idx) = profiles.iter().position(|p| {
            p["id"].as_str() == Some(target_clean)
                || p["name"].as_str() == Some(target_clean)
                || p["email"].as_str().unwrap_or("").to_lowercase() == target_low
        }) else {
            return json!({"ok": false, "error": format!("未找到目标预设账号或凭据为空: {target}")});
        };
        if !profiles[idx]["credential"].is_object() {
            return json!({"ok": false, "error": format!("未找到目标预设账号或凭据为空: {target}")});
        }

        if let Some(refreshed) = refresh_credential_if_needed(&profiles[idx]["credential"], 10) {
            profiles[idx]["credential"] = refreshed;
        }

        if restart {
            kill_antigravity_clients();
        }

        if !write_raw_credential_for(&self.user, &profiles[idx]["credential"]) {
            return json!({"ok": false, "error": "写入 Windows 凭据管理器失败"});
        }
        if let Some((readback, _)) = read_raw_credential_with_source(&self.user) {
            if !cred_matches_tokens(&readback, &profiles[idx]["credential"]) {
                return json!({"ok": false, "error": "写入凭据后回读校验不一致，请重试"});
            }
        }

        profiles[idx]["last_used_at"] = Value::String(now_local_iso());
        let switched_id = profiles[idx]["id"].as_str().unwrap_or("").to_owned();
        let switched_name = profiles[idx]["name"].as_str().unwrap_or("").to_owned();
        let switched_email = profiles[idx]["email"].as_str().unwrap_or("").to_owned();
        matrix["active_profile_id"] = Value::String(switched_id);
        matrix["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&matrix);

        // Invalidate dashboard quota cache so stale pre-switch quota is not shown.
        let _ = fs::remove_file(self.data_dir.join("_quota_cache.json"));

        let launched = if restart {
            launch_antigravity_desktop(&self.local_appdata, &self.user)
        } else {
            false
        };

        let msg = if launched {
            format!("已切换至「{switched_name}」，Antigravity 客户端已重新拉起")
        } else if restart {
            format!("已切换至「{switched_name}」，请手动启动 Antigravity 客户端")
        } else {
            format!("已切换至「{switched_name}」")
        };

        json!({
            "ok": true,
            "switched_to": switched_name,
            "email": switched_email,
            "message": msg,
        })
    }

    pub fn save_current_as_profile(&self, name: &str, profile_id: Option<&str>, notes: &str) -> Value {
        let Some((mut raw_cred, _)) = read_raw_credential_with_source(&self.user) else {
            return json!({"ok": false, "error": "Windows 凭据中未找到活跃的 Antigravity 登录凭据"});
        };
        let mut info = parse_cred_info(&raw_cred);
        self.resolve_email_if_missing(&raw_cred, &mut info);
        let email = info["email"].as_str().filter(|s| !is_placeholder_email(s)).unwrap_or("unknown").to_owned();
        if email != "unknown" && non_empty_str(&raw_cred["id_token_email"]).is_none() {
            raw_cred["id_token_email"] = Value::String(email.clone());
        }
        let mut pid = profile_id
            .map(str::to_owned)
            .unwrap_or_else(|| generated_acc_id(if name.trim().is_empty() { &email } else { name.trim() }));
        let name_final = if name.trim().is_empty() {
            email.split('@').next().filter(|s| !s.is_empty()).unwrap_or("未命名账号").to_owned()
        } else {
            name.trim().to_owned()
        };

        let now_iso = now_local_iso();
        {
            let _g = self.io_lock.lock().unwrap();
            let mut matrix = self.load_profiles_unlocked();
            let mut profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();

            let email_low = email.to_lowercase();
            let existing = profiles
                .iter()
                .position(|p| p["id"].as_str() == Some(&pid))
                .or_else(|| if profile_id.is_none() { find_matching_profile_index(&profiles, &raw_cred, &email_low) } else { None });

            if let Some(idx) = existing {
                pid = profiles[idx]["id"].as_str().unwrap_or(&pid).to_owned();
                profiles[idx]["name"] = Value::String(name_final.clone());
                profiles[idx]["email"] = Value::String(email.clone());
                profiles[idx]["credential"] = raw_cred;
                if !notes.is_empty() {
                    profiles[idx]["notes"] = Value::String(notes.to_owned());
                }
                profiles[idx]["last_used_at"] = Value::String(now_iso);
            } else {
                profiles.push(json!({
                    "id": pid,
                    "name": name_final,
                    "email": email,
                    "notes": notes,
                    "added_at": now_iso,
                    "last_used_at": now_iso,
                    "credential": raw_cred,
                }));
            }
            matrix["active_profile_id"] = Value::String(pid.clone());
            matrix["profiles"] = Value::Array(profiles);
            self.save_profiles_unlocked(&matrix);
        }

        self.clear_403_breaker(&pid);
        json!({
            "ok": true,
            "id": pid,
            "name": name_final,
            "email": email,
            "message": format!("成功将当前登录态「{email}」存为预设「{name_final}」"),
        })
    }

    pub fn add_or_update_profile(&self, name: &str, credential_input: &Value, profile_id: Option<&str>, notes: &str) -> Value {
        let name_clean = name.trim();
        if name_clean.is_empty() {
            return json!({"ok": false, "error": "预设名称不能为空"});
        }

        // The page does not know the stored sign-in: left empty, it stays as it is.
        let kept = profile_id.filter(|_| credential_input.is_null() || credential_input.as_str().is_some_and(|s| s.trim().is_empty()))
            .and_then(|id| self.load_profiles_data()["profiles"].as_array()?.iter().find(|p| p["id"] == id).map(|p| p["credential"].clone()));
        let credential_input = kept.as_ref().unwrap_or(credential_input);
        let mut cred_dict: Option<Value> = None;
        let mut ex_email = String::new();

        if let Some(s) = credential_input.as_str() {
            let trimmed = s.trim();
            if trimmed.starts_with("1//") {
                let res = exchange_rt_for_tokens(trimmed);
                if res["ok"].as_bool() != Some(true) {
                    let err = res["error"].as_str().unwrap_or("");
                    return json!({"ok": false, "error": format!("RT 换取凭证失败: {err}")});
                }
                cred_dict = Some(res["credential"].clone());
                ex_email = res["email"].as_str().unwrap_or("").to_owned();
            } else {
                match serde_json::from_str::<Value>(trimmed) {
                    Ok(v) if v.is_object() => cred_dict = Some(v),
                    Ok(_) => return json!({"ok": false, "error": "无效的凭据数据"}),
                    Err(e) => return json!({"ok": false, "error": format!("凭据解析失败，必须为 1// 开头的 RT 或有效 JSON: {e}")}),
                }
            }
        } else if credential_input.is_object() {
            cred_dict = Some(credential_input.clone());
        }

        let Some(cred) = cred_dict.filter(Value::is_object) else {
            return json!({"ok": false, "error": "无效的凭据数据"});
        };

        let info = parse_cred_info(&cred);
        let email = if !ex_email.is_empty() {
            ex_email
        } else {
            info["email"].as_str().filter(|s| !s.is_empty()).unwrap_or("unknown").to_owned()
        };
        let mut pid = profile_id.map(str::to_owned).unwrap_or_else(|| generated_acc_id(name_clean));
        let now_iso = now_local_iso();

        {
            let _g = self.io_lock.lock().unwrap();
            let mut matrix = self.load_profiles_unlocked();
            let mut profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();

            let email_low = email.to_lowercase();
            let existing = profiles.iter().position(|p| {
                p["id"].as_str() == Some(&pid)
                    || (profile_id.is_none()
                        && email != "unknown"
                        && p["email"].as_str().unwrap_or("").to_lowercase() == email_low)
            });

            if let Some(idx) = existing {
                pid = profiles[idx]["id"].as_str().unwrap_or(&pid).to_owned();
                profiles[idx]["name"] = Value::String(name_clean.to_owned());
                profiles[idx]["email"] = Value::String(email.clone());
                profiles[idx]["credential"] = cred;
                if !notes.is_empty() {
                    profiles[idx]["notes"] = Value::String(notes.to_owned());
                }
                profiles[idx]["last_used_at"] = Value::String(now_iso);
            } else {
                profiles.push(json!({
                    "id": pid,
                    "name": name_clean,
                    "email": email,
                    "notes": notes,
                    "added_at": now_iso,
                    "last_used_at": now_iso,
                    "credential": cred,
                }));
            }
            matrix["profiles"] = Value::Array(profiles);
            self.save_profiles_unlocked(&matrix);
        }

        self.clear_403_breaker(&pid);
        json!({
            "ok": true,
            "id": pid,
            "name": name_clean,
            "email": email,
            "message": format!("预设「{name_clean}」({email}) 保存成功"),
        })
    }

    pub fn delete_profile(&self, profile_id: &str) -> Value {
        let _g = self.io_lock.lock().unwrap();
        let mut matrix = self.load_profiles_unlocked();
        let profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();
        let before = profiles.len();
        let remaining: Vec<Value> = profiles.into_iter().filter(|p| p["id"].as_str() != Some(profile_id)).collect();
        if remaining.len() == before {
            return json!({"ok": false, "error": "未找到要删除的预设"});
        }
        if matrix["active_profile_id"].as_str() == Some(profile_id) {
            matrix["active_profile_id"] = Value::Null;
        }
        matrix["profiles"] = Value::Array(remaining);
        self.save_profiles_unlocked(&matrix);
        json!({"ok": true, "message": "预设删除成功"})
    }

    pub fn move_profile(&self, pid: &str, direction: &str) -> Value {
        let _g = self.io_lock.lock().unwrap();
        let mut matrix = self.load_profiles_unlocked();
        let mut profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();
        let Some(idx) = profiles.iter().position(|p| p["id"].as_str() == Some(pid)) else {
            return json!({"ok": false, "error": "未找到预设"});
        };
        match direction {
            "up" if idx > 0 => profiles.swap(idx, idx - 1),
            "down" if idx + 1 < profiles.len() => profiles.swap(idx, idx + 1),
            "top" if idx > 0 => {
                let item = profiles.remove(idx);
                profiles.insert(0, item);
            }
            _ => {}
        }
        matrix["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&matrix);
        json!({"ok": true, "message": "排序已调整"})
    }

    pub fn reorder_profiles(&self, order_val: &Value) -> Value {
        let Some(order) = order_val.as_array() else {
            return json!({"ok": false, "error": "order 必须是数组"});
        };
        let _g = self.io_lock.lock().unwrap();
        let mut matrix = self.load_profiles_unlocked();
        let profiles = matrix["profiles"].as_array().cloned().unwrap_or_default();
        let mut map: Vec<(Option<String>, Value)> = profiles
            .into_iter()
            .map(|p| (p["id"].as_str().map(str::to_owned), p))
            .collect();

        let mut new_profiles = Vec::new();
        for pid in order {
            if let Some(id_str) = pid.as_str() {
                if let Some(pos) = map.iter().position(|(k, _)| k.as_deref() == Some(id_str)) {
                    new_profiles.push(map.remove(pos).1);
                }
            }
        }
        for (_, p) in map {
            new_profiles.push(p);
        }
        matrix["profiles"] = Value::Array(new_profiles);
        self.save_profiles_unlocked(&matrix);
        json!({"ok": true, "message": "排序已更新"})
    }
}

pub fn exchange_rt_for_tokens(rt: &str) -> Value {
    exchange_rt_for_tokens_mode(rt, false)
}

pub fn exchange_rt_for_tokens_mode(rt: &str, unified: bool) -> Value {
    let clean_rt = rt.trim();
    if clean_rt.is_empty() {
        return json!({"ok": false, "error": "刷新令牌 (RT) 不能为空"});
    }
    let cid = if unified {
        env_non_empty("ANTIGRAVITY_UNIFIED_CLIENT_ID")
            .or_else(|| env_non_empty("ANTIGRAVITY_CLIENT_ID"))
            .unwrap_or_else(|| decode_cred(CLIENT_ID_HEX))
    } else {
        env_non_empty("ANTIGRAVITY_CLIENT_ID").unwrap_or_else(|| decode_cred(CLIENT_ID_HEX))
    };
    let csec = if unified {
        env_non_empty("ANTIGRAVITY_UNIFIED_CLIENT_SECRET")
            .or_else(|| env_non_empty("ANTIGRAVITY_CLIENT_SECRET"))
            .unwrap_or_else(|| decode_cred(CLIENT_SECRET_HEX))
    } else {
        env_non_empty("ANTIGRAVITY_CLIENT_SECRET").unwrap_or_else(|| decode_cred(CLIENT_SECRET_HEX))
    };
    let body = format!(
        "client_id={}&client_secret={}&refresh_token={}&grant_type=refresh_token",
        form_encode(&cid),
        form_encode(&csec),
        form_encode(clean_rt),
    );
    let url = oauth_endpoint();
    let req = https::Request {
        url: &url,
        headers: &[("Content-Type", "application/x-www-form-urlencoded")],
        body: Some(body.as_bytes()),
        timeout_ms: 20_000,
        proxy: !is_loopback_url(&url),
    };
    let ans = match https::send_full(&req, 4 << 20) {
        Ok(a) => a,
        Err(e) => return json!({"ok": false, "error": format!("网络请求失败: {e}")}),
    };
    if ans.status != 200 {
        let err_msg = String::from_utf8_lossy(&ans.body);
        return json!({"ok": false, "error": format!("Google OAuth 拒绝: {err_msg}")});
    }
    let data: Value = match serde_json::from_slice(&ans.body) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": format!("网络请求失败: {e}")}),
    };
    let Some(access_token) = non_empty_str(&data["access_token"]) else {
        return json!({"ok": false, "error": "返回未包含有效 access_token"});
    };
    let expires_in = data["expires_in"].as_i64().unwrap_or(3600);
    let expiry_dt = Utc::now() + TimeDelta::seconds(expires_in);
    let expiry_str = expiry_dt.to_rfc3339_opts(SecondsFormat::Micros, false);

    let id_token = data["id_token"].as_str().unwrap_or("");
    let mut email = "unknown@google.com".to_owned();
    let mut name = String::new();
    if !id_token.is_empty() {
        let jwt_info = parse_jwt_payload(id_token);
        if let Some(e) = non_empty_str(&jwt_info["email"]) {
            email = e.to_owned();
        }
        if let Some(n) = non_empty_str(&jwt_info["name"]) {
            name = n.to_owned();
        }
    }

    let mut cred_dict = json!({
        "token": {
            "access_token": access_token,
            "token_type": data["token_type"].as_str().filter(|s| !s.is_empty()).unwrap_or("Bearer"),
            "refresh_token": clean_rt,
            "expiry": expiry_str,
            "expires_in": expires_in,
        },
        "auth_method": "consumer",
        "id_token_email": email,
    });
    if !id_token.is_empty() {
        cred_dict["id_token"] = Value::String(id_token.to_owned());
    }

    json!({
        "ok": true,
        "email": email,
        "name": name,
        "credential": cred_dict,
        "rt": clean_rt,
    })
}

pub(crate) fn refresh_credential_if_needed(cred_dict: &Value, min_minutes: i64) -> Option<Value> {
    refresh_credential_if_needed_detailed(cred_dict, min_minutes).0
}

fn refresh_credential_if_needed_detailed(cred_dict: &Value, min_minutes: i64) -> (Option<Value>, Option<String>) {
    if !cred_dict.is_object() {
        return (None, None);
    }
    let info = parse_cred_info(cred_dict);
    if info["has_refresh"].as_bool() != Some(true) {
        return (None, None);
    }
    let Some(exp_mins) = info["exp_minutes"].as_i64() else {
        return (None, None);
    };
    if exp_mins > min_minutes {
        return (None, None);
    }
    let Some(token_obj) = cred_dict.get("token").and_then(Value::as_object) else {
        return (None, None);
    };
    let rt = token_obj.get("refresh_token").and_then(Value::as_str).map(str::trim).unwrap_or("");
    if rt.is_empty() {
        return (None, None);
    }
    let is_unified = is_unified_cred(cred_dict);
    let res = exchange_rt_for_tokens_mode(rt, is_unified);
    if res["ok"].as_bool() != Some(true) || !res["credential"].is_object() {
        return (None, res["error"].as_str().map(str::to_owned));
    }
    let mut new_cred = cred_dict.clone();
    let fresh = &res["credential"];
    let mut merged_token = token_obj.clone();
    if let Some(ftok) = fresh["token"].as_object() {
        for (k, v) in ftok {
            merged_token.insert(k.clone(), v.clone());
        }
    }
    new_cred["token"] = Value::Object(merged_token);
    if let Some(idt) = non_empty_str(&fresh["id_token"]) {
        new_cred["id_token"] = Value::String(idt.to_owned());
    }
    if let Some(e) = non_empty_str(&fresh["id_token_email"]).filter(|s| *s != "unknown@google.com") {
        new_cred["id_token_email"] = Value::String(e.to_owned());
    }
    (Some(new_cred), None)
}

pub fn parse_cred_info(cred_dict: &Value) -> Value {
    if !cred_dict.is_object() {
        return json!({
            "email": "未登录",
            "auth_method": "consumer",
            "exp_minutes": null,
            "is_expired": true,
            "has_refresh": false,
            "expiry": null,
            "unified": false,
            "writer_id": null,
        });
    }
    let token_obj = &cred_dict["token"];
    let mut email = non_empty_str(&cred_dict["id_token_email"])
        .or_else(|| non_empty_str(&cred_dict["email"]))
        .or_else(|| non_empty_str(&cred_dict["user_email"]))
        .or_else(|| non_empty_str(&cred_dict["account_email"]))
        .or_else(|| non_empty_str(&cred_dict["account"]["email"]))
        .unwrap_or("")
        .to_owned();
    let id_t = non_empty_str(&cred_dict["id_token"])
        .or_else(|| non_empty_str(&token_obj["id_token"]))
        .unwrap_or("");
    if !id_t.is_empty() {
        let jwt_info = parse_jwt_payload(id_t);
        if let Some(e) = non_empty_str(&jwt_info["email"]) {
            email = e.to_owned();
        }
    }
    if email.is_empty() {
        email = "未知邮箱".into();
    }

    let expiry_val = token_obj
        .get("expiry")
        .filter(|v| !v.is_null())
        .or_else(|| token_obj.get("expiry_date").filter(|v| !v.is_null()))
        .or_else(|| token_obj.get("expires_at").filter(|v| !v.is_null()))
        .cloned()
        .unwrap_or(Value::Null);
    let mut exp_minutes = Value::Null;
    let mut is_expired = false;
    if let Some(exp_secs) = parse_expiry_epoch(&expiry_val) {
        let diff_secs = exp_secs - unix_now_f64();
        exp_minutes = json!((diff_secs / 60.0).floor() as i64);
        is_expired = diff_secs <= 0.0;
    }

    json!({
        "email": email,
        "auth_method": cred_dict["auth_method"].as_str().filter(|s| !s.is_empty()).unwrap_or("consumer"),
        "exp_minutes": exp_minutes,
        "is_expired": is_expired,
        "has_refresh": py::truthy(&token_obj["refresh_token"]),
        "expiry": expiry_val,
        "unified": cred_dict["unified"].as_bool().unwrap_or(false),
        "writer_id": cred_dict.get("writer_id").cloned().unwrap_or(Value::Null),
    })
}

fn post_cloudcode(endpoints: &[String], token: &str, payload: &Value) -> (Option<Value>, Option<i64>, Option<String>) {
    let body = payload.to_string();
    let bearer = format!("Bearer {token}");
    let mut last_err: Option<String> = None;
    for ep in endpoints {
        for attempt in 0..3 {
            let req = https::Request {
                url: ep,
                headers: &[
                    ("Authorization", &bearer),
                    ("Content-Type", "application/json"),
                    ("User-Agent", AG_USER_AGENT),
                    ("X-Aicode-Account-Track", "consumer"),
                    ("Connection", "close"),
                ],
                body: Some(body.as_bytes()),
                timeout_ms: 8_000,
                proxy: !is_loopback_url(ep),
            };
            match https::send_full(&req, 4 << 20) {
                Ok(ans) if ans.status == 200 => {
                    if let Ok(data) = serde_json::from_slice::<Value>(&ans.body) {
                        let unwrapped = if data["response"].is_object() {
                            data["response"].clone()
                        } else {
                            data
                        };
                        return (Some(unwrapped), Some(200), None);
                    }
                    last_err = Some("invalid json".into());
                    break;
                }
                Ok(ans) if ans.status == 401 => {
                    let txt = String::from_utf8_lossy(&ans.body);
                    let msg = if txt.is_empty() { "HTTP 401".to_owned() } else { py::head(&txt, 300).to_owned() };
                    return (None, Some(401), Some(msg));
                }
                Ok(ans) if ans.status == 403 => {
                    let txt = String::from_utf8_lossy(&ans.body);
                    let low = txt.trim_start().to_ascii_lowercase();
                    let up = txt.to_ascii_uppercase();
                    let is_api_403 = low.starts_with('{')
                        || up.contains("TOS_VIOLATION")
                        || up.contains("PERMISSION_DENIED")
                        || up.contains("VALIDATION_REQUIRED");
                    if is_api_403 {
                        let msg = if txt.is_empty() { "HTTP 403".to_owned() } else { py::head(&txt, 300).to_owned() };
                        return (None, Some(403), Some(msg));
                    }
                    last_err = Some("HTTP 403 (non-API)".into());
                    break;
                }
                Ok(ans) => {
                    last_err = Some(format!("HTTP {}", ans.status));
                    if matches!(ans.status, 429 | 500 | 502 | 503 | 504) && attempt < 2 {
                        std::thread::sleep(Duration::from_millis(400));
                        continue;
                    }
                    break;
                }
                Err(e) => {
                    last_err = Some(e.to_string());
                    if attempt < 2 {
                        std::thread::sleep(Duration::from_millis(400));
                        continue;
                    }
                }
            }
        }
    }
    (None, None, last_err)
}

pub(crate) fn fetch_remote_quota_for_token(token: &str, retries: usize) -> Option<Value> {
    if token.is_empty() {
        return None;
    }
    let bases = cloudcode_bases();
    let lca_eps: Vec<String> = bases.iter().map(|b| format!("{b}/v1internal:loadCodeAssist")).collect();
    let sum_eps: Vec<String> = bases.iter().map(|b| format!("{b}/v1internal:retrieveUserQuotaSummary")).collect();
    let fam_eps: Vec<String> = bases.iter().map(|b| format!("{b}/v1internal:fetchAvailableModels")).collect();

    for attempt in 0..retries.max(1) {
        let mut proj = "aicode-consumers".to_owned();
        let mut tier_id: Option<String> = None;

        let (lca_data, lca_code, lca_err) = post_cloudcode(&lca_eps, token, &json!({"metadata": {"ideType": "ANTIGRAVITY"}}));
        if matches!(lca_code, Some(401 | 403)) {
            let code = lca_code.unwrap();
            return Some(json!({"_error_code": code, "_error_msg": lca_err.unwrap_or_else(|| format!("HTTP {code}"))}));
        }
        if let Some(lca) = lca_data.as_ref().filter(|v| v.is_object()) {
            if let Some(p) = non_empty_str(&lca["cloudaicompanionProject"]) {
                proj = p.to_owned();
            }
            tier_id = non_empty_str(&lca["paidTier"]["id"])
                .or_else(|| non_empty_str(&lca["currentTier"]["id"]))
                .map(str::to_owned);
        }

        let (summary_data, sum_code, _sum_err) = post_cloudcode(&sum_eps, token, &json!({"project": proj}));
        if matches!(sum_code, Some(401 | 403)) {
            let code = sum_code.unwrap();
            return Some(json!({"_error_code": code, "_error_msg": format!("HTTP {code}")}));
        }

        let parsed_tmp = summary_data.as_ref().map(parse_quota_summary).unwrap_or_else(|| json!({}));
        let need_models = summary_data.as_ref().is_none_or(|v| !v.is_object())
            || parsed_tmp["gemini_5h_pct"].is_null()
            || parsed_tmp["gemini_weekly_pct"].is_null();

        let mut models_data: Option<Value> = None;
        if need_models {
            let (fam_data, fam_code, fam_err) = post_cloudcode(&fam_eps, token, &json!({"project": proj}));
            if matches!(fam_code, Some(401 | 403)) {
                let code = fam_code.unwrap();
                return Some(json!({"_error_code": code, "_error_msg": fam_err.unwrap_or_else(|| format!("HTTP {code}"))}));
            }
            if let Some(fam) = fam_data.as_ref().filter(|v| v.is_object()) {
                if fam["models"].is_object() {
                    models_data = Some(fam["models"].clone());
                }
            }
        }

        if summary_data.as_ref().is_some_and(Value::is_object) || models_data.is_some() {
            let mut bundle = summary_data.filter(Value::is_object).unwrap_or_else(|| json!({}));
            if let Some(m) = models_data {
                bundle["models"] = m;
            }
            if let Some(t) = tier_id {
                bundle["tier_id"] = Value::String(t);
            }
            return Some(bundle);
        }

        if attempt + 1 < retries {
            std::thread::sleep(Duration::from_millis(300));
        }
    }
    None
}

#[derive(Clone, Copy)]
enum WindowKind {
    FiveHour,
    Weekly,
}

fn quota_window_kind(obj: &Value) -> Option<WindowKind> {
    if !obj.is_object() {
        return None;
    }
    let win = obj["window"].as_str().unwrap_or("").trim().to_lowercase();
    let bid = obj["bucketId"]
        .as_str()
        .or_else(|| obj["bucket_id"].as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let bname = obj["displayName"]
        .as_str()
        .or_else(|| obj["display_name"].as_str())
        .unwrap_or("")
        .trim()
        .to_lowercase();

    if matches!(win.as_str(), "5h" | "five_hour" | "five-hour" | "window_five_hour")
        || win.contains("five_hour")
        || win.contains("five-hour")
        || bid.ends_with("-5h")
        || bid.contains("5h")
        || bname.contains("5h")
        || bname.contains("five hour")
        || bname.contains("five_hour")
    {
        return Some(WindowKind::FiveHour);
    }
    if matches!(win.as_str(), "weekly" | "week")
        || win.contains("weekly")
        || bid.ends_with("-weekly")
        || bid.contains("weekly")
        || bname.contains("week")
        || bname.contains("weekly")
    {
        return Some(WindowKind::Weekly);
    }
    None
}

#[derive(Clone)]
struct SlotVal {
    pct: f64,
    reset: Value,
    epoch: Value,
}

pub fn parse_quota_summary(raw_data: &Value) -> Value {
    if !raw_data.is_object() {
        return json!({});
    }
    let mut res = json!({
        "tier": raw_data.get("tier_id").cloned().unwrap_or(Value::Null),
        "gemini_5h_pct": null,
        "gemini_5h_reset": null,
        "gemini_5h_reset_epoch": null,
        "gemini_5h_desc": "",
        "gemini_weekly_pct": null,
        "gemini_weekly_reset": null,
        "gemini_weekly_reset_epoch": null,
        "gemini_weekly_desc": "",
        "tp_5h_pct": null,
        "tp_5h_reset": null,
        "tp_5h_reset_epoch": null,
        "tp_weekly_pct": null,
        "tp_weekly_reset": null,
        "tp_weekly_reset_epoch": null,
    });

    if let Some(groups) = raw_data["groups"].as_array() {
        for g in groups {
            let dname = g["displayName"].as_str().unwrap_or("").to_lowercase();
            let is_gemini = dname.contains("gemini");
            let is_3p = dname.contains("claude") || dname.contains("gpt") || dname.contains("3p");
            if let Some(buckets) = g["buckets"].as_array() {
                for b in buckets {
                    let bid = b["bucketId"].as_str().unwrap_or("").to_lowercase();
                    let bname = b["displayName"].as_str().unwrap_or("").to_lowercase();
                    let bwin = b["window"].as_str().unwrap_or("").to_lowercase();
                    let pct = b["remainingFraction"]
                        .as_f64()
                        .map(|f| json!(py::round(f * 100.0, 1)))
                        .unwrap_or(Value::Null);
                    let reset_time = b.get("resetTime").cloned().unwrap_or(Value::Null);
                    let epoch = reset_time
                        .as_str()
                        .and_then(parse_iso_timestamp)
                        .map(|d| json!(d.timestamp()))
                        .unwrap_or(Value::Null);
                    let desc = b["description"].as_str().unwrap_or("");

                    let is_5h = bwin == "5h" || bid.ends_with("-5h") || bid.contains("5h") || bname.contains("five");
                    let is_weekly = bwin == "weekly" || bid.ends_with("-weekly") || bid.contains("weekly") || bname.contains("week");

                    if is_gemini {
                        if is_5h {
                            res["gemini_5h_pct"] = pct;
                            res["gemini_5h_reset"] = reset_time;
                            res["gemini_5h_reset_epoch"] = epoch;
                            res["gemini_5h_desc"] = Value::String(desc.to_owned());
                        } else if is_weekly {
                            res["gemini_weekly_pct"] = pct;
                            res["gemini_weekly_reset"] = reset_time;
                            res["gemini_weekly_reset_epoch"] = epoch;
                            res["gemini_weekly_desc"] = Value::String(desc.to_owned());
                        }
                    } else if is_3p {
                        if is_5h {
                            res["tp_5h_pct"] = pct;
                            res["tp_5h_reset"] = reset_time;
                            res["tp_5h_reset_epoch"] = epoch;
                        } else if is_weekly {
                            res["tp_weekly_pct"] = pct;
                            res["tp_weekly_reset"] = reset_time;
                            res["tp_weekly_reset_epoch"] = epoch;
                        }
                    }
                }
            }
        }
    }

    if let Some(models) = raw_data["models"].as_object() {
        let mut best: HashMap<&'static str, SlotVal> = HashMap::new();
        for (mid, minfo) in models {
            let mid_low = mid.to_lowercase();
            if mid_low.starts_with("tab_") || !minfo.is_object() {
                continue;
            }
            let qi = &minfo["quotaInfo"];
            let Some(frac) = qi.get("remainingFraction").and_then(Value::as_f64) else { continue };
            let Some(kind) = quota_window_kind(qi).or_else(|| quota_window_kind(minfo)) else { continue };
            let is_gemini = mid_low.contains("gemini");
            let is_3p = mid_low.contains("claude") || mid_low.contains("gpt");
            if !is_gemini && !is_3p {
                continue;
            }
            let slot = match (is_gemini, kind) {
                (true, WindowKind::FiveHour) => "gemini_5h",
                (true, WindowKind::Weekly) => "gemini_weekly",
                (false, WindowKind::FiveHour) => "tp_5h",
                (false, WindowKind::Weekly) => "tp_weekly",
            };
            let pct = py::round(frac * 100.0, 1);
            let reset_val = qi
                .get("resetTime")
                .filter(|v| !v.is_null())
                .or_else(|| minfo.get("resetTime"))
                .cloned()
                .unwrap_or(Value::Null);
            let epoch_val = reset_val
                .as_str()
                .and_then(parse_iso_timestamp)
                .map(|d| json!(d.timestamp()))
                .unwrap_or(Value::Null);

            let replace = best.get(slot).is_none_or(|cur| pct < cur.pct);
            if replace {
                best.insert(slot, SlotVal { pct, reset: reset_val, epoch: epoch_val });
            }
        }
        for prefix in ["gemini_5h", "gemini_weekly", "tp_5h", "tp_weekly"] {
            if res[format!("{prefix}_pct")].is_null() {
                if let Some(s) = best.get(prefix) {
                    res[format!("{prefix}_pct")] = json!(s.pct);
                    res[format!("{prefix}_reset")] = s.reset.clone();
                    res[format!("{prefix}_reset_epoch")] = s.epoch.clone();
                }
            }
        }
    }

    res
}

fn default_user_dir() -> PathBuf {
    std::env::var_os("USERPROFILE").map(PathBuf::from).unwrap_or_default()
}

fn read_json_cred_file(path: &Path) -> Option<Value> {
    let raw = fs::read_to_string(path).ok()?;
    serde_json::from_str::<Value>(&raw).ok().filter(Value::is_object)
}

fn read_cred_slot(target: &str) -> Option<Value> {
    let w_target = wide(target);
    let mut ptr: *mut CredentialW = null_mut();
    unsafe {
        if CredReadW(w_target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) == 0 || ptr.is_null() {
            return None;
        }
        let len = (*ptr).credential_blob_size as usize;
        let bytes = std::slice::from_raw_parts((*ptr).credential_blob, len).to_vec();
        CredFree(ptr.cast());
        serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object)
    }
}

fn write_cred_slot(target: &str, user_name: &str, cred_dict: &Value) -> bool {
    if !cred_dict.is_object() {
        return false;
    }
    let Ok(mut raw_bytes) = serde_json::to_vec(cred_dict) else { return false };
    let mut w_target = wide(target);
    let mut w_user = wide(user_name);
    let cred = CredentialW {
        flags: 0,
        cred_type: CRED_TYPE_GENERIC,
        target_name: w_target.as_mut_ptr(),
        comment: null_mut(),
        last_written: FileTime { dw_low_date_time: 0, dw_high_date_time: 0 },
        credential_blob_size: raw_bytes.len() as u32,
        credential_blob: raw_bytes.as_mut_ptr(),
        persist: CRED_PERSIST_LOCAL_MACHINE,
        attribute_count: 0,
        attributes: null_mut(),
        target_alias: null_mut(),
        user_name: w_user.as_mut_ptr(),
    };
    unsafe { CredWriteW(&cred, 0) != 0 }
}

fn delete_cred_slot(target: &str) -> bool {
    let w_target = wide(target);
    unsafe { CredDeleteW(w_target.as_ptr(), CRED_TYPE_GENERIC, 0) != 0 }
}

fn generate_writer_id() -> String {
    let mut bytes = [0u8; 32];
    let now = unix_now_f64().to_bits();
    for (i, b) in bytes.iter_mut().enumerate() {
        *b = ((now.wrapping_mul((i as u64) + 17)) ^ ((std::process::id() as u64).rotate_left((i % 24) as u32))) as u8;
    }
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn build_unified_cred(cred_dict: &Value, existing_unified: Option<&Value>) -> Value {
    let mut unified = cred_dict.clone();
    if let Some(obj) = unified.as_object_mut() {
        obj.insert("unified".into(), Value::Bool(true));
        let cur_wid = obj.get("writer_id").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        if cur_wid.is_empty() {
            let inherited = existing_unified
                .and_then(|u| u.get("writer_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(generate_writer_id);
            obj.insert("writer_id".into(), Value::String(inherited));
        }
    }
    unified
}

fn touch_unified_session_marker(user: &Path) {
    if user.as_os_str().is_empty() {
        return;
    }
    let marker = user.join(".gemini").join("antigravity-unified-session");
    if !marker.exists() {
        if let Some(p) = marker.parent() {
            let _ = fs::create_dir_all(p);
        }
        let _ = fs::write(&marker, b"");
    }
}

fn remove_unified_session_marker(user: &Path) {
    if user.as_os_str().is_empty() {
        return;
    }
    let marker = user.join(".gemini").join("antigravity-unified-session");
    if marker.exists() {
        let _ = fs::remove_file(&marker);
    }
}

pub(crate) fn read_raw_credential_with_source(user: &Path) -> Option<(Value, &'static str)> {
    let unified_env = env_non_empty("XY_AG_CRED_UNIFIED_FILE");
    let legacy_env = env_non_empty("XY_AG_CRED_FILE");
    if unified_env.is_some() || legacy_env.is_some() {
        if let Some(path) = unified_env {
            if let Some(v) = read_json_cred_file(Path::new(&path)) {
                return Some((v, "unified"));
            }
        }
        if let Some(path) = legacy_env {
            if let Some(v) = read_json_cred_file(Path::new(&path)) {
                return Some((v, "legacy"));
            }
        }
        return None;
    }
    if let Some(v) = read_cred_slot(TARGET_CREDENTIAL_UNIFIED) {
        return Some((v, "unified"));
    }
    if let Some(v) = read_cred_slot(TARGET_CREDENTIAL) {
        return Some((v, "legacy"));
    }
    if !user.as_os_str().is_empty() {
        for cand in [
            user.join(".gemini").join("jetski-standalone-oauth-token"),
            user.join(".gemini").join("antigravity-cli").join("antigravity-oauth-token"),
        ] {
            if let Some(v) = read_json_cred_file(&cand) {
                return Some((v, "file"));
            }
        }
    }
    None
}

pub(crate) fn write_raw_credential_for(user: &Path, cred_dict: &Value) -> bool {
    if !cred_dict.is_object() {
        return false;
    }
    let unified_env = env_non_empty("XY_AG_CRED_UNIFIED_FILE");
    let legacy_env = env_non_empty("XY_AG_CRED_FILE");
    let is_unified = is_unified_cred(cred_dict);

    if unified_env.is_some() || legacy_env.is_some() {
        if is_unified {
            let existing = unified_env.as_deref().and_then(|p| read_json_cred_file(Path::new(p)));
            let unified_payload = build_unified_cred(cred_dict, existing.as_ref());
            let mut ok_unified = false;
            let mut ok_legacy = false;
            if let Some(ref path) = unified_env {
                if let Ok(bytes) = serde_json::to_vec_pretty(&unified_payload) {
                    ok_unified = py::replace_file(Path::new(path), &bytes).is_ok();
                    if ok_unified {
                        touch_unified_session_marker(user);
                    }
                }
            }
            if let Some(ref path) = legacy_env {
                if let Ok(bytes) = serde_json::to_vec_pretty(cred_dict) {
                    ok_legacy = py::replace_file(Path::new(path), &bytes).is_ok();
                }
            }
            return ok_unified || ok_legacy;
        }
        // Legacy profile: write legacy file, and clear unified file + marker so readback sees legacy slot
        if let Some(ref path) = legacy_env {
            let Ok(bytes) = serde_json::to_vec_pretty(cred_dict) else { return false };
            let ok_legacy = py::replace_file(Path::new(path), &bytes).is_ok();
            if ok_legacy {
                if let Some(ref upath) = unified_env {
                    let _ = fs::remove_file(upath);
                }
                remove_unified_session_marker(user);
            }
            return ok_legacy;
        }
        if let Some(ref upath) = unified_env {
            let Ok(bytes) = serde_json::to_vec_pretty(cred_dict) else { return false };
            return py::replace_file(Path::new(upath), &bytes).is_ok();
        }
        return false;
    }

    if is_unified {
        let existing = read_cred_slot(TARGET_CREDENTIAL_UNIFIED);
        let unified_payload = build_unified_cred(cred_dict, existing.as_ref());
        let unified_ok = write_cred_slot(TARGET_CREDENTIAL_UNIFIED, CRED_USER_UNIFIED, &unified_payload);
        let _ = write_cred_slot(TARGET_CREDENTIAL, CRED_USER, cred_dict);
        if unified_ok {
            touch_unified_session_marker(user);
        }
        return unified_ok;
    }

    let legacy_ok = write_cred_slot(TARGET_CREDENTIAL, CRED_USER, cred_dict);
    if legacy_ok {
        let _ = delete_cred_slot(TARGET_CREDENTIAL_UNIFIED);
        remove_unified_session_marker(user);
    }
    legacy_ok
}

pub(crate) fn read_raw_credential() -> Option<Value> {
    read_raw_credential_with_source(&default_user_dir()).map(|(v, _)| v)
}

pub(crate) fn write_raw_credential(cred_dict: &Value) -> bool {
    write_raw_credential_for(&default_user_dir(), cred_dict)
}

#[cfg(test)]
fn delete_raw_credential() -> bool {
    let unified_env = env_non_empty("XY_AG_CRED_UNIFIED_FILE");
    let legacy_env = env_non_empty("XY_AG_CRED_FILE");
    if unified_env.is_some() || legacy_env.is_some() {
        let mut any = false;
        if let Some(path) = unified_env {
            any |= fs::remove_file(path).is_ok();
        }
        if let Some(path) = legacy_env {
            any |= fs::remove_file(path).is_ok();
        }
        return any;
    }
    let w_uni = wide(TARGET_CREDENTIAL_UNIFIED);
    let w_leg = wide(TARGET_CREDENTIAL);
    unsafe {
        let a = CredDeleteW(w_uni.as_ptr(), CRED_TYPE_GENERIC, 0) != 0;
        let b = CredDeleteW(w_leg.as_ptr(), CRED_TYPE_GENERIC, 0) != 0;
        a || b
    }
}

fn client_ctrl_disabled() -> bool {
    matches!(env_non_empty("XY_AG_NO_CLIENT_CTRL").as_deref(), Some(v) if v != "0" && !v.eq_ignore_ascii_case("false"))
}

fn get_process_status() -> Value {
    if client_ctrl_disabled() {
        return json!({"isRunning": false, "count": 0});
    }
    let Ok(out) = Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq Antigravity.exe", "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return json!({"isRunning": false, "count": 0});
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let count = text.lines().filter(|l| l.contains("Antigravity.exe")).count();
    json!({"isRunning": count > 0, "count": count})
}

fn any_process_alive(names: &[&str]) -> bool {
    for exe in names {
        if let Ok(out) = Command::new("tasklist")
            .args(["/FI", &format!("IMAGENAME eq {exe}"), "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if String::from_utf8_lossy(&out.stdout).lines().any(|l| l.contains(exe)) {
                return true;
            }
        }
    }
    false
}

fn kill_antigravity_clients() {
    if client_ctrl_disabled() {
        return;
    }
    let targets = ["Antigravity.exe", "language_server.exe", "language_server_windows_x64.exe"];
    for exe in targets {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", exe, "/T"])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && any_process_alive(&targets) {
        std::thread::sleep(Duration::from_millis(200));
    }
    std::thread::sleep(Duration::from_millis(300));
}

fn launch_antigravity_desktop(local_appdata: &Path, user: &Path) -> bool {
    if client_ctrl_disabled() {
        return false;
    }
    let candidates = [
        local_appdata.join("Programs").join("antigravity").join("Antigravity.exe"),
        local_appdata.join("Programs").join("Antigravity").join("Antigravity.exe"),
        user.join("AppData").join("Local").join("Programs").join("antigravity").join("Antigravity.exe"),
        user.join("AppData").join("Local").join("Programs").join("Antigravity").join("Antigravity.exe"),
    ];
    let Some(target) = candidates.into_iter().find(|p| p.exists()).or_else(|| crate::homes::installed_program("Antigravity.exe")) else {
        return false;
    };
    Command::new(target)
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .is_ok()
}

pub(crate) fn get_ls_quota_summary(timeout_ms: i32) -> Option<Value> {
    if client_ctrl_disabled() {
        return None;
    }
    let mut pid = None::<String>;
    let mut csrf = None::<String>;
    if let Ok(out) = Command::new("wmic")
        .args(["process", "where", "Name='language_server.exe'", "get", "ProcessId,CommandLine", "/format:csv"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if !line.contains("language_server.exe") {
                continue;
            }
            if let Some(last) = line.trim().rsplit(',').next() {
                if last.trim().chars().all(|c| c.is_ascii_digit()) && !last.trim().is_empty() {
                    pid = Some(last.trim().to_owned());
                }
            }
            if let Some(idx) = line.find("--csrf_token") {
                let rest = line[idx + 12..].trim_start_matches(['=', ' ']);
                let tok: String = rest.chars().take_while(|c| c.is_ascii_hexdigit() || *c == '-').collect();
                if tok.len() >= 8 {
                    csrf = Some(tok);
                }
            }
        }
    }
    if pid.is_none() || csrf.is_none() {
        if let Ok(out) = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "Get-CimInstance Win32_Process -Filter \"Name='language_server.exe'\" | Select-Object ProcessId,CommandLine | ConvertTo-Json -Compress",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) {
                let items = match val {
                    Value::Array(a) => a,
                    Value::Object(_) => vec![val],
                    _ => vec![],
                };
                for item in items {
                    if let (Some(p_id), Some(cmd)) = (item["ProcessId"].as_u64(), item["CommandLine"].as_str()) {
                        if let Some(idx) = cmd.find("--csrf_token") {
                            let rest = cmd[idx + 12..].trim_start_matches(['=', ' ']);
                            let tok: String = rest.chars().take_while(|c| c.is_ascii_hexdigit() || *c == '-').collect();
                            if tok.len() >= 8 {
                                pid = Some(p_id.to_string());
                                csrf = Some(tok);
                                break;
                            }
                        }
                    }
                }
            }
        }
    }
    let pid = pid?;
    let csrf = csrf?;
    let nets = Command::new("netstat")
        .args(["-ano", "-p", "TCP"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let mut ports = Vec::new();
    for line in String::from_utf8_lossy(&nets.stdout).lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 5 && cols[3].eq_ignore_ascii_case("LISTENING") && cols[4] == pid {
            if let Some(p) = cols[1].strip_prefix("127.0.0.1:").and_then(|s| s.parse::<u16>().ok()) {
                if !ports.contains(&p) {
                    ports.push(p);
                }
            }
        }
    }
    let body = br#"{"metadata":{"ideType":"ANTIGRAVITY"}}"#;
    for port in ports {
        let url = format!("http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/RetrieveUserQuotaSummary");
        let req = https::Request {
            url: &url,
            headers: &[
                ("Content-Type", "application/json"),
                ("Connect-Protocol-Version", "1"),
                ("X-Codeium-Csrf-Token", &csrf),
            ],
            body: Some(body),
            timeout_ms,
            proxy: false,
        };
        if let Ok(ans) = https::send_full(&req, 2 << 20) {
            if ans.status == 200 {
                if let Ok(data) = serde_json::from_slice::<Value>(&ans.body) {
                    return Some(if data["response"].is_object() { data["response"].clone() } else { data });
                }
            }
        }
    }
    None
}

fn decode_cred(hex: &str) -> String {
    let bytes = hex.as_bytes();
    let mut out = String::with_capacity(bytes.len() / 2);
    for i in (0..bytes.len()).step_by(2) {
        if let Ok(s) = std::str::from_utf8(&bytes[i..i + 2]) {
            if let Ok(v) = u8::from_str_radix(s, 16) {
                out.push((v ^ 0x5a) as char);
            }
        }
    }
    out
}

fn parse_jwt_payload(token: &str) -> Value {
    let mut parts = token.split('.');
    let Some(_) = parts.next() else { return json!({}) };
    let Some(raw_payload) = parts.next() else { return json!({}) };
    if raw_payload.is_empty() {
        return json!({});
    }
    let mut clean: String = raw_payload.chars().map(|c| match c { '-' => '+', '_' => '/', o => o }).collect();
    while clean.len() % 4 != 0 {
        clean.push('=');
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()) else {
        return json!({});
    };
    serde_json::from_slice::<Value>(&bytes).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))
}

fn parse_iso_timestamp(ts: &str) -> Option<DateTime<Utc>> {
    let s = ts.trim();
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    py::time(&Value::String(s.to_owned())).map(|d| d.with_timezone(&Utc))
}

fn oauth_endpoint() -> String {
    env_non_empty("XY_AG_OAUTH_URL").unwrap_or_else(|| DEFAULT_TOKEN_ENDPOINT.to_owned())
}

fn userinfo_endpoint() -> String {
    env_non_empty("XY_AG_USERINFO_URL").unwrap_or_else(|| DEFAULT_USERINFO_ENDPOINT.to_owned())
}

fn is_placeholder_email(email: &str) -> bool {
    let e = email.trim().to_ascii_lowercase();
    e.is_empty() || matches!(e.as_str(), "未登录" | "未知邮箱" | "unknown" | "unknown@google.com")
}

fn token_cache_key(token: &str) -> String {
    let digest = common::sha256(token.as_bytes()).unwrap_or([0u8; 32]);
    let mut hex = String::with_capacity(64);
    for b in digest {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

fn parse_expiry_epoch(val: &Value) -> Option<f64> {
    match val {
        Value::String(s) => parse_iso_timestamp(s).map(|dt| dt.timestamp_micros() as f64 / 1e6),
        Value::Number(n) => {
            let v = n.as_f64()?;
            Some(if v > 1e12 { v / 1000.0 } else { v })
        }
        _ => None,
    }
}

fn cred_matches_tokens(a: &Value, b: &Value) -> bool {
    let rt_a = a["token"]["refresh_token"].as_str().map(str::trim).unwrap_or("");
    let rt_b = b["token"]["refresh_token"].as_str().map(str::trim).unwrap_or("");
    if !rt_a.is_empty() && !rt_b.is_empty() {
        return rt_a == rt_b;
    }
    let at_a = a["token"]["access_token"].as_str().map(str::trim).unwrap_or("");
    let at_b = b["token"]["access_token"].as_str().map(str::trim).unwrap_or("");
    !at_a.is_empty() && !at_b.is_empty() && at_a == at_b
}

fn find_matching_profile_index(profiles: &[Value], cred: &Value, curr_email_low: &str) -> Option<usize> {
    let rt_cur = cred["token"]["refresh_token"].as_str().map(str::trim).unwrap_or("");
    if !rt_cur.is_empty() {
        if let Some(i) = profiles.iter().position(|p| {
            p["credential"]["token"]["refresh_token"].as_str().map(str::trim) == Some(rt_cur)
        }) {
            return Some(i);
        }
    }
    let at_cur = cred["token"]["access_token"].as_str().map(str::trim).unwrap_or("");
    if !at_cur.is_empty() {
        if let Some(i) = profiles.iter().position(|p| {
            p["credential"]["token"]["access_token"].as_str().map(str::trim) == Some(at_cur)
        }) {
            return Some(i);
        }
    }
    if !is_placeholder_email(curr_email_low) {
        let cur_uni = is_unified_cred(cred);
        if let Some(i) = profiles.iter().position(|p| {
            let p_cred = &p["credential"];
            let p_info = parse_cred_info(p_cred);
            let p_email = non_empty_str(&p["email"])
                .or_else(|| p_info["email"].as_str())
                .unwrap_or("")
                .to_lowercase();
            let p_uni = is_unified_cred(p_cred);
            !is_placeholder_email(&p_email) && p_email == curr_email_low && p_uni == cur_uni
        }) {
            return Some(i);
        }
        if let Some(i) = profiles.iter().position(|p| {
            let p_cred = &p["credential"];
            let p_info = parse_cred_info(p_cred);
            let p_email = non_empty_str(&p["email"])
                .or_else(|| p_info["email"].as_str())
                .unwrap_or("")
                .to_lowercase();
            !is_placeholder_email(&p_email) && p_email == curr_email_low
        }) {
            return Some(i);
        }
    }
    None
}

pub(crate) fn is_unified_cred(cred: &Value) -> bool {
    if !cred.is_object() {
        return false;
    }
    if cred["unified"].as_bool() == Some(true) {
        return true;
    }
    let scope = cred["token"]["scope"]
        .as_str()
        .or_else(|| cred["scope"].as_str())
        .unwrap_or("");
    if scope.contains("flexible-api") {
        return true;
    }
    let id_tok = non_empty_str(&cred["id_token"])
        .or_else(|| non_empty_str(&cred["token"]["id_token"]))
        .unwrap_or("");
    if !id_tok.is_empty() {
        let jwt = parse_jwt_payload(id_tok);
        for key in ["azp", "aud"] {
            if let Some(s) = jwt[key].as_str() {
                if s.starts_with("884354919052-") {
                    return true;
                }
            } else if let Some(arr) = jwt[key].as_array() {
                if arr.iter().any(|x| x.as_str().is_some_and(|s| s.starts_with("884354919052-"))) {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) fn find_agy_bin(local_appdata: &Path) -> Option<PathBuf> {
    if env_non_empty("XY_AG_DISABLE_AGY_CLI").as_deref() == Some("1") {
        return None;
    }
    if let Some(custom) = env_non_empty("XY_AG_AGY_BIN") {
        let p = PathBuf::from(custom);
        return p.is_file().then_some(p);
    }
    let direct = local_appdata.join("agy").join("bin").join("agy.exe");
    if direct.is_file() {
        return Some(direct);
    }
    let user_fb = default_user_dir().join("AppData").join("Local").join("agy").join("bin").join("agy.exe");
    if user_fb.is_file() {
        return Some(user_fb);
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in ["agy.exe", "agy.cmd", "agy"] {
            let cand = dir.join(name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

pub(crate) fn normalize_agy_usage_groups(raw: &Value) -> Option<Value> {
    let groups = raw["command"]["data"]["groups"]
        .as_array()
        .or_else(|| raw["groups"].as_array())?;
    if groups.is_empty() {
        return None;
    }
    let mut out_groups = Vec::with_capacity(groups.len());
    for g in groups {
        let mut out_buckets = Vec::new();
        if let Some(buckets) = g["buckets"].as_array() {
            for b in buckets {
                let frac = if !b["remaining_fraction"].is_null() {
                    b["remaining_fraction"].clone()
                } else {
                    b["remainingFraction"].clone()
                };
                out_buckets.push(json!({
                    "bucketId": non_empty_str(&b["id"]).or_else(|| non_empty_str(&b["bucketId"])).unwrap_or(""),
                    "displayName": non_empty_str(&b["name"]).or_else(|| non_empty_str(&b["displayName"])).unwrap_or(""),
                    "window": non_empty_str(&b["window"]).unwrap_or(""),
                    "remainingFraction": frac,
                    "resetTime": b.get("reset_time").filter(|v| !v.is_null()).or_else(|| b.get("resetTime")).cloned().unwrap_or(Value::Null),
                    "description": non_empty_str(&b["description"]).unwrap_or(""),
                }));
            }
        }
        out_groups.push(json!({
            "displayName": non_empty_str(&g["name"]).or_else(|| non_empty_str(&g["displayName"])).unwrap_or(""),
            "buckets": out_buckets,
        }));
    }
    (!out_groups.is_empty()).then(|| json!({"groups": out_groups, "source": "agy_cli"}))
}

fn stable_install_uuid(stable_key: &str) -> String {
    let d = common::sha256(format!("xy-ag-install:{stable_key}").as_bytes()).unwrap_or([0u8; 32]);
    let mut hex = String::with_capacity(32);
    for b in &d[..16] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

fn detect_local_proxy_url() -> Option<String> {
    for port in [7897u16, 7890, 10808] {
        let addr = std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, port));
        if std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(250)).is_ok() {
            return Some(format!("http://127.0.0.1:{port}"));
        }
    }
    None
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn fetch_quota_via_agy_cli(local_appdata: &Path, cred: &Value, stable_key: &str) -> (Option<Value>, Option<Value>) {
    static NEXT_AGY_TMP: AtomicU64 = AtomicU64::new(0);
    if !cred.is_object() {
        return (None, None);
    }
    let access_token = cred["token"]["access_token"].as_str().map(str::trim).unwrap_or("");
    let refresh_token = cred["token"]["refresh_token"].as_str().map(str::trim).unwrap_or("");
    if access_token.is_empty() && refresh_token.is_empty() {
        return (None, None);
    }
    if env_non_empty("XY_AG_AGY_BIN").is_none()
        && (access_token.starts_with("mock") || access_token.starts_with("tok_") || access_token.starts_with("valid_") || access_token == "acc_tok" || access_token.starts_with("old_"))
    {
        return (None, None);
    }
    let Some(agy) = find_agy_bin(local_appdata) else {
        return (None, None);
    };

    let tmp_root = std::env::temp_dir().join(format!(
        "xy-agy-quota-{}-{}",
        std::process::id(),
        NEXT_AGY_TMP.fetch_add(1, Ordering::Relaxed)
    ));
    let _guard = TempDirGuard(tmp_root.clone());
    let gem = tmp_root.join(".gemini");
    let cli = gem.join("antigravity-cli");
    if fs::create_dir_all(&cli).is_err() {
        return (None, None);
    }
    let _ = fs::write(cli.join("installation_id"), stable_install_uuid(stable_key));

    let is_uni = is_unified_cred(cred);
    let tok_file = if is_uni {
        let p = cli.join("antigravity-oauth-token-unified");
        let _ = fs::write(&p, serde_json::to_vec(cred).unwrap_or_default());
        let _ = fs::write(cli.join("antigravity-oauth-token-unified-session"), "1");
        let _ = fs::write(gem.join("antigravity-unified-session"), "1");
        p
    } else {
        let p = cli.join("antigravity-oauth-token");
        let _ = fs::write(&p, serde_json::to_vec(cred).unwrap_or_default());
        p
    };

    let mut updated_cred = None;
    for attempt in 0..3 {
        let mut cmd = if agy.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat")) {
            let mut c = Command::new("cmd");
            c.arg("/C").arg(&agy);
            c
        } else {
            Command::new(&agy)
        };
        cmd.args(["usage", "--json"])
            .creation_flags(CREATE_NO_WINDOW)
            .env("HOME", &tmp_root)
            .env("USERPROFILE", &tmp_root)
            .env("TMP", &tmp_root)
            .env("TEMP", &tmp_root)
            .env("GEMINI_HOME", &gem)
            .env("AGY_CLI_HOME", &cli)
            .env("AGY_CLI_FORCE_FILE_TOKEN_STORAGE", "1")
            .env("AGY_CLI_NONINTERACTIVE_HEADLESS", "1")
            .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
        if env_non_empty("HTTPS_PROXY").is_none() && env_non_empty("HTTP_PROXY").is_none() {
            if let Some(proxy_url) = detect_local_proxy_url() {
                cmd.env("HTTPS_PROXY", &proxy_url).env("HTTP_PROXY", &proxy_url);
            }
        }

        let Ok(out) = cmd.output() else {
            return (None, updated_cred);
        };

        if let Ok(raw_after) = fs::read_to_string(&tok_file) {
            if let Ok(after) = serde_json::from_str::<Value>(&raw_after) {
                if let Some(after_tok) = after.get("token").and_then(Value::as_object) {
                    let new_at = after_tok.get("access_token").and_then(Value::as_str).unwrap_or("");
                    let new_exp = after_tok.get("expiry").and_then(Value::as_str).unwrap_or("");
                    let old_exp = cred["token"]["expiry"].as_str().unwrap_or("");
                    if !new_at.is_empty() && (new_at != access_token || new_exp != old_exp) {
                        let mut merged = cred.clone();
                        if let Some(dst_tok) = merged.get_mut("token").and_then(Value::as_object_mut) {
                            for (k, v) in after_tok {
                                dst_tok.insert(k.clone(), v.clone());
                            }
                        } else {
                            merged["token"] = Value::Object(after_tok.clone());
                        }
                        if let Some(idt) = non_empty_str(&after["id_token"]) {
                            merged["id_token"] = Value::String(idt.to_owned());
                        }
                        if let Some(em) = non_empty_str(&after["id_token_email"]).filter(|s| !is_placeholder_email(s)) {
                            merged["id_token_email"] = Value::String(em.to_owned());
                        }
                        if is_uni {
                            merged["unified"] = Value::Bool(true);
                        }
                        updated_cred = Some(merged);
                    }
                }
            }
        }

        let stdout_txt = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        let stderr_txt = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        if let Ok(parsed) = serde_json::from_str::<Value>(&stdout_txt) {
            if let Some(bundle) = normalize_agy_usage_groups(&parsed) {
                return (Some(bundle), updated_cred);
            }
        }

        let combined = format!("{stdout_txt}\n{stderr_txt}");
        let upper = combined.to_ascii_uppercase();
        if upper.contains("TOS_VIOLATION") || upper.contains("VALIDATION_REQUIRED") || upper.contains("PERMISSION_DENIED") || combined.to_ascii_lowercase().contains("\"code\": 403") {
            let msg = if !stderr_txt.is_empty() { stderr_txt } else { stdout_txt };
            return (Some(json!({"_error_code": 403, "_error_msg": py::head(&msg, 240)})), updated_cred);
        }
        if attempt < 2 {
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    (None, updated_cred)
}

fn cloudcode_bases() -> Vec<String> {
    if let Some(b) = env_non_empty("XY_AG_CLOUDCODE_BASE") {
        return vec![b.trim_end_matches('/').to_owned()];
    }
    DEFAULT_CLOUDCODE_BASES.iter().map(|s| (*s).to_owned()).collect()
}

fn env_non_empty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

fn non_empty_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn form_encode(s: &str) -> String {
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

fn is_loopback_url(url: &str) -> bool {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")).unwrap_or(url);
    let host = rest.split(['/', '?']).next().unwrap_or("");
    let name = match host.rsplit_once(':') { Some((n, _)) if !n.ends_with(']') => n, _ => host };
    matches!(name, "127.0.0.1" | "localhost" | "[::1]")
}

fn generated_acc_id(seed: &str) -> String {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let slug: String = seed.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    let base = (unix_now_f64() as u64 % 10000).wrapping_add(SEQ.fetch_add(1, Ordering::Relaxed) * 7);
    format!("acc_{slug}_{}", base % 10000)
}

fn unix_now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn now_local_iso() -> String {
    Local::now().naive_local().format("%Y-%m-%dT%H:%M:%S%.6f").to_string()
}

fn now_hms() -> String {
    Local::now().format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    static ENV_GUARD: Mutex<()> = Mutex::new(());

    fn make_jwt(claims: Value) -> String {
        let h = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let p = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
        format!("{h}.{p}.sig")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("xy-ag-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn cred_and_fractional_expiry_parsing() {
        let future = (Utc::now() + TimeDelta::minutes(42)).format("%Y-%m-%dT%H:%M:%S.1234567-00:00").to_string();
        let cred = json!({
            "token": {
                "access_token": "ya29.test",
                "refresh_token": "1//test_rt",
                "expiry": future,
            },
            "id_token": make_jwt(json!({"email": "ag@example.com"})),
            "auth_method": "consumer",
        });
        let info = parse_cred_info(&cred);
        assert_eq!(info["email"], "ag@example.com");
        assert_eq!(info["has_refresh"], true);
        assert_eq!(info["is_expired"], false);
        assert!(info["exp_minutes"].as_i64().unwrap() >= 40);
    }

    #[test]
    fn explicit_window_quota_summary_and_schema_migration() {
        let raw = json!({
            "tier_id": "g1-pro-tier",
            "groups": [
                {
                    "displayName": "Claude / 3P",
                    "buckets": [
                        {"bucketId": "3p-5h", "remainingFraction": 0.75, "resetTime": "2026-12-25T10:00:00Z"},
                        {"bucketId": "3p-weekly", "remainingFraction": 0.5, "resetTime": "2026-12-30T00:00:00Z"}
                    ]
                }
            ],
            "models": {
                "gemini-2.5-pro-unlabelled": {
                    "quotaInfo": {"remainingFraction": 0.2, "resetTime": "2026-12-25T09:00:00Z"}
                },
                "gemini-2.5-flash-labelled": {
                    "quotaInfo": {"window": "five_hour", "remainingFraction": 0.85, "resetTime": "2026-12-25T08:00:00Z"}
                },
                "tab_autocomplete": {
                    "quotaInfo": {"window": "5h", "remainingFraction": 0.1}
                }
            }
        });
        let summary = parse_quota_summary(&raw);
        // Unlabelled gemini model must NOT fill gemini_5h or gemini_weekly!
        assert_eq!(summary["gemini_5h_pct"], 85.0);
        assert!(summary["gemini_weekly_pct"].is_null());
        assert_eq!(summary["tp_5h_pct"], 75.0);
        assert_eq!(summary["tp_weekly_pct"], 50.0);

        // Disk cache schema=1 without `quota_schema` rebuilds from `raw_groups` and drops guessed fields
        let base = temp_dir("schema");
        let data = base.join("data");
        let user = base.join("user");
        let local = base.join("local");
        fs::create_dir_all(&data).unwrap();
        let ag = Antigravity::new(&data, &user, &local);
        fs::write(
            ag.quota_cache_file(),
            json!({
                "quotas": {
                    "p1": {
                        "ts": unix_now_f64(),
                        "data": {
                            "tier": "free",
                            "summary": {"gemini_5h_pct": 100.0},
                            "raw_groups": [{
                                "displayName": "Gemini Models",
                                "buckets": [{"bucketId": "gem-5h", "remainingFraction": 0.4, "resetTime": "2026-12-25T08:00:00Z"}]
                            }]
                        }
                    }
                },
                "blocked": {
                    "p2": {"until": unix_now_f64() + 600.0, "reason": "TOS_VIOLATION"}
                }
            })
            .to_string(),
        )
        .unwrap();

        ag.ensure_disk_cache_loaded();
        let st = ag.quota_lock.lock().unwrap();
        assert_eq!(st.quotas.get("p1").unwrap().1["summary"]["gemini_5h_pct"], 40.0);
        assert_eq!(st.blocked.get("p2").unwrap().1, "TOS_VIOLATION");
        drop(st);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn crud_switch_and_403_breaker_isolation() {
        let _env_lock = ENV_GUARD.lock().unwrap();
        let base = temp_dir("iso");
        let data = base.join("data");
        let user = base.join("user");
        let local = base.join("local");
        fs::create_dir_all(&data).unwrap();
        let cred_file = base.join("cred.json");
        std::env::set_var("XY_AG_CRED_FILE", &cred_file);
        std::env::set_var("XY_AG_NO_CLIENT_CTRL", "1");

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let msg = r#"{"error":"TOS_VIOLATION"}"#;
                let resp = format!(
                    "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    msg.len(),
                    msg
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        std::env::set_var("XY_AG_CLOUDCODE_BASE", format!("http://127.0.0.1:{port}"));

        let ag = Antigravity::new(&data, &user, &local);
        let exp = (Utc::now() + TimeDelta::minutes(50)).to_rfc3339();
        let c1 = json!({"token": {"access_token": "ya29.real_looking_1", "refresh_token": "1//r1", "expiry": exp}, "id_token_email": "one@example.com"});
        let c2 = json!({"token": {"access_token": "ya29.real_looking_2", "refresh_token": "1//r2", "expiry": exp}, "id_token_email": "two@example.com"});
        assert_eq!(ag.add_or_update_profile("One", &c1, Some("p1"), "")["ok"], true);
        assert_eq!(ag.add_or_update_profile("Two", &c2, Some("p2"), "")["ok"], true);
        // Renaming without a sign-in keeps the stored one, and no answer carries it.
        let (_, saved) = ag.answer("POST", "/api/antigravity/profile/save", None, false, json!({"id": "p1", "name": "One", "credential": "", "notes": "n"}));
        assert_eq!(saved["ok"], true);
        assert_eq!(ag.load_profiles_data()["profiles"][0]["credential"], c1);
        assert_eq!(ag.add_or_update_profile("New", &json!(""), None, "")["ok"], false);
        assert_eq!(py::without_secrets(json!({"profiles": [{"id": "p1", "credential": {"token": {"refresh_token": "1//x"}}, "info": {"has_refresh": true}}]})), json!({"profiles": [{"id": "p1", "info": {"has_refresh": true}}]}));
        assert_eq!(ag.move_profile("p2", "top")["ok"], true);

        fs::write(data.join("_quota_cache.json"), b"{}").unwrap();
        assert_eq!(ag.switch_account("p2", false)["ok"], true);
        assert!(!data.join("_quota_cache.json").exists());
        assert_eq!(read_raw_credential().unwrap()["id_token_email"], "two@example.com");

        // Trigger 403 breaker via stub (loadCodeAssist returns 403 on 1st call; 2nd call hits breaker without network!)
        let q1 = ag.quota(Some("p2"), true, true);
        assert_eq!(q1["blocked"], true);
        let q2 = ag.quota(Some("p2"), true, true);
        assert_eq!(q2["blocked"], true);

        assert!(delete_raw_credential());
        drop(h);
        std::env::remove_var("XY_AG_CRED_FILE");
        std::env::remove_var("XY_AG_CLOUDCODE_BASE");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn numeric_expiry_date_and_alternate_email_fields() {
        let ms_future = ((unix_now_f64() + 1800.0) * 1000.0) as i64;
        let cred = json!({
            "token": {
                "access_token": "ya29.alt",
                "expiry_date": ms_future,
            },
            "user_email": "alt@example.com",
            "unified": true,
            "writer_id": "antigravity-desktop",
        });
        let info = parse_cred_info(&cred);
        assert_eq!(info["email"], "alt@example.com");
        assert_eq!(info["unified"], true);
        assert_eq!(info["writer_id"], "antigravity-desktop");
        assert_eq!(info["is_expired"], false);
        assert!(info["exp_minutes"].as_i64().unwrap() >= 28);
    }

    #[test]
    fn unified_slot_priority_dual_write_and_rt_matching() {
        let _env_lock = ENV_GUARD.lock().unwrap();
        let base = temp_dir("unified");
        let data = base.join("data");
        let user = base.join("user");
        let local = base.join("local");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&user).unwrap();

        let unified_file = base.join("cred_unified.json");
        let legacy_file = base.join("cred_legacy.json");
        std::env::set_var("XY_AG_CRED_UNIFIED_FILE", &unified_file);
        std::env::set_var("XY_AG_CRED_FILE", &legacy_file);
        std::env::set_var("XY_AG_NO_CLIENT_CTRL", "1");

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let h = std::thread::spawn(move || {
            for _ in 0..2 {
                if let Ok((mut sock, _)) = listener.accept() {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf);
                    let msg = r#"{"email":"unified@example.com"}"#;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        msg.len(),
                        msg
                    );
                    let _ = sock.write_all(resp.as_bytes());
                }
            }
        });
        std::env::set_var("XY_AG_USERINFO_URL", format!("http://127.0.0.1:{port}/oauth2/v2/userinfo"));

        let exp = (Utc::now() + TimeDelta::minutes(50)).to_rfc3339();
        // Legacy slot holds a stale old account, unified slot holds email-less active token matching p1 by RT!
        fs::write(&legacy_file, json!({"token": {"access_token": "ya29.stale", "refresh_token": "1//stale", "expiry": exp}, "id_token_email": "stale@example.com"}).to_string()).unwrap();
        fs::write(&unified_file, json!({"token": {"access_token": "ya29.unified_active", "refresh_token": "1//uni_rt_1", "expiry": exp}, "unified": true, "writer_id": "antigravity-desktop"}).to_string()).unwrap();

        let ag = Antigravity::new(&data, &user, &local);
        let p1_cred = json!({"token": {"access_token": "ya29.old_tok", "refresh_token": "1//uni_rt_1", "expiry": exp}});
        let p2_cred = json!({"token": {"access_token": "ya29.target_2", "refresh_token": "1//uni_rt_2", "expiry": exp}, "id_token_email": "target2@example.com", "unified": true, "writer_id": "wid-target-2"});
        let p3_cred = json!({"token": {"access_token": "ya29.target_3", "refresh_token": "1//leg_rt_3", "expiry": exp}, "id_token_email": "target2@example.com"});
        assert_eq!(ag.add_or_update_profile("UnifiedOne", &p1_cred, Some("p1"), "")["ok"], true);
        assert_eq!(ag.add_or_update_profile("TargetTwoUni", &p2_cred, Some("p2"), "")["ok"], true);
        assert_eq!(ag.add_or_update_profile("TargetThreeLeg", &p3_cred, Some("p3"), "")["ok"], true);

        let st = ag.status(false, false);
        assert_eq!(st["current_active"]["cred_source"], "unified");
        assert_eq!(st["current_active"]["email"], "unified@example.com");
        assert_eq!(st["active_profile_id"], "p1");

        // Switch to unified profile p2 -> unified slot preserved, legacy synced, session marker kept
        let sw = ag.switch_account("p2", false);
        assert_eq!(sw["ok"], true, "{sw}");
        assert!(user.join(".gemini").join("antigravity-unified-session").exists());
        let u_after: Value = serde_json::from_str(&fs::read_to_string(&unified_file).unwrap()).unwrap();
        let l_after: Value = serde_json::from_str(&fs::read_to_string(&legacy_file).unwrap()).unwrap();
        assert_eq!(u_after["unified"], true);
        assert_eq!(u_after["writer_id"], "wid-target-2");
        assert_eq!(u_after["token"]["refresh_token"], "1//uni_rt_2");
        assert_eq!(l_after["token"]["refresh_token"], "1//uni_rt_2");
        // Disambiguate p2 (unified) vs p3 (legacy) sharing email target2@example.com
        assert_eq!(ag.status(false, false)["active_profile_id"], "p2");

        // Switch to legacy profile p3 -> unified slot & marker removed, legacy slot active
        let sw3 = ag.switch_account("p3", false);
        assert_eq!(sw3["ok"], true, "{sw3}");
        assert!(!unified_file.exists());
        assert!(!user.join(".gemini").join("antigravity-unified-session").exists());
        let st3 = ag.status(false, false);
        assert_eq!(st3["current_active"]["cred_source"], "legacy");
        assert_eq!(st3["active_profile_id"], "p3");

        assert!(delete_raw_credential());
        drop(h);
        std::env::remove_var("XY_AG_CRED_UNIFIED_FILE");
        std::env::remove_var("XY_AG_CRED_FILE");
        std::env::remove_var("XY_AG_USERINFO_URL");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn is_unified_and_agy_usage_normalization() {
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(
            r#"{"azp":"884354919052-36trc1jjb3tguiac32ov6cod268c5blh.apps.googleusercontent.com"}"#,
        );
        assert!(is_unified_cred(&json!({"token": {"access_token": "x"}, "id_token": format!("h.{payload}.s")})));
        assert!(is_unified_cred(&json!({"token": {"access_token": "x", "scope": "https://www.googleapis.com/auth/flexible-api"}})));
        assert!(!is_unified_cred(&json!({"token": {"access_token": "x"}})));

        let sample = json!({
            "status": "SUCCESS",
            "command": {"name": "usage", "data": {"groups": [{
                "name": "Gemini Models",
                "buckets": [
                    {"id": "gemini-5h", "window": "5h", "remaining_fraction": 0.96, "reset_time": "2026-12-25T19:00:00Z"},
                    {"id": "gemini-weekly", "window": "weekly", "remaining_fraction": 0.84, "reset_time": "2026-12-27T03:00:00Z"}
                ]
            }]}}
        });
        let bundle = normalize_agy_usage_groups(&sample).unwrap();
        let parsed = parse_quota_summary(&bundle);
        assert_eq!(parsed["gemini_5h_pct"], 96.0);
        assert_eq!(parsed["gemini_weekly_pct"], 84.0);
        assert_ne!(stable_install_uuid("a"), stable_install_uuid("b"));
        assert_eq!(stable_install_uuid("a").len(), 36);
    }
}
