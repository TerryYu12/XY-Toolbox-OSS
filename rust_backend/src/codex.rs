//! OpenAI Codex multi-account matrix, quota query, OAuth refresh, and cold switch (`codex_switcher.py`).
use crate::{https, py};
use base64::Engine as _;
use chrono::{Local, Utc};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APP_AUMID: &str = r"shell:AppsFolder\OpenAI.Codex_2p2nqsd0c76g0!App";
const OPENAI_OAUTH_CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
const OPENAI_TOKEN_ENDPOINT: &str = "https://auth.openai.com/oauth/token";
const OPENAI_USAGE_ENDPOINT: &str = "https://chatgpt.com/backend-api/wham/usage";
const QUOTA_TTL_SECS: f64 = 45.0;

pub struct Codex {
    accounts_file: PathBuf,
    codex_dir: PathBuf,
    codex_plus_settings: PathBuf,
    quota_cache: Mutex<HashMap<String, (f64, Value)>>,
    io_lock: Mutex<()>,
}

impl Codex {
    pub fn new(data: &Path, user: &Path) -> Self {
        let codex_dir = resolve_codex_dir(user);
        Self {
            accounts_file: data.join("codex_accounts.json"),
            codex_dir,
            codex_plus_settings: user.join(".codex-session-delete").join("settings.json"),
            quota_cache: Mutex::new(HashMap::new()),
            io_lock: Mutex::new(()),
        }
    }

    pub fn answer(&self, method: &str, path: &str, query_id: Option<&str>, force: bool, body: Value) -> (u16, Value) {
        let payload = match (method, path) {
            ("GET", "/api/codex/status") => self.status(),
            ("GET", "/api/codex/quota") => self.quota(query_id.filter(|s| !s.is_empty()), force),
            ("POST", "/api/codex/switch") => {
                let target = non_empty_str(&body["target"]).unwrap_or("big");
                self.switch_account(target)
            }
            ("POST", "/api/codex/save_current") => {
                let name = body["name"].as_str().unwrap_or("");
                let pid = non_empty_str(&body["id"]);
                self.save_current_as_profile(name, pid)
            }
            ("POST", "/api/codex/profile/save") => {
                let name = body["name"].as_str().unwrap_or("");
                let auth_content = body["auth_content"].as_str().unwrap_or("");
                let pid = non_empty_str(&body["id"]);
                self.add_or_update_profile(name, auth_content, pid)
            }
            ("POST", "/api/codex/profile/delete") => {
                let pid = body["id"].as_str().unwrap_or("");
                self.delete_profile(pid)
            }
            ("POST", "/api/codex/reorder") => self.reorder_profiles(&body["order"]),
            ("POST", "/api/codex/profile/move") => {
                let pid = body["id"].as_str().unwrap_or("");
                let direction = non_empty_str(&body["direction"]).unwrap_or("up");
                self.move_profile(pid, direction)
            }
            ("POST", "/api/codex/exchange_rt") => {
                let rt = body["rt"].as_str().unwrap_or("").trim();
                exchange_codex_rt(rt)
            }
            ("POST", "/api/codex/refresh_token") => {
                let pid = body["id"].as_str().map(str::trim).filter(|s| !s.is_empty());
                self.refresh_profile(pid)
            }
            _ => return (404, json!({"error": "not found"})),
        };
        (200, payload)
    }

    fn auth_file(&self) -> PathBuf { self.codex_dir.join("auth.json") }
    fn config_file(&self) -> PathBuf { self.codex_dir.join("config.toml") }

    fn read_current_auth(&self) -> Option<Value> {
        let raw = fs::read_to_string(self.auth_file()).ok()?;
        serde_json::from_str::<Value>(&raw).ok().filter(Value::is_object)
    }

    fn write_current_auth(&self, content: &str) -> std::io::Result<()> {
        py::replace_file(&self.auth_file(), content.as_bytes())
    }

    fn load_profiles_data(&self) -> Value {
        let _guard = self.io_lock.lock().unwrap();
        self.load_profiles_unlocked()
    }

    fn load_profiles_unlocked(&self) -> Value {
        if let Ok(raw) = fs::read_to_string(&self.accounts_file) {
            if let Ok(data) = serde_json::from_str::<Value>(&raw) {
                if data.is_object() && data.get("profiles").is_some_and(Value::is_array) {
                    return data;
                }
            }
        }

        if let Ok(raw) = fs::read_to_string(&self.codex_plus_settings) {
            if let Ok(settings) = serde_json::from_str::<Value>(&raw) {
                let mut imported = Vec::new();
                if let Some(relay) = settings.get("relayProfiles").and_then(Value::as_array) {
                    let now_str = now_local_str();
                    for p in relay {
                        let Some(auth_str) = p.get("authContents").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                            continue;
                        };
                        let Ok(p_auth) = serde_json::from_str::<Value>(auth_str) else { continue };
                        let info = parse_auth_info(&p_auth);
                        if info["account_id"].as_str() != Some("未知ID") || info["has_refresh"].as_bool() == Some(true) {
                            imported.push(json!({
                                "id": p.get("id").cloned().unwrap_or(Value::Null),
                                "name": p.get("name").and_then(Value::as_str).unwrap_or("未命名账号"),
                                "authContents": auth_str,
                                "configContents": p.get("configContents").and_then(Value::as_str).unwrap_or(""),
                                "updated_at": now_str,
                            }));
                        }
                    }
                }
                let init_data = json!({
                    "active_profile_id": settings.get("activeRelayId").and_then(Value::as_str).unwrap_or("default"),
                    "profiles": imported,
                });
                self.save_profiles_unlocked(&init_data);
                return init_data;
            }
        }

