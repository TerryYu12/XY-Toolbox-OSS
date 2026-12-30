//! LiveCodeBench, Vals AI and Scale SEAL leaderboards (`ai_code_rankings.py`).
use super::{as_py_num, py_title};
use crate::{fetch::{json_at, Net}, py};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{collections::HashMap, sync::LazyLock, time::Duration};

const PAGE_TIMEOUT: u32 = 25;
const MAX_ROWS: usize = 100;
const VALS_INDEX_URL: &str = "https://www.vals.ai/benchmarks/vals_index";

pub struct ValsSpec {
    pub id: &'static str,
    pub dim_key: &'static str,
    pub url: &'static str,
    pub name: &'static str,
    pub subnav_name: &'static str,
    pub benchmark: &'static str,
    pub description: &'static str,
    pub source_id: &'static str,
}

pub const VALS_BENCHMARK_SPECS: &[ValsSpec] = &[
    ValsSpec {
        id: "livecodebench",
        dim_key: "lcb",
        url: "https://www.vals.ai/benchmarks/lcb",
        name: "LiveCodeBench 竞赛编程榜",
        subnav_name: "LiveCodeBench",
        benchmark: "LiveCodeBench (hosted by Vals AI)",
        description: "无污染竞赛编程题（LeetCode / AtCoder / Codeforces）pass@1 实测，含单题耗时与成本。",
        source_id: "livecodebench",
    },
    ValsSpec {
        id: "vals__swebench",
        dim_key: "swebench",
        url: "https://www.vals.ai/benchmarks/swebench",
        name: "Vals · SWE-bench Verified",
        subnav_name: "SWE-bench Verified",
        benchmark: "Vals AI · SWE-bench Verified",
        description: "真实 GitHub 仓库 Issue 自动修复与单测通过率。",
        source_id: "vals",
    },
    ValsSpec {
        id: "vals__vibe_code",
        dim_key: "vibe_code",
        url: "https://www.vals.ai/benchmarks/vibe-code-v1-1-1",
        name: "Vals · Vibe Code v1.1.1",
        subnav_name: "Vibe Code v1.1.1",
        benchmark: "Vals AI · Vibe Code v1.1.1",
        description: "端到端交互式应用构建与全栈编程实测。",
        source_id: "vals",
    },
    ValsSpec {
        id: "vals__srebench",
        dim_key: "srebench",
        url: "https://www.vals.ai/benchmarks/srebench",
        name: "Vals · SRE-Bench",
        subnav_name: "SRE-Bench",
        benchmark: "Vals AI · SRE-Bench",
        description: "生产环境故障定位、运维排障与系统恢复 Agent 实测。",
        source_id: "vals",
    },
];

pub struct SealSpec {
    pub id: &'static str,
    pub url: &'static str,
    pub name: &'static str,
    pub subnav_name: &'static str,
    pub benchmark: &'static str,
    pub description: &'static str,
}

pub const SEAL_BENCHMARK_SPECS: &[SealSpec] = &[
    SealSpec {
        id: "seal__swe_bench_pro",
        url: "https://scale.com/leaderboard/swe_bench_pro_public_v2",
        name: "Scale SEAL · SWE-bench Pro",
        subnav_name: "SWE-bench Pro",
        benchmark: "Scale SEAL · SWE-bench Pro (v2)",
        description: "高难度企业级真实软件工程仓库任务（Scale AI 私有防污染评测）。",
    },
    SealSpec {
        id: "seal__swe_atlas",
        url: "https://scale.com/leaderboard/swe-atlas",
        name: "Scale SEAL · SWE Atlas 1.1",
        subnav_name: "SWE Atlas 1.1",
        benchmark: "Scale SEAL · SWE Atlas 1.1",
        description: "大仓库代码理解、单元测试编写与跨文件重构综合评测。",
    },
    SealSpec {
        id: "seal__hle_diamond",
        url: "https://scale.com/leaderboard/hle-diamond",
        name: "Scale SEAL · HLE-Diamond",
        subnav_name: "HLE-Diamond",
        benchmark: "Scale SEAL · Humanity's Last Exam (Diamond)",
        description: "人工专家审校的前沿高难推理集，抗数据污染。",
    },
    SealSpec {
        id: "seal__mcp_atlas",
        url: "https://scale.com/leaderboard/mcp_atlas",
        name: "Scale SEAL · MCP Atlas",
        subnav_name: "MCP Atlas",
        benchmark: "Scale SEAL · MCP Atlas",
        description: "真实 MCP 工具链调用与多步 Agent 编排成功率评测。",
    },
];

