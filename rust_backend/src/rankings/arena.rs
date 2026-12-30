//! LMArena / Arena Hugging Face dataset leaderboards and direct web fallback (`ai_fetcher.py`).
use super::{as_py_num, first_truthy_or, fmt_compact, is_py_num, py_title, slug_key, urlencode};
use crate::{fetch::{parallel, rsc_arrays, Net}, parquet, py};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::{json, Map, Value};
use std::{
    collections::HashSet,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

pub const LMARENA_TEXT_URL: &str = "https://lmarena.ai/leaderboard/text";
pub const ARENA_DATASET: &str = "lmarena-ai/leaderboard-dataset";
pub const ARENA_DATASET_API: &str = "https://datasets-server.huggingface.co";

const DATASET_API_MIN_INTERVAL: f64 = 0.8;
const DATASET_API_MAX_RETRY_AFTER: f64 = 120.0;

static DATASET_API_LOCK: LazyLock<Mutex<Option<Instant>>> = LazyLock::new(|| Mutex::new(None));

const ARENA_CONFIG_LABELS: &[(&str, &str)] = &[
    ("text", "文本"),
    ("text_style_control", "文本（风格控制）"),
    ("text_factuality", "文本事实性"),
    ("vision", "视觉"),
    ("vision_style_control", "视觉（风格控制）"),
    ("search", "搜索"),
    ("search_style_control", "搜索（风格控制）"),
    ("search_factuality", "搜索事实性"),
    ("document", "文档"),
    ("document_style_control", "文档（风格控制）"),
    ("webdev", "代码与 WebDev"),
    ("text_to_image", "文生图"),
    ("image_edit", "图像编辑"),
    ("text_to_video", "文生视频"),
    ("image_to_video", "图生视频"),
    ("video_edit", "视频编辑"),
    ("agent", "Agent"),
    ("agent_bash_recovery_steps", "Agent · Bash 恢复"),
    ("agent_bash_reliability", "Agent · Bash 可靠性"),
    ("agent_capability", "Agent · 综合能力"),
    ("agent_praise_complaint", "Agent · 用户反馈"),
    ("agent_steerability", "Agent · 可控性"),
    ("agent_task_outcome", "Agent · 任务达成"),
    ("agent_task_outcome_explicit", "Agent · 任务完成"),
    ("agent_tool_efficiency", "Agent · 工具效率"),
    ("agent_tool_hallucination", "Agent · 工具幻觉"),
];

const ARENA_CATEGORY_LABELS: &[(&str, &str)] = &[
    ("overall", "综合"),
    ("expert", "专家题"),
    ("hard_prompts", "高难提示"),
    ("coding", "编程"),
    ("math", "数学"),
    ("creative_writing", "创意写作"),
    ("instruction_following", "指令遵循"),
    ("longer_query", "长问题"),
];

fn config_label(config: &str) -> String {
    ARENA_CONFIG_LABELS
        .iter()
        .find(|(k, _)| *k == config)
        .map(|(_, v)| (*v).to_owned())
        .unwrap_or_else(|| py_title(&config.replace('_', " ")))
}

fn category_label(category: &str) -> String {
    ARENA_CATEGORY_LABELS
        .iter()
        .find(|(k, _)| *k == category)
        .map(|(_, v)| (*v).to_owned())
        .unwrap_or_else(|| py_title(&category.replace('_', " ")))
}

fn metric_label(config: &str) -> &'static str {
    if config == "agent" || config.starts_with("agent_") { "IPS" } else { "Arena 分数" }
}

