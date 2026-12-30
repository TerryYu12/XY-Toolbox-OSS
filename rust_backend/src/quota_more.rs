//! Allowances of further agents signed in on this computer: GitHub Copilot, Kiro and ZCode's GLM plan. Sign-ins are only
//! read, never renewed or written; an agent that is not signed in is left out. Queries and reply formats are ported from
//! yetone/magpie `internal/provider` (MIT, Copyright (c) 2026 yetone).
use crate::{common, homes, monitor::{cell, read_only}, py, quota::{aes_gcm_decrypt, http_get_json}, sources::epoch};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::{json, Map, Value};
use std::{fs, path::Path};

const GITHUB: &str = "https://api.github.com/copilot_internal/user";
pub type Ask = Box<dyn FnOnce() -> Value + Send>;

/// Id, name and query of every agent that is signed in here.
pub fn signed_in(user: &Path) -> Vec<(&'static str, &'static str, Ask)> {
    let mut out: Vec<(&'static str, &'static str, Ask)> = Vec::new();
    if let Some(token) = copilot_token(user) { out.push(("copilot", "GitHub Copilot", Box::new(move || copilot(&token)))); }
    if let Some(k) = kiro_sign_in(user) { out.push(("kiro", "Kiro", Box::new(move || kiro(&k)))); }
    if let Some((key, base)) = zcode_key(user) { out.push(("zcode", "ZCode (GLM Coding Plan)", Box::new(move || zcode(&key, base)))); }
    out
}

fn read(p: &Path) -> Value { fs::read(p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default() }
fn word(v: &Value) -> Option<String> { v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned) }
fn number(v: &Value) -> Option<f64> { v.as_f64().or_else(|| v.as_str()?.trim().parse().ok()).filter(|n| n.is_finite()) }
fn window(used: f64, reset: &Value) -> Value {
    let used = used.clamp(0.0, 100.0);
    let at = epoch(reset).map(|t| t as i64);
    json!({"remaining_percent": py::round(100.0 - used, 1), "used_percent": py::round(used, 1), "resets_at": at.and_then(|t| chrono::DateTime::from_timestamp(t, 0)).map(|d| d.to_rfc3339()), "resets_at_epoch": at})
}
fn answer(plan: &str, windows: Map<String, Value>) -> Value {
    if windows.is_empty() { return json!({"status": "error", "note": "上游未返回额度窗口"}); }
    json!({"status": "ok", "plan": plan, "windows": windows, "updated_at": chrono::Utc::now().to_rfc3339()})
}

/// The editors keep their sign-in in `github-copilot`, the command line in `~/.copilot`.
fn copilot_token(user: &Path) -> Option<String> {
    let local = homes::variable(user, "LOCALAPPDATA").unwrap_or_else(|| user.join("AppData").join("Local"));
    let editors = [local, homes::named(user, "XDG_CONFIG_HOME", ".config")].into_iter().flat_map(|d| ["apps.json", "hosts.json"].map(|f| d.join("github-copilot").join(f)));
    let from_editor = editors.into_iter().find_map(|f| read(&f).as_object()?.iter().find_map(|(host, app)| (host.split(':').next() == Some("github.com")).then(|| word(&app["oauth_token"]))?));
    from_editor.or_else(|| read(&homes::named(user, "COPILOT_HOME", ".copilot").join("config.json"))["copilotTokens"].as_object()?.iter().find_map(|(k, v)| k.starts_with("https://github.com:").then(|| word(v))?))
}
fn copilot(token: &str) -> Value {
    let auth = format!("token {token}");
    let headers = [("Authorization", auth.as_str()), ("Accept", "application/json"), ("Editor-Version", "vscode/1.140.0"), ("Editor-Plugin-Version", "copilot-chat/0.68.0"), ("Copilot-Integration-Id", "vscode-chat"), ("User-Agent", "GitHubCopilotChat/0.68.0")];
    let url = common::env_non_empty("XY_QUOTA_COPILOT_URL").unwrap_or_else(|| GITHUB.into());
    http_get_json(&url, &headers, "Copilot", 12_000).map_or_else(|e| e, |v| copilot_answer(&v))
}
fn copilot_answer(v: &Value) -> Value {
    let plan = match v["access_type_sku"].as_str() { Some("free_educational_quota") => "Education".into(), Some("free_limited_copilot") => "Free".into(), _ => word(&v["copilot_plan"]).unwrap_or_default() };
    let mut out = Map::new();
    // Premium requests are what runs out; a free plan only has chat requests.
    for id in ["premium_interactions", "chat"] {
        let w = &v["quota_snapshots"][id];
        let whole = number(&w["entitlement"]);
        let used = if w["unlimited"] == true { if w["has_quota"] == false { 100.0 } else if id == "chat" { continue } else { 0.0 } }
            else if whole.is_some_and(|n| n <= 0.0) { continue }
            else if let (Some(whole), Some(left)) = (whole, number(&w["quota_remaining"])) { (whole - left).max(0.0) / whole * 100.0 }
            else if let Some(left) = number(&w["percent_remaining"]) { 100.0 - left } else { continue };
        let reset = [&w["quota_reset_at"], &v["quota_reset_date_utc"], &v["quota_reset_date"]].into_iter().find(|r| epoch(r).is_some()).unwrap_or(&Value::Null);
        out.insert("monthly".into(), window(used, reset));
        break;
    }
    answer(&plan, out)
}

