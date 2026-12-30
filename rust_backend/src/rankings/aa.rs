//! Artificial Analysis leaderboards, capability boards and model catalogue (`ai_fetcher.py`).
use super::{as_py_num, first_truthy_or, is_py_int, is_py_num, py_round_val};
use crate::{fetch::{rsc_arrays, Net}, py};
use serde_json::{json, Map, Value};

pub const AA_MODELS_URL: &str = "https://artificialanalysis.ai/leaderboards/models";
pub const AA_CODING_AGENT_URL: &str = "https://artificialanalysis.ai/agents/coding-agents";
pub const AA_CYBER_INDEX_URL: &str = "https://artificialanalysis.ai/evaluations/artificial-analysis-cyber-index";

#[derive(Clone, Copy)]
pub enum Scale { Percent, Elo, EloRaw }

impl Scale {
    fn unit(self) -> &'static str {
        match self { Self::Percent => "%", Self::Elo | Self::EloRaw => "Elo" }
    }
}

pub struct CapDim {
    pub key: &'static str,
    pub fields: &'static [&'static str],
    pub label: &'static str,
    pub english: &'static str,
    pub scale: Scale,
    pub desc: &'static str,
}

pub const AA_CAP_DIMS: &[CapDim] = &[
    CapDim { key: "frontiercode", fields: &["frontiercode-2-0"], label: "仓库工程代码", english: "FrontierCode 2.0", scale: Scale::Percent,
        desc: "AA v5 私有真实开源仓库工程任务，以维护者可合并标准自动评测。" },
    CapDim { key: "terminal", fields: &["terminalbench-4-0"], label: "终端编码智能体", english: "Terminal-Bench 4.0", scale: Scale::Percent,
        desc: "Terminal-Bench 4.0：在真实终端环境里完成多步编码运维任务的成功率（不与旧 2.1 混池）。" },
    CapDim { key: "briefcase", fields: &["aa-briefcase"], label: "职场交付 (Briefcase)", english: "AA-Briefcase", scale: Scale::EloRaw,
        desc: "AA v5 知识工作交付物盲测 Elo，衡量金融/法律/咨询复杂分析与交付能力。" },
    CapDim { key: "automation", fields: &["automationbench-aa"], label: "流程自动化", english: "AutomationBench-AA", scale: Scale::Percent,
        desc: "AA v5 多步骤工作流与工具调用企业自动化任务完成率。" },
    CapDim { key: "gdppdf", fields: &["gdp-pdf"], label: "PDF 文档实操", english: "GDP.pdf", scale: Scale::Percent,
        desc: "AA v5 复杂长篇 PDF 跨页核验、提炼与专业交付准确率。" },
    CapDim { key: "termsci", fields: &["terminal-bench-science"], label: "科研终端智能体", english: "Terminal-Bench-Science", scale: Scale::Percent,
        desc: "AA v5 终端环境下的科学计算、实验数据处理与科研代理能力。" },
    CapDim { key: "critpt", fields: &["critpt-v2-hard"], label: "前沿科学 (CritPt v2)", english: "CritPt v2 (Hard)", scale: Scale::Percent,
        desc: "AA v5 启用代码工具的 CritPt v2 高难私有科学推理子集（不与旧版混池）。" },
    CapDim { key: "hle", fields: &["hle-diamond"], label: "人类终极考试 (Diamond)", english: "HLE-Diamond", scale: Scale::Percent,
        desc: "AA v5 HLE 精炼 1000 题集，推理与知识均衡（不与全量旧版混池）。" },
    CapDim { key: "omni", fields: &["omniscience-accuracy", "omniscienceAccuracy"], label: "知识准确率", english: "AA-Omniscience v1.1", scale: Scale::Percent,
        desc: "AA v5 知识问答准确率（不含幻觉惩罚项，已剔除饱和公开题）。" },
    CapDim { key: "gdpval", fields: &["gdpval-aa-normalized", "gdpvalNormalized"], label: "经典交付 (GDPval)", english: "GDPval-AA", scale: Scale::Elo,
        desc: "经典真实世界白领交付物盲测 Elo（供历史模型对照，已修复负 Elo 标度）。" },
    CapDim { key: "scicode", fields: &["scicode"], label: "科研编程", english: "SciCode", scale: Scale::Percent,
        desc: "把科研问题转成可执行代码并复现数值结果，偏科学与工程计算。" },
    CapDim { key: "lcr", fields: &["artificial-analysis-long-context-reasoning", "lcr"], label: "长上下文推理", english: "AA-LCR", scale: Scale::Percent,
        desc: "AA-LCR：长文档中跨段落定位、聚合与推理的能力。" },
    CapDim { key: "gpqa", fields: &["gpqa-diamond", "gpqa"], label: "科学推理 (GPQA)", english: "GPQA Diamond", scale: Scale::Percent,
        desc: "GPQA Diamond：研究生水平的生物/物理/化学题。" },
];

