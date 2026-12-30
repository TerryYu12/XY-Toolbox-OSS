//! Dashboard layout editing, custom image cards (`img-1`..`img-4`), request ripple (`ripple`),
//! and coordinate-consistent hover tooltips for all four dashboard charts.
use crate::dashboard::{
    app_short, civil_from_days, days_from_civil, format_compact, format_date_key,
    format_int_commas, format_money, json_f64, json_u64, now_unix_secs, split_timestamp,
    weekday_from_days,
};
use base64::{engine::general_purpose::STANDARD, Engine as _};
use image::{
    codecs::jpeg::JpegEncoder, imageops::FilterType, ExtendedColorType, ImageEncoder, ImageFormat,
    ImageReader, Limits, RgbImage,
};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    io::Cursor,
    path::PathBuf,
};

pub const MAX_IMG_FILE_BYTES: usize = 20 * 1024 * 1024;
pub const MAX_IMG_PIXELS: u64 = 50_000_000;
pub const MAX_IMG_EDGE: u32 = 1600;
pub const MAX_DATA_URL_CHARS: usize = 3_400_000;
pub const RIPPLE_PAD_X: f64 = 8.0;
pub const RIPPLE_PAD_T: f64 = 12.0;
pub const RIPPLE_BASE_Y: f64 = 110.0;
pub const RIPPLE_TOLERANCE_PX: f64 = 8.0;

pub const IMG_SLOTS: [&str; 4] = ["img-1", "img-2", "img-3", "img-4"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CardDef {
    pub id: &'static str,
    pub title: &'static str,
    pub wide: bool,
    pub default_hidden: bool,
}

/// Complete dashboard card catalog aligned with `ZP_CARD_DEFS` in `webui/app.js`.
pub const ALL_CARDS: &[CardDef] = &[
    CardDef { id: "hero", title: "近 10 分钟速率", wide: false, default_hidden: false },
    CardDef { id: "quota", title: "额度监控", wide: false, default_hidden: false },
    CardDef { id: "kpi-tokens", title: "总 Token", wide: false, default_hidden: false },
    CardDef { id: "kpi-hit", title: "缓存命中率", wide: false, default_hidden: false },
    CardDef { id: "agents", title: "Agent 卡行", wide: true, default_hidden: false },
    CardDef { id: "kpi-cost", title: "预估费用", wide: false, default_hidden: false },
    CardDef { id: "kpi-inout", title: "新输入 / 输出", wide: false, default_hidden: false },
    CardDef { id: "clock", title: "时钟", wide: false, default_hidden: false },
    CardDef { id: "models", title: "模型占比", wide: true, default_hidden: false },
    CardDef { id: "weather", title: "天气", wide: false, default_hidden: false },
    CardDef { id: "sysmon", title: "系统监控", wide: false, default_hidden: false },
    CardDef { id: "budget", title: "预算", wide: false, default_hidden: false },
    CardDef { id: "area", title: "堆叠面积图", wide: true, default_hidden: false },
    CardDef { id: "heatmap", title: "Token 消耗热力图", wide: true, default_hidden: false },
    CardDef { id: "insight", title: "使用概览", wide: true, default_hidden: false },
    CardDef { id: "ranks", title: "用量排行", wide: true, default_hidden: false },
    CardDef { id: "stream", title: "请求流", wide: true, default_hidden: false },
    CardDef { id: "rate-vt", title: "请求速率（v-t图）", wide: true, default_hidden: false },
    CardDef { id: "ripple", title: "请求波", wide: true, default_hidden: true },
    CardDef { id: "img-1", title: "自定义图片 1", wide: false, default_hidden: true },
    CardDef { id: "img-2", title: "自定义图片 2", wide: false, default_hidden: true },
    CardDef { id: "img-3", title: "自定义图片 3", wide: false, default_hidden: true },
    CardDef { id: "img-4", title: "自定义图片 4", wide: false, default_hidden: true },
];

pub const DEFAULT_VISIBLE_ORDER: &[&str] = &[
    "hero",
    "quota",
    "kpi-tokens",
    "kpi-hit",
    "agents",
    "kpi-cost",
    "kpi-inout",
    "clock",
    "models",
    "weather",
    "sysmon",
    "budget",
    "insight",
    "ranks",
    "area",
    "heatmap",
    "stream",
    "rate-vt",
];

pub fn card_def(id: &str) -> Option<&'static CardDef> {
    ALL_CARDS.iter().find(|c| c.id == id)
}

pub fn known_card(id: &str) -> Option<&'static str> {
    card_def(id).map(|c| c.id)
}

pub fn card_title(id: &str) -> &'static str {
    card_def(id).map_or("未知卡片", |c| c.title)
}

pub fn is_wide_card(id: &str) -> bool {
    card_def(id).is_some_and(|c| c.wide)
}

pub fn is_default_hidden(id: &str) -> bool {
    card_def(id).is_some_and(|c| c.default_hidden)
}

/// Resolves `(visible_order, hidden_cards)` from `dashboardLayout`, matching web `defaultHidden`:
/// default-hidden cards absent from saved `order` stay hidden rather than appearing automatically.
pub fn resolve_card_layout(layout: Option<&Value>) -> (Vec<&'static str>, Vec<&'static str>) {
    let Some(layout) = layout.filter(|v| v.is_object()) else {
        let hidden = ALL_CARDS
            .iter()
            .filter(|c| c.default_hidden)
            .map(|c| c.id)
            .collect();
        return (DEFAULT_VISIBLE_ORDER.to_vec(), hidden);
    };
    let hidden_set: HashSet<&str> = layout["hidden"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut order = Vec::new();
    let mut seen_order = HashSet::new();
    if let Some(arr) = layout["order"].as_array() {
        for item in arr.iter().filter_map(Value::as_str) {
            if let Some(card) = known_card(item) {
                if !hidden_set.contains(card) && seen_order.insert(card) {
                    order.push(card);
                }
            }
        }
    }
    for &card in DEFAULT_VISIBLE_ORDER {
        if !hidden_set.contains(card) && seen_order.insert(card) {
            // A card that is new to a saved layout goes above the charts, where it is seen.
            let place = order.iter().position(|c| matches!(*c, "area" | "heatmap" | "stream")).filter(|_| matches!(card, "insight" | "ranks"));
            order.insert(place.unwrap_or(order.len()), card);
        }
    }
    let mut hidden = Vec::new();
    let mut seen_hidden = HashSet::new();
    if let Some(arr) = layout["hidden"].as_array() {
        for item in arr.iter().filter_map(Value::as_str) {
            if let Some(card) = known_card(item) {
                if !seen_order.contains(card) && seen_hidden.insert(card) {
                    hidden.push(card);
                }
            }
        }
    }
    for def in ALL_CARDS {
        if !seen_order.contains(def.id) && seen_hidden.insert(def.id) {
            hidden.push(def.id);
        }
    }
    (order, hidden)
}

pub fn resolve_card_order(layout: Option<&Value>) -> Vec<&'static str> {
    resolve_card_layout(layout).0
}

// ---------- Layout Editing Mutations & Persistence ----------

pub fn move_card_relative(order: &mut Vec<&'static str>, id: &str, delta: i32) -> bool {
    let Some(pos) = order.iter().position(|&c| c == id) else {
        return false;
    };
    let target = if delta < 0 {
        pos.checked_sub(delta.unsigned_abs() as usize)
    } else {
        pos.checked_add(delta as usize).filter(|&t| t < order.len())
    };
    let Some(target) = target else {
        return false;
    };
    if target == pos {
        return false;
    }
    let item = order.remove(pos);
    order.insert(target, item);
    true
}

pub fn move_card_to(order: &mut Vec<&'static str>, source: &str, target: &str) -> bool {
    if source == target {
        return false;
    }
    let Some(src_pos) = order.iter().position(|&c| c == source) else {
        return false;
    };
    if !order.iter().any(|&c| c == target) {
        return false;
    }
    let item = order.remove(src_pos);
    let dst_pos = order
        .iter()
        .position(|&c| c == target)
        .unwrap_or(order.len());
    order.insert(dst_pos, item);
    true
}

