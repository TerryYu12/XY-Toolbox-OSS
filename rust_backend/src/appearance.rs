//! `%LOCALAPPDATA%\XiaoyuToolbox\appearance.json`; rules ported from `stats_server.py`.
use crate::py::{replace_file, truthy};
use base64::{alphabet, engine::{general_purpose::{GeneralPurpose, GeneralPurposeConfig}, Engine}};
use serde_json::{json, Map, Value};
use std::{fs, io, path::PathBuf, sync::Mutex};

const THEMES: &[&str] = &["dark", "light", "ocean", "violet", "forest", "sepia", "slate", "warp"];
const FONTS: &[&str] = &["default", "yahei", "simsun", "kaiti"];
const SCALES: &[&str] = &["0.85", "0.9", "1", "1.1", "1.25", "1.4", "1.55", "1.75"];
const IMAGE_MAX: usize = 3_500_000;
const PRESERVED: [&str; 5] = ["dashboardLayout", "dashboardPresets", "dashboardActivePreset", "modules", "dashboardCards"];
const SCALARS: [&str; 5] = ["theme", "fontFamily", "fontScale", "cardOpacity", "cardBlur"];

pub struct Store { path: PathBuf, lock: Mutex<()> }

impl Store {
    pub fn new(path: PathBuf) -> Self { Self { path, lock: Mutex::new(()) } }
    fn guard(&self) -> std::sync::MutexGuard<'_, ()> { self.lock.lock().unwrap_or_else(|e| e.into_inner()) }
    /// Invalid JSON surfaces as `InvalidData`.
    pub fn read_raw(&self) -> io::Result<Value> { Ok(serde_json::from_slice(&fs::read(&self.path)?)?) }
    /// Updates only `modules.installed` atomically while preserving every other key.
    pub fn set_modules_installed(&self, ids: Vec<String>) -> io::Result<()> {
        let _guard = self.guard();
        let mut map = match self.read_raw() {
            Ok(Value::Object(m)) => m,
            _ => Map::new(),
        };
        map.insert("modules".into(), json!({"installed": ids}));
        self.write(&map)
    }