const VALS_CATALOG_DIMENSIONS: &[(&str, &str, &str)] = &[
    ("vals_index", "Vals 综合价值", "Vals Index"),
    ("coding_index", "工程代码指数", "Vals Coding"),
    ("lcb", "LiveCodeBench", "LiveCodeBench"),
    ("swebench", "SWE-bench", "SWE-bench Verified"),
    ("vibe_code", "Vibe Code", "Vibe Code v1.1.1"),
    ("srebench", "SRE-Bench", "SRE-Bench"),
    ("finance", "金融实务", "Finance"),
    ("legal", "法律检索", "Legal"),
];

const PROVIDER_NAMES: &[(&str, &str)] = &[
    ("anthropic", "Anthropic"),
    ("openai", "OpenAI"),
    ("google", "Google"),
    ("deepseek", "DeepSeek"),
    ("zai", "Z.ai"),
    ("alibaba", "Alibaba"),
    ("kimi", "Moonshot AI"),
    ("meta", "Meta"),
    ("grok", "xAI"),
    ("mistralai", "Mistral"),
    ("xiaomi", "Xiaomi"),
    ("minimax", "MiniMax"),
    ("tencent", "Tencent"),
    ("cohere", "Cohere"),
    ("nvidia", "NVIDIA"),
    ("fireworks", "Fireworks"),
    ("together", "Together"),
    ("stepfun", "StepFun"),
    ("amazon", "Amazon"),
    ("microsoft", "Microsoft"),
    ("cursor", "Cursor"),
    ("thinkingmachines", "Thinking Machines"),
    ("reflection", "Reflection"),
    ("inception", "Inception"),
    ("poolside", "Poolside"),
    ("ai21labs", "AI21"),
    ("ant", "Ant Group"),
];

/// `_call_with_timeout` in `ai_code_rankings.py`: retries once after 0.8 s.
fn call_with_retry<T>(net: &Net, mut f: impl FnMut() -> Result<T, String>) -> Result<T, String> {
    let mut last_err = String::new();
    for attempt in 0..2 {
        match f() {
            Ok(v) => return Ok(v),
            Err(e) => {
                last_err = e;
                if attempt == 0 {
                    net.pause(Duration::from_millis(800));
                }
            }
        }
    }
    Err(last_err)
}