pub fn hide_card(order: &mut Vec<&'static str>, hidden: &mut Vec<&'static str>, id: &str) -> bool {
    let Some(pos) = order.iter().position(|&c| c == id) else {
        return false;
    };
    let card = order.remove(pos);
    if !hidden.contains(&card) {
        hidden.push(card);
    }
    true
}

pub fn add_card(order: &mut Vec<&'static str>, hidden: &mut Vec<&'static str>, id: &str) -> bool {
    let Some(card) = known_card(id) else {
        return false;
    };
    hidden.retain(|&c| c != card);
    if !order.contains(&card) {
        order.push(card);
        return true;
    }
    false
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CardRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub fn hit_test_card(
    rects: &HashMap<String, CardRect>,
    px: f32,
    py: f32,
    source: &str,
) -> Option<String> {
    rects
        .iter()
        .find(|(id, r)| {
            id.as_str() != source
                && r.w > 0.0
                && r.h > 0.0
                && px >= r.x
                && px <= r.x + r.w
                && py >= r.y
                && py <= r.y + r.h
        })
        .map(|(id, _)| id.clone())
}

/// Default `ZP_DEFAULT_LAYOUT` from `webui/app.js` line 652, used when server has no `dashboardLayout`.
pub fn default_zp_layout_json() -> Value {
    json!({
        "order": DEFAULT_VISIBLE_ORDER,
        "size": {
            "quota": [4, 3],
            "hero": [4, 3],
            "kpi-tokens": [2, 3],
            "kpi-cost": [3, 3],
            "kpi-inout": [2, 3],
            "kpi-hit": [2, 3],
            "agents": [5, 10],
            "ripple": [12, 5],
            "area": [12, 6],
            "heatmap": [12, 6],
            "budget": [3, 4],
            "stream": [12, 6],
            "insight": [12, 7],
            "ranks": [12, 9],
            "models": [7, 14],
            "clock": [2, 3],
            "weather": [5, 3],
            "sysmon": [2, 4],
            "rate-vt": [12, 6]
        },
        "hidden": ["img-3", "img-4", "img-2", "img-1", "ripple"],
        "agentsOrder": ["codex", "hermes:default", "claude-desktop", "cc_haha", "antigravity", "zcode", "dsh"],
        "agentsHidden": []
    })
}

pub const GRID_COLS: u8 = 12;
pub const MIN_SPAN_W: u8 = 2;
pub const MAX_SPAN_W: u8 = 12;
pub const MIN_SPAN_H: u8 = 2;
pub const MAX_SPAN_H: u8 = 20;

pub fn default_card_size(id: &str) -> (u8, u8) {
    match id {
        "hero" | "quota" => (4, 3),
        "kpi-tokens" | "kpi-inout" | "kpi-hit" | "clock" => (2, 3),
        "kpi-cost" => (3, 3),
        "agents" => (5, 10),
        "models" => (7, 14),
        "weather" => (5, 3),
        "sysmon" => (2, 4),
        "budget" => (3, 4),
        "area" | "heatmap" | "stream" | "rate-vt" => (12, 6),
        "insight" => (12, 7),
        "ranks" => (12, 9),
        "ripple" => (12, 5),
        "img-1" | "img-2" | "img-3" | "img-4" => (4, 4),
        _ => (4, 4),
    }
}

pub fn default_sizes_map() -> BTreeMap<String, (u8, u8)> {
    ALL_CARDS
        .iter()
        .map(|c| (c.id.to_owned(), default_card_size(c.id)))
        .collect()
}

pub fn clamp_card_size(w: i32, h: i32) -> (u8, u8) {
    (
        w.clamp(i32::from(MIN_SPAN_W), i32::from(MAX_SPAN_W)) as u8,
        h.clamp(i32::from(MIN_SPAN_H), i32::from(MAX_SPAN_H)) as u8,
    )
}

pub fn resolve_card_sizes(layout: Option<&Value>) -> BTreeMap<String, (u8, u8)> {
    let mut out = default_sizes_map();
    let Some(size_obj) = layout.and_then(|l| l.get("size")).and_then(Value::as_object) else {
        return out;
    };
    for (k, v) in size_obj {
        if let Some(arr) = v.as_array().filter(|a| a.len() >= 2) {
            if let (Some(w), Some(h)) = (arr[0].as_i64(), arr[1].as_i64()) {
                if known_card(k).is_some() {
                    out.insert(k.clone(), clamp_card_size(w as i32, h as i32));
                }
            }
        }
    }
    out
}

pub fn set_card_size(sizes: &mut BTreeMap<String, (u8, u8)>, id: &str, w: i32, h: i32) -> bool {
    let Some(card) = known_card(id) else {
        return false;
    };
    let next = clamp_card_size(w, h);
    let prev = sizes.get(card).copied().unwrap_or_else(|| default_card_size(card));
    if prev == next {
        return false;
    }
    sizes.insert(card.to_owned(), next);
    true
}

pub fn resize_card_delta(sizes: &mut BTreeMap<String, (u8, u8)>, id: &str, dw: i32, dh: i32) -> bool {
    let Some(card) = known_card(id) else {
        return false;
    };
    let (cw, ch) = sizes.get(card).copied().unwrap_or_else(|| default_card_size(card));
    set_card_size(sizes, card, i32::from(cw) + dw, i32::from(ch) + dh)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlacedCard {
    pub id: &'static str,
    pub title: &'static str,
    pub order_index: usize,
    pub col: u8,
    pub row: u16,
    pub w: u8,
    pub h: u8,
}

pub fn place_grid_cards(
    order: &[&'static str],
    sizes: &BTreeMap<String, (u8, u8)>,
) -> (Vec<PlacedCard>, u16) {
    let mut occ: Vec<[bool; 12]> = Vec::new();
    let mut placed = Vec::with_capacity(order.len());
    let mut max_row: u16 = 0;

    for (order_index, &id) in order.iter().enumerate() {
        let (raw_w, raw_h) = sizes.get(id).copied().unwrap_or_else(|| default_card_size(id));
        let (w, h) = clamp_card_size(i32::from(raw_w), i32::from(raw_h));
        let max_col = GRID_COLS - w;
        let mut r: usize = 0;
        'search: loop {
            while occ.len() < r + usize::from(h) {
                occ.push([false; 12]);
            }
            for c in 0..=max_col {
                let mut free = true;
                for rr in r..(r + usize::from(h)) {
                    for cc in c..(c + w) {
                        if occ[rr][usize::from(cc)] {
                            free = false;
                            break;
                        }
                    }
                    if !free {
                        break;
                    }
                }
                if free {
                    for rr in r..(r + usize::from(h)) {
                        for cc in c..(c + w) {
                            occ[rr][usize::from(cc)] = true;
                        }
                    }
                    let end_row = (r + usize::from(h)) as u16;
                    if end_row > max_row {
                        max_row = end_row;
                    }
                    placed.push(PlacedCard {
                        id,
                        title: card_title(id),
                        order_index,
                        col: c,
                        row: r as u16,
                        w,
                        h,
                    });
                    break 'search;
                }
            }
            r += 1;
        }
    }
    (placed, max_row)
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LayoutSignature {
    pub has_layout: bool,
    pub order: Vec<String>,
    pub hidden: Vec<String>,
    pub sizes: BTreeMap<String, (u8, u8)>,
}

pub fn layout_signature(config: &Value) -> LayoutSignature {
    let Some(layout) = config.get("dashboardLayout").and_then(Value::as_object) else {
        return LayoutSignature::default();
    };
    let read_list = |k: &str| -> Vec<String> {
        layout
            .get(k)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let mut sizes = BTreeMap::new();
    if let Some(obj) = layout.get("size").and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(arr) = v.as_array().filter(|a| a.len() >= 2) {
                if let (Some(w), Some(h)) = (arr[0].as_i64(), arr[1].as_i64()) {
                    sizes.insert(k.clone(), clamp_card_size(w as i32, h as i32));
                }
            }
        }
    }
    LayoutSignature {
        has_layout: true,
        order: read_list("order"),
        hidden: read_list("hidden"),
        sizes,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LayoutMergeError {
    Conflict,
    Invalid(&'static str),
}

/// Merges new `order`, `hidden`, and `size` into the latest server `config`, preserving
/// `agentsOrder`, `agentsHidden`, and all unknown keys. Fails with `Conflict` if server changed.
pub fn prepare_layout_save(
    server_resp: &Value,
    base: &LayoutSignature,
    new_order: &[&str],
    new_hidden: &[&str],
    new_sizes: &BTreeMap<String, (u8, u8)>,
) -> Result<Value, LayoutMergeError> {
    let cfg = server_resp
        .get("config")
        .and_then(Value::as_object)
        .ok_or(LayoutMergeError::Invalid("外观接口缺少 config 字段"))?;
    let current_sig = layout_signature(&Value::Object(cfg.clone()));
    if current_sig != *base {
        return Err(LayoutMergeError::Conflict);
    }
    let mut out = cfg.clone();
    let mut layout = out
        .get("dashboardLayout")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_else(|| match default_zp_layout_json() {
            Value::Object(m) => m,
            _ => Map::new(),
        });
    layout.insert("order".into(), json!(new_order));
    layout.insert("hidden".into(), json!(new_hidden));
    let mut size_map = layout
        .get("size")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (k, &(w, h)) in new_sizes {
        size_map.insert(k.clone(), json!([w, h]));
    }
    layout.insert("size".into(), Value::Object(size_map));
    out.insert("dashboardLayout".into(), Value::Object(layout));
    Ok(Value::Object(out))
}

pub fn verify_layout_readback(
    readback: &Value,
    expected_order: &[&str],
    expected_hidden: &[&str],
    expected_sizes: &BTreeMap<String, (u8, u8)>,
) -> Result<(), &'static str> {
    let sig = layout_signature(&readback["config"]);
    if !sig.has_layout {
        return Err("保存回读缺少 dashboardLayout");
    }
    let want_order: Vec<String> = expected_order.iter().map(|s| (*s).to_owned()).collect();
    let want_hidden: Vec<String> = expected_hidden.iter().map(|s| (*s).to_owned()).collect();
    if sig.order != want_order || sig.hidden != want_hidden {
        return Err("保存回读校验不一致，请重试");
    }
    for (k, want_sz) in expected_sizes {
        if sig.sizes.get(k) != Some(want_sz) {
            return Err("保存回读尺寸校验不一致，请重试");
        }
    }
    Ok(())
}

// ---------- Custom Image Cards (img-1 .. img-4) ----------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImgCardConfig {
    pub img: String,
    pub fit: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedRgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

pub fn img_slot_index(slot_id: &str) -> Option<usize> {
    IMG_SLOTS.iter().position(|&id| id == slot_id)
}

pub fn normalize_fit(raw: &str) -> &'static str {
    match raw {
        "cover" => "cover",
        "fill" => "fill",
        _ => "contain",
    }
}

pub fn next_img_fit(cur: &str) -> &'static str {
    match cur {
        "contain" => "cover",
        "cover" => "fill",
        _ => "contain",
    }
}

pub fn fit_label(fit: &str) -> &'static str {
    match fit {
        "cover" => "裁剪铺满",
        "fill" => "拉伸",
        _ => "完整显示",
    }
}

pub fn parse_img_cards(appearance_resp: &Value) -> [ImgCardConfig; 4] {
    let cards = &appearance_resp["config"]["dashboardCards"];
    std::array::from_fn(|i| {
        let entry = &cards[IMG_SLOTS[i]];
        let img = entry["img"].as_str().unwrap_or("").to_owned();
        let fit = normalize_fit(entry["fit"].as_str().unwrap_or("contain")).to_owned();
        ImgCardConfig { img, fit }
    })
}

fn looks_like_svg(bytes: &[u8], file_name: &str) -> bool {
    if file_name.to_ascii_lowercase().ends_with(".svg") {
        return true;
    }
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(512)]).to_ascii_lowercase();
    let t = head.trim_start();
    t.starts_with("<svg") || (t.starts_with("<?xml") && head.contains("<svg"))
}