pub fn fetch_aa_rows(net: &Net) -> Result<Vec<Value>, String> {
    let stream = net.rsc_stream(AA_MODELS_URL, 30).map_err(|e| e.message)?;
    let rows = rsc_arrays(&stream, "intelligenceIndex");
    if rows.len() < 10 {
        return Err("AA 页面 rows 解析过少（可能改版）".into());
    }
    Ok(rows)
}

pub fn fetch_aa_index(rows: &[Value]) -> Result<Vec<Value>, String> {
    let mut live: Vec<&Value> = rows
        .iter()
        .filter(|m| m.is_object() && !py::truthy(&m["deprecated"]) && is_py_num(&m["intelligenceIndex"]))
        .collect();
    live.sort_by(|a, b| {
        let va = as_py_num(&a["intelligenceIndex"]).unwrap_or(f64::NEG_INFINITY);
        let vb = as_py_num(&b["intelligenceIndex"]).unwrap_or(f64::NEG_INFINITY);
        vb.total_cmp(&va)
    });
    let out: Vec<Value> = live
        .into_iter()
        .take(100)
        .enumerate()
        .map(|(i, m)| {
            json!({
                "rank": i + 1,
                "model": first_truthy_or(&[&m["shortName"], &m["name"]], json!("--")),
                "org": first_truthy_or(&[&m["modelCreatorName"]], json!("--")),
                "score": py_round_val(&m["intelligenceIndex"], 1),
                "thinking": if py::truthy(&m["isReasoning"]) { "深度思考" } else { "-" },
                "license": if py::truthy(&m["isOpenWeights"]) { "开源" } else { "闭源" },
                "badge": if i == 0 { "综合能力第一" } else { "" },
            })
        })
        .collect();
    if out.len() < 10 {
        return Err("AA 页面 rows 解析过少（可能改版）".into());
    }
    Ok(out)
}

/// Checks `model["scores"][field]` first when key exists in `scores`, otherwise top-level `model[field]`.
fn get_aa_metric(model: &Value, fields: &[&str]) -> Option<f64> {
    let scores = model.get("scores").and_then(Value::as_object);
    for &f in fields {
        let v = match scores {
            Some(s) if s.contains_key(f) => &s[f],
            _ => &model[f],
        };
        if let Some(n) = as_py_num(v).filter(|n| n.is_finite()) {
            return Some(n);
        }
    }
    None
}

pub fn aa_cap_value(scale: Scale, raw: f64) -> Value {
    match scale {
        Scale::EloRaw => json!(raw.round_ties_even() as i64),
        Scale::Elo => {
            let v = if raw > 0.0 && raw <= 10.0 { raw * 2000.0 + 500.0 } else { raw };
            json!(v.round_ties_even() as i64)
        }
        Scale::Percent => json!(if raw <= 1.0 { py::round(raw * 100.0, 1) } else { py::round(raw, 1) }),
    }
}