/// Parses `Retry-After` as seconds or an HTTP date relative to `net.now()`.
fn retry_after_seconds(net: &Net, header: Option<&str>) -> Option<f64> {
    let value = header?.trim();
    if value.is_empty() {
        return None;
    }
    if let Ok(sec) = value.parse::<f64>() {
        if sec.is_finite() {
            return Some(sec.max(0.0));
        }
    }
    let dt_ts = DateTime::parse_from_rfc2822(value)
        .map(|d| d.timestamp() as f64 + d.timestamp_subsec_nanos() as f64 * 1e-9)
        .or_else(|_| {
            NaiveDateTime::parse_from_str(value, "%a, %d %b %Y %H:%M:%S GMT")
                .or_else(|_| NaiveDateTime::parse_from_str(value, "%A, %d-%b-%y %H:%M:%S GMT"))
                .or_else(|_| NaiveDateTime::parse_from_str(value, "%a %b %e %H:%M:%S %Y"))
                .map(|n| n.and_utc().timestamp() as f64)
        })
        .ok()?;
    let now = net.now().with_timezone(&Utc);
    let now_ts = now.timestamp() as f64 + now.timestamp_subsec_nanos() as f64 * 1e-9;
    Some((dt_ts - now_ts).max(0.0))
}

/// Serializes HF Dataset Viewer requests with a minimum gap and Retry-After backoff for 429s.
pub fn dataset_api_json(net: &Net, url: &str) -> Result<Value, String> {
    for attempt in 0..4usize {
        let fetched = {
            let mut last = DATASET_API_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(prev) = *last {
                let gap = DATASET_API_MIN_INTERVAL - prev.elapsed().as_secs_f64();
                if gap > 0.0 {
                    net.pause(Duration::from_secs_f64(gap));
                }
            }
            let res = net.text(url, 30);
            *last = Some(Instant::now());
            res
        };
        match fetched {
            Ok(text) => match serde_json::from_str::<Value>(&text) {
                Ok(v) => return Ok(v),
                Err(e) => {
                    if attempt >= 3 {
                        return Err(e.to_string());
                    }
                    let delay = (1u64 << (attempt + 1)).min(30) as f64;
                    net.pause(Duration::from_secs_f64(delay.max(0.5)));
                }
            },
            Err(e) => {
                let status = e.status;
                if attempt >= 3 || status.is_some_and(|s| s < 500 && s != 429) {
                    return Err(e.message);
                }
                let delay = if status == Some(429) {
                    if let Some(d) = retry_after_seconds(net, e.retry_after.as_deref()) {
                        if d > DATASET_API_MAX_RETRY_AFTER {
                            return Err(e.message);
                        }
                        d
                    } else {
                        (12 * (attempt + 1)) as f64
                    }
                } else {
                    (1u64 << (attempt + 1)).min(30) as f64
                };
                net.pause(Duration::from_secs_f64(delay.max(0.5)));
            }
        }
    }
    Err("Hugging Face Dataset Viewer 请求失败".into())
}

pub fn fetch_arena_direct(net: &Net) -> Result<Vec<Value>, String> {
    let stream = net.rsc_stream(LMARENA_TEXT_URL, 30).map_err(|e| e.message)?;
    let mut rows: Vec<Value> = rsc_arrays(&stream, "rating")
        .into_iter()
        .filter(|r| r.is_object() && is_py_num(&r["rating"]))
        .collect();
    rows.sort_by(|a, b| {
        let ra = if py::truthy(&a["rank"]) { as_py_num(&a["rank"]).unwrap_or(1e9) } else { 1e9 };
        let rb = if py::truthy(&b["rank"]) { as_py_num(&b["rank"]).unwrap_or(1e9) } else { 1e9 };
        ra.total_cmp(&rb)
    });
    let out: Vec<Value> = rows
        .into_iter()
        .take(100)
        .enumerate()
        .map(|(i, r)| {
            let rating = as_py_num(&r["rating"]).unwrap_or(0.0);
            let upper = as_py_num(&r["ratingUpper"]).unwrap_or(0.0);
            let ci = upper - rating;
            let rank = if py::truthy(&r["rank"]) { r["rank"].clone() } else { json!(i + 1) };
            json!({
                "rank": rank,
                "model": first_truthy_or(&[&r["modelDisplayName"], &r["modelKey"]], json!("--")),
                "org": first_truthy_or(&[&r["modelOrganization"]], json!("--")),
                "elo": rating.round_ties_even() as i64,
                "ci": format!("+/-{}", ci.round_ties_even() as i64),
                "votes": fmt_compact(&r["votes"]),
                "license": first_truthy_or(&[&r["license"]], json!("-")),
                "badge": if i == 0 { "人类偏好第一" } else { "" },
            })
        })
        .collect();
    if out.len() < 10 {
        return Err("LMArena 页面 rows 解析过少（可能改版）".into());
    }
    Ok(out)
}