        let mut profiles = Vec::new();
        let mut active_id = String::new();
        if let Some(curr_auth) = self.read_current_auth() {
            let info = parse_auth_info(&curr_auth);
            if info["account_id"].as_str() != Some("未知ID") {
                let email = info["email"].as_str().filter(|s| !s.is_empty()).unwrap_or("我的账号");
                let name = email.split('@').next().unwrap_or(email);
                active_id = "default".into();
                let cfg_str = fs::read_to_string(self.config_file()).unwrap_or_default();
                let auth_str = serde_json::to_string_pretty(&curr_auth).unwrap_or_default();
                profiles.push(json!({
                    "id": active_id,
                    "name": name,
                    "authContents": auth_str,
                    "configContents": cfg_str,
                    "updated_at": now_local_str(),
                }));
            }
        }

        let init_data = json!({
            "active_profile_id": active_id,
            "profiles": profiles,
        });
        if !init_data["profiles"].as_array().is_some_and(Vec::is_empty) {
            self.save_profiles_unlocked(&init_data);
        }
        init_data
    }

    fn save_profiles_unlocked(&self, data: &Value) -> bool {
        let Ok(bytes) = serde_json::to_vec_pretty(data) else { return false };
        if py::replace_file(&self.accounts_file, &bytes).is_err() {
            return false;
        }

        if let Ok(raw) = fs::read_to_string(&self.codex_plus_settings) {
            if let Ok(mut settings) = serde_json::from_str::<Value>(&raw) {
                if let Some(obj) = settings.as_object_mut() {
                    let existing = obj.get("relayProfiles").and_then(Value::as_array).cloned().unwrap_or_default();
                    let mut retained = Vec::new();
                    for p in existing {
                        let auth_str = p.get("authContents").and_then(Value::as_str).unwrap_or("");
                        if auth_str.is_empty() {
                            retained.push(p);
                        } else if let Ok(p_auth) = serde_json::from_str::<Value>(auth_str) {
                            let info = parse_auth_info(&p_auth);
                            if info["account_id"].as_str() == Some("未知ID")
                                && info["has_refresh"].as_bool() != Some(true)
                            {
                                retained.push(p);
                            }
                        } else {
                            retained.push(p);
                        }
                    }

                    let mut final_profiles = Vec::new();
                    if let Some(synced) = data.get("profiles").and_then(Value::as_array) {
                        for cp in synced {
                            final_profiles.push(json!({
                                "id": cp.get("id").cloned().unwrap_or(Value::Null),
                                "name": cp.get("name").cloned().unwrap_or(Value::Null),
                                "upstreamBaseUrl": "",
                                "protocol": "responses",
                                "relayMode": "official",
                                "officialMixApiKey": false,
                                "noAuth": false,
                                "hideOfficialUsageAlert": true,
                                "testModel": "",
                                "configContents": cp.get("configContents").and_then(Value::as_str).unwrap_or(""),
                                "authContents": cp.get("authContents").and_then(Value::as_str).unwrap_or(""),
                            }));
                        }
                    }
                    final_profiles.extend(retained);
                    obj.insert("relayProfiles".into(), Value::Array(final_profiles));
                    if let Some(active) = data.get("active_profile_id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                        obj.insert("activeRelayId".into(), Value::String(active.into()));
                    }
                    if let Ok(s_bytes) = serde_json::to_vec_pretty(&settings) {
                        let _ = py::replace_file(&self.codex_plus_settings, &s_bytes);
                    }
                }
            }
        }
        true
    }

    pub fn status(&self) -> Value {
        let curr_auth = self.read_current_auth();
        let data = self.load_profiles_data();
        let mut active_profile_id = data["active_profile_id"].as_str().unwrap_or("").to_owned();
        let curr_info = curr_auth.as_ref().map(parse_auth_info);

        if let Some(info) = &curr_info {
            if let Some(curr_acc_id) = info["account_id"].as_str().filter(|s| !s.is_empty() && *s != "未知ID") {
                if let Some(arr) = data["profiles"].as_array() {
                    for p in arr {
                        let p_auth_str = p["authContents"].as_str().unwrap_or("{}");
                        if let Ok(p_auth) = serde_json::from_str::<Value>(p_auth_str) {
                            if p_auth["tokens"]["account_id"].as_str() == Some(curr_acc_id) {
                                active_profile_id = p["id"].as_str().unwrap_or("").to_owned();
                                break;
                            }
                        }
                    }
                }
            }
        }

        let cache = self.quota_cache.lock().unwrap();
        let active_quota = curr_info
            .as_ref()
            .and_then(|i| i["account_id"].as_str())
            .filter(|s| !s.is_empty())
            .and_then(|id| cache.get(id).map(|(_, v)| v.clone()))
            .unwrap_or(Value::Null);

        let mut profiles = Vec::new();
        if let Some(arr) = data["profiles"].as_array() {
            for p in arr {
                let pid = p["id"].as_str().unwrap_or("");
                let auth_str = p["authContents"].as_str().unwrap_or("");
                let mut p_info = Value::Null;
                let mut p_quota = Value::Null;
                if !auth_str.is_empty() {
                    if let Ok(p_auth) = serde_json::from_str::<Value>(auth_str) {
                        let parsed = parse_auth_info(&p_auth);
                        if let Some(acc_id) = parsed["account_id"].as_str().filter(|s| !s.is_empty()) {
                            if let Some((_, q)) = cache.get(acc_id) {
                                p_quota = q.clone();
                            }
                        }
                        p_info = parsed;
                    }
                }
                profiles.push(json!({
                    "id": p.get("id").cloned().unwrap_or(Value::Null),
                    "name": p.get("name").cloned().unwrap_or(Value::Null),
                    "is_active": pid == active_profile_id,
                    "info": p_info,
                    "quota": p_quota,
                    "has_auth": !auth_str.is_empty(),
                    "updated_at": p.get("updated_at").cloned().unwrap_or(Value::Null),
                }));
            }
        }

        json!({
            "ok": true,
            "active_profile_id": active_profile_id,
            "current_active": curr_info.unwrap_or(Value::Null),
            "active_quota": active_quota,
            "profiles": profiles,
        })
    }

    pub fn refresh_profile(&self, profile_id: Option<&str>) -> Value {
        let data = self.load_profiles_data();
        let profiles = data["profiles"].as_array().cloned().unwrap_or_default();

        let target_idx = if let Some(pid) = profile_id {
            let found = profiles.iter().position(|p| p["id"].as_str() == Some(pid));
            if found.is_none() {
                return json!({"ok": false, "error": format!("找不到预设 ID '{pid}'")});
            }
            found
        } else {
            let curr_auth = self.read_current_auth();
            let active_id = data["active_profile_id"].as_str().unwrap_or("");
            let found = profiles.iter().position(|p| p["id"].as_str() == Some(active_id));
            if found.is_none() {
                if let Some(ca) = curr_auth {
                    let rt = ca["tokens"]["refresh_token"].as_str().unwrap_or("");
                    if rt.is_empty() {
                        return json!({"ok": false, "error": "当前 auth.json 无 refresh_token，无法续期"});
                    }
                    let ex = exchange_codex_rt(rt);
                    if ex["ok"].as_bool() != Some(true) {
                        return ex;
                    }
                    let _ = self.write_current_auth(ex["auth_content"].as_str().unwrap_or(""));
                    let email = ex["email"].as_str().unwrap_or("");
                    return json!({
                        "ok": true,
                        "message": format!("成功刷新当前账号 {email}！"),
                        "email": email,
                    });
                }
            }
            found
        };

        let Some(idx) = target_idx else {
            return json!({"ok": false, "error": "未找到要刷新的预设"});
        };
        let target_profile = &profiles[idx];
        let p_auth_str = target_profile["authContents"].as_str().unwrap_or("");
        if p_auth_str.is_empty() {
            return json!({"ok": false, "error": "该预设凭据内容为空"});
        }
        let p_auth = match serde_json::from_str::<Value>(p_auth_str) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": format!("凭据解析失败: {e}")}),
        };
        let pname = target_profile["name"].as_str().unwrap_or("").to_owned();
        let pid_str = target_profile["id"].as_str().unwrap_or("").to_owned();
        let rt = p_auth["tokens"]["refresh_token"].as_str().unwrap_or("");
        if rt.is_empty() {
            return json!({"ok": false, "error": format!("预设「{pname}」没有 refresh_token，无法自动续期")});
        }

        let ex = exchange_codex_rt(rt);
        if ex["ok"].as_bool() != Some(true) {
            return ex;
        }
        let auth_content = ex["auth_content"].as_str().unwrap_or("").to_owned();
        let email = ex["email"].as_str().unwrap_or("").to_owned();
        let account_id = ex["account_id"].as_str().unwrap_or("").to_owned();

        // Reload just before updating so concurrent profile edits are not lost across network I/O.
        let _guard = self.io_lock.lock().unwrap();
        let mut latest = self.load_profiles_unlocked();
        let active_id = latest["active_profile_id"].as_str().unwrap_or("").to_owned();
        if let Some(arr) = latest["profiles"].as_array_mut() {
            if let Some(item) = arr.iter_mut().find(|p| p["id"].as_str() == Some(&pid_str)) {
                item["authContents"] = Value::String(auth_content.clone());
                item["updated_at"] = Value::String(now_local_str());
            }
        }
        self.save_profiles_unlocked(&latest);

        if let Some(curr_auth) = self.read_current_auth() {
            let curr_acc_id = curr_auth["tokens"]["account_id"].as_str().unwrap_or("");
            if curr_acc_id == account_id || pid_str == active_id {
                let _ = self.write_current_auth(&auth_content);
            }
        }

        json!({
            "ok": true,
            "message": format!("已成功刷新「{pname}」({email}) 凭据！"),
            "email": email,
            "account_id": account_id,
        })
    }

    pub fn quota(&self, profile_id: Option<&str>, force: bool) -> Value {
        self.quota_inner(profile_id, force, true)
    }

    fn quota_inner(&self, profile_id: Option<&str>, force: bool, allow_401_retry: bool) -> Value {
        let mut target_pid = profile_id.map(str::to_owned);
        let mut target_auth: Option<Value> = None;

        if let Some(pid) = profile_id {
            let data = self.load_profiles_data();
            if let Some(arr) = data["profiles"].as_array() {
                if let Some(p) = arr.iter().find(|p| p["id"].as_str() == Some(pid)) {
                    target_auth = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")).ok();
                }
            }
        } else {
            target_auth = self.read_current_auth();
            if target_auth.is_none() {
                let data = self.load_profiles_data();
                let active_id = data["active_profile_id"].as_str().unwrap_or("");
                if let Some(arr) = data["profiles"].as_array() {
                    if let Some(p) = arr.iter().find(|p| p["id"].as_str() == Some(active_id)) {
                        target_pid = Some(active_id.to_owned());
                        target_auth = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")).ok();
                    }
                }
            }
        }

        let Some(mut auth) = target_auth.filter(Value::is_object) else {
            return json!({"ok": false, "error": "未找到有效账号凭据"});
        };

        let mut access_token = auth["tokens"]["access_token"].as_str().unwrap_or("").to_owned();
        let mut account_id = auth["tokens"]["account_id"].as_str().unwrap_or("").to_owned();
        let refresh_token = auth["tokens"]["refresh_token"].as_str().unwrap_or("").to_owned();

        let cache_key = if !account_id.is_empty() {
            account_id.clone()
        } else if !access_token.is_empty() {
            py::head(&access_token, 20).to_owned()
        } else {
            "default".to_owned()
        };

        let now = unix_now_f64();
        if !force {
            let cache = self.quota_cache.lock().unwrap();
            if let Some((ts, cached)) = cache.get(&cache_key) {
                if now - *ts < QUOTA_TTL_SECS {
                    return cached.clone();
                }
            }
        }

        let info = parse_auth_info(&auth);
        if (info["is_expired"].as_bool() == Some(true) || access_token.is_empty()) && !refresh_token.is_empty() {
            let ref_res = self.refresh_profile(target_pid.as_deref());
            if ref_res["ok"].as_bool() == Some(true) {
                if let Some(pid) = target_pid.as_deref() {
                    let d = self.load_profiles_data();
                    if let Some(arr) = d["profiles"].as_array() {
                        if let Some(p) = arr.iter().find(|p| p["id"].as_str() == Some(pid)) {
                            if let Ok(a) = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")) {
                                auth = a;
                                access_token = auth["tokens"]["access_token"].as_str().unwrap_or("").to_owned();
                                account_id = auth["tokens"]["account_id"].as_str().unwrap_or("").to_owned();
                            }
                        }
                    }
                } else if let Some(ca) = self.read_current_auth() {
                    auth = ca;
                    access_token = auth["tokens"]["access_token"].as_str().unwrap_or("").to_owned();
                    account_id = auth["tokens"]["account_id"].as_str().unwrap_or("").to_owned();
                }
            }
        }

        if access_token.is_empty() {
            return json!({"ok": false, "error": "凭据缺少 access_token"});
        }

        let url = usage_endpoint();
        let bearer = format!("Bearer {access_token}");
        let mut headers = vec![
            ("Authorization", bearer.as_str()),
            ("User-Agent", "codex-cli"),
            ("Accept", "application/json"),
        ];
        if !account_id.is_empty() && account_id != "未知ID" {
            headers.push(("ChatGPT-Account-ID", account_id.as_str()));
        }

        let req = https::Request {
            url: &url,
            headers: &headers,
            body: None,
            timeout_ms: 12_000,
            proxy: !is_loopback_url(&url),
        };
        let ans = match https::send_full(&req, 4 << 20) {
            Ok(a) => a,
            Err(e) => return json!({"ok": false, "error": format!("网络连接异常: {e}")}),
        };

        if ans.status != 200 {
            if ans.status == 401 && allow_401_retry && !refresh_token.is_empty() {
                let ref_res = self.refresh_profile(target_pid.as_deref());
                if ref_res["ok"].as_bool() == Some(true) {
                    return self.quota_inner(target_pid.as_deref(), true, false);
                }
            }
            let err_msg = String::from_utf8_lossy(&ans.body);
            return json!({"ok": false, "error": format!("额度查询失败 ({}): {}", ans.status, py::head(&err_msg, 120))});
        }

        let raw_data: Value = match serde_json::from_slice(&ans.body) {
            Ok(v) => v,
            Err(e) => return json!({"ok": false, "error": format!("网络连接异常: {e}")}),
        };

        let plan_type = raw_data["plan_type"].as_str().unwrap_or("plus");
        let rate_limit = &raw_data["rate_limit"];
        let primary = &rate_limit["primary_window"];
        let secondary = &rate_limit["secondary_window"];

        let res = json!({
            "ok": true,
            "plan_type": plan_type,
            "primary_window": {
                "used_percent": json_or(&primary["used_percent"], json!(0)),
                "limit_window_seconds": json_or(&primary["limit_window_seconds"], json!(18000)),
                "reset_after_seconds": json_or(&primary["reset_after_seconds"], json!(0)),
                "reset_at": primary.get("reset_at").cloned().unwrap_or(Value::Null),
            },
            "secondary_window": {
                "used_percent": json_or(&secondary["used_percent"], json!(0)),
                "limit_window_seconds": json_or(&secondary["limit_window_seconds"], json!(604800)),
                "reset_after_seconds": json_or(&secondary["reset_after_seconds"], json!(0)),
                "reset_at": secondary.get("reset_at").cloned().unwrap_or(Value::Null),
            },
            "code_review": raw_data.get("code_review_rate_limit").cloned().unwrap_or(Value::Null),
            "updated_at": Local::now().format("%H:%M:%S").to_string(),
        });

        self.quota_cache.lock().unwrap().insert(cache_key, (now, res.clone()));
        res
    }

    pub fn save_current_as_profile(&self, name: &str, profile_id: Option<&str>) -> Value {
        let Some(curr_auth) = self.read_current_auth() else {
            return json!({"ok": false, "error": "本地未找到 Codex auth.json，请先在 Codex Desktop 登录账号"});
        };

        let info = parse_auth_info(&curr_auth);
        let email = info["email"].as_str().filter(|s| !s.is_empty()).unwrap_or("codex_user").to_owned();
        let acc_id = info["account_id"].as_str().filter(|s| !s.is_empty()).unwrap_or("未知ID").to_owned();

        let trimmed = name.trim();
        let final_name = if trimmed.is_empty() {
            email.split('@').next().unwrap_or(&email).to_owned()
        } else {
            trimmed.to_owned()
        };

        let auth_str = serde_json::to_string_pretty(&curr_auth).unwrap_or_default();
        let cfg_str = fs::read_to_string(self.config_file()).unwrap_or_default();
        let now_str = now_local_str();

        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let mut profiles = data["profiles"].as_array().cloned().unwrap_or_default();

        let mut target_idx = None;
        if let Some(pid) = profile_id {
            target_idx = profiles.iter().position(|p| p["id"].as_str() == Some(pid));
        } else {
            for (i, p) in profiles.iter().enumerate() {
                if let Ok(pa) = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")) {
                    let p_acc_id = pa["tokens"]["account_id"].as_str().unwrap_or("");
                    let p_info = parse_auth_info(&pa);
                    let p_email = p_info["email"].as_str().unwrap_or("");
                    if (acc_id != "未知ID" && p_acc_id == acc_id) || (email != "未知邮箱" && p_email == email) {
                        target_idx = Some(i);
                        break;
                    }
                }
            }
        }

        let target_id = if let Some(idx) = target_idx {
            let item = &mut profiles[idx];
            item["name"] = Value::String(final_name.clone());
            item["authContents"] = Value::String(auth_str);
            if !cfg_str.is_empty() {
                item["configContents"] = Value::String(cfg_str);
            }
            item["updated_at"] = Value::String(now_str);
            item["id"].as_str().unwrap_or("").to_owned()
        } else {
            let id = unique_acc_id(&profiles);
            profiles.push(json!({
                "id": id,
                "name": final_name,
                "authContents": auth_str,
                "configContents": cfg_str,
                "updated_at": now_str,
            }));
            id
        };

        data["active_profile_id"] = Value::String(target_id.clone());
        data["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&data);

        json!({
            "ok": true,
            "id": target_id,
            "name": final_name,
            "email": email,
            "message": format!("成功保存账号预设「{final_name}」({email})！"),
        })
    }

    pub fn add_or_update_profile(&self, name: &str, auth_content: &str, profile_id: Option<&str>) -> Value {
        let name = name.trim();
        if name.is_empty() {
            return json!({"ok": false, "error": "请输入预设名称"});
        }
        let raw_auth = auth_content.trim();
        if raw_auth.is_empty() {
            return json!({"ok": false, "error": "请输入或导入 auth.json 内容"});
        }
        let auth_dict = match serde_json::from_str::<Value>(raw_auth) {
            Ok(v) if v.is_object() && v.get("tokens").is_some() => v,
            Ok(_) => return json!({"ok": false, "error": "凭据格式不正确：必须是包含 tokens 对象的 auth.json 结构"}),
            Err(e) => return json!({"ok": false, "error": format!("JSON 解析失败: {e}")}),
        };

        let info = parse_auth_info(&auth_dict);
        let email = info["email"].as_str().unwrap_or("").to_owned();
        let p_acc_id = auth_dict["tokens"]["account_id"].as_str().unwrap_or("");
        let auth_str = serde_json::to_string_pretty(&auth_dict).unwrap_or_default();
        let now_str = now_local_str();

        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let mut profiles = data["profiles"].as_array().cloned().unwrap_or_default();

        let mut target_idx = None;
        if let Some(pid) = profile_id {
            target_idx = profiles.iter().position(|p| p["id"].as_str() == Some(pid));
        } else {
            for (i, p) in profiles.iter().enumerate() {
                if let Ok(pa) = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")) {
                    let existing_info = parse_auth_info(&pa);
                    let e_match = !email.is_empty() && email != "未知邮箱" && existing_info["email"].as_str() == Some(&email);
                    let a_match = !p_acc_id.is_empty() && p_acc_id != "未知ID" && pa["tokens"]["account_id"].as_str() == Some(p_acc_id);
                    if e_match || a_match {
                        target_idx = Some(i);
                        break;
                    }
                }
            }
        }

        let target_id = if let Some(idx) = target_idx {
            let item = &mut profiles[idx];
            item["name"] = Value::String(name.to_owned());
            item["authContents"] = Value::String(auth_str);
            item["updated_at"] = Value::String(now_str);
            item["id"].as_str().unwrap_or("").to_owned()
        } else {
            let id = profile_id.map(str::to_owned).unwrap_or_else(|| unique_acc_id(&profiles));
            profiles.push(json!({
                "id": id,
                "name": name,
                "authContents": auth_str,
                "configContents": "",
                "updated_at": now_str,
            }));
            id
        };

        data["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&data);

        json!({
            "ok": true,
            "id": target_id,
            "name": name,
            "email": email,
            "message": format!("已成功保存预设「{name}」！"),
        })
    }

    pub fn delete_profile(&self, profile_id: &str) -> Value {
        if profile_id.is_empty() {
            return json!({"ok": false, "error": "缺少要删除的预设 ID"});
        }

        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let profiles = data["profiles"].as_array().cloned().unwrap_or_default();
        let Some(found) = profiles.iter().find(|p| p["id"].as_str() == Some(profile_id)) else {
            return json!({"ok": false, "error": format!("未找到 ID 为 '{profile_id}' 的预设")});
        };
        let found_name = found["name"].as_str().unwrap_or("").to_owned();

        let remaining: Vec<Value> = profiles.into_iter().filter(|p| p["id"].as_str() != Some(profile_id)).collect();
        if data["active_profile_id"].as_str() == Some(profile_id) {
            let first = remaining.first().and_then(|p| p["id"].as_str()).unwrap_or("").to_owned();
            data["active_profile_id"] = Value::String(first);
        }
        data["profiles"] = Value::Array(remaining);
        self.save_profiles_unlocked(&data);

        json!({"ok": true, "message": format!("已成功删除预设「{found_name}」")})
    }

    pub fn reorder_profiles(&self, order_val: &Value) -> Value {
        let order_ids: Vec<String> = if order_val.is_null() {
            Vec::new()
        } else if let Some(arr) = order_val.as_array() {
            arr.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()
        } else {
            return json!({"ok": false, "error": "order_ids 必须为列表"});
        };

        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let profiles = data["profiles"].as_array().cloned().unwrap_or_default();
        let mut map: Vec<(Option<String>, Value)> = profiles
            .into_iter()
            .map(|p| (p["id"].as_str().map(str::to_owned), p))
            .collect();

        let mut reordered = Vec::new();
        for pid in order_ids {
            if let Some(pos) = map.iter().position(|(id, _)| id.as_deref() == Some(&pid)) {
                reordered.push(map.remove(pos).1);
            }
        }
        for (_, remaining) in map {
            reordered.push(remaining);
        }

        data["profiles"] = Value::Array(reordered);
        self.save_profiles_unlocked(&data);
        json!({"ok": true, "message": "账号矩阵排序已更新"})
    }

    pub fn move_profile(&self, profile_id: &str, direction: &str) -> Value {
        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let mut profiles = data["profiles"].as_array().cloned().unwrap_or_default();
        let Some(idx) = profiles.iter().position(|p| p["id"].as_str() == Some(profile_id)) else {
            return json!({"ok": false, "error": format!("未找到 ID 为 '{profile_id}' 的预设")});
        };

        match direction {
            "top" => {
                if idx > 0 {
                    let item = profiles.remove(idx);
                    profiles.insert(0, item);
                }
            }
            "up" => {
                if idx > 0 {
                    profiles.swap(idx - 1, idx);
                }
            }
            "down" => {
                if idx + 1 < profiles.len() {
                    profiles.swap(idx, idx + 1);
                }
            }
            other => return json!({"ok": false, "error": format!("未知移动方向 '{other}'")}),
        }

        data["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&data);
        json!({"ok": true, "message": "排序已更新"})
    }

    pub fn switch_account(&self, target_key: &str) -> Value {
        let target_id = profile_alias(&target_key.to_lowercase()).unwrap_or(target_key);

        let _guard = self.io_lock.lock().unwrap();
        let mut data = self.load_profiles_unlocked();
        let mut profiles = data["profiles"].as_array().cloned().unwrap_or_default();

        let Some(target_idx) = profiles
            .iter()
            .position(|p| p["id"].as_str() == Some(target_id) || p["name"].as_str() == Some(target_key))
        else {
            return json!({"ok": false, "error": format!("找不到预设 '{target_key}' 或该预设缺少凭据")});
        };
        let target_auth_content = profiles[target_idx]["authContents"].as_str().unwrap_or("").to_owned();
        if target_auth_content.is_empty() {
            return json!({"ok": false, "error": format!("找不到预设 '{target_key}' 或该预设缺少凭据")});
        }

        if let Some(curr_auth) = self.read_current_auth() {
            if let Some(curr_acc_id) = curr_auth["tokens"]["account_id"].as_str() {
                let updated_json = serde_json::to_string_pretty(&curr_auth).unwrap_or_default();
                let now_str = now_local_str();
                for p in &mut profiles {
                    if let Ok(p_dict) = serde_json::from_str::<Value>(p["authContents"].as_str().unwrap_or("{}")) {
                        if p_dict["tokens"]["account_id"].as_str() == Some(curr_acc_id) {
                            p["authContents"] = Value::String(updated_json);
                            p["updated_at"] = Value::String(now_str);
                            break;
                        }
                    }
                }
            }
        }

        kill_codex_clients();

        if let Err(e) = self.write_current_auth(&target_auth_content) {
            return json!({"ok": false, "error": format!("写入 auth.json 失败: {e}")});
        }

        if let Ok(latest_cfg) = fs::read_to_string(self.config_file()) {
            profiles[target_idx]["configContents"] = Value::String(latest_cfg);
        }

        let target_id_out = profiles[target_idx]["id"].as_str().unwrap_or("").to_owned();
        let target_name = profiles[target_idx]["name"].as_str().unwrap_or("").to_owned();
        data["active_profile_id"] = Value::String(target_id_out);
        data["profiles"] = Value::Array(profiles);
        self.save_profiles_unlocked(&data);

        launch_codex_desktop();

        let target_email = serde_json::from_str::<Value>(&target_auth_content)
            .ok()
            .and_then(|v| parse_auth_info(&v)["email"].as_str().map(str::to_owned))
            .unwrap_or_else(|| "未知邮箱".into());

        json!({
            "ok": true,
            "target_name": target_name,
            "target_email": target_email,
            "message": format!("成功切换至 {target_name} ({target_email}) 并已冷启动客户端！"),
        })
    }
}

