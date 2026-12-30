//! Public media leaderboards (video / image / audio / STT) (`ai_media_rankings.py`).
use super::{as_py_num, floor_char_boundary, is_py_num};
use crate::{fetch::{json_at, Net}, py};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

const PAGE_TIMEOUT: u32 = 120;
const MAX_ROWS: usize = 100;
const AA_STT_URL: &str = "https://artificialanalysis.ai/speech-to-text/non-streaming";
const REPO_API: &str = "https://huggingface.co/api/models/";

struct MediaBoard {
    id: &'static str,
    name: &'static str,
    url: &'static str,
    mode: &'static str,
}

const MEDIA_PAGE_BOARDS: &[MediaBoard] = &[
    MediaBoard { id: "video__text_to_video__audio", name: "文生视频 · 有音频", url: "https://artificialanalysis.ai/video/leaderboard/text-to-video", mode: "withAudio" },
    MediaBoard { id: "video__text_to_video__no_audio", name: "文生视频 · 无音频", url: "https://artificialanalysis.ai/video/leaderboard/text-to-video", mode: "noAudio" },
    MediaBoard { id: "video__image_to_video__audio", name: "图生视频 · 有音频", url: "https://artificialanalysis.ai/video/leaderboard/image-to-video", mode: "withAudio" },
    MediaBoard { id: "video__image_to_video__no_audio", name: "图生视频 · 无音频", url: "https://artificialanalysis.ai/video/leaderboard/image-to-video", mode: "noAudio" },
    MediaBoard { id: "image__text_to_image", name: "文生图", url: "https://artificialanalysis.ai/image/leaderboard/text-to-image", mode: "global" },
    MediaBoard { id: "image__editing", name: "图片编辑", url: "https://artificialanalysis.ai/image/leaderboard/editing", mode: "global" },
    MediaBoard { id: "audio__tts", name: "语音合成", url: "https://artificialanalysis.ai/text-to-speech/leaderboard/provider-voice", mode: "global" },
    MediaBoard { id: "audio__music_instrumental", name: "纯音乐生成", url: "https://artificialanalysis.ai/music/leaderboard/instrumental", mode: "global" },
    MediaBoard { id: "audio__music_vocals", name: "人声音乐生成", url: "https://artificialanalysis.ai/music/leaderboard/vocals", mode: "global" },
];

const GENERIC_REF_NAMES: &[&str] = &[
    "initialData", "data", "rows", "leaderboardData", "modelsData", "tableData",
    "arenaData", "eloData", "leaderboard",
];

fn board_meta(board_id: &str) -> (&'static str, &'static str) {
    if board_id == "audio__asr" {
        return ("语音识别", AA_STT_URL);
    }
    MEDIA_PAGE_BOARDS
        .iter()
        .find(|b| b.id == board_id)
        .map(|b| (b.name, b.url))
        .unwrap_or(("", ""))
}