pub fn arena_score(row: &Value) -> Option<f64> {
    for field in ["rating", "score", "index_score"] {
        if let Some(v) = as_py_num(&row[field]) {
            return Some(v);
        }
    }
    None
}

pub fn filter_arena_rows(raw_rows: Vec<Value>) -> Vec<Value> {
    let mut deduped = Vec::new();
    let mut seen = HashSet::<(String, String)>::new();
    for row in raw_rows {
        if !row.is_object() {
            continue;
        }
        let model = py::text(&row["model_name"]).trim().to_owned();
        let cat_raw = if py::truthy(&row["category"]) { py::text(&row["category"]) } else { "overall".into() };
        let category = cat_raw.trim().to_owned();
        if model.is_empty() || arena_score(&row).is_none_or(|s| !s.is_finite()) {
            continue;
        }
        if seen.insert((model, category)) {
            deduped.push(row);
        }
    }
    deduped
}

pub fn sort_arena_configs(configs: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut uniq: Vec<String> = configs.into_iter().collect::<HashSet<_>>().into_iter().collect();
    uniq.sort_by_key(|c| (c != "text", c != "vision", c != "webdev", c != "agent", c.clone()));
    uniq
}

fn discover_arena_configs(net: &Net) -> Result<Vec<String>, String> {
    let mut configs = Vec::new();
    let tree_url = format!("https://huggingface.co/api/datasets/{ARENA_DATASET}/tree/main");
    match net.text(&tree_url, 15).map_err(|e| e.message).and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string())) {
        Ok(Value::Array(entries)) => {
            for e in entries {
                if e.is_object() && e["type"] == "directory" && py::truthy(&e["path"]) {
                    configs.push(py::text(&e["path"]));
                }
            }
        }
        Ok(_) => {}
        Err(e) => eprintln!("[fetch] Arena HF 目录树发现失败，回退 splits API: {e}"),
    }
    if configs.is_empty() {
        let split_url = format!("{ARENA_DATASET_API}/splits?{}", urlencode(&[("dataset", ARENA_DATASET)]));
        let split_data = dataset_api_json(net, &split_url)?;
        if let Some(splits) = split_data["splits"].as_array() {
            for s in splits {
                if s["split"] == "latest" && py::truthy(&s["config"]) {
                    configs.push(py::text(&s["config"]));
                }
            }
        }
    }
    let configs = sort_arena_configs(configs);
    if configs.is_empty() {
        return Err("Arena 数据集没有可用的 latest 配置".into());
    }
    Ok(configs)
}

fn fetch_arena_config_parquet(net: &Net, config: &str) -> Result<Vec<Value>, String> {
    let url = format!("https://huggingface.co/datasets/{ARENA_DATASET}/resolve/main/{config}/latest-00000-of-00001.parquet");
    let mut last_err = String::new();
    for attempt in 0..3u64 {
        match net.get(&url, 25).map_err(|e| e.message).and_then(|raw| parquet::read(&raw)) {
            Ok(rows) => return Ok(filter_arena_rows(rows)),
            Err(e) => {
                last_err = e;
                if attempt < 2 {
                    net.pause(Duration::from_secs(1 + attempt));
                }
            }
        }
    }
    Err(last_err)
}