pub fn parse_jwt_payload(token: &str) -> Value {
    let mut parts = token.split('.');
    let Some(_) = parts.next() else { return json!({}) };
    let Some(raw_payload) = parts.next() else { return json!({}) };
    if raw_payload.is_empty() {
        return json!({});
    }
    let mut clean: String = raw_payload.chars().map(|c| match c { '-' => '+', '_' => '/', other => other }).collect();
    while clean.len() % 4 != 0 {
        clean.push('=');
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()) else {
        return json!({});
    };
    let text = String::from_utf8_lossy(&bytes);
    serde_json::from_str::<Value>(&text).ok().filter(Value::is_object).unwrap_or_else(|| json!({}))
}

pub fn parse_auth_info(auth_dict: &Value) -> Value {
    let tokens = if auth_dict.is_object() { &auth_dict["tokens"] } else { &Value::Null };
    let id_t = tokens["id_token"].as_str().unwrap_or("");
    let at = tokens["access_token"].as_str().unwrap_or("");
    let info = if !id_t.is_empty() { parse_jwt_payload(id_t) } else { json!({}) };
    let at_info = if !at.is_empty() { parse_jwt_payload(at) } else { json!({}) };

    let email = non_empty_str(&info["email"])
        .or_else(|| non_empty_str(&at_info["https://api.openai.com/profile"]["email"]))
        .or_else(|| non_empty_str(&at_info["email"]))
        .or_else(|| non_empty_str(&tokens["account_email"]))
        .unwrap_or("未知邮箱");

    let account_id = non_empty_str(&tokens["account_id"])
        .or_else(|| non_empty_str(&at_info["https://api.openai.com/auth"]["chatgpt_account_id"]))
        .or_else(|| non_empty_str(&info["https://api.openai.com/auth"]["chatgpt_account_id"]))
        .unwrap_or("未知ID");

    let plan_type = non_empty_str(&at_info["https://api.openai.com/auth"]["chatgpt_plan_type"])
        .or_else(|| non_empty_str(&info["https://api.openai.com/auth"]["chatgpt_plan_type"]))
        .unwrap_or("plus");

    let exp_val = [at_info.get("exp"), info.get("exp")]
        .into_iter()
        .flatten()
        .find(|v| py::truthy(v))
        .cloned()
        .unwrap_or(Value::Null);

    let (exp_minutes, is_expired) = if let Some(exp) = exp_val.as_f64() {
        let diff = exp - unix_now_f64();
        (json!((diff / 60.0).floor() as i64), diff <= 0.0)
    } else {
        (Value::Null, false)
    };

    json!({
        "account_id": account_id,
        "email": email,
        "plan_type": plan_type,
        "exp_timestamp": exp_val,
        "exp_minutes": exp_minutes,
        "is_expired": is_expired,
        "has_refresh": py::truthy(&tokens["refresh_token"]),
        "last_refresh": auth_dict.get("last_refresh").cloned().unwrap_or(Value::Null),
    })
}