pub fn capability_boards(rows: &[Value], today: &str) -> Map<String, Value> {
    let live: Vec<&Value> = rows.iter().filter(|m| m.is_object() && !py::truthy(&m["deprecated"])).collect();
    let mut out = Map::new();
    for dim in AA_CAP_DIMS {
        let mut scored: Vec<(&Value, f64)> = live
            .iter()
            .filter_map(|&m| get_aa_metric(m, dim.fields).map(|v| (m, v)))
            .collect();
        if scored.len() < 10 {
            eprintln!("[fetch] 能力维度 {} 有值条目过少（{}），跳过", dim.key, scored.len());
            continue;
        }
        scored.sort_by(|a, b| b.1.total_cmp(&a.1));
        let items: Vec<Value> = scored
            .into_iter()
            .take(100)
            .enumerate()
            .map(|(i, (m, val))| {
                json!({
                    "rank": i + 1,
                    "model": first_truthy_or(&[&m["shortName"], &m["name"]], json!("--")),
                    "org": first_truthy_or(&[&m["modelCreatorName"]], json!("--")),
                    "value": aa_cap_value(dim.scale, val),
                    "unit": dim.scale.unit(),
                    "license": if py::truthy(&m["isOpenWeights"]) { "开源" } else { "闭源" },
                    "badge": if i == 0 { "该维度第一" } else { "" },
                })
            })
            .collect();
        out.insert(
            format!("cap_{}", dim.key),
            json!({
                "name": format!("能力榜 · {}", dim.label),
                "benchmark": format!("Artificial Analysis · {}（官方直取）", dim.english),
                "description": dim.desc,
                "updated_at": today,
                "items": items,
                "source": "live",
            }),
        );
    }
    out
}

pub fn build_model_catalog(rows: &[Value], today: &str) -> Value {
    let mut models = Vec::new();
    for m in rows {
        if !m.is_object() || py::truthy(&m["deprecated"]) {
            continue;
        }
        let mut cap = Map::new();
        for dim in AA_CAP_DIMS {
            if let Some(v) = get_aa_metric(m, dim.fields) {
                cap.insert(dim.key.into(), aa_cap_value(dim.scale, v));
            }
        }
        if cap.is_empty() {
            continue;
        }
        let speed = if !m["outputSpeed"].is_null() { &m["outputSpeed"] } else { &m["medianOutputTokensPerSecond"] };
        let ttft = if !m["timeToFirstAnswerToken"].is_null() { &m["timeToFirstAnswerToken"] } else { &m["timeToFirstToken"] };
        let cost_task = &m["intelligenceIndexCostPerTask"];
        let time_task = &m["intelligenceIndexTimePerTask"];
        models.push(json!({
            "name": first_truthy_or(&[&m["shortName"], &m["name"]], json!("--")),
            "org": first_truthy_or(&[&m["modelCreatorName"]], json!("--")),
            "open_weights": py::truthy(&m["isOpenWeights"]),
            "reasoning": py::truthy(&m["isReasoning"]),
            "intelligence": if is_py_num(&m["intelligenceIndex"]) { py_round_val(&m["intelligenceIndex"], 1) } else { Value::Null },
            "context": m.get("contextWindowTokens").cloned().unwrap_or(Value::Null),
            "price_in": m.get("price1mInputTokens").cloned().unwrap_or(Value::Null),
            "price_out": m.get("price1mOutputTokens").cloned().unwrap_or(Value::Null),
            "speed": if is_py_num(speed) { py_round_val(speed, 1) } else { Value::Null },
            "ttft": if is_py_num(ttft) { py_round_val(ttft, 2) } else { Value::Null },
            "cost_per_task": if is_py_num(cost_task) { py_round_val(cost_task, 2) } else { Value::Null },
            "time_per_task": as_py_num(time_task).map_or(Value::Null, |v| json!(v.round_ties_even() as i64)),
            "cap": cap,
        }));
    }
    models.sort_by(|a, b| {
        let va = as_py_num(&a["intelligence"]).unwrap_or(-1e9);
        let vb = as_py_num(&b["intelligence"]).unwrap_or(-1e9);
        vb.total_cmp(&va)
    });
    let dimensions: Vec<Value> = AA_CAP_DIMS
        .iter()
        .map(|d| json!({"key": d.key, "label": d.label, "english": d.english, "unit": d.scale.unit()}))
        .collect();
    json!({"updated_at": today, "dimensions": dimensions, "models": models})
}

fn fmt_duration_sec(sec: &Value) -> String {
    let v = match sec {
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    };
    let Some(v) = v.filter(|v| v.is_finite() && *v >= 0.0) else { return "--".into() };
    if v < 60.0 {
        format!("{}s", v.round_ties_even() as i64)
    } else if v < 3600.0 {
        format!("{:.1}m", v / 60.0)
    } else {
        format!("{:.1}h", v / 3600.0)
    }
}