fn num(val: &Value) -> Option<f64> {
    let v = match val {
        Value::Bool(_) | Value::Null => return None,
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    v.is_finite().then_some(v)
}

fn unwrap_astro(obj: Value) -> Value {
    match obj {
        Value::Array(mut arr) => {
            if arr.len() == 2 {
                let tag = match &arr[0] {
                    Value::Number(n) if n.is_i64() => n.as_i64(),
                    Value::Bool(b) => Some(*b as i64),
                    _ => None,
                };
                if tag == Some(0) {
                    return unwrap_astro(arr.pop().unwrap());
                }
                if tag == Some(1) {
                    let inner = arr.pop().unwrap();
                    return match inner {
                        Value::Array(items) => Value::Array(items.into_iter().map(unwrap_astro).collect()),
                        other => unwrap_astro(other),
                    };
                }
            }
            Value::Array(arr)
        }
        Value::Object(map) => Value::Object(map.into_iter().map(|(k, v)| (k, unwrap_astro(v))).collect()),
        other => other,
    }
}

fn html_unescape(s: &str) -> String {
    if !s.contains('&') {
        return s.to_owned();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let tail = &rest[amp + 1..];
        let Some(semi) = tail.find(';').filter(|&i| i <= 12) else {
            out.push('&');
            rest = tail;
            continue;
        };
        let entity = &tail[..semi];
        let decoded = if let Some(hex) = entity.strip_prefix("#x").or_else(|| entity.strip_prefix("#X")) {
            u32::from_str_radix(hex, 16).ok().and_then(char::from_u32).map(|c| c.to_string())
        } else if let Some(dec) = entity.strip_prefix('#') {
            dec.parse::<u32>().ok().and_then(char::from_u32).map(|c| c.to_string())
        } else {
            match entity {
                "quot" => Some("\"".into()),
                "amp" => Some("&".into()),
                "lt" => Some("<".into()),
                "gt" => Some(">".into()),
                "apos" => Some("'".into()),
                "nbsp" => Some("\u{00a0}".into()),
                "ndash" => Some("\u{2013}".into()),
                "mdash" => Some("\u{2014}".into()),
                "lsquo" => Some("\u{2018}".into()),
                "rsquo" => Some("\u{2019}".into()),
                "ldquo" => Some("\u{201c}".into()),
                "rdquo" => Some("\u{201d}".into()),
                "hellip" => Some("\u{2026}".into()),
                "plusmn" => Some("\u{00b1}".into()),
                "middot" => Some("\u{00b7}".into()),
                _ => None,
            }
        };
        if let Some(ch) = decoded {
            out.push_str(&ch);
            rest = &tail[semi + 1..];
        } else {
            out.push('&');
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn extract_vals_islands(html_text: &str) -> Vec<Value> {
    static PROPS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"props="([^"]+)""#).unwrap());
    let mut islands = Vec::new();
    for cap in PROPS_RE.captures_iter(html_text) {
        let raw_prop = &cap[1];
        if !raw_prop.contains("benchmarkView") && !raw_prop.contains("regularLeaderboardItems") {
            continue;
        }
        let unescaped = html_unescape(raw_prop);
        if let Ok(decoded) = serde_json::from_str::<Value>(&unescaped) {
            islands.push(unwrap_astro(decoded));
        }
    }
    islands
}

fn norm_slug_key(raw: &str) -> String {
    raw.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

fn format_vals_model_identity(raw_slug: &str, display_names: &HashMap<String, (String, String)>) -> (String, String) {
    let slug = raw_slug.trim();
    if let Some(hit) = display_names.get(&norm_slug_key(slug)) {
        return hit.clone();
    }
    let (provider, rest) = match slug.split_once('/') {
        Some((p, r)) => (p, r),
        None => ("", slug),
    };
    let org = if provider.is_empty() {
        "--".into()
    } else {
        let low = provider.to_lowercase();
        PROVIDER_NAMES
            .iter()
            .find(|(k, _)| *k == low)
            .map(|(_, v)| (*v).to_owned())
            .unwrap_or_else(|| py_title(provider))
    };
    let name = if !rest.is_empty() {
        rest.to_owned()
    } else if !slug.is_empty() {
        slug.to_owned()
    } else {
        "--".into()
    };
    (name, org)
}

fn fmt_cost(val: &Value) -> String {
    let Some(v) = num(val) else { return "--".into() };
    if v >= 1.0 {
        format!("${v:.2}")
    } else if v >= 0.01 {
        format!("${v:.3}")
    } else {
        format!("${v:.4}")
    }
}

fn fmt_latency(val: Option<f64>) -> String {
    let Some(v) = val else { return "--".into() };
    if v >= 60.0 {
        format!("{:.1}m", v / 60.0)
    } else {
        format!("{v:.1}s")
    }
}

pub struct IndexRecord {
    slug: String,
    name: String,
    org: String,
    vals_index: f64,
    sections: Map<String, Value>,
    cost_num: Option<f64>,
    latency_num: Option<f64>,
}

pub struct SlugScore {
    slug: String,
    name: String,
    org: String,
    score: f64,
}

pub fn parse_vals_index_html(html_text: &str, updated_at: &str) -> Result<(Value, Vec<IndexRecord>), String> {
    let target = extract_vals_islands(html_text)
        .into_iter()
        .find(|island| island.is_object() && island["regularLeaderboardItems"].is_array())
        .ok_or("Vals Index 页面未找到 regularLeaderboardItems")?;

    let published_at = py::head(&py::text(&target["graphDate"]), 10).to_owned();
    let raw_items = target["regularLeaderboardItems"].as_array().cloned().unwrap_or_default();
    let mut scored: Vec<(f64, Value)> = Vec::new();
    for row in raw_items {
        if !row.is_object() {
            continue;
        }
        let Some(acc) = num(&row["accuracy"]) else { continue };
        let name = py::text(&row["model"]).trim().to_owned();
        if name.is_empty() {
            continue;
        }
        scored.push((acc, row));
    }
    scored.sort_by(|a, b| {
        let pa = as_py_num(&a.1["position"]).unwrap_or(1e9);
        let pb = as_py_num(&b.1["position"]).unwrap_or(1e9);
        pa.total_cmp(&pb).then_with(|| b.0.total_cmp(&a.0))
    });
    if scored.len() < 5 {
        return Err("Vals Index 有效条目过少".into());
    }

    let mut items = Vec::new();
    let mut records = Vec::new();
    for (idx, (acc, row)) in scored.into_iter().enumerate() {
        let rank = as_py_num(&row["position"]).map_or((idx + 1) as i64, |v| v as i64);
        let name = if py::truthy(&row["model"]) { py::text(&row["model"]).trim().to_owned() } else { "--".into() };
        let org = if py::truthy(&row["company"]) { py::text(&row["company"]).trim().to_owned() } else { "--".into() };
        let slug = py::text(&row["slug"]).trim().to_owned();
        let mut sec_map = Map::new();
        let mut sec_parts = Vec::new();
        for sec in row["sections"].as_array().into_iter().flatten() {
            if !sec.is_object() {
                continue;
            }
            let lbl = py::text(&sec["label"]).trim().to_owned();
            if let Some(sval) = num(&sec["score"]) {
                if !lbl.is_empty() {
                    sec_map.insert(lbl.to_lowercase(), json!(py::round(sval, 2)));
                    sec_parts.push(format!("{lbl} {sval:.1}%"));
                }
            }
        }
        let mut lat_sec = num(&row["latency"]);
        if let Some(l) = lat_sec {
            if l > 300.0 {
                lat_sec = Some(l / 1000.0);
            }
        }
        let score_r = py::round(acc, 2);
        let breakdown = if sec_parts.is_empty() { "--".into() } else { sec_parts.iter().take(4).cloned().collect::<Vec<_>>().join(" · ") };
        if idx < MAX_ROWS {
            items.push(json!({
                "rank": rank,
                "model": name,
                "org": org,
                "score": score_r,
                "value": score_r,
                "unit": "%",
                "cost": fmt_cost(&row["cost"]),
                "latency": fmt_latency(lat_sec),
                "breakdown": breakdown,
                "published_at": published_at,
                "badge": if rank == 1 { "榜首" } else { "" },
            }));
        }
        records.push(IndexRecord {
            slug,
            name,
            org,
            vals_index: score_r,
            sections: sec_map,
            cost_num: num(&row["cost"]),
            latency_num: lat_sec.map(|v| py::round(v, 1)),
        });
    }

    let ranking = json!({
        "name": "Vals Index · 经济价值聚合榜",
        "subnav_name": "Vals Index · 经济价值聚合",
        "benchmark": "Vals AI · Vals Index (Finance / Coding / Legal / Tax)",
        "description": "按美国各行业 GDP 权重聚合金融、代码、法律、税务四大真实专业任务，含单次评测成本与耗时。",
        "updated_at": updated_at,
        "published_at": published_at,
        "source": "live",
        "source_id": "vals",
        "items": items,
    });
    Ok((ranking, records))
}

pub fn parse_vals_benchmark_html(
    html_text: &str,
    spec: &ValsSpec,
    updated_at: &str,
    display_names: &HashMap<String, (String, String)>,
) -> Result<(Value, Vec<SlugScore>, String), String> {
    let mut found = None;
    for island in extract_vals_islands(html_text) {
        if island.is_object() && island["benchmarkView"].is_object() && island["benchmarkView"]["tasks"].is_object() {
            let graph_date = py::head(&py::text(&island["graphDate"]), 10).to_owned();
            found = Some((island["benchmarkView"].clone(), graph_date));
            break;
        }
    }
    let Some((bv, graph_date)) = found else {
        return Err(format!("Vals {} 未找到 benchmarkView.tasks", spec.id));
    };
    let meta = bv.get("metadata").filter(|v| v.is_object()).unwrap_or(&Value::Null);
    let pub_raw = if py::truthy(&meta["updated"]) { py::text(&meta["updated"]) } else { graph_date };
    let published_at = py::head(&pub_raw, 10).to_owned();

    let tasks = bv["tasks"].as_object().unwrap();
    let overall = match tasks.get("overall").and_then(Value::as_object).filter(|m| !m.is_empty()) {
        Some(m) => m,
        None => tasks.values().next().and_then(Value::as_object).ok_or_else(|| format!("Vals {} tasks 数据为空", spec.id))?,
    };

    let mut scored: Vec<(f64, String, &Value)> = Vec::new();
    for (raw_slug, row) in overall {
        if !row.is_object() {
            continue;
        }
        let Some(acc) = num(&row["accuracy"]) else { continue };
        scored.push((acc, raw_slug.clone(), row));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase())));
    if scored.len() < 5 {
        return Err(format!("Vals {} 有效模型过少（{}）", spec.id, scored.len()));
    }

    let mut items = Vec::new();
    let mut slug_scores = Vec::new();
    for (idx, (acc, raw_slug, row)) in scored.into_iter().enumerate() {
        let rank = idx + 1;
        let (name, org) = format_vals_model_identity(&raw_slug, display_names);
        let stderr = num(&row["stderr"]);
        let lat = num(&row["latency"]);
        let score_val = py::round(acc, 2);
        if idx < MAX_ROWS {
            items.push(json!({
                "rank": rank,
                "model": name,
                "org": org,
                "score": score_val,
                "value": score_val,
                "unit": "%",
                "ci": stderr.map_or_else(|| "--".into(), |s| format!("±{s:.2}%")),
                "cost": fmt_cost(&row["cost_per_test"]),
                "latency": fmt_latency(lat),
                "published_at": published_at,
                "badge": if rank == 1 { "榜首" } else { "" },
            }));
        }
        slug_scores.push(SlugScore { slug: raw_slug, name, org, score: score_val });
    }

    let ranking = json!({
        "name": spec.name,
        "subnav_name": spec.subnav_name,
        "benchmark": spec.benchmark,
        "description": spec.description,
        "updated_at": updated_at,
        "published_at": published_at,
        "source": "live",
        "source_id": spec.source_id,
        "items": items,
    });
    Ok((ranking, slug_scores, published_at))
}

fn rsc_model_arrays(stream: &str) -> Vec<Value> {
    let mut best = Vec::new();
    for (start, _) in stream.match_indices("[{\"model\":") {
        if let Some((Value::Array(rows), _)) = json_at(stream, start) {
            if rows.len() > best.len() {
                best = rows;
            }
        }
    }
    best
}

pub fn parse_scale_seal_stream(stream: &str, spec: &SealSpec, updated_at: &str) -> Result<Value, String> {
    let mut live: Vec<Value> = rsc_model_arrays(stream)
        .into_iter()
        .filter(|r| {
            r.is_object()
                && !py::truthy(&r["deprecated"])
                && num(&r["score"]).is_some()
                && !py::text(&r["model"]).trim().is_empty()
        })
        .collect();
    if live.len() < 5 {
        return Err(format!("Scale SEAL {} 有效模型过少（{}）", spec.id, live.len()));
    }
    live.sort_by(|a, b| {
        let ra = as_py_num(&a["rank"]).unwrap_or(1e9);
        let rb = as_py_num(&b["rank"]).unwrap_or(1e9);
        let sa = num(&a["score"]).unwrap_or(0.0);
        let sb = num(&b["score"]).unwrap_or(0.0);
        ra.total_cmp(&rb).then_with(|| sb.total_cmp(&sa))
    });
    let published_at = live
        .iter()
        .filter(|r| py::truthy(&r["createdAt"]))
        .map(|r| py::head(&py::text(&r["createdAt"]), 10).to_owned())
        .max()
        .unwrap_or_default();

    let items: Vec<Value> = live
        .into_iter()
        .take(MAX_ROWS)
        .enumerate()
        .map(|(idx, row)| {
            let rank = as_py_num(&row["rank"]).map_or((idx + 1) as i64, |v| v as i64);
            let score_val = py::round(num(&row["score"]).unwrap_or(0.0), 2);
            let ci_up = num(&row["confidenceInterval_upper"]);
            let created = py::head(&py::text(&row["createdAt"]), 10).to_owned();
            let row_pub = if created.is_empty() { published_at.clone() } else { created };
            json!({
                "rank": rank,
                "model": if py::truthy(&row["model"]) { py::text(&row["model"]).trim().to_owned() } else { "--".into() },
                "org": if py::truthy(&row["company"]) { py::text(&row["company"]).trim().to_owned() } else { "--".into() },
                "score": score_val,
                "value": score_val,
                "unit": "%",
                "ci": ci_up.map_or_else(|| "--".into(), |c| format!("±{c:.2}")),
                "published_at": row_pub,
                "badge": if rank == 1 { "榜首" } else { "" },
            })
        })
        .collect();

    Ok(json!({
        "name": spec.name,
        "subnav_name": spec.subnav_name,
        "benchmark": spec.benchmark,
        "description": spec.description,
        "updated_at": updated_at,
        "published_at": published_at,
        "source": "live",
        "source_id": "seal",
        "items": items,
    }))
}

pub fn build_vals_catalog(
    index_records: &[IndexRecord],
    bench_entries_by_dim: &[(&str, Vec<SlugScore>)],
    updated_at: &str,
    published_at: &str,
) -> Value {
    let mut models_by_key: Vec<(String, Value)> = Vec::new();
    let mut key_pos: HashMap<String, usize> = HashMap::new();

    for rec in index_records {
        let key_src = if !rec.slug.is_empty() { rec.slug.as_str() } else { rec.name.as_str() };
        let key = norm_slug_key(key_src);
        if key.is_empty() {
            continue;
        }
        let mut cap = Map::new();
        cap.insert("vals_index".into(), json!(rec.vals_index));
        if let Some(v) = rec.sections.get("coding") {
            cap.insert("coding_index".into(), v.clone());
        }
        if let Some(v) = rec.sections.get("finance") {
            cap.insert("finance".into(), v.clone());
        }
        if let Some(v) = rec.sections.get("legal") {
            cap.insert("legal".into(), v.clone());
        }
        let entry = json!({
            "name": rec.name,
            "org": rec.org,
            "overall": rec.vals_index,
            "cost": rec.cost_num,
            "latency": rec.latency_num,
            "cap": cap,
        });
        if let Some(&idx) = key_pos.get(&key) {
            models_by_key[idx].1 = entry;
        } else {
            key_pos.insert(key.clone(), models_by_key.len());
            models_by_key.push((key, entry));
        }
    }

    for (dim_key, entries) in bench_entries_by_dim {
        for entry in entries {
            let key_src = if !entry.slug.is_empty() { entry.slug.as_str() } else { entry.name.as_str() };
            let key = norm_slug_key(key_src);
            if key.is_empty() {
                continue;
            }
            let idx = if let Some(&i) = key_pos.get(&key) {
                i
            } else {
                let i = models_by_key.len();
                key_pos.insert(key.clone(), i);
                models_by_key.push((key, json!({
                    "name": entry.name,
                    "org": entry.org,
                    "overall": null,
                    "cost": null,
                    "latency": null,
                    "cap": {},
                })));
                i
            };
            models_by_key[idx].1["cap"][*dim_key] = json!(entry.score);
        }
    }

    let mut catalog_models = Vec::new();
    for (_, mut m) in models_by_key {
        let vals: Option<Vec<f64>> = m["cap"]
            .as_object()
            .filter(|c| !c.is_empty())
            .map(|c| c.values().filter_map(as_py_num).collect());
        let Some(vals) = vals else { continue };
        if m["overall"].is_null() && !vals.is_empty() {
            let avg = vals.iter().sum::<f64>() / vals.len() as f64;
            m["overall"] = json!(py::round(avg, 2));
        }
        catalog_models.push(m);
    }

    catalog_models.sort_by(|a, b| {
        let oa = a["overall"].as_f64().unwrap_or(-1e9);
        let ob = b["overall"].as_f64().unwrap_or(-1e9);
        ob.total_cmp(&oa).then_with(|| {
            a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
        })
    });

    let dimensions: Vec<Value> = VALS_CATALOG_DIMENSIONS
        .iter()
        .map(|(k, l, e)| json!({"key": k, "label": l, "english": e, "unit": "%"}))
        .collect();

    json!({
        "updated_at": updated_at,
        "published_at": published_at,
        "dimensions": dimensions,
        "models": catalog_models,
    })
}

pub fn fetch_code_and_aggregator_rankings(net: &Net, source: Option<&str>) -> (Map<String, Value>, Option<Value>, Map<String, Value>) {
    let updated_at = net.stamp();
    let mut rankings = Map::new();
    let mut errors = Map::new();
    let mut display_names = HashMap::new();
    let mut index_records = Vec::new();
    let mut bench_entries_by_dim: Vec<(&'static str, Vec<SlugScore>)> = Vec::new();
    let mut published_dates: Vec<String> = Vec::new();

    let want_lcb = matches!(source, None | Some("livecodebench") | Some("vals"));
    let want_vals = matches!(source, None | Some("vals"));
    let want_seal = matches!(source, None | Some("seal"));

    if want_vals {
        let res = call_with_retry(net, || net.text(VALS_INDEX_URL, PAGE_TIMEOUT).map_err(|e| e.message))
            .and_then(|html| parse_vals_index_html(&html, &updated_at));
        match res {
            Ok((idx_rank, records)) => {
                if let Some(pub_d) = idx_rank["published_at"].as_str().filter(|s| !s.is_empty()) {
                    published_dates.push(pub_d.to_owned());
                }
                for rec in &records {
                    let k = norm_slug_key(&rec.slug);
                    if !k.is_empty() {
                        display_names.insert(k, (rec.name.clone(), rec.org.clone()));
                    }
                }
                index_records = records;
                rankings.insert("vals__index".into(), idx_rank);
            }
            Err(e) => {
                eprintln!("[fetch] Vals Index 失败: {e}");
                errors.insert("vals__index".into(), Value::String(e));
            }
        }
    }

    if want_lcb || want_vals {
        for spec in VALS_BENCHMARK_SPECS {
            if source == Some("livecodebench") && spec.id != "livecodebench" {
                continue;
            }
            let res = call_with_retry(net, || net.text(spec.url, PAGE_TIMEOUT).map_err(|e| e.message))
                .and_then(|html| parse_vals_benchmark_html(&html, spec, &updated_at, &display_names));
            match res {
                Ok((rank_dict, slug_scores, pub_d)) => {
                    rankings.insert(spec.id.into(), rank_dict);
                    bench_entries_by_dim.push((spec.dim_key, slug_scores));
                    if !pub_d.is_empty() {
                        published_dates.push(pub_d);
                    }
                }
                Err(e) => {
                    eprintln!("[fetch] {} 失败: {e}", spec.id);
                    errors.insert(spec.id.into(), Value::String(e));
                }
            }
        }
    }

    if want_seal {
        for spec in SEAL_BENCHMARK_SPECS {
            let res = call_with_retry(net, || net.rsc_stream(spec.url, PAGE_TIMEOUT).map_err(|e| e.message))
                .and_then(|stream| parse_scale_seal_stream(&stream, spec, &updated_at));
            match res {
                Ok(rank_dict) => {
                    rankings.insert(spec.id.into(), rank_dict);
                }
                Err(e) => {
                    eprintln!("[fetch] {} 失败: {e}", spec.id);
                    errors.insert(spec.id.into(), Value::String(e));
                }
            }
        }
    }

    let vals_catalog = if want_vals && (!index_records.is_empty() || !bench_entries_by_dim.is_empty()) {
        let pub_max = published_dates.iter().max().map(String::as_str).unwrap_or("");
        Some(build_vals_catalog(&index_records, &bench_entries_by_dim, &updated_at, pub_max))
    } else {
        None
    };

    (rankings, vals_catalog, errors)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn html_escape(s: &str) -> String {
        s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
    }

    fn rsc_html(stream: &str) -> String {
        format!("<script>self.__next_f.push([1,{}])</script>", serde_json::to_string(stream).unwrap())
    }

    #[test]
    fn vals_and_seal_parsers_and_isolation() {
        let mut idx_rows = vec![json!([0, {
            "model": [0, "Claude Fable 5.2"],
            "company": [0, "Anthropic"],
            "accuracy": [0, "70.06"],
            "position": [0, 1],
            "slug": [0, "anthropic_claude-fable-5-2"],
            "cost": [0, 17.9],
            "latency": [0, 2600],
            "sections": [1, [
                [0, {"label": [0, "Coding"], "score": [0, 78.1]}],
                [0, {"label": [0, "Finance"], "score": [0, 73.4]}]
            ]]
        }])];
        for i in 0..5 {
            idx_rows.push(json!([0, {
                "model": [0, format!("Model {i}")],
                "company": [0, "Org"],
                "accuracy": [0, format!("{}", 60 - i)],
                "position": [0, i + 2],
                "slug": [0, format!("org_model-{i}")],
                "sections": [1, []]
            }]));
        }
        let idx_payload = json!({"graphDate": [0, "2026-12-02"], "regularLeaderboardItems": [1, idx_rows]});
        let lcb_payload = json!({
            "graphDate": [0, "2026-09-01"],
            "benchmarkView": [0, {
                "metadata": [0, {"updated": [0, "2026-09-01"]}],
                "tasks": [0, {"overall": [0, {
                    "anthropic/claude-fable-5-2": [0, {"accuracy": [0, 91.2], "stderr": [0, 0.8], "latency": [0, 42.0], "cost_per_test": [0, 0.25]}],
                    "zai/glm-5.3": [0, {"accuracy": [0, 82.4], "stderr": [0, 1.1], "latency": [0, 18.0], "cost_per_test": [0, 0.04]}],
                    "openai/m3": [0, {"accuracy": [0, 75.0]}],
                    "google/m4": [0, {"accuracy": [0, 74.0]}],
                    "deepseek/m5": [0, {"accuracy": [0, 73.0]}]
                }]}]
            }]
        });
        let idx_html = format!(r#"<astro-island props="{}"></astro-island>"#, html_escape(&idx_payload.to_string()));
        let lcb_html = format!(r#"<astro-island props="{}"></astro-island>"#, html_escape(&lcb_payload.to_string()));
        let mut seal_rows = vec![json!({"model":"GLM 5.3 (mini-swe-agent) max","rank":1,"score":62.5,"confidenceInterval_upper":2.1,"company":"zai","createdAt":"2026-12-01T00:00:00Z","deprecated":false})];
        for i in 0..5 {
            seal_rows.push(json!({"model": format!("M{i}"), "rank": i + 2, "score": 50 - i, "company": "Org", "createdAt": "2026-11-30T00:00:00Z", "deprecated": false}));
        }
        let seal_page = rsc_html(&format!("prefix {} suffix", Value::Array(seal_rows)));

        let dir = std::env::temp_dir().join(format!("xy-code-replay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("idx.html"), idx_html).unwrap();
        fs::write(dir.join("lcb.html"), lcb_html).unwrap();
        fs::write(dir.join("seal.html"), seal_page).unwrap();
        let mut pages = Map::new();
        pages.insert(VALS_INDEX_URL.into(), json!({"file": "idx.html"}));
        pages.insert("https://www.vals.ai/benchmarks/lcb".into(), json!({"file": "lcb.html"}));
        pages.insert("https://scale.com/leaderboard/swe_bench_pro_public_v2".into(), json!({"file": "seal.html"}));
        let index = json!({"now": 1796284800, "pages": pages});
        fs::write(dir.join("index.json"), index.to_string()).unwrap();

        let net = Net::new(Some(&dir));
        let (ranks, catalog, errs) = fetch_code_and_aggregator_rankings(&net, None);
        assert!(ranks.contains_key("vals__index"));
        assert!(ranks.contains_key("livecodebench"));
        assert!(ranks.contains_key("seal__swe_bench_pro"));
        assert_eq!(ranks["livecodebench"]["items"][0]["model"], "Claude Fable 5.2");
        assert_eq!(ranks["livecodebench"]["items"][1]["org"], "Z.ai");
        assert!(errs.contains_key("vals__swebench"));
        assert!(catalog.unwrap()["models"].as_array().unwrap().len() >= 6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn code_empty_and_missing_fields() {
        assert!(parse_vals_index_html("", "2026-12-03 00:00:00").is_err());
        assert!(parse_vals_benchmark_html("<html></html>", &VALS_BENCHMARK_SPECS[0], "2026-12-03 00:00:00", &HashMap::new()).is_err());
        assert!(parse_scale_seal_stream("no json", &SEAL_BENCHMARK_SPECS[0], "2026-12-03 00:00:00").is_err());
        let empty_cat = build_vals_catalog(&[], &[], "2026-12-03 00:00:00", "");
        assert_eq!(empty_cat["models"], json!([]));
    }
}