fn decode_checked_bytes(bytes: &[u8]) -> Result<(ImageFormat, image::DynamicImage), String> {
    if bytes.is_empty() {
        return Err("图片数据为空".into());
    }
    if bytes.len() > MAX_IMG_FILE_BYTES {
        return Err("图片体积超过 20 MB 上限".into());
    }
    let probe = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "无法识别图片格式".to_owned())?;
    let fmt = probe
        .format()
        .ok_or_else(|| "不支持的图片格式（支持 PNG / JPEG / WebP / BMP / GIF）".to_owned())?;
    if !matches!(
        fmt,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Gif
    ) {
        return Err("不支持的图片格式（支持 PNG / JPEG / WebP / BMP / GIF）".into());
    }
    let (w, h) = probe
        .into_dimensions()
        .map_err(|_| "图片已损坏或头部无效".to_owned())?;
    if w == 0 || h == 0 || u64::from(w).saturating_mul(u64::from(h)) > MAX_IMG_PIXELS {
        return Err("图片像素数超过 5000 万上限".into());
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "无法读取图片数据".to_owned())?;
    let mut limits = Limits::default();
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    let dyn_img = reader
        .decode()
        .map_err(|_| "图片解码失败，文件可能已损坏".to_owned())?;
    Ok((fmt, dyn_img))
}

pub fn decode_image_data_url(data_url: &str) -> Result<DecodedRgba, String> {
    let trimmed = data_url.trim();
    if trimmed.is_empty() {
        return Err("图片数据为空".into());
    }
    if trimmed.starts_with("data:image/svg+xml") {
        return Err("暂不支持 SVG 图片".into());
    }
    let b64 = trimmed
        .strip_prefix("data:image/png;base64,")
        .or_else(|| trimmed.strip_prefix("data:image/jpeg;base64,"))
        .or_else(|| trimmed.strip_prefix("data:image/jpg;base64,"))
        .ok_or_else(|| "仅支持 PNG / JPEG dataURL".to_owned())?;
    if b64.len() > MAX_IMG_FILE_BYTES * 2 {
        return Err("图片编码体积超出上限".into());
    }
    let bytes = STANDARD
        .decode(b64)
        .map_err(|_| "图片 base64 数据已损坏".to_owned())?;
    let (_, dyn_img) = decode_checked_bytes(&bytes)?;
    let rgba = dyn_img.to_rgba8();
    Ok(DecodedRgba {
        width: rgba.width(),
        height: rgba.height(),
        pixels: rgba.into_raw(),
    })
}

/// Mirrors `zpCompressImageFile` in `webui/app.js`:
/// - Rejects SVG, >20 MB files, >50M pixels, and corrupt images.
/// - Preserves PNG verbatim if its dataURL is <= 3,400,000 chars.
/// - Resizes everything else to max edge 1600, flattens alpha on white, encodes JPEG quality 85.
pub fn compress_image_bytes(bytes: &[u8], file_name: &str) -> Result<String, String> {
    if looks_like_svg(bytes, file_name) {
        return Err("暂不支持 SVG 图片，请选择 PNG / JPEG / WebP / BMP / GIF".into());
    }
    let (fmt, dyn_img) = decode_checked_bytes(bytes)?;
    if fmt == ImageFormat::Png {
        let raw_url = format!("data:image/png;base64,{}", STANDARD.encode(bytes));
        if raw_url.chars().count() <= MAX_DATA_URL_CHARS {
            return Ok(raw_url);
        }
    }
    let (w, h) = (dyn_img.width(), dyn_img.height());
    let max_dim = w.max(h);
    let scaled = if max_dim > MAX_IMG_EDGE {
        let ratio = f64::from(MAX_IMG_EDGE) / f64::from(max_dim);
        let nw = ((f64::from(w) * ratio).round() as u32).max(1);
        let nh = ((f64::from(h) * ratio).round() as u32).max(1);
        dyn_img.resize_exact(nw, nh, FilterType::Triangle)
    } else {
        dyn_img
    };
    let rgba = scaled.to_rgba8();
    let (rw, rh) = (rgba.width(), rgba.height());
    let mut rgb_raw = Vec::with_capacity((rw as usize) * (rh as usize) * 3);
    for px in rgba.as_raw().chunks_exact(4) {
        let a = u16::from(px[3]);
        let inv = 255 - a;
        let blend = |c: u8| ((u16::from(c) * a + 255 * inv + 127) / 255) as u8;
        rgb_raw.push(blend(px[0]));
        rgb_raw.push(blend(px[1]));
        rgb_raw.push(blend(px[2]));
    }
    let rgb = RgbImage::from_raw(rw, rh, rgb_raw).ok_or_else(|| "图片像素转换失败".to_owned())?;
    let mut jpeg_bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg_bytes, 85)
        .write_image(rgb.as_raw(), rw, rh, ExtendedColorType::Rgb8)
        .map_err(|_| "JPEG 压缩编码失败".to_owned())?;
    let out_url = format!("data:image/jpeg;base64,{}", STANDARD.encode(&jpeg_bytes));
    if out_url.chars().count() > MAX_DATA_URL_CHARS {
        return Err("图片过大（压缩后仍超过 3.4 MB 上限）".into());
    }
    Ok(out_url)
}