pub fn parse_aa_coding_agent_rows(rows: &[Value]) -> Vec<Value> {
    let mut live: Vec<&Value> = rows
        .iter()
        .filter(|r| r.is_object() && !py::truthy(&r["isUnavailable"]) && is_py_num(&r["indexScore"]))
        .collect();
    live.sort_by(|a, b| {
        let va = as_py_num(&a["indexScore"]).unwrap_or(f64::NEG_INFINITY);
        let vb = as_py_num(&b["indexScore"]).unwrap_or(f64::NEG_INFINITY);
        vb.total_cmp(&va)
    });
    live.into_iter()
        .take(100)
        .enumerate()
        .map(|(i, r)| {
            let creator = r.get("agentCreator").filter(|v| v.is_object()).unwrap_or(&Value::Null);
            let mean = r.get("mean").filter(|v| v.is_object()).unwrap_or(&Value::Null);
            let cost = &mean["costUsd"];
            let wall = &mean["agentWallTimeSec"];
            let evals = if is_py_int(&r["evalCount"]) { r["evalCount"].clone() } else { json!("--") };
            json!({
                "rank": i + 1,
                "model": first_truthy_or(&[&r["displayLabel"], &r["agentName"]], json!("--")),
                "org": first_truthy_or(&[&creator["name"]], json!("--")),
                "score": py::round(as_py_num(&r["indexScore"]).unwrap_or(0.0) * 100.0, 1),
                "cost": as_py_num(cost).map_or_else(|| "--".into(), |c| format!("${c:.2}")),
                "time": if is_py_num(wall) { fmt_duration_sec(wall) } else { "--".into() },
                "evals": evals,
                "badge": if i == 0 { "编程 Agent 第一" } else { "" },
            })
        })
        .collect()
}

pub fn parse_aa_cyber_rows(rows: &[Value]) -> Vec<Value> {
    let mut live: Vec<&Value> = rows
        .iter()
        .filter(|r| r.is_object() && !py::truthy(&r["deprecated"]) && is_py_num(&r["cyberIndex"]))
        .collect();
    live.sort_by(|a, b| {
        let va = as_py_num(&a["cyberIndex"]).unwrap_or(f64::NEG_INFINITY);
        let vb = as_py_num(&b["cyberIndex"]).unwrap_or(f64::NEG_INFINITY);
        vb.total_cmp(&va)
    });
    live.into_iter()
        .take(100)
        .enumerate()
        .map(|(i, r)| {
            let creator = r.get("creator").filter(|v| v.is_object()).unwrap_or(&Value::Null);
            json!({
                "rank": i + 1,
                "model": first_truthy_or(&[&r["shortName"], &r["name"]], json!("--")),
                "org": first_truthy_or(&[&creator["name"], &r["modelCreatorName"]], json!("--")),
                "score": py::round(as_py_num(&r["cyberIndex"]).unwrap_or(0.0), 1),
                "thinking": if py::truthy(&r["isReasoning"]) { "深度思考" } else { "-" },
                "license": if py::truthy(&r["isOpenWeights"]) { "开源" } else { "闭源" },
                "badge": if i == 0 { "网络攻防第一" } else { "" },
            })
        })
        .collect()
}

