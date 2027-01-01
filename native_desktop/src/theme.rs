//! Appearance shared with the web UI: colours mirror the `--*` tokens in `webui/style.css`.
use crate::{MainWindow, Theme, ThemeChip};
use serde_json::{json, Value};
use slint::{platform::WindowEvent, Color, ComponentHandle, Global};
use std::{cell::{Cell, RefCell}, collections::{BTreeMap, BTreeSet}, path::PathBuf};

pub struct Palette { pub key: &'static str, pub name: &'static str, pub dark: bool, pub colors: [u32; 11] }
// bg, s1, s2, s3, hair, tx, tx2, acc, acc-tx, acc-soft, ok (ARGB)
pub const THEMES: [Palette; 8] = [
    Palette { key: "dark", name: "深色·微靛蓝", dark: true, colors: [0xff090a0f,0xff111319,0xff171a23,0xff202431,0x12ffffff,0xffe6e8ef,0xff9aa0ae,0xff5e6ad2,0xffc3c8f2,0x245e6ad2,0xff10b981] },
    Palette { key: "light", name: "亮色·云白", dark: false, colors: [0xfff3f4f9,0xffffffff,0xfff5f6fa,0xffe9ebf2,0x1a161c34,0xff1c2333,0xff525a6e,0xff5661cc,0xff4753b3,0x1a5661cc,0xff0c9e6d] },
    Palette { key: "ocean", name: "深海蓝", dark: true, colors: [0xff08131f,0xff0e1c2b,0xff14263a,0xff1c3349,0x14ffffff,0xffe2ecf5,0xff93a8bd,0xff3d8bfd,0xff9cc6ff,0x263d8bfd,0xff2fd4a0] },
    Palette { key: "violet", name: "紫罗兰", dark: true, colors: [0xff0f0a1a,0xff191130,0xff221741,0xff2d1f55,0x14ffffff,0xffeae4f7,0xffa89cc4,0xff8b5cf6,0xffc4b0ff,0x298b5cf6,0xff34d399] },
    Palette { key: "forest", name: "森林绿", dark: true, colors: [0xff06120e,0xff0c1d17,0xff122a21,0xff1a3a2e,0x14ffffff,0xffe2f0e8,0xff96b3a6,0xff2ec27e,0xff9df0c4,0x262ec27e,0xff0fa968] },
    Palette { key: "sepia", name: "暖纸", dark: false, colors: [0xfff6efe2,0xfffffaf1,0xfff3ead9,0xffe8dcc6,0x244a3820,0xff3b2f20,0xff6b5a44,0xffb5651d,0xff8f4e12,0x1fb5651d,0xff0f8a5f] },
    Palette { key: "slate", name: "雾灰", dark: false, colors: [0xffeef1f5,0xffffffff,0xfff4f6f9,0xffe2e7ee,0x1f233042,0xff232c38,0xff4e5b6b,0xff4a6785,0xff35506b,0x1f4a6785,0xff0f8a63] },
    Palette { key: "warp", name: "暖炭终端 · Warp", dark: true, colors: [0xff2b2622,0xff383330,0xff231f1b,0xff413b37,0xff3f3a36,0xfff7f5f0,0xffc9c0ad,0xfff7f5f0,0xfff7f5f0,0x1cf7f5f0,0xff88b892] },
];
pub fn palette(key: &str) -> Option<&'static Palette> { THEMES.iter().find(|t| t.key == key) }