pub fn prepare_img_card_save(
    server_resp: &Value,
    slot_id: &str,
    card: Option<&ImgCardConfig>,
) -> Result<Value, &'static str> {
    if img_slot_index(slot_id).is_none() {
        return Err("未知图片槽位");
    }
    let cfg = server_resp
        .get("config")
        .and_then(Value::as_object)
        .ok_or("外观接口缺少 config 字段")?;
    let mut out = cfg.clone();
    let mut cards = out
        .get("dashboardCards")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    match card {
        Some(c) if !c.img.is_empty() => {
            // Merge like the web page's Object.assign: keep slot keys this version does not know.
            let mut slot = cards
                .get(slot_id)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            slot.insert("img".into(), json!(c.img));
            slot.insert("fit".into(), json!(normalize_fit(&c.fit)));
            cards.insert(slot_id.to_owned(), Value::Object(slot));
        }
        _ => {
            cards.remove(slot_id);
        }
    }
    out.insert("dashboardCards".into(), Value::Object(cards));
    Ok(Value::Object(out))
}

pub fn verify_img_card_readback(
    readback: &Value,
    slot_id: &str,
    expected: Option<&ImgCardConfig>,
) -> Result<(), &'static str> {
    let cards = &readback["config"]["dashboardCards"];
    let actual = &cards[slot_id];
    match expected {
        Some(c) if !c.img.is_empty() => {
            let got_img = actual["img"].as_str().unwrap_or("");
            let got_fit = normalize_fit(actual["fit"].as_str().unwrap_or("contain"));
            if got_img != c.img || got_fit != normalize_fit(&c.fit) {
                return Err("图片保存回读校验未通过");
            }
            Ok(())
        }
        _ => {
            if actual["img"].as_str().is_some_and(|s| !s.is_empty()) {
                return Err("图片移除回读校验未通过");
            }
            Ok(())
        }
    }
}

pub fn rgba_to_slint_image(rgba: &DecodedRgba) -> slint::Image {
    let expected = (rgba.width as usize)
        .saturating_mul(rgba.height as usize)
        .saturating_mul(4);
    if rgba.width == 0 || rgba.height == 0 || rgba.pixels.len() != expected {
        return slint::Image::default();
    }
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        &rgba.pixels,
        rgba.width,
        rgba.height,
    );
    slint::Image::from_rgba8(buf)
}

/// Opens the native Windows file picker on a worker thread (never call on UI thread).
pub fn pick_image_file_blocking() -> Result<Option<PathBuf>, String> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        use windows_sys::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
            OFN_PATHMUSTEXIST,
        };
        let filter: Vec<u16> =
            "图片文件 (*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif)\0*.png;*.jpg;*.jpeg;*.webp;*.bmp;*.gif\0所有文件 (*.*)\0*.*\0\0"
                .encode_utf16()
                .collect();
        let title: Vec<u16> = "选择图片\0".encode_utf16().collect();
        let mut file_buf = vec![0u16; 32_768];
        let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
        ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
        ofn.lpstrFilter = filter.as_ptr();
        ofn.nFilterIndex = 1;
        ofn.lpstrFile = file_buf.as_mut_ptr();
        ofn.nMaxFile = file_buf.len() as u32;
        ofn.lpstrTitle = title.as_ptr();
        ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
        let ok = unsafe { GetOpenFileNameW(&mut ofn) };
        if ok == 0 {
            return Ok(None);
        }
        let end = file_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(file_buf.len());
        if end == 0 {
            return Ok(None);
        }
        Ok(Some(PathBuf::from(std::ffi::OsString::from_wide(
            &file_buf[..end],
        ))))
    }
    #[cfg(not(windows))]
    {
        Err("当前平台不支持原生文件选择对话框".into())
    }
}

// ---------- Request Ripple Card (app.js 2248-2340) ----------

