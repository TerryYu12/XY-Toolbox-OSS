//! LiveBench public release CSV / categories / modelLinks fetcher (`ai_fetcher.py`).
use super::{py_title, slug_key};
use crate::{fetch::Net, py};
use regex::Regex;
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
};

pub const LIVEBENCH_REPO: &str = "https://raw.githubusercontent.com/LiveBench/livebench.github.io/main";
pub const LIVEBENCH_APP_URL: &str = "https://raw.githubusercontent.com/LiveBench/livebench.github.io/main/src/App.js";
pub const LIVEBENCH_MODEL_LINKS_URL: &str = "https://raw.githubusercontent.com/LiveBench/livebench.github.io/main/src/Table/modelLinks.js";

#[derive(Default)]
struct ModelMeta {
    display_name: String,
    organization: String,
    openweight: String,
    reasoner: String,
}

fn js_model_link_map(source: &str) -> HashMap<String, ModelMeta> {
    static ENTRY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"["']([^"']+)["']\s*:\s*\{([^{}]*)\}"#).unwrap());
    static DISPLAY_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bdisplayName\s*:\s*(?:"([^"]*)"|'([^']*)'|(true|false))"#).unwrap());
    static ORG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\borganization\s*:\s*(?:"([^"]*)"|'([^']*)'|(true|false))"#).unwrap());
    static OPEN_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\bopenweight\s*:\s*(?:"([^"]*)"|'([^']*)'|(true|false))"#).unwrap());
    static REASON_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\breasoner\s*:\s*(?:"([^"]*)"|'([^']*)'|(true|false))"#).unwrap());

    let grab = |re: &Regex, body: &str| -> String {
        re.captures(body)
            .and_then(|c| c.get(1).or_else(|| c.get(2)).or_else(|| c.get(3)))
            .map(|m| m.as_str().to_owned())
            .unwrap_or_default()
    };

    let mut out = HashMap::new();
    for cap in ENTRY_RE.captures_iter(source) {
        let model_id = cap[1].to_owned();
        let body = &cap[2];
        out.insert(model_id, ModelMeta {
            display_name: grab(&DISPLAY_RE, body),
            organization: grab(&ORG_RE, body),
            openweight: grab(&OPEN_RE, body),
            reasoner: grab(&REASON_RE, body),
        });
    }
    out
}

fn parse_releases(manifest: &str) -> Option<String> {
    static DATE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"['"](20\d{2}-\d{2}-\d{2})['"]"#).unwrap());
    static BLOCK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?s)RELEASES\s*=\s*\[(.*?)\]"#).unwrap());
    static QUOTED_DATE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#""(20\d{2}-\d{2}-\d{2})""#).unwrap());

    let releases: BTreeSet<String> = DATE_RE.captures_iter(manifest).map(|c| c[1].to_owned()).collect();
    if let Some(last) = releases.into_iter().next_back() {
        return Some(last);
    }
    let block = BLOCK_RE.captures(manifest)?;
    QUOTED_DATE_RE.captures_iter(&block[1]).map(|c| c[1].to_owned()).last()
}

/// Parses RFC-4180 CSV into `Vec<HashMap<String, String>>`, matching `csv.DictReader`.
fn parse_csv_dicts(text: &str) -> Vec<HashMap<String, String>> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut field = String::new();
    let mut in_quotes = false;
    let mut chars = text.chars().peekable();

    while let Some(c) = chars.next() {
        if in_quotes {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    in_quotes = false;
                }
            } else {
                field.push(c);
            }
        } else {
            match c {
                '"' if field.is_empty() => in_quotes = true,
                ',' => {
                    row.push(std::mem::take(&mut field));
                }
                '\r' => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                '\n' => {
                    row.push(std::mem::take(&mut field));
                    rows.push(std::mem::take(&mut row));
                }
                _ => field.push(c),
            }
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }

    let mut it = rows.into_iter();
    let Some(headers) = it.next() else { return Vec::new() };
    let mut out = Vec::new();
    for values in it {
        if values.len() == 1 && values[0].is_empty() {
            continue;
        }
        let mut map = HashMap::with_capacity(headers.len());
        for (i, h) in headers.iter().enumerate() {
            let val = values.get(i).cloned().unwrap_or_default();
            map.insert(h.clone(), val);
        }
        out.push(map);
    }
    out
}