pub fn install(ui: &MainWindow) {
    let chips = THEMES.iter().map(|t| ThemeChip { key: t.key.into(), name: t.name.into(),
        surface: Color::from_argb_encoded(t.colors[0]), accent: Color::from_argb_encoded(t.colors[7]) }).collect::<Vec<_>>();
    Theme::get(ui).set_chips(chips.as_slice().into());
}
/// Every window has its own copy of the theme.
pub fn set_theme<T>(ui: &T, key: &str) where for<'a> Theme<'a>: slint::Global<'a, T> {
    let Some(p) = palette(key) else { return };
    let t = Theme::get(ui);
    if t.get_key() == key && t.get_bg() == Color::from_argb_encoded(p.colors[0]) { return; }
    let [bg, s1, s2, s3, hair, tx, tx2, acc, acc_tx, acc_soft, ok] = p.colors.map(Color::from_argb_encoded);
    t.set_bg(bg); t.set_s1(s1); t.set_s2(s2); t.set_s3(s3); t.set_hair(hair); t.set_tx(tx); t.set_tx2(tx2);
    t.set_acc(acc); t.set_acc_tx(acc_tx); t.set_acc_soft(acc_soft); t.set_ok(ok);
    t.set_dark(p.dark); t.set_key(p.key.into());
}
pub fn set_font(ui: &MainWindow, key: &str) {
    let family = match key { "default" => "Microsoft YaHei UI", "yahei" => "Microsoft YaHei", "simsun" => "SimSun", "kaiti" => "KaiTi", _ => return };
    Theme::get(ui).set_font(family.into());
}
pub const FONT_SCALES: &[&str] = &["0.85", "0.9", "1", "1.1", "1.25", "1.4", "1.55", "1.75"];
pub const DEFAULT_FONT_SCALE: &str = "1.25";
thread_local! {
    static SCALE: Cell<(f32, f32)> = const { Cell::new((0.0, 0.0)) }; // (monitor factor, factor we applied)
    static LAST_SCALE_KEY: RefCell<String> = const { RefCell::new(String::new()) };
}
pub fn last_scale_key() -> String { LAST_SCALE_KEY.with(|c| c.borrow().clone()) }
/// Whole-window zoom, like the web UI's `body zoom`. A factor we did not set came from the monitor.
pub fn set_scale(ui: &MainWindow, key: &str) {
    let Some(zoom) = FONT_SCALES.contains(&key).then(|| key.parse::<f32>().unwrap()) else { return };
    LAST_SCALE_KEY.with(|c| *c.borrow_mut() = key.to_owned());
    let current = ui.window().scale_factor();
    let (monitor, applied) = SCALE.get();
    let monitor = if (current - applied).abs() < 0.001 { monitor } else { current };
    let target = monitor * zoom;
    SCALE.set((monitor, target));
    if (current - target).abs() < 0.001 { return; }
    let size = ui.window().size();
    ui.window().dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: target });
    ui.window().dispatch_event(WindowEvent::Resized { size: size.to_logical(target) });
}
/// Accepts the `config` object of `/api/appearance` or `/api/appearance/scalars`.
pub fn apply_config(ui: &MainWindow, config: &Value) {
    for (key, set) in [("theme", set_theme as fn(&MainWindow, &str)), ("fontFamily", set_font), ("fontScale", set_scale)] {
        if let Some(v) = config[key].as_str() { set(ui, v); }
    }
    #[cfg(windows)]
    if let Some(key) = config["theme"].as_str() { crate::popup_window::set_theme(key); }
}