#[derive(Clone, Debug, PartialEq)]
pub struct RipplePoint {
    pub ts: f64,
    pub x: f64,
    pub app: String,
    pub model: String,
    pub kind: String,
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    pub total: u64,
    pub cost: f64,
    pub status: i64,
    pub latency_ms: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RippleView {
    pub agent_label: String,
    pub count_label: String,
    pub status: String,
    pub base_path: String,
    pub ok_path: String,
    pub bad_path: String,
    pub bad_dots: String,
    pub points: Vec<RipplePoint>,
    pub now_secs: f64,
}

/// Shared forward x mapping for the 30-minute ripple window.
pub fn ripple_x(ts: f64, now_secs: f64, width: f64) -> f64 {
    let inner_w = (width - RIPPLE_PAD_X * 2.0).max(1.0);
    let frac = (1.0 - (now_secs - ts) / 1800.0).clamp(0.0, 1.0);
    RIPPLE_PAD_X + frac * inner_w
}

/// Log-scaled spike height matching `webui/app.js` line 2295:
/// `max(3, log10(tok + 1) / log10(maxTok + 1) * innerH)`.
pub fn ripple_spike_height(tok: u64, max_tok: u64, inner_h: f64) -> f64 {
    let denom = ((max_tok.max(1) as f64) + 1.0).log10();
    if denom <= 0.0 || inner_h <= 0.0 {
        return 3.0;
    }
    let h = ((tok as f64) + 1.0).log10() / denom * inner_h;
    h.clamp(3.0, inner_h.max(3.0))
}

fn push_seg(buf: &mut String, prefix: char, x: f64, y: f64) {
    use std::fmt::Write;
    if !buf.is_empty() {
        buf.push(' ');
    }
    let _ = write!(buf, "{prefix} {x:.1} {y:.1}");
}

fn push_dot(buf: &mut String, cx: f64, cy: f64, r: f64) {
    // 8-point polygon circle for software Path reliability.
    for i in 0..8 {
        let a = (i as f64) * std::f64::consts::FRAC_PI_4;
        push_seg(
            buf,
            if i == 0 { 'M' } else { 'L' },
            cx + a.cos() * r,
            cy + a.sin() * r,
        );
    }
    buf.push_str(" Z");
}

pub fn parse_ripple(
    pulse: Option<&Value>,
    focus_app: &str,
    focus_name: &str,
    width: f64,
) -> RippleView {
    let w = width.max(120.0);
    let Some(p) = pulse.filter(|v| v["available"].as_bool() != Some(false)) else {
        return RippleView {
            agent_label: "全部 Agent".into(),
            count_label: "— 次请求".into(),
            status: "逐请求数据暂不可用（/api/stats/pulse）".into(),
            ..Default::default()
        };
    };
    let rows: Vec<&Value> = p["ripple"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| focus_app.is_empty() || r["app"].as_str() == Some(focus_app))
        .collect();
    let latest_model = rows
        .last()
        .or_else(|| rows.first())
        .and_then(|r| r["model"].as_str())
        .filter(|s| !s.is_empty());
    let agent_label = if !focus_app.is_empty() {
        let base = if focus_name.is_empty() {
            app_short(focus_app)
        } else {
            focus_name.to_owned()
        };
        match latest_model {
            Some(m) => format!("聚焦: {base} · {m}"),
            None => format!("聚焦: {base}"),
        }
    } else {
        match latest_model {
            Some(m) => format!("全部 Agent · 最新: {m}"),
            None => "全部 Agent".into(),
        }
    };
    let count_label = format!("{} 次请求", rows.len());
    if rows.is_empty() {
        return RippleView {
            agent_label,
            count_label,
            status: if focus_app.is_empty() {
                "最近 30 分钟内暂无请求".into()
            } else {
                format!("{} 最近 30 分钟无请求", app_short(focus_app))
            },
            ..Default::default()
        };
    }

    let raw_now = json_f64(&p["now"]);
    let now_secs = if raw_now > 0.0 {
        raw_now
    } else {
        now_unix_secs() as f64
    };
    let max_tok = rows
        .iter()
        .map(|r| {
            json_u64(&r["input"])
                .saturating_add(json_u64(&r["output"]))
                .saturating_add(json_u64(&r["cache_read"]))
                .saturating_add(json_u64(&r["cache_creation"]))
        })
        .max()
        .unwrap_or(1)
        .max(1);
    let inner_h = RIPPLE_BASE_Y - RIPPLE_PAD_T;
    let mut base_path = String::new();
    push_seg(&mut base_path, 'M', RIPPLE_PAD_X, RIPPLE_BASE_Y);
    push_seg(&mut base_path, 'L', w - RIPPLE_PAD_X, RIPPLE_BASE_Y);

    let (mut ok_path, mut bad_path, mut bad_dots) = (String::new(), String::new(), String::new());
    let mut points = Vec::with_capacity(rows.len());
    for r in rows {
        let input = json_u64(&r["input"]);
        let output = json_u64(&r["output"]);
        let cache_read = json_u64(&r["cache_read"]);
        let cache_creation = json_u64(&r["cache_creation"]);
        let total = input
            .saturating_add(output)
            .saturating_add(cache_read)
            .saturating_add(cache_creation);
        let ts = json_f64(&r["ts"]);
        let x = ripple_x(ts, now_secs, w);
        let h = ripple_spike_height(total, max_tok, inner_h);
        let status = r["status"].as_i64().unwrap_or(200);
        let bad = status >= 400;
        let top_y = RIPPLE_BASE_Y - h;
        let target = if bad { &mut bad_path } else { &mut ok_path };
        push_seg(target, 'M', x, RIPPLE_BASE_Y);
        push_seg(target, 'L', x, top_y);
        if bad {
            push_dot(&mut bad_dots, x, (top_y - 4.0).max(4.0), 2.8);
        }
        points.push(RipplePoint {
            ts,
            x,
            app: r["app"].as_str().unwrap_or("").to_owned(),
            model: r["model"].as_str().unwrap_or("").to_owned(),
            kind: r["kind"].as_str().unwrap_or("").to_owned(),
            input,
            output,
            cache_read,
            cache_creation,
            total,
            cost: json_f64(&r["cost"]),
            status,
            latency_ms: json_f64(&r["latency_ms"]),
        });
    }
    RippleView {
        agent_label,
        count_label,
        status: String::new(),
        base_path,
        ok_path,
        bad_path,
        bad_dots,
        points,
        now_secs,
    }
}

/// Finds the nearest ripple spike within `tolerance_px` (8 px in webui).
pub fn ripple_nearest_from_x(
    mx: f64,
    points: &[RipplePoint],
    now_secs: f64,
    width: f64,
    tolerance_px: f64,
) -> Option<usize> {
    if points.is_empty() || width <= 0.0 || !mx.is_finite() {
        return None;
    }
    let mut best: Option<(usize, f64)> = None;
    for (i, pt) in points.iter().enumerate() {
        let d = (ripple_x(pt.ts, now_secs, width) - mx).abs();
        if best.is_none_or(|(_, bd)| d < bd) {
            best = Some((i, d));
        }
    }
    best.filter(|(_, d)| *d <= tolerance_px).map(|(i, _)| i)
}

pub fn format_ripple_tooltip(pt: &RipplePoint, offset_secs: i64) -> (String, String) {
    let (_, _, _, hh, mm, ss, _) = split_timestamp(pt.ts as i64, offset_secs);
    let kind_label = match pt.kind.as_str() {
        "sess" => "会话",
        "call" => "调用",
        _ => "请求",
    };
    let title = format!(
        "{hh:02}:{mm:02}:{ss:02} · {} · {} · {kind_label}",
        app_short(&pt.app),
        if pt.model.is_empty() { "—" } else { &pt.model }
    );
    let cost_s = if pt.cost > 0.0 {
        format_money(pt.cost)
    } else {
        "—".into()
    };
    let lat_s = if pt.latency_ms > 0.0 {
        format!("{:.1}s", pt.latency_ms / 1000.0)
    } else {
        "—".into()
    };
    let body = format!(
        "Token: {}\n输入/输出: {} / {}\n费用: {} · 状态: {} ({lat_s})",
        format_compact(pt.total as f64),
        format_compact(pt.input as f64),
        format_compact(pt.output as f64),
        cost_s,
        pt.status,
    );
    (title, body)
}

// ---------- Shared Chart Coordinate Mapping & Hover Tooltips ----------

/// Forward x coordinate for hourly stacked area chart (matches `build_stacked_area_paths` + `stretch_x`).
pub fn area_x(hour: usize, n: usize, width: f64) -> f64 {
    let denom = 23.0_f64.max(n.saturating_sub(1) as f64);
    (hour as f64 / denom) * width
}

/// Inverse of `area_x`: maps pointer x to hour index `0..n`.
pub fn area_hour_from_x(mx: f64, n: usize, width: f64) -> Option<usize> {
    if n == 0 || width <= 0.0 || !mx.is_finite() {
        return None;
    }
    let denom = 23.0_f64.max(n.saturating_sub(1) as f64);
    let raw = ((mx / width) * denom).round() as isize;
    Some(raw.clamp(0, (n - 1) as isize) as usize)
}

pub fn format_area_tooltip(
    pulse: Option<&Value>,
    area_day: i32,
    area_mode: i32,
    show: [bool; 4],
    focus_app: &str,
    cur_hour: usize,
    mx: f64,
    width: f64,
) -> Option<(f32, String, String)> {
    let p = pulse.filter(|v| v["available"].as_bool() != Some(false))?;
    let buckets = if area_day == 1 {
        p["hours_yesterday"].as_array()
    } else if !focus_app.is_empty() {
        p["hours_today_by_app"][focus_app]
            .as_array()
            .or_else(|| p["hours_today"].as_array())
    } else {
        p["hours_today"].as_array()
    }?;
    if buckets.is_empty() {
        return None;
    }
    let n = if area_day == 1 {
        buckets.len().min(24)
    } else {
        (cur_hour + 1).clamp(2, buckets.len().min(24))
    };
    let h = area_hour_from_x(mx, n, width)?;
    let b = &buckets[h];
    let cost_mode = area_mode == 1;
    let val_of = |k: usize| -> f64 {
        if !cost_mode {
            return match k {
                0 => json_f64(&b["input"]),
                1 => json_f64(&b["output"]),
                2 => json_f64(&b["cache_creation"]),
                _ => json_f64(&b["cache_read"]),
            };
        }
        if !b["input_cost"].is_null() {
            return match k {
                0 => json_f64(&b["input_cost"]),
                1 => json_f64(&b["output_cost"]),
                2 => json_f64(&b["cache_creation_cost"]),
                _ => json_f64(&b["cache_read_cost"]),
            };
        }
        let tot = json_f64(&b["input"])
            + json_f64(&b["output"])
            + json_f64(&b["cache_creation"])
            + json_f64(&b["cache_read"]);
        if tot <= 0.0 {
            return 0.0;
        }
        let part = match k {
            0 => json_f64(&b["input"]),
            1 => json_f64(&b["output"]),
            2 => json_f64(&b["cache_creation"]),
            _ => json_f64(&b["cache_read"]),
        };
        json_f64(&b["cost"]) * (part / tot)
    };
    let fmt = |v: f64| {
        if cost_mode {
            format_money(v)
        } else {
            format_compact(v)
        }
    };
    let labels = ["输入", "输出", "缓存写入", "缓存读取"];
    let mut lines = Vec::new();
    let mut sum = 0.0;
    for (k, lbl) in labels.iter().enumerate() {
        if show[k] {
            let v = val_of(k).max(0.0);
            sum += v;
            lines.push(format!("{lbl}: {}", fmt(v)));
        }
    }
    let total_display = if cost_mode {
        format_money(json_f64(&b["cost"]).max(sum))
    } else {
        format_compact(sum)
    };
    lines.push(format!("合计: {total_display}"));
    let title = format!(
        "{h:02}:00 – {:02}:00 · {} 次请求",
        h + 1,
        json_u64(&b["requests"])
    );
    let snap_x = area_x(h, n, width) as f32;
    Some((snap_x, title, lines.join("\n")))
}

/// Forward x coordinate for v-t rate chart (matches `build_rate_vt_paths` + `stretch_x`).
pub fn vt_x(idx: usize, count: usize, width: f64) -> f64 {
    if count <= 1 {
        0.0
    } else {
        (idx as f64 / (count - 1) as f64) * width
    }
}

/// Inverse of `vt_x`: maps pointer x to bucket index `0..count`.
pub fn vt_index_from_x(mx: f64, count: usize, width: f64) -> Option<usize> {
    if count == 0 || width <= 0.0 || !mx.is_finite() {
        return None;
    }
    if count == 1 {
        return Some(0);
    }
    let frac = (mx / width).clamp(0.0, 1.0);
    Some(((frac * (count - 1) as f64).round() as usize).min(count - 1))
}

#[allow(clippy::too_many_arguments)]
pub fn format_vt_tooltip(
    pulse: Option<&Value>,
    rate_series: Option<&Value>,
    vt_range: i32,
    vt_mode: i32,
    selected_model: &str,
    offset_secs: i64,
    mx: f64,
    width: f64,
) -> Option<(f32, String, String)> {
    let use_series = vt_range != 60
        && rate_series.is_some_and(|v| {
            v["available"].as_bool() != Some(false)
                && v["minutes"].is_array()
                && v["range_min"].as_i64() == Some(i64::from(vt_range))
        });
    let (src_minutes, by_model, bucket_sec, raw_now) = if use_series {
        let v = rate_series?;
        (
            v["minutes"].as_array()?,
            v["minutes_by_model"].as_object(),
            v["bucket_sec"].as_i64().unwrap_or(60).max(1),
            json_f64(&v["now"]) as i64,
        )
    } else {
        let p = pulse.filter(|v| v["available"].as_bool() != Some(false) && v["minutes"].is_array())?;
        (
            p["minutes"].as_array()?,
            p["minutes_by_model"].as_object(),
            60,
            json_f64(&p["now"]) as i64,
        )
    };
    let now_secs = if raw_now > 0 { raw_now } else { now_unix_secs() };
    let buckets: &[Value] = if selected_model.is_empty() {
        src_minutes.as_slice()
    } else if let Some(arr) = by_model
        .and_then(|m| m.get(selected_model))
        .and_then(Value::as_array)
    {
        arr.as_slice()
    } else {
        return None;
    };
    let n = buckets.len();
    let idx = vt_index_from_x(mx, n, width)?;
    let m = &buckets[idx];
    let b = bucket_sec as f64;
    let rate = match vt_mode {
        1 => json_f64(&m["requests"]) * 60.0 / b,
        2 => json_f64(&m["tokens"]) / b,
        _ => json_f64(&m["output_tokens"]) / b,
    };
    let sec_ago = ((n - 1 - idx) as i64) * bucket_sec;
    let ts = now_secs.saturating_sub(sec_ago);
    let (_, _, _, hh, mm, _, _) = split_timestamp(ts, offset_secs);
    let ago_label = if sec_ago == 0 {
        if bucket_sec == 60 { "当前分钟".into() } else { "当前时段".into() }
    } else if sec_ago % 3600 == 0 {
        format!("{} 小时前", sec_ago / 3600)
    } else {
        format!("{} 分钟前", (sec_ago + 30) / 60)
    };
    let unit = if vt_mode == 1 { "req/min" } else { "tok/s" };
    let rate_s = if vt_mode == 1 {
        format_int_commas(rate.round() as i64)
    } else if rate >= 100.0 {
        format_compact(rate.round())
    } else if rate > 0.0 {
        format!("{rate:.1}")
    } else {
        "0".into()
    };
    let speed_name = match vt_mode {
        1 => "请求流速",
        2 => "吞吐流速",
        _ => "生成流速",
    };
    let title = if selected_model.is_empty() {
        format!("{hh:02}:{mm:02} · {ago_label}")
    } else {
        format!("{hh:02}:{mm:02} · {ago_label} · {selected_model}")
    };
    let body = format!(
        "{speed_name}: {rate_s} {unit}\n请求: {} 次\n纯输出: {} · 吞吐: {}",
        format_int_commas(json_u64(&m["requests"]) as i64),
        format_compact(json_f64(&m["output_tokens"])),
        format_compact(json_f64(&m["tokens"])),
    );
    let snap_x = vt_x(idx, n, width) as f32;
    Some((snap_x, title, body))
}

/// Shared pitch `(pitch_x, pitch_y)` for heatmap grid drawing and pointer coordinate inversion.
pub fn heatmap_pitch(cols: usize, width: f64, height: f64) -> (f64, f64) {
    (width / cols.max(1) as f64, height / 7.0)
}

/// Forward center `(cx, cy)` of a heatmap grid cell (matches `build_heatmap_paths` + `stretch_x`).
pub fn heatmap_cell_center(col: usize, row: usize, cols: usize, width: f64, height: f64) -> (f64, f64) {
    let (pitch_x, pitch_y) = heatmap_pitch(cols, width, height);
    ((col as f64 + 0.5) * pitch_x, (row as f64 + 0.5) * pitch_y)
}

/// Inverse of heatmap cell grid: maps plot-local `(mx, my)` to day index `0..days_len`.
pub fn heatmap_day_from_xy(
    mx: f64,
    my: f64,
    start_dow: usize,
    days_len: usize,
    cols: usize,
    width: f64,
    height: f64,
) -> Option<usize> {
    if cols == 0
        || days_len == 0
        || width <= 0.0
        || height <= 0.0
        || !mx.is_finite()
        || !my.is_finite()
        || mx < 0.0
        || my < 0.0
        || mx >= width
        || my >= height
    {
        return None;
    }
    let (pitch_x, pitch_y) = heatmap_pitch(cols, width, height);
    let col = ((mx / pitch_x).floor() as usize).min(cols - 1);
    let row = ((my / pitch_y).floor() as usize).min(6);
    let slot = col * 7 + row;
    if slot < start_dow {
        return None;
    }
    let idx = slot - start_dow;
    (idx < days_len).then_some(idx)
}

pub fn heatmap_source_label(id: &str) -> &str {
    match id {
        "claude" => "Claude 本机直读",
        "cc_haha" => "cc-haha",
        "dsh" => "DSH",
        "hermes" => "Hermes",
        "codex" => "Codex",
        "zcode" => "ZCode",
        "pi" => "Pi / OMP",
        "opencode" => "OpenCode",
        "commandcode" => "CommandCode",
        "xiaomi_mimo" => "Xiaomi MiMo 桌面端",
        "workbuddy" => "WorkBuddy",
        "antigravity" => "Antigravity",
        "ccs" => "CCS 代理日志",
        other => crate::dash_prefs::source_name(other).unwrap_or(other),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn format_heatmap_tooltip(
    heatmap: Option<&Value>,
    days: i32,
    metric: i32,
    today_days: i64,
    mx: f64,
    my: f64,
    width: f64,
    height: f64,
) -> Option<(f32, f32, String, String)> {
    let data = heatmap.filter(|v| v["available"].as_bool() != Some(false) && v["entries"].is_array())?;
    let days = match days {
        90 | 180 | 365 => days as usize,
        _ => 180,
    };
    let start_day = today_days - (days as i64 - 1);
    let start_dow = (weekday_from_days(start_day) + 6) % 7;
    let cols = (start_dow + days).div_ceil(7);
    let idx = heatmap_day_from_xy(mx, my, start_dow, days, cols, width, height)?;

    let target_day = start_day + idx as i64;
    let (y, m, d) = civil_from_days(target_day);
    let date_key = format_date_key(y, m, d);
    let week_names = ["周日", "周一", "周二", "周三", "周四", "周五", "周六"];
    let week_label = week_names[weekday_from_days(target_day) % 7];

    let entry = data["entries"]
        .as_array()
        .and_then(|arr| arr.iter().find(|e| e["date"].as_str() == Some(date_key.as_str())));

    let (mut total, mut input, mut output, mut cr, mut cw, mut reqs) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
    let mut src_rows: Vec<(String, u64, u64)> = Vec::new();
    if let Some(sources) = entry.and_then(|e| e["sources"].as_object()) {
        for (src_id, s) in sources {
            let s_tot = json_u64(&s["total"]);
            let s_in = json_u64(&s["input"]);
            let s_out = json_u64(&s["output"]);
            let s_cr = json_u64(&s["cache_read"]);
            let s_cw = json_u64(&s["cache_write"]);
            let s_req = json_u64(&s["requests"]);
            if s_tot == 0 && s_in == 0 && s_out == 0 && s_cr == 0 && s_cw == 0 && s_req == 0 {
                continue;
            }
            total = total.saturating_add(s_tot);
            input = input.saturating_add(s_in);
            output = output.saturating_add(s_out);
            cr = cr.saturating_add(s_cr);
            cw = cw.saturating_add(s_cw);
            reqs = reqs.saturating_add(s_req);
            let s_val = match metric {
                1 => s_in.saturating_add(s_out),
                2 => s_out,
                3 => s_req,
                _ => s_tot,
            };
            src_rows.push((heatmap_source_label(src_id).to_owned(), s_val, s_tot));
        }
    }
    src_rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));

    let title = if !src_rows.is_empty() {
        format!(
            "{date_key} {week_label} · {} 次请求",
            format_int_commas(reqs as i64)
        )
    } else {
        format!("{date_key} {week_label}")
    };
    let body = if total > 0 || reqs > 0 {
        let mut lines = vec![
            format!("总 Token: {}", format_compact(total as f64)),
            format!(
                "新输入 / 输出: {} / {}",
                format_compact(input as f64),
                format_compact(output as f64)
            ),
            format!(
                "缓存读 / 写: {} / {}",
                format_compact(cr as f64),
                format_compact(cw as f64)
            ),
        ];
        for (lbl, _, stot) in src_rows.into_iter().take(4) {
            lines.push(format!("· {lbl}: {}", format_compact(stot as f64)));
        }
        lines.join("\n")
    } else {
        "当日无消耗记录".into()
    };

    let slot = start_dow + idx;
    let (cx, cy) = heatmap_cell_center(slot / 7, slot % 7, cols, width, height);
    Some((cx as f32, cy as f32, title, body))
}

// ---------- Unit Tests ----------

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::png::PngEncoder;