pub fn exchange_codex_rt(rt: &str) -> Value {
    let clean_rt = rt.trim();
    if clean_rt.is_empty() {
        return json!({"ok": false, "error": "刷新令牌 (RT) 不能为空"});
    }

    let body = format!(
        "grant_type=refresh_token&refresh_token={}&client_id={}",
        form_encode(clean_rt),
        form_encode(OPENAI_OAUTH_CLIENT_ID)
    );
    let url = oauth_endpoint();
    let req = https::Request {
        url: &url,
        headers: &[
            ("Content-Type", "application/x-www-form-urlencoded"),
            ("User-Agent", "codex-cli"),
            ("Accept", "application/json"),
        ],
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
        return json!({"ok": false, "error": format!("OpenAI OAuth 拒绝 ({}): {}", ans.status, py::head(&err_msg, 200))});
    }
    let data: Value = match serde_json::from_slice(&ans.body) {
        Ok(v) => v,
        Err(e) => return json!({"ok": false, "error": format!("网络请求失败: {e}")}),
    };
    let Some(access_token) = non_empty_str(&data["access_token"]) else {
        return json!({"ok": false, "error": "返回未包含有效 access_token"});
    };

    let new_refresh_token = non_empty_str(&data["refresh_token"]).unwrap_or(clean_rt);
    let id_token = data["id_token"].as_str().unwrap_or("");
    let expires_in = json_or(&data["expires_in"], json!(3600));

    let id_info = if !id_token.is_empty() { parse_jwt_payload(id_token) } else { json!({}) };
    let acc_info = parse_jwt_payload(access_token);

    let email = non_empty_str(&id_info["email"])
        .or_else(|| non_empty_str(&acc_info["https://api.openai.com/profile"]["email"]))
        .or_else(|| non_empty_str(&acc_info["email"]))
        .unwrap_or("codex_user@openai.com");
    let account_id = non_empty_str(&acc_info["https://api.openai.com/auth"]["chatgpt_account_id"])
        .or_else(|| non_empty_str(&id_info["https://api.openai.com/auth"]["chatgpt_account_id"]))
        .unwrap_or("未知ID");
    let plan_type = non_empty_str(&acc_info["https://api.openai.com/auth"]["chatgpt_plan_type"]).unwrap_or("plus");

    let auth_dict = json!({
        "auth_mode": "chatgpt",
        "OPENAI_API_KEY": null,
        "tokens": {
            "access_token": access_token,
            "refresh_token": new_refresh_token,
            "id_token": id_token,
            "account_id": account_id,
        },
        "last_refresh": Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
    });
    let auth_content = serde_json::to_string_pretty(&auth_dict).unwrap_or_default();

    json!({
        "ok": true,
        "email": email,
        "account_id": account_id,
        "plan_type": plan_type,
        "expires_in": expires_in,
        "auth_dict": auth_dict,
        "auth_content": auth_content,
    })
}