pub fn fetch_livebench_source(net: &Net) -> Result<(Map<String, Value>, Value), String> {
    let manifest = net.text(LIVEBENCH_APP_URL, 25).map_err(|e| e.message)?;
    let release = parse_releases(&manifest).ok_or("LiveBench release 清单缺失或格式变化")?;
    let token = release.replace('-', "_");
    let raw_base = format!("{LIVEBENCH_REPO}/public");
    let table_text = net.text(&format!("{raw_base}/table_{token}.csv"), 30).map_err(|e| e.message)?;
    let categories_text = net.text(&format!("{raw_base}/categories_{token}.json"), 25).map_err(|e| e.message)?;

    let rows = parse_csv_dicts(&table_text);
    let categories_val: Value = serde_json::from_str(&categories_text).map_err(|e| e.to_string())?;
    let Some(categories) = categories_val.as_object() else {
        return Err("LiveBench 数据行数或类别不足".into());
    };
    if rows.len() < 10 || categories.len() < 3 {
        return Err("LiveBench 数据行数或类别不足".into());
    }

    let links = match net.text(LIVEBENCH_MODEL_LINKS_URL, 25) {
        Ok(text) => js_model_link_map(&text),
        Err(e) => {
            eprintln!("[fetch] LiveBench 模型信息抓取失败，使用模型 ID: {e}");
            HashMap::new()
        }
    };

    let category_list: Vec<(&str, Vec<&str>)> = categories
        .iter()
        .map(|(cat, tasks)| {
            let task_names = tasks.as_array().into_iter().flatten().filter_map(Value::as_str).collect();
            (cat.as_str(), task_names)
        })
        .collect();

    let mut data = Vec::new();
    for row in &rows {
        let model_id = row.get("model").map(|s| s.trim()).unwrap_or("");
        if model_id.is_empty() {
            continue;
        }
        let mut cap = Map::new();
        let mut category_values = Vec::new();
        for (category, tasks) in &category_list {
            let mut values = Vec::new();
            for task in tasks {
                if let Some(raw) = row.get(*task) {
                    if let Ok(v) = raw.trim().parse::<f64>() {
                        if v.is_finite() {
                            values.push(v);
                        }
                    }
                }
            }
            if !values.is_empty() {
                let avg = values.iter().sum::<f64>() / values.len() as f64;
                cap.insert(slug_key(category), json!(py::round(avg, 2)));
                category_values.push(avg);
            }
        }
        if cap.is_empty() {
            continue;
        }
        let meta = links.get(model_id);
        let overall = category_values.iter().sum::<f64>() / category_values.len() as f64;
        let name = meta
            .map(|m| m.display_name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(model_id)
            .to_owned();
        let org = meta
            .map(|m| m.organization.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| py_title(model_id.split('-').next().unwrap_or("")));
        let open_weights = meta.is_some_and(|m| m.openweight.eq_ignore_ascii_case("true"));
        let reasoning = meta.is_some_and(|m| m.reasoner.eq_ignore_ascii_case("true"));
        data.push(json!({
            "id": model_id,
            "name": name,
            "org": org,
            "open_weights": open_weights,
            "reasoning": reasoning,
            "overall": py::round(overall, 2),
            "cap": cap,
        }));
    }

    if data.len() < 10 {
        return Err("LiveBench 有效模型不足".into());
    }
    data.sort_by(|a, b| {
        let oa = a["overall"].as_f64().unwrap_or(0.0);
        let ob = b["overall"].as_f64().unwrap_or(0.0);
        ob.total_cmp(&oa).then_with(|| {
            a["name"].as_str().unwrap_or("").to_lowercase().cmp(&b["name"].as_str().unwrap_or("").to_lowercase())
        })
    });

    let updated_at = net.stamp();
    let dimensions: Vec<Value> = category_list
        .iter()
        .map(|(cat, _)| {
            let label = if *cat == "IF" { "Instruction Following" } else { *cat };
            json!({"key": slug_key(cat), "label": label, "english": cat, "unit": "%"})
        })
        .collect();

    let mut rankings = Map::new();
    let overall_items: Vec<Value> = data
        .iter()
        .enumerate()
        .map(|(i, m)| {
            json!({
                "rank": i + 1,
                "model": m["name"],
                "org": m["org"],
                "score": m["overall"],
                "value": m["overall"],
                "unit": "%",
                "open_weights": m["open_weights"],
                "reasoning": m["reasoning"],
                "published_at": release,
                "badge": if i == 0 { "LiveBench 综合第一" } else { "" },
            })
        })
        .collect();
    rankings.insert("livebench__overall".into(), json!({
        "name": "LiveBench · 综合",
        "benchmark": format!("LiveBench {release} · 七类平均分"),
        "subnav_name": "综合",
        "description": "总分按官方页面算法先算类别均分，再对有分的类别取平均。",
        "updated_at": updated_at,
        "published_at": release,
        "source": "live",
        "source_id": "livebench",
        "items": overall_items,
    }));

    for dim in &dimensions {
        let dim_key = dim["key"].as_str().unwrap_or("");
        let dim_label = dim["label"].as_str().unwrap_or("");
        let dim_eng = dim["english"].as_str().unwrap_or("");
        let mut scored: Vec<(f64, &Value)> = data
            .iter()
            .filter_map(|m| m["cap"].get(dim_key).and_then(Value::as_f64).map(|v| (v, m)))
            .collect();
        scored.sort_by(|a, b| b.0.total_cmp(&a.0));
        let items: Vec<Value> = scored
            .into_iter()
            .enumerate()
            .map(|(i, (val, m))| {
                json!({
                    "rank": i + 1,
                    "model": m["name"],
                    "org": m["org"],
                    "score": val,
                    "value": val,
                    "unit": "%",
                    "open_weights": m["open_weights"],
                    "reasoning": m["reasoning"],
                    "published_at": release,
                    "badge": if i == 0 { "该类第一" } else { "" },
                })
            })
            .collect();
        rankings.insert(format!("livebench__{dim_key}"), json!({
            "name": format!("LiveBench · {dim_label}"),
            "subnav_name": dim_label,
            "benchmark": format!("LiveBench {release} · {dim_eng}"),
            "description": "该类分数为有成绩子任务的算术平均值，范围 0–100。",
            "updated_at": updated_at,
            "published_at": release,
            "source": "live",
            "source_id": "livebench",
            "items": items,
        }));
    }

    let catalog = json!({
        "updated_at": updated_at,
        "published_at": release,
        "dimensions": dimensions,
        "models": data,
    });
    Ok((rankings, catalog))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn livebench_release_and_links_parsing() {
        let app_js = r#"
        const [selectedDate, setSelectedDate] = useState('2026-06-25');
        setSelectedDate('2024-06-24');
        setSelectedDate('2024-11-25');
        setSelectedDate('2026-01-08');
        setSelectedDate('2026-06-25');
        "#;
        assert_eq!(parse_releases(app_js).as_deref(), Some("2026-06-25"));
        assert_eq!(parse_releases("no dates here"), None);

        let links_js = r#"
        export const links = {
            "gpt-5": { displayName: "GPT-5", organization: 'OpenAI', openweight: false, reasoner: true },
        };
        "#;
        let map = js_model_link_map(links_js);
        assert_eq!(map["gpt-5"].display_name, "GPT-5");
        assert_eq!(map["gpt-5"].organization, "OpenAI");
        assert_eq!(map["gpt-5"].reasoner, "true");
    }

    #[test]
    fn livebench_fetch_from_replay_and_empty_inputs() {
        let dir = std::env::temp_dir().join(format!("xy-lb-replay-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let mut csv = String::from("\u{feff}model,t1,t2,t3\n");
        for i in 0..10 {
            csv.push_str(&format!("acme-m{i},{},{},{}\n", 80 + i, 70 + i, 60 + i));
        }
        fs::write(dir.join("app.js"), "useState('2026-06-25')").unwrap();
        fs::write(dir.join("table.csv"), csv).unwrap();
        fs::write(dir.join("cats.json"), r#"{"Reasoning":["t1"],"Coding":["t2"],"IF":["t3"]}"#).unwrap();
        fs::write(dir.join("links.js"), r#"{ "acme-m9": { displayName: "Acme M9", organization: "Acme", openweight: true, reasoner: true } }"#).unwrap();
        let mut pages = Map::new();
        pages.insert(LIVEBENCH_APP_URL.into(), json!({"file": "app.js"}));
        pages.insert(format!("{LIVEBENCH_REPO}/public/table_2026_06_25.csv"), json!({"file": "table.csv"}));
        pages.insert(format!("{LIVEBENCH_REPO}/public/categories_2026_06_25.json"), json!({"file": "cats.json"}));
        pages.insert(LIVEBENCH_MODEL_LINKS_URL.into(), json!({"file": "links.js"}));
        let index = json!({"now": 1796284800, "pages": pages});
        fs::write(dir.join("index.json"), index.to_string()).unwrap();

        let net = Net::new(Some(&dir));
        let (ranks, cat) = fetch_livebench_source(&net).unwrap();
        assert_eq!(ranks["livebench__overall"]["items"][0]["model"], "Acme M9");
        assert_eq!(ranks["livebench__if"]["subnav_name"], "Instruction Following");
        assert_eq!(cat["models"].as_array().unwrap().len(), 10);
        assert!(parse_csv_dicts("").is_empty());

        let _ = fs::remove_dir_all(&dir);
    }
}