    fn make_png(w: u32, h: u32) -> Vec<u8> {
        let pixels = vec![128u8; (w as usize) * (h as usize) * 4];
        let mut buf = Vec::new();
        PngEncoder::new(&mut buf)
            .write_image(&pixels, w, h, ExtendedColorType::Rgba8)
            .unwrap();
        buf
    }

    fn make_jpeg(w: u32, h: u32) -> Vec<u8> {
        let pixels = vec![200u8; (w as usize) * (h as usize) * 3];
        let mut buf = Vec::new();
        JpegEncoder::new_with_quality(&mut buf, 90)
            .write_image(&pixels, w, h, ExtendedColorType::Rgb8)
            .unwrap();
        buf
    }

    #[test]
    fn default_hidden_cards_do_not_auto_appear_and_order_ops_work() {
        // Older saved layout that does not mention ripple or img-1..4 at all.
        let saved = json!({"order": ["clock", "hero"], "hidden": ["weather"]});
        let (mut order, mut hidden) = resolve_card_layout(Some(&saved));
        assert!(!order.contains(&"ripple"));
        assert!(!order.contains(&"img-1"));
        assert!(hidden.contains(&"ripple"));
        assert!(hidden.contains(&"img-1"));
        assert!(hidden.contains(&"weather"));
        assert_eq!(order[0], "clock");
        assert_eq!(order[1], "hero");

        // Move relative, drag insert, hide, add.
        assert!(move_card_relative(&mut order, "hero", -1));
        assert_eq!((order[0], order[1]), ("hero", "clock"));
        assert!(!move_card_relative(&mut order, "hero", -1));

        assert!(move_card_to(&mut order, "area", "hero"));
        assert_eq!(order[0], "area");

        assert!(hide_card(&mut order, &mut hidden, "clock"));
        assert!(!order.contains(&"clock"));
        assert!(hidden.contains(&"clock"));

        assert!(add_card(&mut order, &mut hidden, "img-1"));
        assert_eq!(order.last(), Some(&"img-1"));
        assert!(!hidden.contains(&"img-1"));
        assert!(add_card(&mut order, &mut hidden, "ripple"));
        assert_eq!(order.last(), Some(&"ripple"));
    }