fn resolve_codex_dir(user: &Path) -> PathBuf {
    if let Some(dir) = env_non_empty("XY_CODEX_DIR") {
        return PathBuf::from(dir);
    }
    crate::homes::codex(user).swap_remove(0)
}

fn client_ctrl_disabled() -> bool {
    matches!(env_non_empty("XY_CODEX_NO_CLIENT_CTRL").as_deref(), Some(v) if v != "0" && !v.eq_ignore_ascii_case("false"))
}

fn kill_codex_clients() {
    if client_ctrl_disabled() {
        return;
    }
    for exe in ["ChatGPT.exe", "codex.exe"] {
        let _ = Command::new("taskkill")
            .args(["/F", "/IM", exe])
            .creation_flags(CREATE_NO_WINDOW)
            .output();
    }
    std::thread::sleep(Duration::from_millis(500));
}

fn launch_codex_desktop() {
    if client_ctrl_disabled() {
        return;
    }
    let _ = Command::new("explorer.exe").arg(APP_AUMID).spawn();
}

fn profile_alias(key: &str) -> Option<&'static str> {
    match key {
        "big" | "default" | "大号" | "谷歌大" | "1" => Some("default"),
        "small" | "relay-mv5bk5v6" | "小号" | "谷歌小" | "2" => Some("relay-mv5bk5v6"),
        _ => None,
    }
}