fn fetch_arena_config_api(net: &Net, config: &str) -> Result<Vec<Value>, String> {
    let (mut rows, mut offset, mut total) = (Vec::new(), 0usize, None::<usize>);
    while total.is_none_or(|t| offset < t) {
        let off_s = offset.to_string();
        let query = urlencode(&[
            ("dataset", ARENA_DATASET),
            ("config", config),
            ("split", "latest"),
            ("offset", &off_s),
            ("length", "100"),
        ]);
        let url = format!("{ARENA_DATASET_API}/rows?{query}");
        let page = dataset_api_json(net, &url)?;
        total = Some(py::int(&page["num_rows_total"]).max(0) as usize);
        let page_rows = page["rows"].as_array().cloned().unwrap_or_default();
        for wrapped in &page_rows {
            if wrapped.is_object() && wrapped["row"].is_object() {
                rows.push(wrapped["row"].clone());
            }
        }
        if page_rows.is_empty() || page_rows.len() < 100 {
            break;
        }
        offset += page_rows.len();
    }
    Ok(filter_arena_rows(rows))
}

pub fn fetch_arena_dataset_rows(net: &Net) -> Result<(Vec<(String, Vec<Value>)>, Map<String, Value>), String> {
    let configs = discover_arena_configs(net)?;
    let results = parallel(&configs, 4, |config| {
        match fetch_arena_config_parquet(net, config) {
            Ok(rows) => (config.clone(), rows, None),
            Err(pq_err) => match fetch_arena_config_api(net, config) {
                Ok(rows) => (config.clone(), rows, None),
                Err(api_err) => {
                    let msg = format!("parquet={pq_err}; api={api_err}");
                    eprintln!("[fetch] Arena {config} 失败: {msg}");
                    (config.clone(), Vec::new(), Some(msg))
                }
            },
        }
    });
    let mut by_config = Vec::new();
    let mut errors = Map::new();
    for (config, rows, err) in results {
        if !rows.is_empty() {
            by_config.push((config, rows));
        } else if let Some(msg) = err {
            errors.insert(config, Value::String(msg));
        } else {
            errors.insert(config, Value::String("latest 分片没有有效模型记录".into()));
        }
    }
    if by_config.is_empty() {
        return Err("Arena latest 数据全部不可用".into());
    }
    Ok((by_config, errors))
}