    #[test]
    fn layout_save_preserves_unknown_keys_size_and_detects_conflict() {
        let server = json!({
            "exists": true,
            "config": {
                "theme": "sepia",
                "unknownTop": {"keep": 42},
                "dashboardLayout": {
                    "order": ["hero", "clock"],
                    "hidden": ["weather"],
                    "size": {"hero": [6, 4], "futureCard": [3, 3]},
                    "agentsOrder": ["codex"],
                    "agentsHidden": ["dsh"],
                    "futureLayoutKey": true
                }
            }
        });
        let base = layout_signature(&server["config"]);
        let mut sizes = resolve_card_sizes(Some(&server["config"]["dashboardLayout"]));
        assert_eq!(sizes.get("hero"), Some(&(6, 4)));
        assert!(resize_card_delta(&mut sizes, "hero", 1, 2));
        assert_eq!(sizes.get("hero"), Some(&(7, 6)));
        assert!(set_card_size(&mut sizes, "clock", 99, 1));
        assert_eq!(sizes.get("clock"), Some(&(12, 2)));

        let merged = prepare_layout_save(&server, &base, &["clock", "hero"], &["weather", "sysmon"], &sizes)
            .expect("no conflict");
        assert_eq!(merged["theme"], "sepia");
        assert_eq!(merged["unknownTop"]["keep"], 42);
        assert_eq!(merged["dashboardLayout"]["size"]["hero"], json!([7, 6]));
        assert_eq!(merged["dashboardLayout"]["size"]["clock"], json!([12, 2]));
        assert_eq!(merged["dashboardLayout"]["size"]["futureCard"], json!([3, 3]));
        assert_eq!(merged["dashboardLayout"]["agentsOrder"], json!(["codex"]));
        assert_eq!(merged["dashboardLayout"]["agentsHidden"], json!(["dsh"]));
        assert_eq!(merged["dashboardLayout"]["futureLayoutKey"], true);
        assert_eq!(merged["dashboardLayout"]["order"], json!(["clock", "hero"]));
        assert_eq!(merged["dashboardLayout"]["hidden"], json!(["weather", "sysmon"]));

        // Readback verification.
        assert!(verify_layout_readback(&json!({"config": merged}), &["clock", "hero"], &["weather", "sysmon"], &sizes).is_ok());

        // Conflict when server changed externally.
        let mut stale_base = base.clone();
        stale_base.order = vec!["clock".into(), "hero".into()];
        assert_eq!(
            prepare_layout_save(&server, &stale_base, &["hero"], &["clock"], &sizes),
            Err(LayoutMergeError::Conflict)
        );

        // Missing dashboardLayout backfills ZP_DEFAULT_LAYOUT size/agentsOrder.
        let bare = json!({"exists": false, "config": {"theme": "dark"}});
        let bare_base = layout_signature(&bare["config"]);
        let def_sizes = default_sizes_map();
        let filled = prepare_layout_save(&bare, &bare_base, &["hero"], &["clock"], &def_sizes).unwrap();
        assert_eq!(filled["dashboardLayout"]["size"]["hero"], json!([4, 3]));
        assert!(filled["dashboardLayout"]["agentsOrder"].is_array());
    }