fn oauth_endpoint() -> String {
    env_non_empty("XY_CODEX_OAUTH_URL").unwrap_or_else(|| OPENAI_TOKEN_ENDPOINT.to_owned())
}

fn usage_endpoint() -> String {
    env_non_empty("XY_CODEX_USAGE_URL").unwrap_or_else(|| OPENAI_USAGE_ENDPOINT.to_owned())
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

fn non_empty_str(v: &Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

fn json_or(v: &Value, default: Value) -> Value {
    if v.is_null() { default } else { v.clone() }
}

fn unix_now_f64() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

fn now_local_str() -> String {
    Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn unique_acc_id(profiles: &[Value]) -> String {
    let mut secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    loop {
        let candidate = format!("acc-{secs}");
        if !profiles.iter().any(|p| p["id"].as_str() == Some(&candidate)) {
            return candidate;
        }
        secs += 1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn make_jwt(claims: Value) -> String {
        let h = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"none"}"#);
        let p = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string().as_bytes());
        format!("{h}.{p}.sig")
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("xy-codex-test-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn jwt_and_auth_info_extraction() {
        let exp = unix_now_f64() as i64 + 1800;
        let id_tok = make_jwt(json!({ "email": "alice@example.com" }));
        let at_tok = make_jwt(json!({
            "exp": exp,
            "https://api.openai.com/auth": {
                "chatgpt_account_id": "acc_123",
                "chatgpt_plan_type": "team"
            }
        }));
        let auth = json!({
            "tokens": {
                "id_token": id_tok,
                "access_token": at_tok,
                "refresh_token": "rt_secret",
            },
            "last_refresh": "2026-12-24T00:00:00Z"
        });
        let info = parse_auth_info(&auth);
        assert_eq!(info["email"], "alice@example.com");
        assert_eq!(info["account_id"], "acc_123");
        assert_eq!(info["plan_type"], "team");
        assert_eq!(info["has_refresh"], true);
        assert_eq!(info["is_expired"], false);
        assert!(info["exp_minutes"].as_i64().unwrap() >= 29);
    }

    #[test]
    fn profile_crud_order_and_codex_plus_preservation() {
        let base = temp_dir("crud");
        let data = base.join("data");
        let user = base.join("user");
        fs::create_dir_all(user.join(".codex")).unwrap();
        fs::create_dir_all(user.join(".codex-session-delete")).unwrap();

        let non_official = json!({
            "id": "custom-relay",
            "name": "ThirdParty",
            "relayMode": "proxy",
            "authContents": json!({"OPENAI_API_KEY": "sk-123"}).to_string()
        });
        fs::write(
            user.join(".codex-session-delete").join("settings.json"),
            serde_json::to_vec_pretty(&json!({ "relayProfiles": [non_official] })).unwrap(),
        )
        .unwrap();

        let codex = Codex::new(&data, &user);
        let at1 = make_jwt(json!({"exp": 4102444800_i64, "https://api.openai.com/auth": {"chatgpt_account_id": "org1"}}));
        let auth1 = json!({"tokens": {"access_token": at1, "account_id": "org1", "refresh_token": "rt1", "account_email": "one@example.com"}});
        let r1 = codex.add_or_update_profile("One", &auth1.to_string(), Some("p1"));
        assert_eq!(r1["ok"], true);

        let at2 = make_jwt(json!({"exp": 4102444800_i64, "https://api.openai.com/auth": {"chatgpt_account_id": "org2"}}));
        let auth2 = json!({"tokens": {"access_token": at2, "account_id": "org2", "refresh_token": "rt2", "account_email": "two@example.com"}});
        let r2 = codex.add_or_update_profile("Two", &auth2.to_string(), Some("p2"));
        assert_eq!(r2["ok"], true);

        assert_eq!(codex.move_profile("p2", "top")["ok"], true);
        let st = codex.status();
        let ids: Vec<&str> = st["profiles"].as_array().unwrap().iter().map(|p| p["id"].as_str().unwrap()).collect();
        assert_eq!(ids, vec!["p2", "p1"]);

        // Verify Codex++ settings.json retained the non-official profile alongside synced ones.
        let settings: Value = serde_json::from_str(&fs::read_to_string(user.join(".codex-session-delete/settings.json")).unwrap()).unwrap();
        let relay = settings["relayProfiles"].as_array().unwrap();
        assert_eq!(relay.len(), 3);
        assert!(relay.iter().any(|p| p["id"] == "custom-relay"));

        assert_eq!(codex.reorder_profiles(&json!(["p1", "p2"]))["ok"], true);
        assert_eq!(codex.delete_profile("p1")["ok"], true);
        assert_eq!(codex.status()["profiles"].as_array().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn quota_cache_and_401_refresh_via_local_stub() {
        let base = temp_dir("stub");
        let data = base.join("data");
        let user = base.join("user");
        fs::create_dir_all(user.join(".codex")).unwrap();

        let new_at = make_jwt(json!({
            "exp": unix_now_f64() as i64 + 3600,
            "https://api.openai.com/auth": { "chatgpt_account_id": "acc_stub", "chatgpt_plan_type": "pro" }
        }));
        let new_id = make_jwt(json!({"email": "stub@example.com"}));

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            for idx in 0..3 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("POST /oauth/token") {
                    json!({
                        "access_token": new_at,
                        "refresh_token": "rt_rotated",
                        "id_token": new_id,
                        "expires_in": 3600
                    })
                    .to_string()
                } else if idx == 0 {
                    let msg = r#"{"error":"expired"}"#;
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        msg.len(),
                        msg
                    );
                    let _ = sock.write_all(resp.as_bytes());
                    continue;
                } else {
                    json!({
                        "plan_type": "pro",
                        "rate_limit": {
                            "primary_window": {"used_percent": 12, "limit_window_seconds": 18000, "reset_after_seconds": 900, "reset_at": 2000},
                            "secondary_window": {"used_percent": 4, "limit_window_seconds": 604800, "reset_after_seconds": 86400, "reset_at": 3000}
                        }
                    })
                    .to_string()
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });

        std::env::set_var("XY_CODEX_NO_CLIENT_CTRL", "1");
        std::env::set_var("XY_CODEX_OAUTH_URL", format!("http://127.0.0.1:{port}/oauth/token"));
        std::env::set_var("XY_CODEX_USAGE_URL", format!("http://127.0.0.1:{port}/wham/usage"));

        let codex = Codex::new(&data, &user);
        let old_at = make_jwt(json!({
            "exp": unix_now_f64() as i64 + 3600,
            "https://api.openai.com/auth": { "chatgpt_account_id": "acc_stub" }
        }));
        let old_auth = json!({"tokens": {"access_token": old_at, "refresh_token": "rt_old", "account_id": "acc_stub", "account_email": "stub@example.com"}});
        codex.add_or_update_profile("Stub", &old_auth.to_string(), Some("pstub"));

        let q = codex.quota(Some("pstub"), false);
        assert_eq!(q["ok"], true, "quota failed: {q}");
        assert_eq!(q["plan_type"], "pro");
        assert_eq!(q["primary_window"]["used_percent"], 12);

        // Cached call does not hit the server again.
        let q2 = codex.quota(Some("pstub"), false);
        assert_eq!(q2["primary_window"]["used_percent"], 12);

        let _ = handle.join();
        std::env::remove_var("XY_CODEX_OAUTH_URL");
        std::env::remove_var("XY_CODEX_USAGE_URL");
        let _ = fs::remove_dir_all(&base);
    }
}
