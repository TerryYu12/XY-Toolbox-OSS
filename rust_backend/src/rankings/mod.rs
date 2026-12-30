//! Leaderboards and the model catalogues of the comparison page (`ai_fetcher.py`, `ai_media_rankings.py`, `ai_code_rankings.py`).
mod aa;
mod arena;
mod code;
mod livebench;
mod media;

use crate::{fetch::{json_at, Net}, py};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    fs, io,
    path::Path,
    sync::LazyLock,
    time::Duration,
};

const HF_API: &str = "https://huggingface.co/api/models?filter=text-generation&sort=downloads&limit=200&full=false";
const OPENROUTER_API: &str = "https://openrouter.ai/api/v1/models";
const DATALEARNER_URL: &str = "https://www.datalearner.com/leaderboards";

const RANK_CACHE: &str = "ai_rankings_cache.json";
const MODELS_CACHE: &str = "ai_models_cache.json";
const MEDIA_METADATA_CACHE: &str = "ai_media_metadata_cache.json";

// ------------------------------------------------------------------ Shared helpers

pub(crate) fn floor_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Python `isinstance(v, (int, float))` — `bool` is a subclass of `int`.
pub(crate) fn is_py_num(v: &Value) -> bool {
    matches!(v, Value::Number(_) | Value::Bool(_))
}

/// Python `isinstance(v, int)` — `bool` is a subclass of `int`.
pub(crate) fn is_py_int(v: &Value) -> bool {
    matches!(v, Value::Bool(_)) || v.as_i64().is_some() || v.as_u64().is_some()
}

pub(crate) fn as_py_num(v: &Value) -> Option<f64> {
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    }
}

/// Python `round(v, digits)`: keeps integer values as JSON integers and rounds floats with banker's rounding.
pub(crate) fn py_round_val(v: &Value, digits: usize) -> Value {
    match v {
        Value::Bool(b) => json!(*b as i64),
        Value::Number(n) if n.is_i64() || n.is_u64() => Value::Number(n.clone()),
        Value::Number(n) => json!(py::round(n.as_f64().unwrap_or(0.0), digits)),
        _ => Value::Null,
    }
}

/// First truthy value in `items`, preserving its JSON type, or `default`.
pub(crate) fn first_truthy_or(items: &[&Value], default: Value) -> Value {
    items.iter().find(|v| py::truthy(v)).map(|v| (*v).clone()).unwrap_or(default)
}

/// Python `str.title()`: uppercases the first alphabetic character after any non-alphabetic character.
pub(crate) fn py_title(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_cased = false;
    for ch in s.chars() {
        if ch.is_alphabetic() {
            if prev_cased {
                for c in ch.to_lowercase() { out.push(c); }
            } else {
                for c in ch.to_uppercase() { out.push(c); }
            }
            prev_cased = true;
        } else {
            out.push(ch);
            prev_cased = false;
        }
    }
    out
}

/// `_slug_key`: lowercase ASCII alphanumeric runs joined by `_`, falling back to `"unknown"`.
pub(crate) fn slug_key(value: &str) -> String {
    static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^a-z0-9]+").unwrap());
    let lower = value.to_lowercase();
    let s = RE.replace_all(&lower, "_");
    let trimmed = s.trim_matches('_');
    if trimmed.is_empty() { "unknown".into() } else { trimmed.to_owned() }
}