    pub fn load(&self) -> Value {
        match self.read_raw().ok().and_then(|raw| sanitize(&raw).ok()) {
            Some(config) => json!({"exists": true, "config": config}),
            None => json!({"exists": false, "config": defaults()}),
        }
    }
    /// Whole-form save: keys the form does not send keep their stored value.
    pub fn save(&self, raw: &Value) -> (u16, Value) {
        let _guard = self.guard();
        let mut config = match sanitize(raw) { Ok(c) => c, Err(e) => return (400, json!({"error": e})) };
        if let Ok(Value::Object(stored)) = self.read_raw() {
            for key in PRESERVED {
                if raw.get(key).is_none() { if let Some(v) = stored.get(key) { config.insert(key.into(), v.clone()); } }
            }
        }
        match self.write(&config) {
            Ok(()) => (200, json!({"ok": true})),
            Err(e) => (500, json!({"error": format!("操作异常: {e}")})),
        }
    }
    fn stored(&self) -> Result<(bool, Map<String, Value>), io::Error> {
        match self.read_raw() {
            Ok(Value::Object(raw)) => { sanitize_map(&raw).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?; Ok((true, raw)) }
            Ok(_) => Err(io::ErrorKind::InvalidData.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((false, Map::new())),
            Err(e) => Err(e),
        }
    }
    pub fn scalars(&self) -> (u16, Value) {
        let _guard = self.guard();
        match self.stored() {
            Ok((exists, raw)) => (200, scalar_view(&raw, exists)),
            Err(_) => (409, json!({"ok": false, "error": "外观配置不可读取；未改动"})),
        }
    }
    pub fn patch(&self, body: &Value) -> (u16, Value) {
        let invalid = || (400, json!({"ok": false, "error": "局部配置无效或已有配置损坏；未改动"}));
        let _guard = self.guard();
        let (Some(expected), Some(patch), Some(2)) = (body["expected"].as_object(), body["patch"].as_object(), body.as_object().map(Map::len)) else { return invalid() };
        let raw = match self.stored() {
            Ok((_, raw)) => raw,
            Err(e) if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => return invalid(),
            Err(_) => return (500, json!({"ok": false, "error": "配置保存失败"})),
        };
        match merge(&raw, expected, patch) {
            Err(Refusal::Invalid) => invalid(),
            Err(Refusal::Conflict) => (409, json!({"ok": false, "error": "配置已变化；请刷新再试"})),
            Ok(merged) => match self.write(&merged) {
                Ok(()) => (200, scalar_view(&merged, true)),
                Err(_) => (500, json!({"ok": false, "error": "配置保存失败"})),
            },
        }
    }
    fn write(&self, config: &Map<String, Value>) -> io::Result<()> {
        replace_file(&self.path, format!("{}\n", serde_json::to_string_pretty(config)?).as_bytes())
    }
}

#[derive(Debug, PartialEq)]
enum Refusal { Invalid, Conflict }
fn merge(raw: &Map<String, Value>, expected: &Map<String, Value>, patch: &Map<String, Value>) -> Result<Map<String, Value>, Refusal> {
    if patch.is_empty() || patch.len() != expected.len() { return Err(Refusal::Invalid); }
    let now = sanitize_map(raw).map_err(|_| Refusal::Invalid)?;
    let mut merged = raw.clone();
    for (key, value) in patch {
        let before = expected.get(key).ok_or(Refusal::Invalid)?;
        if !allowed(key, value) || !allowed(key, before) { return Err(Refusal::Invalid); }
        if now[key.as_str()] != *before { return Err(Refusal::Conflict); }
        merged.insert(key.clone(), value.clone());
    }
    Ok(merged)
}
fn allowed(key: &str, value: &Value) -> bool {
    let text = |set: &[&str]| value.as_str().is_some_and(|v| set.contains(&v));
    match key {
        "theme" => text(THEMES), "fontFamily" => text(FONTS), "fontScale" => text(SCALES),
        "cardOpacity" => value.as_u64().is_some_and(|n| n <= 100), "cardBlur" => value.as_u64().is_some_and(|n| n <= 24),
        _ => false,
    }
}
fn scalar_view(raw: &Map<String, Value>, exists: bool) -> Value {
    let config = sanitize_map(raw).unwrap_or_else(|_| defaults());
    let view = SCALARS.iter().map(|k| (k.to_string(), config[*k].clone())).collect::<Map<_, _>>();
    json!({"ok": true, "exists": exists, "editable": true, "config": view})
}

fn defaults() -> Map<String, Value> {
    let v = json!({"theme": "dark", "lastDarkTheme": "dark", "lastLightTheme": "light", "fontFamily": "default", "fontScale": "1.25", "bgImage": "",
        "bgOpacity": 100, "bgBrightness": 100, "bgZoom": 100, "bgX": 0, "bgY": 0, "cardOpacity": 100, "cardBlur": 0});
    match v { Value::Object(m) => m, _ => unreachable!() }
}
fn sanitize(raw: &Value) -> Result<Map<String, Value>, &'static str> { sanitize_map(raw.as_object().ok_or("外观配置必须是 JSON 对象")?) }
fn sanitize_map(raw: &Map<String, Value>) -> Result<Map<String, Value>, &'static str> {
    let mut out = defaults();
    for (key, set) in [("theme", THEMES), ("lastDarkTheme", THEMES), ("lastLightTheme", THEMES), ("fontFamily", FONTS), ("fontScale", SCALES)] {
        if let Some(v) = raw.get(key).and_then(Value::as_str).filter(|v| set.contains(v)) { out[key] = v.into(); }
    }
    if let Some(image) = raw.get("bgImage").filter(|v| truthy(v)) {
        let data = image.as_str().filter(|s| s.chars().count() <= IMAGE_MAX).and_then(|s| s.strip_prefix("data:image/jpeg;base64,")).ok_or("背景图格式不受支持或文件过大")?;
        let strict = GeneralPurpose::new(&alphabet::STANDARD, GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true));
        if !strict.decode(data).map_err(|_| "背景图数据无效")?.starts_with(b"\xff\xd8\xff") { return Err("背景图不是有效的 JPEG"); }
        out["bgImage"] = image.clone();
    }
    let int = |key: &str, low: i64, high: i64, default: i64| raw.get(key).and_then(python_int).unwrap_or(default).clamp(low, high);
    let zoom = int("bgZoom", 100, 250, 100);
    let limit = ((zoom - 100) / 2).min(50);
    out["bgOpacity"] = int("bgOpacity", 0, 100, 100).into();
    out["bgBrightness"] = int("bgBrightness", 50, 150, 100).into();
    out["bgZoom"] = zoom.into();
    for key in ["bgX", "bgY"] { out[key] = pan(raw.get(key), limit); }
    out["cardOpacity"] = int("cardOpacity", 0, 100, 100).into();
    out["cardBlur"] = int("cardBlur", 0, 24, 0).into();
    // Dashboard layout lives here because the WebView profile is recreated on every start.
    if let Some(v) = raw.get("dashboardLayout").filter(|v| v.is_object() && python_len(v) <= 64_000) { out.insert("dashboardLayout".into(), v.clone()); }
    if let Some(presets) = raw.get("dashboardPresets").and_then(Value::as_object) {
        let clean = presets.iter().take(20).filter(|(k, v)| short(k, 40) && v.is_object() && python_len(v) <= 64_000)
            .map(|(k, v)| (k.clone(), v.clone())).collect::<Map<_, _>>();
        out.insert("dashboardPresets".into(), clean.into());
    }
    if let Some(active) = raw.get("dashboardActivePreset").and_then(Value::as_str) {
        if out.get("dashboardPresets").is_some_and(|p| p.get(active).is_some()) { out.insert("dashboardActivePreset".into(), active.into()); }
    }
    if let Some(items) = raw.get("modules").and_then(|m| m.get("installed")).and_then(Value::as_array) {
        let mut clean = Vec::<&str>::new();
        for id in items.iter().filter_map(Value::as_str).filter(|s| short(s, 64)) {
            if clean.len() < 64 && !clean.contains(&id) { clean.push(id); }
        }
        out.insert("modules".into(), json!({"installed": clean}));
    }
    if let Some(cards) = raw.get("dashboardCards").and_then(Value::as_object) { out.insert("dashboardCards".into(), clean_cards(cards).into()); }
    Ok(out)
}
fn clean_cards(cards: &Map<String, Value>) -> Map<String, Value> {
    let (mut clean, mut total) = (Map::new(), 0);
    for (name, card) in cards.iter().take(32).filter(|(k, v)| short(k, 40) && v.is_object()) {
        let mut entry = Map::new();
        if let Some(image) = card.get("img").filter(|v| truthy(v)) {
            let valid = image.as_str().is_some_and(|s| s.chars().count() <= IMAGE_MAX && ["data:image/jpeg;base64,", "data:image/png;base64,"].iter().any(|p| s.starts_with(p)));
            if !valid { continue; }
            entry.insert("img".into(), image.clone());
        }
        if let Some(fit) = card["fit"].as_str().filter(|f| ["contain", "cover", "fill"].contains(f)) { entry.insert("fit".into(), fit.into()); }
        for (key, max) in [("city", 40), ("timezone", 60)] {
            if let Some(v) = card[key].as_str().map(str::trim).filter(|v| short(v, max)) { entry.insert(key.into(), v.into()); }
        }
        if entry.is_empty() { continue; }
        let single = json!({name.as_str(): entry});
        total += python_len(&single);
        if total > 11_000_000 { break; }
        clean.insert(name.clone(), single[name.as_str()].clone());
    }
    clean
}