/// Window layout that the web UI keeps in localStorage and the backend does not know about.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub rail_collapsed: bool,
    pub groups: BTreeSet<String>,
    pub density: f32,
    pub theme: String,
    pub font_scale: String,
    /// `None` means key missing/invalid (defaults to all 12); `Some(empty)` means explicitly cleared.
    pub dash_sources: Option<BTreeSet<String>>,
    pub dash_budget: Option<f64>,
    pub dash_prices: BTreeMap<String, crate::dashboard::ModelPrice>,
    pub skipped_update_version: Option<String>,
    /// Preserves unrecognized top-level keys across saves.
    pub extra: serde_json::Map<String, Value>,
}
impl Default for Layout {
    fn default() -> Self {
        Self {
            rail_collapsed: false,
            groups: BTreeSet::new(),
            density: 1.0,
            theme: "dark".into(),
            font_scale: DEFAULT_FONT_SCALE.into(),
            dash_sources: None,
            dash_budget: None,
            dash_prices: BTreeMap::new(),
            skipped_update_version: None,
            extra: serde_json::Map::new(),
        }
    }
}
impl Layout {
    fn path() -> Option<PathBuf> { std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("XiaoyuToolbox").join("native_ui.json")) }
    pub fn from_json(v: &Value) -> Self {
        let mut out = Self::default();
        out.rail_collapsed = v["railCollapsed"].as_bool().unwrap_or(false);
        out.groups = v["groupsCollapsed"].as_array().into_iter().flatten().filter_map(Value::as_str).take(16).map(str::to_owned).collect();
        if let Some(d) = v["density"].as_f64().map(|d| d as f32).filter(|d| DENSITIES.contains(d)) { out.density = d; }
        if let Some(t) = v["lastTheme"].as_str().filter(|t| palette(t).is_some()) { out.theme = t.into(); }
        if let Some(s) = v["lastFontScale"].as_str().filter(|s| FONT_SCALES.contains(s)) { out.font_scale = (*s).into(); }
        if let Some(obj) = v.as_object() {
            if let Some(raw) = obj.get("dashSources") { out.dash_sources = crate::dash_prefs::sanitize_sources(raw); }
            if let Some(s) = &mut out.dash_sources { crate::dash_prefs::add_unseen(s, obj.get("dashSourcesSeen")); }
            if let Some(raw) = obj.get("dashBudget") { out.dash_budget = crate::dash_prefs::sanitize_budget(raw); }
            if let Some(raw) = obj.get("dashPrices") { out.dash_prices = crate::dash_prefs::sanitize_prices(raw); }
            out.skipped_update_version = v["skippedUpdateVersion"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 64)
                .map(str::to_owned);
            for (k, val) in obj {
                if !matches!(k.as_str(), "railCollapsed" | "groupsCollapsed" | "density" | "lastTheme" | "lastFontScale" | "dashSources" | "dashSourcesSeen" | "dashBudget" | "dashPrices" | "skippedUpdateVersion") {
                    out.extra.insert(k.clone(), val.clone());
                }
            }
        }
        out
    }
    pub fn to_json(&self) -> Value {
        let mut map = self.extra.clone();
        map.insert("railCollapsed".into(), json!(self.rail_collapsed));
        map.insert("groupsCollapsed".into(), json!(self.groups));
        map.insert("density".into(), json!((self.density as f64 * 100.0).round() / 100.0));
        map.insert("lastTheme".into(), json!(self.theme));
        map.insert("lastFontScale".into(), json!(self.font_scale));
        if let Some(sources) = &self.dash_sources { map.insert("dashSources".into(), json!(sources)); map.insert("dashSourcesSeen".into(), json!(crate::dash_prefs::default_sources())); }
        if let Some(budget) = self.dash_budget.filter(|b| b.is_finite() && *b > 0.0) { map.insert("dashBudget".into(), json!(budget)); }
        if !self.dash_prices.is_empty() { map.insert("dashPrices".into(), crate::dash_prefs::prices_to_json(&self.dash_prices)); }
        if let Some(ver) = self.skipped_update_version.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            map.insert("skippedUpdateVersion".into(), json!(ver));
        }
        Value::Object(map)
    }
    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).map(|v| Self::from_json(&v)).unwrap_or_default()
    }
    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let tmp = path.with_extension("json.tmp");
        let written = path.parent().map(std::fs::create_dir_all).transpose()
            .and_then(|_| std::fs::write(&tmp, self.to_json().to_string())).and_then(|_| std::fs::rename(&tmp, &path));
        if written.is_err() { let _ = std::fs::remove_file(&tmp); }
    }
}
pub const DENSITIES: [f32; 3] = [0.82, 1.0, 1.18];

#[cfg(test)]
mod tests {
    use super::*;
    /// Every built-in theme must keep a unique key, valid lookup, and opaque core ink/surface colours.
    #[test] fn palettes_have_unique_keys_and_valid_colors() {
        assert_eq!(THEMES.len(), 8);
        let mut keys = BTreeSet::new();
        for t in &THEMES {
            assert!(!t.key.is_empty() && keys.insert(t.key), "duplicate or empty key: {}", t.key);
            assert!(!t.name.is_empty(), "empty name for {}", t.key);
            let found = palette(t.key).unwrap_or_else(|| panic!("palette({}) missing", t.key));
            assert_eq!(found.colors, t.colors);
            for idx in [0, 5, 7, 10] {
                assert_eq!(t.colors[idx] >> 24, 0xff, "{} color[{idx}] must be opaque", t.key);
            }
        }
    }
    #[test] fn layout_round_trips_and_rejects_bad_values() {
        let l = Layout {
            rail_collapsed: true,
            groups: ["ai".to_owned()].into(),
            density: 0.82,
            theme: "sepia".into(),
            font_scale: "1.4".into(),
            skipped_update_version: Some("3.1.0".into()),
            ..Default::default()
        };
        let encoded = l.to_json();
        assert_eq!(encoded["skippedUpdateVersion"], "3.1.0");
        let decoded = Layout::from_json(&encoded);
        assert_eq!(decoded, l);
        assert!(!decoded.extra.contains_key("skippedUpdateVersion"));
        assert_eq!(Layout::from_json(&json!({"density": 9, "lastTheme": "x", "lastFontScale": "2.5", "groupsCollapsed": 3, "skippedUpdateVersion": "   "})), Layout::default());
        assert_eq!(Layout::default().font_scale, "1.25");
    }
}