pub fn build_arena_source(config_rows: &[(String, Vec<Value>)], updated_at: &str) -> Result<(Map<String, Value>, Value), String> {
    let mut rankings = Map::new();
    let mut boards = Map::new();
    for (config, rows) in config_rows {
        let mut category_rows: Vec<(String, Vec<&Value>)> = Vec::new();
        for row in rows {
            let cat = if py::truthy(&row["category"]) { py::text(&row["category"]) } else { "overall".into() };
            if let Some(entry) = category_rows.iter_mut().find(|(k, _)| *k == cat) {
                entry.1.push(row);
            } else {
                category_rows.push((cat, vec![row]));
            }
        }
        let mut dimensions = Vec::new();
        let mut models: Vec<(String, Value)> = Vec::new();
        let mut published_dates: Vec<String> = Vec::new();
        let unit = metric_label(config);
        let board_label = config_label(config);

        for (category, mut group) in category_rows {
            let dim_key = slug_key(&category);
            let label = category_label(&category);
            dimensions.push(json!({"key": dim_key, "label": label, "english": category, "unit": unit}));
            group.sort_by(|a, b| {
                let ra = as_py_num(&a["rank"]).unwrap_or(1e9);
                let rb = as_py_num(&b["rank"]).unwrap_or(1e9);
                let sa = arena_score(a).unwrap_or(0.0);
                let sb = arena_score(b).unwrap_or(0.0);
                ra.total_cmp(&rb).then_with(|| sb.total_cmp(&sa))
            });

            let mut items = Vec::new();
            for (index, row) in group.iter().enumerate() {
                let model = if py::truthy(&row["model_name"]) { py::text(&row["model_name"]) } else { "--".into() };
                let org = if py::truthy(&row["organization"]) { py::text(&row["organization"]) } else { "--".into() };
                let score = arena_score(row).unwrap_or(0.0);
                let score_r = py::round(score, 3);
                let rank = as_py_num(&row["rank"]).map_or((index + 1) as i64, |v| v as i64);

                let raw_sc = if !row["vote_count"].is_null() {
                    &row["vote_count"]
                } else if py::truthy(&row["observation_count"]) {
                    &row["observation_count"]
                } else {
                    &row["session_count"]
                };
                let sc_val = if let Some(n) = as_py_num(raw_sc).filter(|n| n.is_finite()) {
                    json!(n as i64)
                } else {
                    raw_sc.clone()
                };
                let votes = if py::truthy(&sc_val) { sc_val } else { json!(0) };

                let low = if !row["rating_lower"].is_null() {
                    &row["rating_lower"]
                } else if !row["score_ci_lower"].is_null() {
                    &row["score_ci_lower"]
                } else {
                    &row["index_score_ci_lower"]
                };
                let high = if !row["rating_upper"].is_null() {
                    &row["rating_upper"]
                } else if !row["score_ci_upper"].is_null() {
                    &row["score_ci_upper"]
                } else {
                    &row["index_score_ci_upper"]
                };
                let ci = match (as_py_num(low), as_py_num(high)) {
                    (Some(l), Some(h)) => format!("{l:.1}–{h:.1}"),
                    _ => "--".into(),
                };
                let published = py::text(&row["leaderboard_publish_date"]);
                if !published.is_empty() {
                    published_dates.push(published.clone());
                }
                let license = first_truthy_or(&[&row["license"]], json!("--"));
                if index < 100 {
                    items.push(json!({
                        "rank": rank,
                        "model": model,
                        "org": org,
                        "score": score_r,
                        "value": score_r,
                        "unit": unit,
                        "ci": ci,
                        "votes": votes,
                        "license": license,
                        "badge": if rank == 1 { "榜首" } else { "" },
                        "published_at": published,
                    }));
                }

                let rec = if let Some(existing) = models.iter_mut().find(|(k, _)| *k == model) {
                    &mut existing.1
                } else {
                    models.push((model.clone(), json!({
                        "name": model,
                        "org": org,
                        "cap": {},
                        "rank_by_dimension": {},
                        "license": license,
                    })));
                    &mut models.last_mut().unwrap().1
                };
                rec["cap"][dim_key.as_str()] = json!(score_r);
                rec["rank_by_dimension"][dim_key.as_str()] = json!(rank);
                if category == "overall" {
                    rec["overall"] = json!(score_r);
                    rec["rank"] = json!(rank);
                    rec["votes"] = votes;
                    rec["ci"] = json!(ci);
                }
            }

            let board_key = format!("arena__{config}__{dim_key}");
            let pub_max = published_dates.iter().max().cloned().unwrap_or_default();
            let board_val = json!({
                "name": format!("Arena · {board_label} · {label}"),
                "subnav_name": format!("{board_label} · {label}"),
                "benchmark": format!("Arena {unit} · {board_label}"),
                "description": "官方最新分片；表格保留分数、置信区间、投票/观测量与发布日期。",
                "updated_at": updated_at,
                "published_at": pub_max,
                "source": "live",
                "source_id": "arena",
                "board": config,
                "category": category,
                "items": items,
            });
            let is_text_overall = config == "text" && category == "overall";
            rankings.insert(board_key, board_val.clone());
            if is_text_overall {
                rankings.insert("arena".into(), board_val);
            }
        }

        dimensions.sort_by(|a, b| {
            let ka = (a["key"].as_str() != Some("overall"), a["label"].as_str().unwrap_or(""));
            let kb = (b["key"].as_str() != Some("overall"), b["label"].as_str().unwrap_or(""));
            ka.cmp(&kb)
        });
        let mut board_models: Vec<Value> = models.into_iter().map(|(_, v)| v).collect();
        board_models.sort_by(|a, b| {
            let ra = a.get("rank").and_then(as_py_num).unwrap_or(1e9);
            let rb = b.get("rank").and_then(as_py_num).unwrap_or(1e9);
            ra.total_cmp(&rb).then_with(|| {
                a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
            })
        });
        let pub_max = published_dates.iter().max().cloned().unwrap_or_default();
        boards.insert(config.clone(), json!({
            "board": config,
            "board_label": board_label,
            "updated_at": updated_at,
            "published_at": pub_max,
            "dimensions": dimensions,
            "models": board_models,
        }));
    }
    if boards.is_empty() {
        return Err("Arena 数据未生成可用榜单".into());
    }
    let board_options: Vec<Value> = boards
        .iter()
        .map(|(key, val)| json!({"id": key, "name": val["board_label"]}))
        .collect();
    Ok((rankings, json!({"updated_at": updated_at, "boards": boards, "board_options": board_options})))
}