pub fn fetch_aa_extra_boards(net: &Net, today: &str) -> Map<String, Value> {
    let mut boards = Map::new();
    match net.rsc_stream(AA_CODING_AGENT_URL, 25) {
        Ok(stream) => {
            let items = parse_aa_coding_agent_rows(&rsc_arrays(&stream, "indexScore"));
            if items.len() >= 5 {
                boards.insert("aa_coding_agent".into(), json!({
                    "name": "AA 编程 Agent 榜",
                    "benchmark": "Artificial Analysis Coding Agent Index（官方直取）",
                    "description": "端到端软件工程 Agent（Claude Code / Codex / Devin 等）真实仓库修 Bug、实现与问答综合通过率及成本耗时。",
                    "updated_at": today,
                    "items": items,
                    "source": "live",
                }));
            }
        }
        Err(e) => eprintln!("[fetch] AA 编程 Agent 榜失败: {e}"),
    }
    match net.rsc_stream(AA_CYBER_INDEX_URL, 25) {
        Ok(stream) => {
            let items = parse_aa_cyber_rows(&rsc_arrays(&stream, "cyberIndex"));
            if items.len() >= 5 {
                boards.insert("aa_cyber".into(), json!({
                    "name": "AA 网络安全榜",
                    "benchmark": "Artificial Analysis Cyber Index（官方直取）",
                    "description": "面向网络安全攻防与代码仓库漏洞发现/复现/安全修复的智能体专项评估指数。",
                    "updated_at": today,
                    "items": items,
                    "source": "live",
                }));
            }
        }
        Err(e) => eprintln!("[fetch] AA 网络安全榜失败: {e}"),
    }
    boards
}

pub fn aa_index_board(items: Vec<Value>, today: &str) -> Value {
    json!({
        "name": "AA 智能指数榜",
        "benchmark": "Artificial Analysis Intelligence Index v5.0.1（官方直取）",
        "description": "AA v5.0.1 综合智能指数（60% 私有集，涵盖代码/科学/知识工作/通用推理四大支柱，取前 100）。",
        "updated_at": today,
        "items": items,
        "source": "live",
    })
}