    #[test]
    fn place_grid_cards_packs_16_cards_on_12_columns() {
        let order = [
            "hero", "quota", "kpi-tokens", "kpi-hit", "rate-vt", "agents", "models",
            "kpi-cost", "kpi-inout", "budget", "sysmon", "clock", "weather", "area",
            "heatmap", "stream",
        ];
        let mut sizes = default_sizes_map();
        sizes.insert("heatmap".into(), (12, 5));
        let (placed, total_rows) = place_grid_cards(&order, &sizes);
        assert_eq!(placed.len(), 16);
        let pos = |id: &str| placed.iter().find(|p| p.id == id).map(|p| (p.col, p.row, p.w, p.h)).unwrap();
        assert_eq!(pos("hero"), (0, 0, 4, 3));
        assert_eq!(pos("quota"), (4, 0, 4, 3));
        assert_eq!(pos("kpi-tokens"), (8, 0, 2, 3));
        assert_eq!(pos("kpi-hit"), (10, 0, 2, 3));
        assert_eq!(pos("rate-vt"), (0, 3, 12, 6));
        assert_eq!(pos("agents"), (0, 9, 5, 10));
        assert_eq!(pos("models"), (5, 9, 7, 14));
        assert_eq!(pos("kpi-cost"), (0, 19, 3, 3));
        assert_eq!(pos("kpi-inout"), (3, 19, 2, 3));
        assert_eq!(pos("budget"), (0, 22, 3, 4));
        assert_eq!(pos("sysmon"), (3, 22, 2, 4));
        assert_eq!(pos("clock"), (5, 23, 2, 3));
        assert_eq!(pos("weather"), (7, 23, 5, 3));
        assert_eq!(pos("area"), (0, 26, 12, 6));
        assert_eq!(pos("heatmap"), (0, 32, 12, 5));
        assert_eq!(pos("stream"), (0, 37, 12, 6));
        assert_eq!(total_rows, 43);
    }

    #[test]
    fn image_data_url_decoding_and_compression_cover_valid_and_bad_inputs() {
        let small_png = make_png(16, 12);
        let kept = compress_image_bytes(&small_png, "a.png").unwrap();
        assert!(kept.starts_with("data:image/png;base64,"));
        let decoded = decode_image_data_url(&kept).unwrap();
        assert_eq!((decoded.width, decoded.height), (16, 12));
        assert_eq!(decoded.pixels.len(), 16 * 12 * 4);

        // Large JPEG gets resized to max edge 1600 and re-encoded as JPEG.
        let big_jpg = make_jpeg(2400, 1200);
        let shrunk = compress_image_bytes(&big_jpg, "photo.jpg").unwrap();
        assert!(shrunk.starts_with("data:image/jpeg;base64,"));
        let dec2 = decode_image_data_url(&shrunk).unwrap();
        assert_eq!((dec2.width, dec2.height), (1600, 800));

        // SVG & corrupt inputs are rejected cleanly without panic.
        assert!(compress_image_bytes(b"<svg xmlns='http://www.w3.org/2000/svg'/>", "icon.svg").is_err());
        assert!(compress_image_bytes(b"not-a-real-image", "broken.png").is_err());
        assert!(decode_image_data_url("data:image/png;base64,%%%bad%%%").is_err());
        assert!(decode_image_data_url("data:image/svg+xml;base64,AAAA").is_err());
        assert!(decode_image_data_url("").is_err());

        // Saving image card touches only that slot.
        let srv = json!({"config": {"theme": "dark", "dashboardCards": {"weather": {"city": "昆明"}}}});
        let cfg = ImgCardConfig { img: kept.clone(), fit: "cover".into() };
        let body = prepare_img_card_save(&srv, "img-2", Some(&cfg)).unwrap();
        assert_eq!(body["dashboardCards"]["weather"]["city"], "昆明");
        assert_eq!(body["dashboardCards"]["img-2"]["fit"], "cover");
        assert!(verify_img_card_readback(&json!({"config": body}), "img-2", Some(&cfg)).is_ok());

        let removed = prepare_img_card_save(&json!({"config": body}), "img-2", None).unwrap();
        assert!(removed["dashboardCards"].get("img-2").is_none());
        assert!(verify_img_card_readback(&json!({"config": removed}), "img-2", None).is_ok());
    }

    #[test]
    fn ripple_heights_status_split_and_empty_states_work() {
        assert_eq!(ripple_spike_height(0, 1000, 98.0), 3.0);
        assert!((ripple_spike_height(1000, 1000, 98.0) - 98.0).abs() < 1e-6);

        let empty = parse_ripple(Some(&json!({"available": true, "now": 2000, "ripple": []})), "", "", 600.0);
        assert!(empty.points.is_empty());
        assert!(empty.status.contains("暂无请求"));

        let pulse = json!({
            "available": true,
            "now": 2000,
            "ripple": [
                {"ts": 200, "app": "claude", "model": "Sonnet", "input": 100, "output": 50, "status": 200},
                {"ts": 2000, "app": "codex", "model": "Terra", "input": 5000, "output": 1000, "status": 429}
            ]
        });
        let v = parse_ripple(Some(&pulse), "", "", 616.0);
        assert_eq!(v.points.len(), 2);
        assert!(!v.ok_path.is_empty());
        assert!(!v.bad_path.is_empty());
        assert!(!v.bad_dots.is_empty());
        assert_eq!(v.count_label, "2 次请求");

        // Coordinate inversion on first & last point + tolerance miss.
        let x0 = ripple_x(200.0, 2000.0, 616.0);
        let x1 = ripple_x(2000.0, 2000.0, 616.0);
        assert_eq!(ripple_nearest_from_x(x0, &v.points, 2000.0, 616.0, 8.0), Some(0));
        assert_eq!(ripple_nearest_from_x(x1, &v.points, 2000.0, 616.0, 8.0), Some(1));
        assert_eq!(ripple_nearest_from_x((x0 + x1) * 0.5, &v.points, 2000.0, 616.0, 8.0), None);
    }

    #[test]
    fn chart_coordinate_inversions_round_trip_first_and_last_points() {
        // Area chart: first (0) and last (15) hours.
        let w = 720.0;
        assert_eq!(area_hour_from_x(area_x(0, 16, w), 16, w), Some(0));
        assert_eq!(area_hour_from_x(area_x(15, 16, w), 16, w), Some(15));
        assert_eq!(area_hour_from_x(area_x(23, 24, w), 24, w), Some(23));
        assert_eq!(area_hour_from_x(0.0, 0, w), None);

        // Rate v-t chart: first (0) and last (59) buckets.
        assert_eq!(vt_index_from_x(vt_x(0, 60, w), 60, w), Some(0));
        assert_eq!(vt_index_from_x(vt_x(59, 60, w), 60, w), Some(59));
        assert_eq!(vt_index_from_x(10.0, 0, w), None);

        // Heatmap: first day (with start_dow padding) and last day.
        let start_dow = 3usize; // Thursday
        let days = 90usize;
        let cols = (start_dow + days).div_ceil(7);
        let (fx, fy) = heatmap_cell_center(0, start_dow, cols, 640.0, 96.0);
        assert_eq!(heatmap_day_from_xy(fx, fy, start_dow, days, cols, 640.0, 96.0), Some(0));
        let last_slot = start_dow + days - 1;
        let (lx, ly) = heatmap_cell_center(last_slot / 7, last_slot % 7, cols, 640.0, 96.0);
        assert_eq!(heatmap_day_from_xy(lx, ly, start_dow, days, cols, 640.0, 96.0), Some(days - 1));
        // Leading pad cell (row 0, col 0) must return None.
        let (px, py) = heatmap_cell_center(0, 0, cols, 640.0, 96.0);
        assert_eq!(heatmap_day_from_xy(px, py, start_dow, days, cols, 640.0, 96.0), None);

        // Heatmap tooltip includes top 4 sources and Chinese labels.
        let hm = json!({
            "available": true,
            "entries": [{
                "date": "2026-12-23",
                "sources": {
                    "claude": {"total": 5000, "input": 1000, "output": 500, "cache_read": 3000, "cache_write": 500, "requests": 4},
                    "codex": {"total": 2000, "input": 500, "output": 200, "cache_read": 1300, "cache_write": 0, "requests": 2}
                }
            }]
        });
        let today = days_from_civil(2026, 12, 23);
        let sdow = (weekday_from_days(today - 89) + 6) % 7;
        let c = (sdow + 90).div_ceil(7);
        let ls = sdow + 89;
        let (tx, ty) = heatmap_cell_center(ls / 7, ls % 7, c, 640.0, 96.0);
        let (_, _, title, body) = format_heatmap_tooltip(Some(&hm), 90, 0, today, tx, ty, 640.0, 96.0).unwrap();
        assert!(title.contains("2026-12-23") && title.contains("周三") && title.contains("6 次请求"));
        assert!(body.contains("Claude 本机直读") && body.contains("Codex") && body.contains("缓存读 / 写"));
    }
}