pub fn arena_direct_catalog(items: &[Value], updated_at: &str) -> Value {
    let dimensions = json!([{"key": "overall", "label": "Text Arena 综合", "english": "Text Arena", "unit": "Arena rating"}]);
    let mut models = Vec::new();
    for item in items {
        let value = &item["elo"];
        if !is_py_num(value) {
            continue;
        }
        models.push(json!({
            "name": first_truthy_or(&[&item["model"]], json!("--")),
            "org": first_truthy_or(&[&item["org"]], json!("--")),
            "overall": value,
            "rank": item.get("rank").cloned().unwrap_or(Value::Null),
            "ci": first_truthy_or(&[&item["ci"]], json!("--")),
            "license": first_truthy_or(&[&item["license"]], json!("--")),
            "votes_label": first_truthy_or(&[&item["votes"]], json!("--")),
            "cap": {"overall": value},
        }));
    }
    json!({
        "updated_at": updated_at,
        "published_at": "",
        "boards": {
            "text": {
                "board": "text",
                "board_label": "文本",
                "updated_at": updated_at,
                "published_at": "",
                "dimensions": dimensions,
                "models": models,
            }
        },
        "board_options": [{"id": "text", "name": "文本"}],
    })
}

pub fn append_arena_text_fallback(
    rankings: &mut Map<String, Value>,
    catalog: &mut Value,
    items: &[Value],
    updated_at: &str,
) {
    let fallback = arena_direct_catalog(items, updated_at);
    if !catalog.is_object() {
        *catalog = json!({"updated_at": updated_at, "boards": {}, "board_options": []});
    }
    let mut boards = catalog["boards"].as_object().cloned().unwrap_or_default();
    boards.insert("text".into(), fallback["boards"]["text"].clone());
    catalog["boards"] = Value::Object(boards);

    let mut options: Vec<(String, Value)> = Vec::new();
    for item in catalog["board_options"].as_array().into_iter().flatten() {
        let id = item.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        if let Some(slot) = options.iter_mut().find(|(k, _)| *k == id) {
            slot.1 = item.clone();
        } else {
            options.push((id, item.clone()));
        }
    }
    let text_opt = json!({"id": "text", "name": "文本"});
    if let Some(slot) = options.iter_mut().find(|(k, _)| k == "text") {
        slot.1 = text_opt;
    } else {
        options.push(("text".into(), text_opt));
    }
    catalog["board_options"] = Value::Array(options.into_iter().map(|(_, v)| v).collect());

    let items_out: Vec<Value> = items
        .iter()
        .map(|item| {
            json!({
                "rank": item.get("rank").cloned().unwrap_or(Value::Null),
                "model": item.get("model").cloned().unwrap_or(Value::Null),
                "org": item.get("org").cloned().unwrap_or(Value::Null),
                "score": item.get("elo").cloned().unwrap_or(Value::Null),
                "value": item.get("elo").cloned().unwrap_or(Value::Null),
                "unit": "Arena 分数",
                "ci": first_truthy_or(&[&item["ci"]], json!("--")),
                "votes": first_truthy_or(&[&item["votes"]], json!("--")),
                "license": first_truthy_or(&[&item["license"]], json!("--")),
                "badge": first_truthy_or(&[&item["badge"]], json!("")),
            })
        })
        .collect();
    let ranking = json!({
        "name": "Arena · 文本 · 综合",
        "subnav_name": "文本 · 综合",
        "benchmark": "Arena 官方 Text Arena rating（网页回退）",
        "description": "数据集 API 限流时回退到 Arena 官方文本榜；发布日期未提供。",
        "updated_at": updated_at,
        "source": "live",
        "source_id": "arena",
        "board": "text",
        "category": "overall",
        "items": items_out,
    });
    rankings.insert("arena__text__overall".into(), ranking.clone());
    rankings.insert("arena".into(), ranking);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn arena_filter_and_config_priority() {
        let rows = filter_arena_rows(vec![
            json!({"model_name": "GLM-5.4 (Max)", "index_score": 1450.2, "category": "overall"}),
            json!({"model_name": "GLM-5.4 (Max)", "index_score": 1440.0, "category": "overall"}),
            json!({"model_name": "BadRow", "category": "overall"}),
            json!("not_an_object"),
        ]);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["model_name"], "GLM-5.4 (Max)");

        let sorted = sort_arena_configs(["search", "vision", "webdev", "agent", "text", "document"].into_iter().map(str::to_owned));
        assert_eq!(sorted[0], "text");
        assert_eq!(sorted[1], "vision");
        assert_eq!(sorted[2], "webdev");
        assert_eq!(sorted[3], "agent");
    }

    #[test]
    fn arena_parquet_falls_back_to_api_via_replay() {
        let dir = std::env::temp_dir().join(format!("xy-arena-replay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let tree_url = format!("https://huggingface.co/api/datasets/{ARENA_DATASET}/tree/main");
        let pq_url = format!("https://huggingface.co/datasets/{ARENA_DATASET}/resolve/main/agent/latest-00000-of-00001.parquet");
        let api_url = format!("{ARENA_DATASET_API}/rows?dataset=lmarena-ai%2Fleaderboard-dataset&config=agent&split=latest&offset=0&length=100");
        fs::write(dir.join("tree.json"), r#"[{"type":"directory","path":"agent"}]"#).unwrap();
        fs::write(dir.join("rows.json"), r#"{"num_rows_total":1,"rows":[{"row":{"model_name":"GLM-5.4 (Max)","score":1500.0,"category":"overall"}}]}"#).unwrap();
        let mut pages = Map::new();
        pages.insert(tree_url, json!({"file": "tree.json"}));
        pages.insert(pq_url, json!({"status": 503}));
        pages.insert(api_url, json!({"file": "rows.json"}));
        let index = json!({"now": 1796284800, "pages": pages});
        fs::write(dir.join("index.json"), index.to_string()).unwrap();

        let net = Net::new(Some(&dir));
        let (by_cfg, errs) = fetch_arena_dataset_rows(&net).unwrap();
        assert_eq!(by_cfg.len(), 1);
        assert_eq!(by_cfg[0].0, "agent");
        assert!(errs.is_empty());

        // Retry-After parsing: seconds and HTTP date
        assert_eq!(retry_after_seconds(&net, Some("42.5")), Some(42.5));
        assert_eq!(retry_after_seconds(&net, Some("Wed, 21 Oct 2015 07:28:00 GMT")), Some(0.0));
        assert_eq!(retry_after_seconds(&net, None), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn arena_empty_and_missing_fields() {
        assert!(filter_arena_rows(vec![]).is_empty());
        assert!(build_arena_source(&[], "2026-12-03 00:00:00").is_err());
        let cat = arena_direct_catalog(&[json!({"model": "M1"}), json!({"elo": 1300})], "2026-12-03 00:00:00");
        assert_eq!(cat["boards"]["text"]["models"].as_array().unwrap().len(), 1);
        assert_eq!(cat["boards"]["text"]["models"][0]["name"], "--");
    }
}