pub fn fetch_aa_source(net: &Net) -> Result<(Map<String, Value>, Value), String> {
    let today = net.today();
    let rows = fetch_aa_rows(net)?;
    let mut rankings = Map::new();
    rankings.insert("aa_index".into(), aa_index_board(fetch_aa_index(&rows)?, &today));
    rankings.extend(capability_boards(&rows, &today));
    rankings.extend(fetch_aa_extra_boards(net, &today));
    Ok((rankings, build_model_catalog(&rows, &today)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aa_v5_scores_no_mixing_and_metrics() {
        let sample_rows = vec![
            json!({
                "name": "Model-v5",
                "shortName": "Model v5",
                "deprecated": false,
                "isReasoning": true,
                "isOpenWeights": false,
                "intelligenceIndex": 64.56,
                "outputSpeed": 112.4,
                "timeToFirstAnswerToken": 23.9,
                "intelligenceIndexCostPerTask": 9.08,
                "intelligenceIndexTimePerTask": 889.1,
                "scores": {
                    "frontiercode-2-0": 0.488,
                    "terminalbench-4-0": 0.596,
                    "aa-briefcase": 1784.66,
                    "automationbench-aa": 0.764,
                    "gdp-pdf": 0.242,
                    "terminal-bench-science": 0.733,
                    "critpt-v2-hard": 0.765,
                    "hle-diamond": 0.802,
                    "omniscience-accuracy": 0.791,
                    "gdpval-aa-normalized": 1820.5,
                    "scicode": 0.62,
                    "artificial-analysis-long-context-reasoning": 0.88,
                    "gpqa-diamond": 0.92
                }
            }),
            json!({
                "name": "Model-Legacy",
                "shortName": "Model Legacy",
                "deprecated": false,
                "isReasoning": false,
                "isOpenWeights": true,
                "intelligenceIndex": 32.0,
                "medianOutputTokensPerSecond": 45.0,
                "gdpvalNormalized": 0.60,
                "scores": {
                    "terminalbench-2-1": 0.884,
                    "humanitys-last-exam": 0.65,
                    "critpt": 0.70,
                    "gdpval-aa-normalized": -402.49
                },
                "scicode": 0.35,
                "lcr": 0.50,
                "gpqa": 0.55,
                "omniscienceAccuracy": 0.50
            }),
        ];
        let catalog = build_model_catalog(&sample_rows, "2026-11-17");
        let models = catalog["models"].as_array().unwrap();
        assert_eq!(models.len(), 2);

        let m_v5 = models.iter().find(|m| m["name"] == "Model v5").unwrap();
        assert_eq!(m_v5["speed"], json!(112.4));
        assert_eq!(m_v5["ttft"], json!(23.9));
        assert_eq!(m_v5["cost_per_task"], json!(9.08));
        assert_eq!(m_v5["time_per_task"], json!(889));
        assert_eq!(m_v5["cap"]["frontiercode"], json!(48.8));
        assert_eq!(m_v5["cap"]["terminal"], json!(59.6));
        assert_eq!(m_v5["cap"]["briefcase"], json!(1785));
        assert_eq!(m_v5["cap"]["automation"], json!(76.4));
        assert_eq!(m_v5["cap"]["gdppdf"], json!(24.2));
        assert_eq!(m_v5["cap"]["termsci"], json!(73.3));
        assert_eq!(m_v5["cap"]["critpt"], json!(76.5));
        assert_eq!(m_v5["cap"]["hle"], json!(80.2));
        assert_eq!(m_v5["cap"]["omni"], json!(79.1));
        assert_eq!(m_v5["cap"]["gdpval"], json!(1820));

        let m_leg = models.iter().find(|m| m["name"] == "Model Legacy").unwrap();
        assert_eq!(m_leg["speed"], json!(45.0));
        assert_eq!(m_leg["cap"]["gdpval"], json!(-402));
        assert!(m_leg["cap"].get("terminal").is_none());
        assert!(m_leg["cap"].get("hle").is_none());
        assert!(m_leg["cap"].get("critpt").is_none());
    }

    #[test]
    fn aa_cap_value_scaling() {
        assert_eq!(aa_cap_value(Scale::EloRaw, 0.0), json!(0));
        assert_eq!(aa_cap_value(Scale::EloRaw, 1784.66), json!(1785));
        assert_eq!(aa_cap_value(Scale::Elo, 1850.4), json!(1850));
        assert_eq!(aa_cap_value(Scale::Elo, -402.49), json!(-402));
        assert_eq!(aa_cap_value(Scale::Elo, 0.0), json!(0));
        assert_eq!(aa_cap_value(Scale::Elo, 0.70), json!(1900));
        assert_eq!(aa_cap_value(Scale::Percent, 0.854), json!(85.4));
        assert_eq!(aa_cap_value(Scale::Percent, 85.4), json!(85.4));
    }

    #[test]
    fn aa_coding_agent_and_cyber_parsers() {
        let agent_rows = vec![
            json!("ignored_non_dict"),
            json!({
                "displayLabel": "Claude Code - Fable 5.2",
                "agentCreator": {"name": "Anthropic"},
                "indexScore": 0.582,
                "evalCount": 3,
                "mean": {"costUsd": 7.506, "agentWallTimeSec": 1878.9}
            }),
            json!({
                "displayLabel": "Unavailable Agent",
                "isUnavailable": true,
                "indexScore": 0.99
            }),
        ];
        let agents = parse_aa_coding_agent_rows(&agent_rows);
        assert_eq!(agents.len(), 1);
        assert_eq!(agents[0]["score"], json!(58.2));
        assert_eq!(agents[0]["cost"], json!("$7.51"));
        assert_eq!(agents[0]["time"], json!("31.3m"));
        assert_eq!(agents[0]["badge"], json!("编程 Agent 第一"));

        let cyber_rows = vec![
            json!({
                "shortName": "Model Cyber",
                "creator": {"name": "OpenAI"},
                "cyberIndex": 68.66,
                "isReasoning": true,
                "isOpenWeights": false,
                "deprecated": false
            }),
            json!({"shortName": "Deprecated", "cyberIndex": 99.0, "deprecated": true}),
        ];
        let cyber = parse_aa_cyber_rows(&cyber_rows);
        assert_eq!(cyber.len(), 1);
        assert_eq!(cyber[0]["score"], json!(68.7));
        assert_eq!(cyber[0]["license"], json!("闭源"));
        assert_eq!(cyber[0]["thinking"], json!("深度思考"));
    }

    #[test]
    fn aa_empty_and_missing_fields() {
        assert!(fetch_aa_index(&[]).is_err());
        assert!(capability_boards(&[], "2026-12-01").is_empty());
        assert_eq!(build_model_catalog(&[json!({}), json!({"deprecated": true})], "2026-12-01")["models"], json!([]));
        assert!(parse_aa_coding_agent_rows(&[]).is_empty());
        assert!(parse_aa_cyber_rows(&[]).is_empty());
    }
}