fn short(s: &str, max: usize) -> bool { !s.is_empty() && s.chars().count() <= max }
/// `int(value)`, saturating because every caller clamps the result.
fn python_int(v: &Value) -> Option<i64> {
    match v {
        Value::Bool(b) => Some(*b as i64),
        Value::Number(n) => n.as_i64().or_else(|| n.as_f64().map(|f| f as i64)),
        Value::String(s) => {
            let s = s.trim();
            let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
            Some(s.parse().unwrap_or(if s.starts_with('-') { i64::MIN } else { i64::MAX }))
        }
        _ => None,
    }
}
/// `round(float(value), 1)` limited to ±limit; a value at the limit stays an integer as in Python.
fn pan(v: Option<&Value>, limit: i64) -> Value {
    let value = match v {
        Some(Value::Bool(b)) => Some(*b as i64 as f64),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(value) = value else { return 0.into() };
    let value = format!("{value:.1}").parse::<f64>().unwrap_or(value);
    let edge = limit as f64;
    if value < edge { if value > -edge { json!(value) } else { json!(-limit) } } else { json!(limit) }
}
/// Length of `json.dumps(value, ensure_ascii=False)`: compact form plus a space after every `,` and `:`.
fn python_len(v: &Value) -> usize {
    match v {
        Value::Array(a) => 2 + a.iter().map(python_len).sum::<usize>() + a.len().saturating_sub(1) * 2,
        Value::Object(o) => 2 + o.iter().map(|(k, v)| python_len(&Value::from(k.as_str())) + 2 + python_len(v)).sum::<usize>() + o.len().saturating_sub(1) * 2,
        other => other.to_string().chars().count(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn obj(v: Value) -> Map<String, Value> { v.as_object().unwrap().clone() }
    #[test] fn numbers_follow_python_rules() {
        let c = sanitize(&json!({"bgZoom": "200", "bgX": 12.34, "bgY": -99, "cardOpacity": 55.9, "cardBlur": null, "bgOpacity": true, "bgBrightness": "x"})).unwrap();
        assert_eq!([&c["bgZoom"], &c["bgX"], &c["bgY"], &c["cardOpacity"], &c["cardBlur"], &c["bgOpacity"], &c["bgBrightness"]],
            [&json!(200), &json!(12.3), &json!(-50), &json!(55), &json!(0), &json!(1), &json!(100)]);
        assert_eq!(python_len(&json!({"a": [1, "中"], "b": {}})), r#"{"a": [1, "中"], "b": {}}"#.chars().count());
    }
    #[test] fn images_must_be_real_jpegs() {
        assert!(sanitize(&json!({"bgImage": "data:image/jpeg;base64,/9j/"})).is_ok());
        for bad in ["data:image/png;base64,/9j/", "data:image/jpeg;base64,AAAA", "data:image/jpeg;base64,/9j", "data:image/jpeg;base64,/9j/ "] { assert!(sanitize(&json!({"bgImage": bad})).is_err(), "{bad}"); }
        assert_eq!(clean_cards(&obj(json!({"a": {"img": "x"}, "b": {"fit": "cover", "city": " 昆明 "}, "c": {}}))), obj(json!({"b": {"fit": "cover", "city": "昆明"}})));
    }
    #[test] fn patch_is_conditional_and_keeps_unknown_keys() {
        let raw = obj(json!({"future": {"x": 1}, "theme": "sepia"}));
        let m = |e: Value, p: Value| merge(&raw, &obj(e), &obj(p));
        assert_eq!(m(json!({"theme": "sepia"}), json!({"theme": "warp"})).unwrap(), obj(json!({"future": {"x": 1}, "theme": "warp"})));
        assert_eq!(m(json!({"theme": "dark"}), json!({"theme": "warp"})), Err(Refusal::Conflict));
        for (e, p) in [(json!({}), json!({})), (json!({"cardBlur": 0}), json!({"cardBlur": 25})), (json!({"cardBlur": 0}), json!({"cardBlur": true})), (json!({"bgZoom": 100}), json!({"bgZoom": 120})), (json!({"theme": "sepia"}), json!({"fontScale": "1"}))] {
            assert_eq!(m(e, p), Err(Refusal::Invalid));
        }
    }
    #[test] fn font_scale_defaults_and_range() {
        assert_eq!(defaults()["fontScale"], json!("1.25"));
        for valid in ["0.85", "0.9", "1", "1.1", "1.25", "1.4", "1.55", "1.75"] {
            let c = sanitize(&json!({"fontScale": valid})).unwrap();
            assert_eq!(c["fontScale"], json!(valid));
        }
        let invalid = sanitize(&json!({"fontScale": "2.5"})).unwrap();
        assert_eq!(invalid["fontScale"], json!("1.25"));
    }
    #[test] fn concurrent_patches_never_tear_the_file() {
        let dir = std::env::temp_dir().join(format!("xy-backend-test-{}", std::process::id()));
        let store = Store::new(dir.join("appearance.json"));
        let wins = std::thread::scope(|s| {
            let jobs = (1..=16).map(|n| { let store = &store; s.spawn(move || store.patch(&json!({"expected": {"cardBlur": 0}, "patch": {"cardBlur": n}})).0) }).collect::<Vec<_>>();
            jobs.into_iter().map(|j| j.join().unwrap()).filter(|c| *c == 200).count()
        });
        assert_eq!(wins, 1);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "temporary files left behind");
        fs::write(&store.path, b"{broken").unwrap();
        assert_eq!((store.scalars().0, store.patch(&json!({"expected": {"cardBlur": 0}, "patch": {"cardBlur": 1}})).0), (409, 400));
        assert_eq!(fs::read(&store.path).unwrap(), b"{broken", "a damaged file must stay untouched");
        fs::remove_dir_all(&dir).unwrap();
    }
}