fn num(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(_) => None,
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.replace([',', '$'], "").trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn py_str(v: &Value) -> String {
    match v {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn media_text(value: &Value, fallback: &str) -> String {
    if value.is_null() || value.as_str().is_some_and(|s| s.is_empty() || s == "$undefined") {
        return fallback.to_owned();
    }
    py_str(value)
}

fn pick<'a>(val: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    let obj = val.as_object()?;
    for &k in keys {
        if let Some(v) = obj.get(k) {
            if !v.is_null() && v.as_str() != Some("") {
                return Some(v);
            }
        }
    }
    None
}

fn rank_rows(items: Vec<Value>, higher: bool, limit: usize) -> Vec<Value> {
    let mut valid: Vec<Value> = items.into_iter().filter(|it| is_py_num(&it["score"])).collect();
    valid.sort_by(|a, b| {
        let sa = as_py_num(&a["score"]).unwrap_or(0.0);
        let sb = as_py_num(&b["score"]).unwrap_or(0.0);
        if higher { sb.total_cmp(&sa) } else { sa.total_cmp(&sb) }
    });
    valid
        .into_iter()
        .take(limit)
        .enumerate()
        .map(|(i, mut it)| {
            if let Some(obj) = it.as_object_mut() {
                obj.insert("rank".into(), json!(i + 1));
            }
            it
        })
        .collect()
}

// ------------------------------------------------------------------ ASR (AA Speech-to-Text)

fn stt_host_model_ok(obj: &Value) -> bool {
    obj.as_object().is_some_and(|m| {
        m.contains_key("aaWerIndex")
            && m.contains_key("name")
            && m.get("host").is_some_and(Value::is_object)
            && m.get("model").is_some_and(Value::is_object)
    })
}

pub fn extract_stt_host_models(stream: &str) -> Vec<Value> {
    fn collect(val: &Value, seen: &mut HashSet<String>, out: &mut Vec<Value>) {
        match val {
            Value::Object(map) => {
                if stt_host_model_ok(val) {
                    let key = if py::truthy(&val["id"]) {
                        format!("id:{}", serde_json::to_string(&val["id"]).unwrap_or_default())
                    } else {
                        format!(
                            "nh:{}\0{}",
                            serde_json::to_string(&val["name"]).unwrap_or_default(),
                            serde_json::to_string(&val["host"]["name"]).unwrap_or_default(),
                        )
                    };
                    if seen.insert(key) {
                        out.push(val.clone());
                    }
                }
                for x in map.values() {
                    if x.is_object() || x.is_array() {
                        collect(x, seen, out);
                    }
                }
            }
            Value::Array(arr) => {
                for x in arr {
                    if x.is_object() || x.is_array() {
                        collect(x, seen, out);
                    }
                }
            }
            _ => {}
        }
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0usize;
    let bytes = stream.len();
    while i < bytes {
        let Some(rel) = stream[i..].find('{') else { break };
        let j = i + rel;
        match json_at(stream, j) {
            Some((val, end)) => {
                collect(&val, &mut seen, &mut out);
                i = end.max(j + 1);
            }
            None => i = j + 1,
        }
    }
    out
}

pub fn normalize_stt_rows(rows: &[Value], limit: usize) -> Vec<Value> {
    let mut items = Vec::new();
    for entry in rows {
        if !stt_host_model_ok(entry) {
            continue;
        }
        let Some(wer) = num(&entry["aaWerIndex"]) else { continue };
        if !py::truthy(&entry["name"]) {
            continue;
        }
        let host = &entry["host"];
        let model = &entry["model"];
        let creator = model.get("creator").filter(|v| v.is_object()).unwrap_or(&Value::Null);
        let perf = entry.get("performance").filter(|v| v.is_object()).unwrap_or(&Value::Null);
        let open_status = match model.get("openWeights") {
            Some(Value::Bool(true)) => "开放权重",
            Some(Value::Bool(false)) => "闭源",
            _ => "未知",
        };
        let price_val = num(&entry["pricePer1kMinutes"]);
        let speed = num(&perf["medianSpeedFactor"]);
        let org_src = if py::truthy(&host["name"]) { &host["name"] } else { &creator["name"] };
        let released = if py::truthy(&model["releaseDate"]) { model["releaseDate"].clone() } else { Value::Null };
        items.push(json!({
            "source_id": entry.get("id").cloned().unwrap_or(Value::Null),
            "model": py_str(&entry["name"]),
            "org": media_text(org_src, "未知"),
            "score": py::round(wer * 100.0, 2),
            "unit": "WER",
            "direction": "lower",
            "ci": null,
            "samples": null,
            "released": released,
            "price": price_val.map(|p| json!(format!("${p:.2} /1K 分钟"))).unwrap_or(Value::Null),
            "open_status": open_status,
            "parameters_b": null,
            "license": "未知",
            "source_url": AA_STT_URL,
            "details": {
                "speed_factor": speed.map(|s| json!(py::round(s, 1))).unwrap_or(Value::Null),
                "creator": media_text(&creator["name"], ""),
                "wer_datasets": {
                    "aa_stt": num(&entry["aaSttDatasetWer"]),
                    "voxpopuli_cleaned": num(&entry["voxpopuliCleanedWer"]),
                    "earnings22_cleaned": num(&entry["earnings22CleanedWer"]),
                },
            },
        }));
    }
    rank_rows(items, false, limit)
}

fn fetch_stt_board(net: &Net, limit: usize) -> Result<Value, String> {
    let stream = net.rsc_stream(AA_STT_URL, PAGE_TIMEOUT).map_err(|e| e.message)?;
    let rows = extract_stt_host_models(&stream);
    if rows.is_empty() {
        return Err("未取到语音转写榜单数据（页面结构可能变更）".into());
    }
    let items = normalize_stt_rows(&rows, limit);
    if items.is_empty() {
        return Err("语音转写榜单为空或缺少 aaWerIndex/name 字段".into());
    }
    let (name, source_url) = board_meta("audio__asr");
    Ok(json!({
        "name": name,
        "benchmark": "Artificial Analysis Speech to Text · AA-WER v2.2（非流式）",
        "description": "Artificial Analysis 语音转写榜：AA-WER（识别错误率）越低越好；按模型与托管方粒度收录，含中位速度倍数与每千分钟价格。",
        "unit": "WER",
        "direction": "lower",
        "items": items,
        "num_rows_total": rows.len(),
        "source_url": source_url,
        "source": "live",
        "updated_at": net.stamp(),
    }))
}

// ------------------------------------------------------------------ AA RSC page parsing

fn find_frame_start(stream: &str, fid: &str) -> Option<usize> {
    let head = format!("{fid}:");
    if stream.starts_with(&head) {
        return Some(head.len());
    }
    let needle = format!("\n{fid}:");
    stream.find(&needle).map(|i| i + needle.len())
}

fn frame_value(stream: &str, ref_id: &str) -> Option<Value> {
    let tail = ref_id.chars().next().map(|c| &ref_id[c.len_utf8()..]).unwrap_or("");
    let tail_lower = tail.to_lowercase();
    for fid in [ref_id, tail, tail_lower.as_str()] {
        if fid.is_empty() {
            continue;
        }
        let Some(start) = find_frame_start(stream, fid) else { continue };
        let limit = floor_char_boundary(stream, start.saturating_add(4_000_000));
        let slice = stream[start..limit].trim_start();
        if let Some((val, _)) = json_at(slice, 0) {
            if val.as_array().is_some_and(|a| !a.is_empty()) {
                return Some(val);
            }
        }
    }
    None
}

fn rows_from_value(val: &Value, stream: Option<&str>, depth: usize) -> Vec<Value> {
    if depth > 3 {
        return Vec::new();
    }
    if let (Some(s), Some(st)) = (val.as_str(), stream) {
        if let Some(ref_id) = s.strip_prefix('$') {
            if let Some(fv) = frame_value(st, ref_id) {
                return rows_from_value(&fv, Some(st), depth + 1);
            }
            return Vec::new();
        }
    }
    let Some(arr) = val.as_array().filter(|a| !a.is_empty()) else { return Vec::new() };
    if arr[0].is_object() {
        return arr.clone();
    }
    let pairs: Vec<&[Value]> = arr.iter().filter_map(|p| p.as_array().map(Vec::as_slice)).filter(|p| p.len() == 2).collect();
    if !pairs.is_empty() {
        for pair in pairs {
            let (tag, payload) = (&pair[0], &pair[1]);
            if tag.is_null() || matches!(py_str(tag).to_lowercase().as_str(), "all" | "overall") {
                let rows = rows_from_value(payload, stream, depth + 1);
                if !rows.is_empty() {
                    return rows;
                }
            }
        }
        return Vec::new();
    }
    for p in arr {
        if p.is_array() {
            let found = rows_from_value(p, stream, depth + 1);
            if !found.is_empty() {
                return found;
            }
        }
    }
    Vec::new()
}

fn formatted_arrays(stream: &str) -> Vec<Vec<Value>> {
    let mut out = Vec::new();
    for (start, _) in stream.match_indices("[{\"") {
        if let Some((Value::Array(arr), _)) = json_at(stream, start) {
            if let Some(first) = arr.first().and_then(Value::as_object) {
                if first.contains_key("formatted") && first.contains_key("values") {
                    out.push(arr);
                }
            }
        }
    }
    out
}

pub fn select_rows(stream: &str, mode: &str) -> Vec<Value> {
    static REF_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""([A-Za-z][A-Za-z0-9_]{1,40})"\s*:\s*"\$([A-Za-z0-9]{1,6})""#).unwrap());
    let audio_names: &[&str] = match mode {
        "withAudio" => &["withAudioData", "withAudio"],
        "noAudio" => &["withoutAudioData", "noAudioData", "noAudio"],
        _ => &[],
    };
    let is_audio = !audio_names.is_empty();
    let names = if is_audio { audio_names } else { GENERIC_REF_NAMES };

    for cap in REF_RE.captures_iter(stream) {
        if !names.contains(&&cap[1]) {
            continue;
        }
        if let Some(fv) = frame_value(stream, &cap[2]) {
            let rows = rows_from_value(&fv, Some(stream), 0);
            if !rows.is_empty() {
                return rows;
            }
        }
    }
    if is_audio {
        // Audio-mode video boards must come from their ref key; never guess from another mode.
        return Vec::new();
    }
    formatted_arrays(stream).into_iter().next().unwrap_or_default()
}

pub fn normalize_aa_rows(board_id: &str, rows: &[Value], limit: usize) -> Vec<Value> {
    let (_, source_url) = board_meta(board_id);
    let mut items = Vec::new();
    let mut seen = HashSet::<String>::new();
    for entry in rows {
        if !entry.is_object() {
            continue;
        }
        let fmt = entry.get("formatted").filter(|v| v.is_object()).unwrap_or(&Value::Null);
        let val = entry.get("values").filter(|v| py::truthy(v) && v.is_object()).unwrap_or(entry);
        let elo = match pick(val, &["elo"]) {
            Some(v) => num(v),
            None => num(&fmt["elo"]),
        };
        let Some(elo) = elo else { continue };

        let key = match pick(val, &["id"]).filter(|v| py::truthy(v)) {
            Some(id) => format!("id:{}", serde_json::to_string(id).unwrap_or_default()),
            None => {
                let n = pick(val, &["name"]).map(py_str).unwrap_or_else(|| "None".into());
                let d = pick(val, &["releaseDate"]).map(py_str).unwrap_or_else(|| "None".into());
                format!("fb:{n}{d}")
            }
        };
        if !seen.insert(key) {
            continue;
        }

        let creator = val.get("creator").filter(|v| v.is_object()).unwrap_or(&Value::Null);
        let open_url = pick(val, &["openWeightsUrl", "open_weight_url"]);
        let open_status = if open_url.is_some_and(py::truthy) || val["openWeights"] == Value::Bool(true) {
            "开放权重"
        } else if val["openWeights"] == Value::Bool(false)
            || pick(val, &["openWeightsLabel"]).map(py::text).unwrap_or_default().to_lowercase() == "proprietary"
        {
            "闭源"
        } else {
            "未知"
        };

        let ci = match pick(val, &["ci"]).filter(|v| py::truthy(v)) {
            Some(v) => v.clone(),
            None => match (num(&val["ciLower"]), num(&val["ciUpper"])) {
                (Some(lo), Some(hi)) => json!(format!("{}/{}", lo.round_ties_even() as i64, hi.round_ties_even() as i64)),
                _ => Value::Null,
            },
        };

        let price = pick(val, &["price", "pricePerMinute", "pricePer1mCharacters", "pricePer1kImages"]);
        let price_unit = if !val["pricePerMinute"].is_null() {
            "/min"
        } else if !val["pricePer1mCharacters"].is_null() {
            "/1M 字符"
        } else if !val["pricePer1kImages"].is_null() {
            "/1K 图"
        } else {
            ""
        };
        let price_out = match price {
            Some(p) => json!(format!("${} {price_unit}", py_str(p)).trim()),
            None => pick(fmt, &["price"]).cloned().unwrap_or(Value::Null),
        };

        let opt_int = |v: Option<&Value>| -> Value {
            let n = v.and_then(num).map(|f| f as i64).unwrap_or(0);
            if n != 0 { json!(n) } else { Value::Null }
        };

        let name_src = pick(val, &["name"]).filter(|v| py::truthy(v)).unwrap_or(&fmt["name"]);
        let org_src = pick(creator, &["name"])
            .filter(|v| py::truthy(v))
            .or_else(|| pick(val, &["creator"]).filter(|v| py::truthy(v)))
            .unwrap_or(&fmt["creator"]);
        let rel_src = pick(val, &["releaseDate", "released"])
            .filter(|v| py::truthy(v))
            .or_else(|| pick(fmt, &["released", "release_date"]))
            .unwrap_or(&Value::Null);

        items.push(json!({
            "source_id": pick(val, &["id"]).cloned().unwrap_or(Value::Null),
            "model": media_text(name_src, "未知"),
            "org": media_text(org_src, "未知"),
            "score": py::round(elo, 1),
            "unit": "Elo",
            "direction": "higher",
            "ci": ci,
            "samples": opt_int(pick(val, &["appearances", "samples"])),
            "released": media_text(rel_src, "未知"),
            "price": price_out,
            "open_status": open_status,
            "parameters_b": null,
            "license": "未知",
            "source_url": source_url,
            "details": {
                "repository_url": open_url.cloned().unwrap_or(Value::Null),
                "win_rate": pick(val, &["winRate"]).and_then(num),
                "voices": opt_int(pick(val, &["voiceCount", "voices"])),
                "note": media_text(pick(val, &["note"]).unwrap_or(&Value::Null), ""),
            },
        }));
    }
    rank_rows(items, true, limit)
}

// ------------------------------------------------------------------ Model metadata enrichment

fn repo_id_from_url(url: Option<&str>) -> Option<String> {
    let url = url?;
    let (_, after) = url.split_once("huggingface.co/")?;
    let repo = after.split('#').next()?.split('?').next()?.trim_matches('/');
    (!repo.is_empty()).then(|| repo.to_owned())
}

pub fn enrich_model_metadata(
    items: &mut [Value],
    metadata_cache: &Map<String, Value>,
    mut fetch_metadata: impl FnMut(&str) -> Result<Value, String>,
) -> Map<String, Value> {
    let mut cache = metadata_cache.clone();
    for item in items.iter_mut() {
        let Some(obj) = item.as_object_mut() else { continue };
        let repo_url = obj
            .get("details")
            .and_then(|d| d.get("repository_url"))
            .and_then(Value::as_str);
        let Some(repo) = repo_id_from_url(repo_url) else { continue };
        let info = if let Some(cached) = cache.get(&repo).filter(|v| !v.is_null()) {
            cached.clone()
        } else {
            let fetched = fetch_metadata(&repo).unwrap_or(Value::Null);
            cache.insert(repo, fetched.clone());
            fetched
        };
        if !info.is_object() {
            continue;
        }
        let mut params: Option<f64> = None;
        if let Some(sizes) = info["safetensors"]["parameters"].as_object() {
            let nums: Vec<f64> = sizes.values().filter_map(|v| match v {
                Value::Number(n) => n.as_f64(),
                _ => None,
            }).collect();
            if !nums.is_empty() {
                params = Some(nums.into_iter().sum());
            }
        }
        if params.is_none() {
            params = num(&info["config"]["num_parameters"]);
        }
        if let Some(p) = params.filter(|&p| p != 0.0) {
            obj.insert("parameters_b".into(), json!(py::round(p / 1_000_000_000.0, 3)));
        }
        if py::truthy(&info["license"]) {
            obj.insert("license".into(), json!(py_str(&info["license"])));
        }
        let promote = obj.get("open_status").and_then(Value::as_str) == Some("未知")
            && obj.get("license").and_then(Value::as_str).is_some_and(|l| {
                l != "未知" && !matches!(l.trim().to_lowercase().as_str(), "proprietary" | "other")
            });
        if promote {
            obj.insert("open_status".into(), json!("开放权重"));
        }
    }
    cache
}

fn fetch_repo_metadata(net: &Net, repo: &str) -> Result<Value, String> {
    let text = net.text(&format!("{REPO_API}{repo}"), 30).map_err(|e| e.message)?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

// ------------------------------------------------------------------ Entry point

pub fn fetch_media_rankings(net: &Net, metadata_cache: &Map<String, Value>) -> (Map<String, Value>, Map<String, Value>, Map<String, Value>) {
    let mut boards = Map::new();
    let mut errors = Map::new();
    let mut pages = HashMap::<&'static str, String>::new();

    for spec in MEDIA_PAGE_BOARDS {
        let res = (|| -> Result<Value, String> {
            if !pages.contains_key(spec.url) {
                let stream = net.rsc_stream(spec.url, PAGE_TIMEOUT).map_err(|e| e.message)?;
                pages.insert(spec.url, stream);
            }
            let rows = select_rows(&pages[spec.url], spec.mode);
            if rows.is_empty() {
                return Err("未取到全局榜数组（页面结构可能变更）".into());
            }
            let items = normalize_aa_rows(spec.id, &rows, MAX_ROWS);
            if items.is_empty() {
                return Err("全局榜数组为空或缺少 Elo 字段".into());
            }
            Ok(json!({
                "name": spec.name,
                "benchmark": "Artificial Analysis 公开榜（Elo）",
                "description": "Artificial Analysis 公开榜单数据，保留原始 Elo 与置信区间，越高越好。",
                "unit": "Elo",
                "direction": "higher",
                "items": items,
                "source_url": spec.url,
                "source": "live",
                "updated_at": net.stamp(),
            }))
        })();
        match res {
            Ok(board) => { boards.insert(spec.id.into(), board); }
            Err(e) => { errors.insert(spec.id.into(), Value::String(e)); }
        }
    }

    match fetch_stt_board(net, MAX_ROWS) {
        Ok(board) => { boards.insert("audio__asr".into(), board); }
        Err(e) => { errors.insert("audio__asr".into(), Value::String(e)); }
    }

    // Enrich items across all fetched boards in place, preserving cache deduplication.
    let mut cache = metadata_cache.clone();
    for board in boards.values_mut() {
        if let Some(items) = board["items"].as_array_mut() {
            cache = enrich_model_metadata(items, &cache, |repo| fetch_repo_metadata(net, repo));
        }
    }

    (boards, cache, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn rsc_html(stream: &str) -> String {
        format!("<script>self.__next_f.push([1,{}])</script>", serde_json::to_string(stream).unwrap())
    }

    #[test]
    fn stt_sorts_lower_wer_first_and_dedupes_refs() {
        let rows = vec![
            json!({
                "id": "h2", "name": "open-asr", "aaWerIndex": 0.0873,
                "pricePer1kMinutes": 0.366667,
                "host": {"name": "HostB"},
                "model": {"name": "open-asr", "openWeights": true, "releaseDate": "2026-04-22", "creator": {"name": "VendorB"}},
                "performance": {"medianSpeedFactor": 131.5836},
                "aaSttDatasetWer": 0.09, "voxpopuliCleanedWer": 0.08, "earnings22CleanedWer": 0.10
            }),
            json!({
                "id": "h1", "name": "closed-asr", "aaWerIndex": 0.0434,
                "pricePer1kMinutes": 2.5,
                "host": {"name": "HostA"},
                "model": {"name": "closed-asr", "openWeights": false, "releaseDate": null, "creator": {"name": "VendorA"}},
                "performance": {"medianSpeedFactor": 19.812},
                "aaSttDatasetWer": 0.04, "voxpopuliCleanedWer": 0.05, "earnings22CleanedWer": 0.06
            }),
        ];
        let items = normalize_stt_rows(&rows, MAX_ROWS);
        assert_eq!(items[0]["model"], "closed-asr");
        assert_eq!(items[0]["score"], json!(4.34));
        assert_eq!(items[0]["direction"], "lower");
        assert_eq!(items[0]["open_status"], "闭源");
        assert_eq!(items[0]["price"], "$2.50 /1K 分钟");
        assert_eq!(items[0]["org"], "HostA");
        assert_eq!(items[0]["parameters_b"], Value::Null);
        assert_eq!(items[0]["license"], "未知");
        assert_eq!(items[1]["open_status"], "开放权重");
        assert_eq!(items[1]["released"], "2026-04-22");
        assert_eq!(items[1]["details"]["speed_factor"], json!(131.6));
        assert_eq!(items[1]["details"]["creator"], "VendorB");
        assert_eq!(items[1]["details"]["wer_datasets"]["aa_stt"], json!(0.09));

        // Cap at 100
        let many: Vec<Value> = (0..125)
            .map(|i| json!({"name": format!("m{i}"), "aaWerIndex": (i + 1) as f64 / 100.0, "host": {"name": "Host"}, "model": {}}))
            .collect();
        let capped = normalize_stt_rows(&many, MAX_ROWS);
        assert_eq!(capped.len(), 100);
        assert_eq!(capped[0]["rank"], json!(1));
        assert_eq!(capped[99]["rank"], json!(100));

        // Dedupe Flight refs
        let model_a = json!({"id": "a", "name": "A", "aaWerIndex": 0.012, "host": {"name": "H"}, "model": {}});
        let model_b = json!({"id": "b", "name": "B", "aaWerIndex": 0.034, "host": {"name": "H2"}, "model": {}});
        let stream = format!(
            "7e:[\"$\",\"div\",null,{{\"defaultSelected\":[{model_a}]}}]\n7f:[\"$\",\"div\",null,{{\"hostModels\":[\"$7e:props:children:props:defaultSelected:0\",{model_a},{model_b}]}}]\n"
        );
        let extracted = extract_stt_host_models(&stream);
        let mut ids: Vec<&str> = extracted.iter().filter_map(|r| r["id"].as_str()).collect();
        ids.sort();
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn aa_rows_and_metadata_enrichment() {
        let rows = vec![json!({
            "formatted": {"name": "MiniMax H3", "creator": "MiniMax", "release_date": "2026-07", "price": "$7.80 /min"},
            "values": {"id": "minimax-h3", "elo": 1220, "ci": "-8/+8", "appearances": 8602, "open_weight_url": "https://huggingface.co/minimax/h3"}
        })];
        let item = &normalize_aa_rows("video__text_to_video__audio", &rows, MAX_ROWS)[0];
        assert_eq!(item["source_id"], "minimax-h3");
        assert_eq!(item["score"], json!(1220.0));
        assert_eq!(item["ci"], "-8/+8");
        assert_eq!(item["samples"], json!(8602));
        assert_eq!(item["released"], "2026-07");
        assert_eq!(item["price"], "$7.80 /min");
        assert_eq!(item["open_status"], "开放权重");
        assert_eq!(item["details"]["repository_url"], "https://huggingface.co/minimax/h3");

        let mut items = vec![
            json!({"model": "a", "details": {"repository_url": "https://huggingface.co/acme/a"}, "parameters_b": null, "license": "未知", "open_status": "未知"}),
            json!({"model": "b", "details": {"repository_url": "https://huggingface.co/acme/a"}, "parameters_b": null, "license": "未知", "open_status": "未知"}),
            json!({"model": "c", "details": {"repository_url": "https://huggingface.co/acme/missing"}, "parameters_b": null, "license": "未知", "open_status": "未知"}),
        ];
        let mut calls = Vec::new();
        let cache = enrich_model_metadata(&mut items, &Map::new(), |repo| {
            calls.push(repo.to_owned());
            if repo.ends_with("missing") {
                return Err("timeout".into());
            }
            Ok(json!({"safetensors": {"parameters": {"F16": 1_200_000_000, "BF16": 300_000_000}}, "license": "apache-2.0"}))
        });
        assert_eq!(calls, vec!["acme/a", "acme/missing"]);
        assert_eq!(items[0]["parameters_b"], json!(1.5));
        assert_eq!(items[1]["parameters_b"], json!(1.5));
        assert_eq!(items[0]["open_status"], "开放权重");
        assert_eq!(items[2]["parameters_b"], Value::Null);
        assert!(cache.contains_key("acme/a"));
    }

    #[test]
    fn media_replay_selects_refs_and_isolates_errors() {
        let dir = std::env::temp_dir().join(format!("xy-media-replay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let with_audio = json!([
            [null, [
                {"formatted": {"name": "A"}, "values": {"id": "a", "elo": 1200}},
                {"formatted": {"name": "A dup"}, "values": {"id": "a", "elo": 1100}},
                {"formatted": {"name": "B"}, "values": {"id": "b", "elo": 1190}}
            ]],
            ["animals", [{"formatted": {"name": "Animal"}, "values": {"id": "animal", "elo": 1500}}]]
        ]);
        let no_audio = json!([[null, [{"formatted": {"name": "Silent"}, "values": {"id": "silent", "elo": 1000}}]]]);
        let t2v_stream = format!("1:{{\"withAudioData\":\"$Q3a\",\"withoutAudioData\":\"$Q3b\"}}\n3a:{with_audio}\n3b:{no_audio}\n");
        let stt_stream = json!({"models": [
            {"id": "s2", "name": "M2", "aaWerIndex": 0.02, "host": {"name": "H"}, "model": {}},
            {"id": "s1", "name": "M1", "aaWerIndex": 0.01, "host": {"name": "H"}, "model": {}}
        ]}).to_string();

        fs::write(dir.join("t2v.html"), rsc_html(&t2v_stream)).unwrap();
        fs::write(dir.join("stt.html"), rsc_html(&stt_stream)).unwrap();
        let mut pages = Map::new();
        pages.insert("https://artificialanalysis.ai/video/leaderboard/text-to-video".into(), json!({"file": "t2v.html"}));
        pages.insert(AA_STT_URL.into(), json!({"file": "stt.html"}));
        let index = json!({"now": 1796284800, "pages": pages});
        fs::write(dir.join("index.json"), index.to_string()).unwrap();

        let net = Net::new(Some(&dir));
        let (boards, _meta, errors) = fetch_media_rankings(&net, &Map::new());
        assert_eq!(boards["video__text_to_video__audio"]["items"][0]["source_id"], "a");
        assert_eq!(boards["video__text_to_video__audio"]["items"][1]["source_id"], "b");
        assert_eq!(boards["video__text_to_video__no_audio"]["items"][0]["source_id"], "silent");
        assert!(errors.contains_key("video__image_to_video__audio"));
        assert_eq!(boards["audio__asr"]["items"][0]["model"], "M1");
        assert_eq!(boards["audio__asr"]["num_rows_total"], json!(2));

        // Empty / malformed inputs
        assert!(select_rows("", "withAudio").is_empty());
        assert!(select_rows("", "global").is_empty());
        assert!(normalize_aa_rows("image__editing", &[json!({}), json!("bad")], MAX_ROWS).is_empty());
        assert!(normalize_stt_rows(&[json!({})], MAX_ROWS).is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