/// `_fmt_compact`: formats counts as B / M / K / plain integer.
pub(crate) fn fmt_compact(v: &Value) -> String {
    let n = py::int(v);
    if n >= 1_000_000_000 {
        format!("{:.2}B", n as f64 / 1e9)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1_000 {
        format!("{:.0}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

/// `urllib.parse.urlencode` (percent-encoding with `quote_plus` rules).
pub(crate) fn urlencode(pairs: &[(&str, &str)]) -> String {
    fn encode_part(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            if b.is_ascii_alphanumeric() || b"-._".contains(&b) {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", encode_part(k), encode_part(v)))
        .collect::<Vec<_>>()
        .join("&")
}

fn load_json_obj(path: &Path) -> Map<String, Value> {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn py_str_raw(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

// ------------------------------------------------------------------ Datalearner & existing rankings

fn fetch_datalearner_boards(net: &Net) -> Result<Map<String, Value>, String> {
    static LABEL_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""scoreLabel":"([^"]+)""#).unwrap());
    let stream = net.rsc_stream(DATALEARNER_URL, 20).map_err(|e| e.message)?;
    let mut boards = Map::new();
    for (start, _) in stream.match_indices("\"rows\":[") {
        let Some((rows, end)) = json_at(&stream, start + 7) else { continue };
        let tail_end = floor_char_boundary(&stream, end.saturating_add(200));
        let label = LABEL_RE
            .captures(&stream[end..tail_end])
            .map(|c| c[1].to_owned())
            .unwrap_or_default();
        if label.contains("Elo") {
            boards.insert("arena".into(), rows);
        } else if label.contains("分数") {
            boards.insert("aa_index".into(), rows);
        }
    }
    if boards.is_empty() {
        return Err("页面未内嵌 rows 评测数据（可能改版）".into());
    }
    Ok(boards)
}

fn parse_price_or_one(v: &Value) -> Option<f64> {
    if !py::truthy(v) {
        return Some(1.0);
    }
    match v {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn fetch_existing_rankings(net: &Net) -> (Map<String, Value>, Value) {
    static NOISE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)tiny[-_.]|debug|test| playground").unwrap());
    let mut out = Map::new();

    let hf: Option<Vec<Value>> = match net
        .text(HF_API, 12)
        .map_err(|e| e.message)
        .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
    {
        Ok(Value::Array(arr)) if !arr.is_empty() => Some(arr),
        Ok(_) => None,
        Err(e) => {
            eprintln!("[fetch] HF API 失败: {e}");
            None
        }
    };

    let or_models: Option<Vec<Value>> = match net
        .text(OPENROUTER_API, 12)
        .map_err(|e| e.message)
        .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()))
    {
        Ok(v) => v["data"].as_array().filter(|a| !a.is_empty()).cloned(),
        Err(e) => {
            eprintln!("[fetch] OpenRouter API 失败: {e}");
            None
        }
    };

    let today = net.today();

    if let Some(hf) = &hf {
        // ---- Overall popularity (HF downloads) ----
        let hf_main: Vec<&Value> = hf
            .iter()
            .filter(|m| m["id"].as_str().is_some_and(|id| !NOISE_RE.is_match(id)))
            .collect();
        let items: Vec<Value> = hf_main
            .into_iter()
            .take(100)
            .enumerate()
            .map(|(i, m)| {
                let lic = m["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .find_map(|t| t.strip_prefix("license:"))
                    .unwrap_or("自定义");
                let org = m.get("author").cloned().unwrap_or_else(|| json!("--"));
                let likes = m.get("likes").map(py_str_raw).unwrap_or_else(|| "0".into());
                let updated = py::head(&py::text(&m["lastModified"]), 10).to_owned();
                let badge = if i == 0 { "热度第一" } else if i < 3 { "开源顶流" } else { "" };
                json!({
                    "rank": i + 1,
                    "model": m["id"],
                    "org": org,
                    "downloads": fmt_compact(&m["downloads"]),
                    "likes": likes,
                    "updated": updated,
                    "license": lic,
                    "badge": badge,
                })
            })
            .collect();
        out.insert("overall".into(), json!({
            "name": "开源模型热度总榜",
            "benchmark": "HuggingFace 下载量 / 点赞",
            "description": "HF 全平台真实下载量排序（仅覆盖开源模型）。闭源旗舰（Claude/GPT/Gemini 等）不在 HF 记账，全模型能力口径见 AA 智能指数榜与 LMArena 偏好榜。",
            "updated_at": today,
            "items": items,
            "source": "live",
        }));

        // ---- Open-source ecosystem (HF open licenses) ----
        let mut os_items = Vec::new();
        for m in hf {
            if !m["id"].is_string() {
                continue;
            }
            let tags: Vec<&str> = m["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let lic = tags.iter().find_map(|t| t.strip_prefix("license:")).unwrap_or("");
            if lic.is_empty() || matches!(lic, "other" | "custom") {
                continue;
            }
            let rank = os_items.len() + 1;
            let params = tags
                .iter()
                .copied()
                .find(|t| t.contains("size") || (t.contains('B') && !t.contains("params")))
                .unwrap_or("-");
            let org = m.get("author").cloned().unwrap_or_else(|| json!("--"));
            let likes = m.get("likes").map(py_str_raw).unwrap_or_else(|| "0".into());
            os_items.push(json!({
                "rank": rank,
                "model": m["id"],
                "org": org,
                "params": params,
                "license": lic,
                "downloads": fmt_compact(&m["downloads"]),
                "likes": likes,
                "badge": if rank == 1 { "开源热度第一" } else { "" },
            }));
            if rank >= 50 {
                break;
            }
        }
        if !os_items.is_empty() {
            out.insert("opensource".into(), json!({
                "name": "开源模型生态热度榜",
                "benchmark": "HuggingFace 下载量（开放许可）",
                "description": "仅收录开放许可模型，按真实下载量排序——热度即生态。",
                "updated_at": today,
                "items": os_items,
                "source": "live",
            }));
        }

        // ---- Coding popularity (HF code models) ----
        let mut code_items = Vec::new();
        for m in hf {
            let Some(id) = m["id"].as_str() else { continue };
            let tags: Vec<&str> = m["tags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            let ident = format!("{id} {}", tags.join(" ")).to_lowercase();
            if !["coder", "code", "codestral", "devstral"].iter().any(|k| ident.contains(k)) {
                continue;
            }
            let rank = code_items.len() + 1;
            let org = m.get("author").cloned().unwrap_or_else(|| json!("--"));
            let likes = m.get("likes").map(py_str_raw).unwrap_or_else(|| "0".into());
            let updated = py::head(&py::text(&m["lastModified"]), 10).to_owned();
            code_items.push(json!({
                "rank": rank,
                "model": m["id"],
                "org": org,
                "downloads": fmt_compact(&m["downloads"]),
                "likes": likes,
                "updated": updated,
                "badge": if rank == 1 { "代码模型热度第一" } else { "" },
            }));
            if rank >= 50 {
                break;
            }
        }
        if !code_items.is_empty() {
            out.insert("coding".into(), json!({
                "name": "代码模型生态热度榜",
                "benchmark": "HuggingFace 下载量（代码特化模型）",
                "description": "全部代码特化开源模型按真实下载量排序。SWE-bench 等跑分榜无公开 API，暂以生态热度口径替代。",
                "updated_at": today,
                "items": code_items,
                "source": "live",
            }));
        }
    }

    // ---- Cost efficiency & context window (OpenRouter pricing) ----
    if let Some(or_models) = &or_models {
        let mut priced: Vec<(&Value, f64, f64)> = Vec::new();
        for m in or_models {
            if !m["id"].is_string() {
                continue;
            }
            let p = m.get("pricing").filter(|v| v.is_object()).unwrap_or(&Value::Null);
            let (Some(out_p), Some(in_p)) = (parse_price_or_one(&p["completion"]), parse_price_or_one(&p["prompt"])) else {
                continue;
            };
            let (out_price, in_price) = (out_p * 1e6, in_p * 1e6);
            if out_price <= 0.0 && in_price <= 0.0 {
                continue;
            }
            priced.push((m, in_price, out_price));
        }
        priced.sort_by(|a, b| a.2.total_cmp(&b.2));
        let items: Vec<Value> = priced
            .into_iter()
            .take(100)
            .enumerate()
            .map(|(i, (m, ip, op))| {
                let id = m["id"].as_str().unwrap_or("");
                let org = id.split('/').next().unwrap_or("");
                let fmt_p = |p: f64| if p >= 0.01 { format!("${p:.2}") } else { format!("${p:.3}") };
                json!({
                    "rank": i + 1,
                    "model": id,
                    "org": org,
                    "input_cost": fmt_p(ip),
                    "output_cost": fmt_p(op),
                    "context": format!("{} tok", fmt_compact(&m["context_length"])),
                    "badge": if i == 0 { "全网最低价" } else { "" },
                })
            })
            .collect();
        out.insert("efficiency".into(), json!({
            "name": "性价比与上下文窗口榜",
            "benchmark": "OpenRouter 官方定价（USD / 1M Tokens）",
            "description": "447 个接入模型的官方真实定价，按每百万 Token 输出价格升序取前 100。吞吐速度无公开统一源，暂不展示。",
            "updated_at": today,
            "items": items,
            "source": "live",
        }));
    }

    // ---- AA official (2 retries) + LMArena direct + datalearner fallback ----
    let mut aa_raw: Option<Vec<Value>> = None;
    for attempt in 0..3u64 {
        match aa::fetch_aa_rows(net) {
            Ok(rows) => {
                aa_raw = Some(rows);
                break;
            }
            Err(e) => {
                if attempt == 2 {
                    eprintln!("[fetch] AA 官方榜失败: {e}");
                } else {
                    net.pause(Duration::from_secs(2 + attempt));
                }
            }
        }
    }
    let mut aa_rows = aa_raw.as_deref().and_then(|rows| match aa::fetch_aa_index(rows) {
        Ok(items) => Some(items),
        Err(e) => {
            eprintln!("[fetch] AA 官方榜失败: {e}");
            None
        }
    });
    let mut arena_rows = match arena::fetch_arena_direct(net) {
        Ok(items) => Some(items),
        Err(e) => {
            eprintln!("[fetch] LMArena 官方榜失败: {e}");
            None
        }
    };
    if aa_rows.is_none() || arena_rows.is_none() {
        let dl = match fetch_datalearner_boards(net) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[fetch] datalearner 抓取失败: {e}");
                Map::new()
            }
        };
        if aa_rows.is_none() {
            if let Some(arr) = dl.get("aa_index").and_then(Value::as_array) {
                aa_rows = Some(
                    arr.iter()
                        .take(10)
                        .map(|r| {
                            json!({
                                "rank": r.get("rank").cloned().unwrap_or(Value::Null),
                                "model": r.get("modelName").cloned().unwrap_or(Value::Null),
                                "org": first_truthy_or(&[&r["organization"]], json!("--")),
                                "score": r.get("score").cloned().unwrap_or(Value::Null),
                                "thinking": if py::truthy(&r["thinkingMode"]) { "深度思考" } else { "-" },
                                "badge": if as_py_num(&r["rank"]) == Some(1.0) { "综合能力第一" } else { "" },
                            })
                        })
                        .collect(),
                );
            }
        }
        if arena_rows.is_none() {
            if let Some(arr) = dl.get("arena").and_then(Value::as_array) {
                arena_rows = Some(
                    arr.iter()
                        .take(10)
                        .map(|r| {
                            json!({
                                "rank": r.get("rank").cloned().unwrap_or(Value::Null),
                                "model": r.get("modelName").cloned().unwrap_or(Value::Null),
                                "org": first_truthy_or(&[&r["organization"]], json!("--")),
                                "elo": r.get("score").cloned().unwrap_or(Value::Null),
                                "ci": first_truthy_or(&[&r["ci"]], json!("-")),
                                "votes": fmt_compact(&r["votes"]),
                                "license": first_truthy_or(&[&r["license"]], json!("-")),
                                "badge": if as_py_num(&r["rank"]) == Some(1.0) { "人类偏好第一" } else { "" },
                            })
                        })
                        .collect(),
                );
            }
        }
    }
    if let Some(items) = aa_rows.filter(|v| !v.is_empty()) {
        out.insert("aa_index".into(), aa::aa_index_board(items, &today));
    }
    if let Some(items) = arena_rows.filter(|v| !v.is_empty()) {
        out.insert("arena".into(), json!({
            "name": "LMArena 人类偏好榜",
            "benchmark": "LMArena 盲测 Elo（官方直取）",
            "description": "大社区盲测投票 Elo，官方页面内嵌全表直取前 100。",
            "updated_at": today,
            "items": items,
            "source": "live",
        }));
    }

    if let Some(rows) = aa_raw.as_deref().filter(|r| !r.is_empty()) {
        out.extend(aa::capability_boards(rows, &today));
    }
    out.extend(aa::fetch_aa_extra_boards(net, &today));
    let catalog = aa_raw
        .as_deref()
        .filter(|r| !r.is_empty())
        .map(|r| aa::build_model_catalog(r, &today))
        .unwrap_or_else(|| json!({}));
    (out, catalog)
}

fn fetch_media_rankings_cached(net: &Net, dir: &Path) -> (Map<String, Value>, Map<String, Value>) {
    let meta_path = dir.join(MEDIA_METADATA_CACHE);
    let old_meta = load_json_obj(&meta_path);
    let (rankings, new_meta, errors) = media::fetch_media_rankings(net, &old_meta);
    if new_meta != old_meta {
        if let Err(e) = py::write_json(&meta_path, &Value::Object(new_meta)) {
            eprintln!("[fetch] 媒体模型资料缓存写入失败: {e}");
        }
    }
    (rankings, errors)
}

// ------------------------------------------------------------------ Orchestration & cache merging

fn fetch_rankings(net: &Net, dir: &Path, source: Option<&str>) -> Result<(Map<String, Value>, Map<String, Value>, Map<String, Value>), String> {
    match source {
        Some("aa") => {
            let (rankings, catalog) = aa::fetch_aa_source(net)?;
            let mut catalogs = Map::new();
            catalogs.insert("aa".into(), catalog);
            Ok((rankings, catalogs, Map::new()))
        }
        Some("vals") => {
            let (rankings, vals_catalog, errors) = code::fetch_code_and_aggregator_rankings(net, Some("vals"));
            let mut catalogs = Map::new();
            if let Some(cat) = vals_catalog.filter(|c| py::truthy(&c["models"])) {
                catalogs.insert("vals".into(), cat);
            }
            Ok((rankings, catalogs, errors))
        }
        Some("arena") => {
            let updated_at = net.stamp();
            match arena::fetch_arena_dataset_rows(net)
                .and_then(|(rows, errs)| arena::build_arena_source(&rows, &updated_at).map(|(r, c)| (rows, r, c, errs)))
            {
                Ok((config_rows, mut rankings, mut catalog, mut errors)) => {
                    if !config_rows.iter().any(|(k, _)| k == "text") {
                        match arena::fetch_arena_direct(net) {
                            Ok(items) => {
                                arena::append_arena_text_fallback(&mut rankings, &mut catalog, &items, &updated_at);
                                errors.shift_remove("text");
                            }
                            Err(fallback_err) => {
                                errors.insert("text_fallback".into(), Value::String(fallback_err));
                            }
                        }
                    }
                    let mut catalogs = Map::new();
                    catalogs.insert("arena".into(), catalog);
                    Ok((rankings, catalogs, errors))
                }
                Err(e) => {
                    eprintln!("[fetch] Arena 数据集失败，尝试旧文本榜回退: {e}");
                    match arena::fetch_arena_direct(net) {
                        Ok(items) => {
                            let mut rankings = Map::new();
                            rankings.insert("arena".into(), json!({
                                "name": "LMArena 人类偏好榜",
                                "benchmark": "Arena 官方 Text Arena rating",
                                "description": "Hugging Face 数据集不可用时回退到 Arena 官方文本榜。",
                                "updated_at": updated_at,
                                "items": items,
                                "source": "live",
                            }));
                            let mut catalogs = Map::new();
                            catalogs.insert("arena".into(), arena::arena_direct_catalog(&items, &updated_at));
                            let mut errors = Map::new();
                            errors.insert("arena".into(), Value::String(e));
                            Ok((rankings, catalogs, errors))
                        }
                        Err(direct_err) => {
                            let mut errors = Map::new();
                            errors.insert("arena".into(), Value::String(format!("{e}; direct fallback: {direct_err}")));
                            Ok((Map::new(), Map::new(), errors))
                        }
                    }
                }
            }
        }
        Some("livebench") => {
            let (rankings, catalog) = livebench::fetch_livebench_source(net)?;
            let mut catalogs = Map::new();
            catalogs.insert("livebench".into(), catalog);
            Ok((rankings, catalogs, Map::new()))
        }
        Some(other) => Err(format!("未知模型数据源: {other}")),
        None => {
            let (mut rankings, aa_catalog) = fetch_existing_rankings(net);
            let mut catalogs = Map::new();
            if py::truthy(&aa_catalog["models"]) {
                catalogs.insert("aa".into(), aa_catalog.clone());
            }
            let mut errors = Map::new();
            let updated_at = net.stamp();

            // Arena dataset
            match arena::fetch_arena_dataset_rows(net)
                .and_then(|(rows, errs)| arena::build_arena_source(&rows, &updated_at).map(|(r, c)| (rows, r, c, errs)))
            {
                Ok((config_rows, mut arena_rankings, mut arena_catalog, mut arena_errors)) => {
                    if !config_rows.iter().any(|(k, _)| k == "text") {
                        let existing_items = rankings
                            .get("arena")
                            .and_then(|b| b["items"].as_array())
                            .filter(|a| !a.is_empty())
                            .cloned();
                        match existing_items.map(Ok).unwrap_or_else(|| arena::fetch_arena_direct(net)) {
                            Ok(items) => {
                                arena::append_arena_text_fallback(&mut arena_rankings, &mut arena_catalog, &items, &updated_at);
                                arena_errors.shift_remove("text");
                            }
                            Err(fallback_err) => {
                                arena_errors.insert("text_fallback".into(), Value::String(fallback_err));
                            }
                        }
                    }
                    rankings.extend(arena_rankings);
                    catalogs.insert("arena".into(), arena_catalog);
                    if !arena_errors.is_empty() {
                        let joined = arena_errors
                            .iter()
                            .map(|(k, v)| format!("{k}: {}", py::text(v)))
                            .collect::<Vec<_>>()
                            .join("; ");
                        errors.insert("arena".into(), Value::String(joined));
                    }
                }
                Err(e) => {
                    eprintln!("[fetch] Arena 分类榜失败，保留已有文本榜缓存: {e}");
                    let mut arena_err = e;
                    let existing_items = rankings
                        .get("arena")
                        .and_then(|b| b["items"].as_array())
                        .filter(|a| !a.is_empty())
                        .cloned();
                    match existing_items.map(Ok).unwrap_or_else(|| arena::fetch_arena_direct(net)) {
                        Ok(items) if !items.is_empty() => {
                            catalogs.insert("arena".into(), arena::arena_direct_catalog(&items, &updated_at));
                        }
                        Ok(_) => {}
                        Err(fallback_err) => {
                            arena_err.push_str("; text fallback: ");
                            arena_err.push_str(&fallback_err);
                        }
                    }
                    errors.insert("arena".into(), Value::String(arena_err));
                }
            }

            // LiveBench
            match livebench::fetch_livebench_source(net) {
                Ok((lb_rankings, lb_catalog)) => {
                    rankings.extend(lb_rankings);
                    catalogs.insert("livebench".into(), lb_catalog);
                }
                Err(e) => {
                    eprintln!("[fetch] LiveBench 失败（保留旧缓存）: {e}");
                    errors.insert("livebench".into(), Value::String(e));
                }
            }

            // Vertical code & aggregator leaderboards (LiveCodeBench / Vals AI / Scale SEAL)
            let (code_rankings, vals_catalog, code_errors) = code::fetch_code_and_aggregator_rankings(net, None);
            rankings.extend(code_rankings);
            if let Some(cat) = vals_catalog.filter(|c| py::truthy(&c["models"])) {
                catalogs.insert("vals".into(), cat);
            }
            for (k, v) in code_errors {
                errors.insert(format!("code:{k}"), v);
            }

            // Media leaderboards (video / image / audio / STT) — full refresh only
            let (media_rankings, media_errors) = fetch_media_rankings_cached(net, dir);
            rankings.extend(media_rankings);
            for (board_id, msg) in media_errors {
                errors.insert(format!("media:{board_id}"), msg);
            }

            if !py::truthy(&aa_catalog["models"]) {
                errors.insert("aa".into(), Value::String("AA 模型目录未抓到新数据".into()));
            }
            Ok((rankings, catalogs, errors))
        }
    }
}

fn merge_rankings_cache(net: &Net, dir: &Path, new_data: &Map<String, Value>) -> io::Result<Vec<String>> {
    let path = dir.join(RANK_CACHE);
    let mut merged = load_json_obj(&path)
        .get("rankings")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for (key, val) in new_data {
        if val.is_object() && py::truthy(&val["items"]) {
            merged.insert(key.clone(), val.clone());
        }
    }
    let mut keys: Vec<String> = merged.keys().cloned().collect();
    keys.sort();
    py::write_json(&path, &json!({"updated_at": net.stamp(), "rankings": merged}))?;
    Ok(keys)
}

fn merge_model_catalog_cache(net: &Net, dir: &Path, new_catalogs: &Map<String, Value>) -> io::Result<Vec<String>> {
    let path = dir.join(MODELS_CACHE);
    let cached = load_json_obj(&path);
    let mut sources = if let Some(s) = cached.get("sources").and_then(Value::as_object) {
        s.clone()
    } else if cached.get("models").is_some_and(py::truthy) {
        let mut s = Map::new();
        s.insert("aa".into(), Value::Object(cached));
        s
    } else {
        Map::new()
    };

    for (source, catalog) in new_catalogs {
        let Some(cat_obj) = catalog.as_object() else { continue };
        let mut cat = cat_obj.clone();
        if source == "arena" {
            if let Some(new_boards) = cat.get("boards").and_then(Value::as_object) {
                let mut boards = sources
                    .get("arena")
                    .and_then(|a| a.get("boards"))
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                for (k, v) in new_boards {
                    boards.insert(k.clone(), v.clone());
                }
                let board_options: Vec<Value> = boards
                    .iter()
                    .map(|(k, v)| json!({"id": k, "name": first_truthy_or(&[&v["board_label"]], json!(k))}))
                    .collect();
                cat.insert("boards".into(), Value::Object(boards));
                cat.insert("board_options".into(), Value::Array(board_options));
            }
        }
        let valid = cat.get("models").is_some_and(py::truthy)
            || cat
                .get("boards")
                .and_then(Value::as_object)
                .is_some_and(|bs| bs.values().any(|v| py::truthy(&v["models"])));
        if valid {
            sources.insert(source.clone(), Value::Object(cat));
        }
    }

    let mut keys: Vec<String> = sources.keys().cloned().collect();
    keys.sort();
    py::write_json(
        &path,
        &json!({"schema_version": 2, "updated_at": net.stamp(), "sources": sources}),
    )?;
    Ok(keys)
}

fn err_result(label: &str, err: String) -> Value {
    let mut errs = Map::new();
    errs.insert(label.into(), Value::String(err));
    json!({"source": label, "updated": [], "errors": errs})
}

/// `refresh_rankings`: `{"source", "updated", "errors"}`. `source` is `None` or one of aa, arena, livebench, vals.
pub fn refresh(net: &Net, dir: &Path, source: Option<&str>) -> Value {
    let label = source.unwrap_or("all");
    match fetch_rankings(net, dir, source) {
        Ok((data, catalogs, errors)) => {
            if !data.is_empty() {
                match merge_rankings_cache(net, dir, &data) {
                    Ok(keys) => eprintln!("[fetch] 排行榜缓存已更新: {keys:?}"),
                    Err(e) => {
                        eprintln!("[fetch] 排行榜刷新异常: {e}");
                        return err_result(label, e.to_string());
                    }
                }
            }
            if !catalogs.is_empty() {
                match merge_model_catalog_cache(net, dir, &catalogs) {
                    Ok(sources) => eprintln!("[fetch] 模型对比来源已更新: {sources:?}"),
                    Err(e) => {
                        eprintln!("[fetch] 排行榜刷新异常: {e}");
                        return err_result(label, e.to_string());
                    }
                }
            }
            let mut updated: Vec<String> = data.keys().cloned().collect();
            updated.sort();
            json!({"source": label, "updated": updated, "errors": errors})
        }
        Err(e) => {
            eprintln!("[fetch] 排行榜刷新异常: {e}");
            err_result(label, e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replay_net(dir: &Path, pages: Value) -> Net {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("index.json"), json!({"now": 1796284800, "pages": pages}).to_string()).unwrap();
        Net::new(Some(dir))
    }

    #[test]
    fn helpers_match_python_semantics() {
        assert_eq!(urlencode(&[("dataset", "lmarena-ai/leaderboard-dataset"), ("q", "a b")]), "dataset=lmarena-ai%2Fleaderboard-dataset&q=a+b");
        assert_eq!(slug_key("Creative Writing!"), "creative_writing");
        assert_eq!(slug_key("___"), "unknown");
        assert_eq!(py_title("text style control"), "Text Style Control");
        assert_eq!(py_title("ai21labs"), "Ai21Labs");
        assert_eq!(fmt_compact(&json!(1_500_000_000)), "1.50B");
        assert_eq!(fmt_compact(&json!(2_340_000)), "2.3M");
        assert_eq!(fmt_compact(&json!(1_200)), "1K");
        assert_eq!(fmt_compact(&json!(42)), "42");
        // Integer stays integer under round(x, 1); float rounds to float
        assert_eq!(serde_json::to_string(&py_round_val(&json!(65), 1)).unwrap(), "65");
        assert_eq!(serde_json::to_string(&py_round_val(&json!(65.0), 1)).unwrap(), "65.0");
        assert_eq!(serde_json::to_string(&py_round_val(&json!(true), 1)).unwrap(), "1");
    }

    #[test]
    fn failed_board_keeps_old_cache_and_migrates_legacy_models() {
        let base = std::env::temp_dir().join(format!("xy-rank-merge-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let replay = base.join("replay");
        let data_dir = base.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        let net = replay_net(&replay, json!({}));

        fs::write(
            data_dir.join(RANK_CACHE),
            json!({"rankings": {"image__editing": {"items": [{"rank": 1, "model": "old"}]}}}).to_string(),
        ).unwrap();
        let mut incoming = Map::new();
        incoming.insert("audio__asr".into(), json!({"items": [{"rank": 1, "model": "new"}]}));
        incoming.insert("image__editing".into(), json!({"items": []}));
        let keys = merge_rankings_cache(&net, &data_dir, &incoming).unwrap();
        assert_eq!(keys, vec!["audio__asr", "image__editing"]);
        let saved = load_json_obj(&data_dir.join(RANK_CACHE));
        assert_eq!(saved["rankings"]["image__editing"]["items"][0]["model"], "old");
        assert_eq!(saved["rankings"]["audio__asr"]["items"][0]["model"], "new");

        // Legacy v1 ai_models_cache.json (top-level models) migrates into sources.aa, and arena merges boards
        fs::write(
            data_dir.join(MODELS_CACHE),
            json!({"models": [{"name": "LegacyAA"}], "updated_at": "2026-01-01"}).to_string(),
        ).unwrap();
        let mut new_cats = Map::new();
        new_cats.insert("arena".into(), json!({
            "updated_at": "2026-12-03",
            "boards": {"vision": {"board": "vision", "board_label": "视觉", "models": [{"name": "V1"}]}},
            "board_options": [{"id": "vision", "name": "视觉"}],
        }));
        let sources = merge_model_catalog_cache(&net, &data_dir, &new_cats).unwrap();
        assert_eq!(sources, vec!["aa", "arena"]);
        let models_saved = load_json_obj(&data_dir.join(MODELS_CACHE));
        assert_eq!(models_saved["schema_version"], json!(2));
        assert_eq!(models_saved["sources"]["aa"]["models"][0]["name"], "LegacyAA");
        assert_eq!(models_saved["sources"]["arena"]["boards"]["vision"]["models"][0]["name"], "V1");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn malformed_metadata_cache_and_source_isolation() {
        let base = std::env::temp_dir().join(format!("xy-rank-meta-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let replay = base.join("replay");
        let data_dir = base.join("data");
        fs::create_dir_all(&data_dir).unwrap();
        fs::write(data_dir.join(MEDIA_METADATA_CACHE), "{not json").unwrap();
        let net = replay_net(&replay, json!({}));

        // Source-specific refresh ("aa") fails cleanly without touching media metadata cache or panicking
        let res = refresh(&net, &data_dir, Some("aa"));
        assert_eq!(res["source"], "aa");
        assert_eq!(res["updated"], json!([]));
        assert!(res["errors"]["aa"].is_string());
        assert_eq!(fs::read_to_string(data_dir.join(MEDIA_METADATA_CACHE)).unwrap(), "{not json");

        // Full refresh when all pages are missing records error keys without panicking
        let full = refresh(&net, &data_dir, None);
        assert_eq!(full["source"], "all");
        let errs = full["errors"].as_object().unwrap();
        assert!(errs.contains_key("arena"));
        assert!(errs.contains_key("livebench"));
        assert!(errs.contains_key("aa"));
        assert!(errs.contains_key("code:vals__index"));
        assert!(errs.contains_key("media:audio__asr"));

        let _ = fs::remove_dir_all(&base);
    }
}