struct Kiro { token: String, profile: String, kind: &'static str, expired: bool }
fn kiro_sign_in(user: &Path) -> Option<Kiro> {
    const BUILDER: &str = "arn:aws:codewhisperer:us-east-1:638616132270:profile/AAAACCCCXXXX";
    let past = |v: &Value| epoch(v).is_some_and(|t| t < chrono::Utc::now().timestamp() as f64);
    let make = |token: &Value, profile: &Value, builder: bool, kind: &'static str, expires: &Value|
        Some(Kiro { token: word(token)?, profile: word(profile).or_else(|| builder.then(|| BUILDER.into()))?, kind, expired: past(expires) });
    let store = homes::roaming(user).join("kiro-cli").join("data.sqlite3");
    let command_line = || {
        let db = if store.is_file() { read_only(&store).ok()? } else { return None };
        ["social", "odic", "external-idp"].iter().find_map(|kind| {
            let raw = db.query_row("SELECT value FROM auth_kv WHERE key = ?", [format!("kirocli:{kind}:token")], |r| cell(r, 0)).ok()?;
            let t: Value = serde_json::from_str(raw.as_str()?).ok()?;
            let builder = *kind == "odic" && t["start_url"].as_str().is_none_or(|u| u.is_empty() || u == "https://view.awsapps.com/start");
            make(&t["access_token"], &t["profile_arn"], builder, if *kind == "external-idp" { "EXTERNAL_IDP" } else { "" }, &t["expires_at"])
        })
    };
    let editor = || {
        let t = read(&user.join(".aws").join("sso").join("cache").join("kiro-auth-token.json"));
        make(&t["accessToken"], &t["profileArn"], t["provider"].as_str().is_some_and(|p| p.eq_ignore_ascii_case("BuilderId")), "", &t["expiresAt"])
    };
    // The editor and the command line renew their own sign-ins; the one still valid is used.
    let (a, b) = (command_line(), editor());
    match (a, b) { (Some(a), Some(b)) => Some(if a.expired { b } else { a }), (a, b) => a.or(b) }
}
fn kiro(k: &Kiro) -> Value {
    if k.expired { return json!({"status": "signed_out", "note": "Kiro 登录已过期，打开 Kiro 后会自动续期"}); }
    let region = k.profile.split(':').nth(3).filter(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).unwrap_or("us-east-1");
    let base = common::env_non_empty("XY_QUOTA_KIRO_URL").unwrap_or_else(|| format!("https://management.{region}.kiro.dev/Get-Usage-Limits"));
    let profile: String = k.profile.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let auth = format!("Bearer {}", k.token);
    let mut headers = vec![("Authorization", auth.as_str()), ("Accept", "application/json")];
    if !k.kind.is_empty() { headers.push(("tokentype", k.kind)); }
    http_get_json(&format!("{base}?origin=KIRO_CLI&profileArn={profile}&resourceType=CREDIT&isEmailRequired=false"), &headers, "Kiro", 12_000).map_or_else(|e| e, |v| kiro_answer(&v))
}
fn kiro_answer(v: &Value) -> Value {
    let mut out = Map::new();
    if let Some(u) = v["usageBreakdownList"].as_array().into_iter().flatten().find(|u| number(&u["usageLimitWithPrecision"]).is_some_and(|n| n > 0.0)) {
        let (used, whole) = (number(&u["currentUsageWithPrecision"]).unwrap_or(0.0), number(&u["usageLimitWithPrecision"]).unwrap_or(1.0));
        out.insert("monthly".into(), window(used / whole * 100.0, if u["nextDateReset"].is_null() { &v["nextDateReset"] } else { &u["nextDateReset"] }));
    }
    answer(v["subscriptionInfo"]["subscriptionTitle"].as_str().unwrap_or(""), out)
}

/// ZCode seals values with a key made from this computer's user, unless the user set one.
fn zcode_open(seed: &str, sealed: &str) -> Option<String> {
    let parts: Vec<Vec<u8>> = sealed.strip_prefix("enc:v1:")?.split('.').map(|p| URL_SAFE_NO_PAD.decode(p.trim_end_matches('='))).collect::<Result<_, _>>().ok()?;
    let [nonce, tag, body] = &parts[..] else { return None };
    String::from_utf8(aes_gcm_decrypt(&common::sha256(seed.as_bytes()).ok()?, nonce, body, tag)?).ok()
}
/// The plan's key and whether it belongs to Z.ai's or BigModel's site.
fn zcode_key(user: &Path) -> Option<(String, &'static str)> {
    let seed = common::env_non_empty("ZCODE_CREDENTIAL_SECRET").unwrap_or_else(|| format!("zcode-credential-fallback:win32:{}:{}", user.display(), std::env::var("USERNAME").unwrap_or_default()));
    let dir = homes::zcode(user).parent()?.join("v2");
    let usable = |k: &str| k.contains('.') && !k.contains([' ', '{', '$']);
    let (stored, config) = (read(&dir.join("credentials.json")), read(&dir.join("config.json")));
    [("zai", "https://api.z.ai"), ("bigmodel", "https://open.bigmodel.cn")].iter().find_map(|(site, base)| {
        let sealed = || stored.as_object()?.iter().filter(|(k, _)| k.contains(":coding-plan:") && k.ends_with(":api-key") && k.contains(&format!(":{site}-"))).find_map(|(_, v)| zcode_open(&seed, v.as_str()?));
        let plain = || [format!("builtin:{site}-coding-plan"), format!("account:{site}-individual-coding-plan")].iter().find_map(|id| { let k = word(&config["provider"][id]["options"]["apiKey"])?; if k.starts_with("enc:") { zcode_open(&seed, &k) } else { Some(k) } });
        sealed().filter(|k| usable(k)).or_else(|| plain().filter(|k| usable(k))).map(|k| (k.trim().to_owned(), *base))
    })
}
fn zcode(key: &str, base: &str) -> Value {
    let url = common::env_non_empty("XY_QUOTA_ZCODE_URL").unwrap_or_else(|| format!("{base}/api/monitor/usage/quota/limit"));
    // This interface takes the bare key.
    http_get_json(&url, &[("Authorization", key), ("Accept", "application/json")], "GLM", 12_000).map_or_else(|e| e, |v| zcode_answer(&v))
}
fn zcode_answer(v: &Value) -> Value {
    // A key without a plan is an ordinary API key: there is no allowance to show for it.
    if v["success"] == false || !v["data"].is_object() { return json!({"status": "no_plan", "note": py::head(v["msg"].as_str().unwrap_or("上游未返回套餐额度"), 120)}); }
    let mut out = Map::new();
    for l in v["data"]["limits"].as_array().into_iter().flatten().filter(|l| !l["type"].as_str().is_some_and(|t| t.eq_ignore_ascii_case("TIME_LIMIT"))) {
        let name = match l["unit"].as_i64() { Some(3) => "five_hour", Some(6) => "weekly", _ => continue };
        out.entry(name).or_insert_with(|| window(number(&l["percentage"]).unwrap_or(0.0), &l["nextResetTime"]));
    }
    answer(v["data"]["level"].as_str().unwrap_or(""), out)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn left(v: &Value, w: &str) -> f64 { assert_eq!(v["status"], "ok", "{v}"); v["windows"][w]["remaining_percent"].as_f64().unwrap() }

    #[test] fn replies() {
        let paid = copilot_answer(&json!({"copilot_plan": "individual_pro", "quota_reset_date": "2027-01-01", "quota_snapshots": {"chat": {"unlimited": true}, "premium_interactions": {"entitlement": 300, "quota_remaining": "75"}}}));
        assert_eq!((left(&paid, "monthly"), paid["windows"]["monthly"]["resets_at_epoch"].is_number()), (25.0, true));
        assert_eq!(left(&copilot_answer(&json!({"access_type_sku": "free_limited_copilot", "quota_snapshots": {"premium_interactions": {"entitlement": 0}, "chat": {"percent_remaining": 40.0}}})), "monthly"), 40.0);
        let k = kiro_answer(&json!({"subscriptionInfo": {"subscriptionTitle": "KIRO PRO"}, "nextDateReset": 1798761600.0, "usageBreakdownList": [{"currentUsageWithPrecision": 250.0, "usageLimitWithPrecision": 1000.0}]}));
        assert_eq!((left(&k, "monthly"), &k["plan"], &k["windows"]["monthly"]["resets_at_epoch"]), (75.0, &json!("KIRO PRO"), &json!(1798761600)));
        let z = zcode_answer(&json!({"success": true, "data": {"level": "pro", "limits": [{"type": "TIME_LIMIT", "unit": 5, "percentage": 90}, {"type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 30, "nextResetTime": 1798761600000_i64}, {"type": "TOKENS_LIMIT", "unit": 6, "percentage": 10}]}}));
        assert_eq!((left(&z, "five_hour"), left(&z, "weekly")), (70.0, 90.0));
        assert_eq!(zcode_answer(&json!({"success": false, "msg": "当前用户不存在coding plan"}))["status"], "no_plan");
    }
    #[test] fn sign_ins_are_found_only_where_present() {
        let home = std::env::temp_dir().join(format!("xy-quota-more-{}", std::process::id()));
        let _ = fs::remove_dir_all(&home);
        let put = |f: &str, v: Value| { let p = home.join(f); fs::create_dir_all(p.parent().unwrap()).unwrap(); fs::write(p, v.to_string()).unwrap(); };
        fs::create_dir_all(&home).unwrap();
        assert!(signed_in(&home).is_empty());
        put("AppData/Local/github-copilot/apps.json", json!({"ghe.example:1": {"oauth_token": "no"}, "github.com:Iv1": {"oauth_token": "tok"}}));
        put(".aws/sso/cache/kiro-auth-token.json", json!({"accessToken": "a", "provider": "BuilderId", "expiresAt": "2020-01-01T00:00:00Z"}));
        put(".zcode/v2/config.json", json!({"provider": {"builtin:bigmodel-coding-plan": {"options": {"apiKey": "id.secret"}}}}));
        assert_eq!(copilot_token(&home).as_deref(), Some("tok"));
        assert_eq!(zcode_key(&home), Some(("id.secret".into(), "https://open.bigmodel.cn")));
        assert_eq!(kiro(&kiro_sign_in(&home).unwrap())["status"], "signed_out"); // decided without asking the network
        assert_eq!(signed_in(&home).iter().map(|s| s.0).collect::<Vec<_>>(), ["copilot", "kiro", "zcode"]);
        let _ = fs::remove_dir_all(&home);
    }
}
