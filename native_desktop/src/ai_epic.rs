//! Pure view-model builders and SVG radar geometry for Batch 2 redesigned pages
//! (每日要闻, 实时快讯, 模型天梯, 模型对比 + 雷达图, Epic 喜加一).
use crate::{
    dashboard::{now_unix_secs, parse_iso_to_unix},
    AiEpicState, BriefingSection, CompareDimRow, CompareSlotInfo, Entry, EpicGameCard,
    EpicHistoryItem, EpicUpcomingItem, MainWindow, NewsTimelineRow, RadarAxis, RadarDimBadge,
    RadarLegendItem, RankBoardNav, RankPodiumCard, SimpleEntryRef,
};
use slint::{Global, Model, ModelRc, SharedString};
use std::fmt::Write;

const RADAR_W: f64 = 440.0;
const RADAR_H: f64 = 320.0;
const RADAR_CX: f64 = 220.0;
const RADAR_CY: f64 = 160.0;
const RADAR_R: f64 = 92.0;

pub fn sync_all(
    ui: &MainWindow,
    pins: &[Option<Entry>; 5],
    radar_focus_slot: i32,
) {
    sync_briefings(ui);
    sync_news(ui);
    sync_rankings(ui);
    sync_compare(ui, pins, radar_focus_slot);
    sync_epic(ui);
}

// ---------- 1. Briefings (每日要闻) ----------

/// Invisible marks before a section's heading and link, so that long ones and those without text below are told apart from prose.
pub const HEADING: char = '\u{2063}';
pub const LINK: char = '\u{2064}';

pub fn parse_briefing_parts(detail: &str, category: &str) -> (String, Vec<BriefingSection>) {
    let blocks: Vec<&str> = detail
        .split("\n\n")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if blocks.is_empty() {
        return (String::new(), Vec::new());
    }
    if let Some(first) = blocks.iter().position(|b| b.starts_with(HEADING)) {
        let mut sections: Vec<(String, String, Vec<&str>)> = Vec::new();
        for b in &blocks[first..] {
            if let Some(h) = b.strip_prefix(HEADING) {
                sections.push((h.to_owned(), String::new(), Vec::new()));
            } else if let Some(u) = b.strip_prefix(LINK) {
                if let Some(s) = sections.last_mut() {
                    if s.1.is_empty() && crate::pages::web_url(u) {
                        s.1 = u.to_owned();
                    }
                }
            } else if let Some(s) = sections.last_mut() {
                s.2.push(b);
            }
        }
        let sections = sections
            .into_iter()
            .map(|(h, url, body)| BriefingSection {
                category: Default::default(),
                heading: h.into(),
                body: body.join("\n\n").into(),
                url: url.into(),
            })
            .collect();
        return (blocks[..first].join("\n\n"), sections);
    }
    let lead = blocks[0].to_owned();
    let mut sections: Vec<BriefingSection> = Vec::new();
    let cat_palette = ["开源", "工具与 Agent", "行业动态", "模型前沿"];
    let mut i = 1usize;
    let is_short_heading = |s: &str| {
        let n = s.chars().count();
        n <= 44 && !s.ends_with('。') && !s.ends_with('.') && !s.ends_with('！') && !s.ends_with('？')
    };
    while i < blocks.len() {
        let cur = blocks[i];
        let cat = if !category.is_empty() && sections.is_empty() {
            category.to_owned()
        } else {
            cat_palette[sections.len() % cat_palette.len()].to_owned()
        };
        if i + 1 < blocks.len() && is_short_heading(cur) {
            let mut body_parts = Vec::new();
            let mut j = i + 1;
            while j < blocks.len() {
                if j > i + 1 && j + 1 < blocks.len() && is_short_heading(blocks[j]) {
                    break;
                }
                body_parts.push(blocks[j]);
                j += 1;
            }
            sections.push(BriefingSection {
                category: cat.into(),
                heading: cur.into(),
                body: body_parts.join("\n\n").into(),
                url: Default::default(),
            });
            i = j;
        } else {
            sections.push(BriefingSection {
                category: cat.into(),
                heading: format!("要点 {}", sections.len() + 1).into(),
                body: cur.into(),
                url: Default::default(),
            });
            i += 1;
        }
    }
    (lead, sections)
}

pub fn sync_briefings(ui: &MainWindow) {
    let ae = AiEpicState::get(ui);
    if ui.get_page() != 2 {
        return;
    }
    let date = ui.get_panel_subtitle().to_string();
    let key = ui.get_panel_key();
    let badge = ui
        .get_panel_rows()
        .iter()
        .find(|r| r.key == key)
        .map(|r| r.badge.to_string())
        .unwrap_or_default();
    let (lead, sections) = parse_briefing_parts(&ui.get_panel_detail(), &badge);
    let top: Vec<BriefingSection> = sections.iter().take(3).cloned().collect();
    let more: Vec<BriefingSection> = sections.into_iter().skip(3).collect();
    ae.set_briefing_overline(
        if badge.is_empty() {
            "AI DAILY · 每日要闻".to_owned()
        } else {
            format!("AI DAILY · {badge}")
        }
        .into(),
    );
    ae.set_briefing_date(if date.is_empty() { "最新一期".into() } else { date.into() });
    ae.set_briefing_lead(lead.into());
    ae.set_briefing_top_sections(top.as_slice().into());
    ae.set_briefing_more_sections(more.as_slice().into());
}

// ---------- 2. News Feed (实时快讯) ----------

fn extract_time_short(sub: &str) -> (String, String) {
    // Expected subtitle format: "2026-12-20 09:42 · 模拟来源" or "2026-12-20 · RSS"
    let (left, right) = sub
        .split_once(" · ")
        .map(|(l, r)| (l.trim(), r.trim()))
        .unwrap_or((sub.trim(), ""));
    let time_part = left
        .split_whitespace()
        .find(|tok| tok.contains(':') && tok.len() >= 4)
        .map(|tok| tok.chars().take(5).collect::<String>())
        .or_else(|| {
            // Try MM-DD from YYYY-MM-DD
            left.split('-').nth(1).and_then(|m| {
                left.split('-').nth(2).map(|d| format!("{m}-{}", d.chars().take(2).collect::<String>()))
            })
        })
        .unwrap_or_else(|| {
            if left.is_empty() {
                "最新".into()
            } else {
                left.chars().take(8).collect()
            }
        });
    let source = if !right.is_empty() {
        right.to_owned()
    } else if time_part != left {
        left.to_owned()
    } else {
        "AI 快讯".to_owned()
    };
    (time_part, source)
}

fn summarize_news_detail(detail: &str) -> String {
    let first = detail.split("\n\n").next().unwrap_or(detail).trim();
    let mut out: String = first.chars().take(150).collect();
    if first.chars().count() > 150 {
        out.push('…');
    }
    out
}

pub fn build_news_rows(rows: &ModelRc<Entry>, selected_key: &str) -> Vec<NewsTimelineRow> {
    rows.iter()
        .map(|r| {
            let (time_short, src_name) = extract_time_short(&r.sub);
            let badge = r.badge.replace("热门 · ", "");
            let source_meta = if badge.is_empty() || badge == src_name {
                src_name
            } else {
                format!("{src_name} · {badge}")
            };
            let hot = r.badge.contains("热门");
            let has_url = r
                .metrics
                .iter()
                .any(|m| m.key == "url" && !m.value.is_empty());
            NewsTimelineRow {
                key: r.key.clone(),
                title: r.title.clone(),
                time_short: time_short.into(),
                source_meta: source_meta.into(),
                summary: summarize_news_detail(&r.detail).into(),
                hot,
                selected: r.key == selected_key,
                has_url,
                raw_sub: r.sub.clone(),
                raw_detail: r.detail.clone(),
            }
        })
        .collect()
}

pub fn sync_news(ui: &MainWindow) {
    if ui.get_page() != 3 {
        return;
    }
    let rows = build_news_rows(&ui.get_panel_rows(), ui.get_panel_key().as_str());
    AiEpicState::get(ui).set_news_items(rows.as_slice().into());
}

// ---------- 3. Rankings (模型天梯) ----------

fn board_group_name(id: &str, title: &str) -> String {
    if id.starts_with("cap_") {
        return "能力八维".into();
    }
    if matches!(id, "overall" | "coding" | "opensource" | "efficiency") {
        return "热度与性价比".into();
    }
    if let Some((prefix, _)) = title.split_once(" · ") {
        return prefix.trim().to_owned();
    }
    if matches!(
        id,
        "multimodal__vision"
            | "arena__text__coding"
            | "arena__text__math"
            | "arena__text__creative_writing"
            | "multimodal__document"
    ) {
        return "能力专项".into();
    }
    "综合榜单".into()
}

pub fn build_rank_boards(
    names: &ModelRc<SharedString>,
    ids: &ModelRc<SharedString>,
    active_choice: i32,
) -> (Vec<RankBoardNav>, String) {
    let mut out = Vec::new();
    let mut last_group = String::new();
    let mut active_title = "排行榜".to_owned();
    for (idx, name_ss) in names.iter().enumerate() {
        let id_ss = ids.row_data(idx).unwrap_or_default();
        let raw_title = name_ss.to_string();
        let group = board_group_name(id_ss.as_str(), &raw_title);
        let short_title = raw_title
            .split_once(" · ")
            .map(|(_, rhs)| rhs.trim().to_owned())
            .unwrap_or_else(|| raw_title.clone());
        let show_group = group != last_group;
        last_group = group.clone();
        let active = idx as i32 == active_choice;
        if active {
            active_title = raw_title;
        }
        out.push(RankBoardNav {
            idx: idx as i32,
            group: group.into(),
            show_group,
            title: short_title.into(),
            active,
        });
    }
    (out, active_title)
}

pub fn build_rank_podium(podium: &ModelRc<Entry>) -> Vec<RankPodiumCard> {
    let find_rank = |r: i32| podium.iter().find(|e| e.rank == r);
    let mut ordered = Vec::new();
    for want in [2, 1, 3] {
        if let Some(e) = find_rank(want) {
            ordered.push(RankPodiumCard {
                key: e.key,
                title: e.title,
                sub: e.sub,
                badge: e.badge,
                detail: e.detail,
                rank: e.rank,
            });
        }
    }
    ordered
}

pub fn sync_rankings(ui: &MainWindow) {
    if ui.get_page() != 4 {
        return;
    }
    let (boards, active_title) =
        build_rank_boards(&ui.get_board_names(), &ui.get_board_ids(), ui.get_choice());
    let podium = build_rank_podium(&ui.get_podium_rows());
    let ae = AiEpicState::get(ui);
    ae.set_rank_boards(boards.as_slice().into());
    ae.set_rank_active_board(active_title.into());
    ae.set_rank_podium(podium.as_slice().into());
}

// ---------- 4. Model Comparison & Redesigned Radar Chart (模型对比) ----------

#[derive(Clone, Debug)]
struct DimSpec {
    key: String,
    label: String,
    preference: i32,
}

#[derive(Clone, Copy)]
struct AaCandidate {
    metric_key: &'static str,
    bench: &'static str,
    unit: &'static str,
}

#[derive(Clone, Copy)]
struct AaDimDef {
    label: &'static str,
    desc: &'static str,
    candidates: &'static [AaCandidate],
}

const AA_CORE_DIMS: &[AaDimDef] = &[
    AaDimDef {
        label: "代码工程",
        desc: "FrontierCode 2.0 / Terminal-Bench 4.0 / SciCode",
        candidates: &[
            AaCandidate { metric_key: "cap:frontiercode", bench: "FrontierCode 2.0", unit: "%" },
            AaCandidate { metric_key: "cap:terminal", bench: "Terminal-Bench 4.0", unit: "%" },
            AaCandidate { metric_key: "cap:scicode", bench: "SciCode", unit: "%" },
        ],
    },
    AaDimDef {
        label: "科学推理",
        desc: "HLE-Diamond / TB-Science / GPQA Diamond",
        candidates: &[
            AaCandidate { metric_key: "cap:hle", bench: "HLE-Diamond", unit: "%" },
            AaCandidate { metric_key: "cap:termsci", bench: "TB-Science", unit: "%" },
            AaCandidate { metric_key: "cap:gpqa", bench: "GPQA Diamond", unit: "%" },
        ],
    },
    AaDimDef {
        label: "文档长文",
        desc: "AA-LCR / GDP.pdf",
        candidates: &[
            AaCandidate { metric_key: "cap:lcr", bench: "AA-LCR", unit: "%" },
            AaCandidate { metric_key: "cap:gdppdf", bench: "GDP.pdf", unit: "%" },
        ],
    },
    AaDimDef {
        label: "综合智力",
        desc: "AA Intelligence Index v5",
        candidates: &[
            AaCandidate { metric_key: "intelligence", bench: "AA v5 综合智能", unit: "" },
        ],
    },
    AaDimDef {
        label: "响应速度",
        desc: "托管 API 中位数输出吞吐",
        candidates: &[
            AaCandidate { metric_key: "speed", bench: "输出吞吐", unit: " T/s" },
        ],
    },
    AaDimDef {
        label: "极致性价比",
        desc: "综合智力 / 1M Token 均价",
        candidates: &[
            AaCandidate { metric_key: "value", bench: "智力/均价", unit: " 点/$" },
        ],
    },
    AaDimDef {
        label: "知识准确率",
        desc: "AA-Omniscience v1.1",
        candidates: &[
            AaCandidate { metric_key: "cap:omni", bench: "AA-Omni v1.1", unit: "%" },
        ],
    },
    AaDimDef {
        label: "职场交付",
        desc: "AA-Briefcase / AutomationBench / GDPval",
        candidates: &[
            AaCandidate { metric_key: "cap:briefcase", bench: "AA-Briefcase", unit: " Elo" },
            AaCandidate { metric_key: "cap:automation", bench: "AutomationBench", unit: "%" },
            AaCandidate { metric_key: "cap:gdpval", bench: "GDPval", unit: " Elo" },
        ],
    },
];

struct ResolvedAaDim {
    raw: f64,
    metric_key: &'static str,
    bench: &'static str,
    shown: String,
    ratio: f64,
    grade: &'static str,
    level: i32,
    rank: usize,
}

fn format_dim_num(v: f64, unit: &str) -> String {
    let base = if (v - v.round()).abs() < 1e-6 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.1}");
        s.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    if unit.is_empty() { base } else { format!("{base}{unit}") }
}

fn subpool_for_key(catalog: &[Entry], pins: &[Option<Entry>; 5], key: &str) -> Vec<f64> {
    let mut vals: Vec<f64> = catalog.iter().filter_map(|e| parse_metric_val(e, key)).collect();
    for p in pins.iter().flatten() {
        if let Some(v) = parse_metric_val(p, key) {
            if !vals.iter().any(|x| (*x - v).abs() < 1e-9) {
                vals.push(v);
            }
        }
    }
    vals
}

fn resolve_aa_dim(
    dim: &AaDimDef,
    entry: &Entry,
    catalog: &[Entry],
    pins: &[Option<Entry>; 5],
) -> Option<ResolvedAaDim> {
    for c in dim.candidates {
        if let Some(raw) = parse_metric_val(entry, c.metric_key) {
            let pool = subpool_for_key(catalog, pins, c.metric_key);
            let (pct, grade, level, rank) = eval_percentile(raw, &pool, 1);
            let ratio = 0.16 + 0.84 * pct;
            let shown = format_dim_num(raw, c.unit);
            return Some(ResolvedAaDim {
                raw,
                metric_key: c.metric_key,
                bench: c.bench,
                shown,
                ratio,
                grade,
                level,
                rank,
            });
        }
    }
    None
}

fn uses_aa_core_dims(pins: &[Option<Entry>; 5]) -> bool {
    let mut matched = 0usize;
    for dim in AA_CORE_DIMS {
        if pins.iter().flatten().any(|e| dim.candidates.iter().any(|c| parse_metric_val(e, c.metric_key).is_some())) {
            matched += 1;
        }
    }
    // Activate AA 8-axis mode whenever real AA capability dimensions exist (>= 3 unique AA dims or any frontier/hle/omni/briefcase key).
    let has_aa_cap = pins.iter().flatten().any(|e| {
        e.metrics.iter().any(|m| matches!(
            m.key.as_str(),
            "cap:frontiercode" | "cap:terminal" | "cap:hle" | "cap:termsci" | "cap:lcr"
            | "cap:gdppdf" | "cap:omni" | "cap:briefcase" | "cap:automation" | "value"
        ))
    });
    has_aa_cap || matched >= 5
}

pub struct RadarComputed {
    pub visible: bool,
    pub title: String,
    pub subtitle: String,
    pub focus_slot: i32,
    pub focus_name: String,
    pub grid_rings: String,
    pub grid_axes: String,
    pub polys: [String; 5],
    pub focus_dots: String,
    pub axes: Vec<RadarAxis>,
    pub legend: Vec<RadarLegendItem>,
    pub badges: Vec<RadarDimBadge>,
    pub warning: String,
}

fn push_poly_cmd(buf: &mut String, prefix: char, x: f64, y: f64) {
    if !buf.is_empty() {
        buf.push(' ');
    }
    let _ = write!(buf, "{prefix} {x:.1} {y:.1}");
}

fn radar_point(idx: usize, n: usize, ratio: f64) -> (f64, f64) {
    let angle = -std::f64::consts::FRAC_PI_2 + (idx as f64) * std::f64::consts::TAU / (n as f64);
    (
        RADAR_CX + angle.cos() * RADAR_R * ratio,
        RADAR_CY + angle.sin() * RADAR_R * ratio,
    )
}

fn parse_metric_val(entry: &Entry, key: &str) -> Option<f64> {
    entry
        .metrics
        .iter()
        .find(|m| m.key == key)
        .and_then(|m| m.value.trim().parse::<f64>().ok())
        .filter(|x| x.is_finite())
}

fn eval_percentile(
    val: f64,
    all_vals: &[f64],
    preference: i32,
) -> (f64, &'static str, i32, usize) {
    let n = all_vals.len();
    if n < 2 {
        return (0.75, "B", 2, 1);
    }
    let lower_is_better = preference < 0;
    let mut strictly_better = 0usize;
    let mut worse = 0usize;
    let mut equal = 0usize;
    for &x in all_vals {
        if (x - val).abs() < 1e-9 {
            equal += 1;
        } else if (lower_is_better && x < val) || (!lower_is_better && x > val) {
            strictly_better += 1;
        } else {
            worse += 1;
        }
    }
    let pct = ((worse as f64 + 0.5 * (equal.saturating_sub(1)) as f64) / ((n - 1) as f64))
        .clamp(0.0, 1.0);
    let rank = strictly_better + 1;
    let (letter, level) = if pct >= 0.90 {
        ("A", 1)
    } else if pct >= 0.75 {
        ("B", 2)
    } else if pct >= 0.50 {
        ("C", 3)
    } else if pct >= 0.20 {
        ("D", 4)
    } else {
        ("E", 5)
    };
    (pct, letter, level, rank)
}

pub fn build_compare_radar(
    pins: &[Option<Entry>; 5],
    catalog: &[Entry],
    choice: i32,
    requested_focus: i32,
) -> RadarComputed {
    let source_name = match choice {
        1 => "LMArena 文本",
        2 => "LiveBench",
        3 => "Vals AI",
        4 => "LMArena 视觉",
        5 => "LMArena 文档",
        _ => "Artificial Analysis",
    };

    let active_slots: Vec<usize> = (0..5).filter(|&i| pins[i].is_some()).collect();
    if active_slots.is_empty() {
        return RadarComputed {
            visible: false,
            title: format!("{source_name} 能力维度雷达图"),
            subtitle: String::new(),
            focus_slot: 0,
            focus_name: String::new(),
            grid_rings: String::new(),
            grid_axes: String::new(),
            polys: Default::default(),
            focus_dots: String::new(),
            axes: Vec::new(),
            legend: Vec::new(),
            badges: Vec::new(),
            warning: String::new(),
        };
    }

    let focus_slot = if usize::try_from(requested_focus)
        .ok()
        .is_some_and(|s| s < 5 && pins[s].is_some())
    {
        requested_focus as usize
    } else {
        active_slots[0]
    };

    // When real AA v5 metrics exist on pinned models, render the WebUI's full 8-axis
    // AA_CORE_DIMS radar with candidate fallbacks and exact subpool percentiles.
    if uses_aa_core_dims(pins) {
        let dims = AA_CORE_DIMS;
        let n = dims.len();
        let mut grid_rings = String::new();
        for r in [0.2, 0.4, 0.6, 0.8, 1.0] {
            for i in 0..n {
                let (x, y) = radar_point(i, n, r);
                push_poly_cmd(&mut grid_rings, if i == 0 { 'M' } else { 'L' }, x, y);
            }
            grid_rings.push_str(" Z");
        }
        let mut grid_axes = String::new();
        for i in 0..n {
            let (x, y) = radar_point(i, n, 1.0);
            push_poly_cmd(&mut grid_axes, 'M', RADAR_CX, RADAR_CY);
            push_poly_cmd(&mut grid_axes, 'L', x, y);
        }

        let eval_aa = |entry: &Entry, dim_idx: usize| -> (f64, String, String, i32) {
            match resolve_aa_dim(&dims[dim_idx], entry, catalog, pins) {
                Some(r) => {
                    let grade_txt = if subpool_for_key(catalog, pins, r.metric_key).len() >= 2 {
                        format!("{} #{}", r.grade, r.rank)
                    } else {
                        r.grade.to_owned()
                    };
                    (r.ratio, grade_txt, r.shown, r.level)
                }
                None => (0.10, "无".into(), "未测".into(), 0),
            }
        };

        let mut polys: [String; 5] = Default::default();
        for slot in 0..5 {
            if let Some(entry) = pins[slot].as_ref() {
                let mut p = String::new();
                for i in 0..n {
                    let (ratio, ..) = eval_aa(entry, i);
                    let (x, y) = radar_point(i, n, ratio);
                    push_poly_cmd(&mut p, if i == 0 { 'M' } else { 'L' }, x, y);
                }
                p.push_str(" Z");
                polys[slot] = p;
            }
        }

        let focused = pins[focus_slot].as_ref().unwrap();
        let mut focus_dots = String::new();
        let mut axes = Vec::with_capacity(n);
        let mut badges = Vec::with_capacity(n);
        let mut missing_dims: Vec<String> = Vec::new();

        for (i, d) in dims.iter().enumerate() {
            let angle = -std::f64::consts::FRAC_PI_2 + (i as f64) * std::f64::consts::TAU / (n as f64);
            let cos = angle.cos();
            let sin = angle.sin();
            let (ratio, grade, val_str, level) = eval_aa(focused, i);
            if level == 0 {
                missing_dims.push(d.label.to_owned());
            }
            let (vx, vy) = radar_point(i, n, ratio);
            for k in 0..8 {
                let a = (k as f64) * std::f64::consts::FRAC_PI_4;
                push_poly_cmd(
                    &mut focus_dots,
                    if k == 0 { 'M' } else { 'L' },
                    vx + a.cos() * 3.4,
                    vy + a.sin() * 3.4,
                );
            }
            focus_dots.push_str(" Z");

            let lx = (RADAR_CX + cos * (RADAR_R + 36.0)).clamp(58.0, RADAR_W - 58.0);
            let ly = (RADAR_CY + sin * (RADAR_R + 26.0)).clamp(22.0, RADAR_H - 22.0);
            let align_mode = if cos.abs() < 0.25 { 0 } else if cos > 0.0 { 1 } else { -1 };

            axes.push(RadarAxis {
                x: lx as f32,
                y: ly as f32,
                label: d.label.into(),
                grade: grade.as_str().into(),
                value: val_str.as_str().into(),
                align_mode,
                grade_level: level,
            });
            badges.push(RadarDimBadge {
                label: d.label.into(),
                grade: grade.into(),
                value: val_str.into(),
                grade_level: level,
            });
        }

        let legend: Vec<RadarLegendItem> = active_slots
            .iter()
            .map(|&slot| {
                let e = pins[slot].as_ref().unwrap();
                let summary = parse_metric_val(e, "intelligence")
                    .map(|v| format!("智能指数 {v:.0}"))
                    .unwrap_or_default();
                RadarLegendItem {
                    slot: slot as i32,
                    name: e.title.clone(),
                    color_idx: slot as i32,
                    active: slot == focus_slot,
                    summary: summary.into(),
                }
            })
            .collect();

        let warning = if missing_dims.is_empty() {
            String::new()
        } else {
            format!("当前聚焦模型缺少 {} 实测数据，相应顶点贴中心显示", missing_dims.join("、"))
        };

        return RadarComputed {
            visible: true,
            title: format!("{source_name} 8 维能力雷达图"),
            subtitle: "按各自基准子池全网实测位次分档 · 点击图例切换聚焦模型".into(),
            focus_slot: focus_slot as i32,
            focus_name: focused.title.to_string(),
            grid_rings,
            grid_axes,
            polys,
            focus_dots,
            axes,
            legend,
            badges,
            warning,
        };
    }

    // Fallback for non-AA sources or partial synthetic fixtures: gather numeric dimensions
    // present across pinned models; cap:* dimensions come first.
    let mut cap_dims: Vec<DimSpec> = Vec::new();
    let mut core_dims: Vec<(i32, DimSpec)> = Vec::new();
    for entry in pins.iter().flatten() {
        for m in entry.metrics.iter() {
            if m.key == "open_weights" || m.key == "url" {
                continue;
            }
            if m.value.trim().parse::<f64>().ok().is_none_or(|x| !x.is_finite()) {
                continue;
            }
            let pref = if m.preference == 0 { 1 } else { m.preference };
            if m.key.starts_with("cap:") {
                if !cap_dims.iter().any(|d| d.key == m.key.as_str()) {
                    cap_dims.push(DimSpec {
                        key: m.key.to_string(),
                        label: m.label.to_string(),
                        preference: pref,
                    });
                }
            } else if !core_dims.iter().any(|(_, d)| d.key == m.key.as_str()) {
                core_dims.push((
                    m.order,
                    DimSpec {
                        key: m.key.to_string(),
                        label: m.label.to_string(),
                        preference: pref,
                    },
                ));
            }
        }
    }
    core_dims.sort_by_key(|(order, _)| *order);
    let mut dims: Vec<DimSpec> = cap_dims;
    for (_, d) in core_dims {
        if dims.len() >= 8 {
            break;
        }
        dims.push(d);
    }
    dims.truncate(8);

    if dims.len() < 3 {
        return RadarComputed {
            visible: false,
            title: format!("{source_name} 能力维度雷达图"),
            subtitle: "至少需要 3 个可对比数值维度才可绘制雷达图".into(),
            focus_slot: focus_slot as i32,
            focus_name: pins[focus_slot].as_ref().map(|e| e.title.to_string()).unwrap_or_default(),
            grid_rings: String::new(),
            grid_axes: String::new(),
            polys: Default::default(),
            focus_dots: String::new(),
            axes: Vec::new(),
            legend: Vec::new(),
            badges: Vec::new(),
            warning: String::new(),
        };
    }

    let n = dims.len();
    let mut grid_rings = String::new();
    for r in [0.2, 0.4, 0.6, 0.8, 1.0] {
        for i in 0..n {
            let (x, y) = radar_point(i, n, r);
            push_poly_cmd(&mut grid_rings, if i == 0 { 'M' } else { 'L' }, x, y);
        }
        grid_rings.push_str(" Z");
    }
    let mut grid_axes = String::new();
    for i in 0..n {
        let (x, y) = radar_point(i, n, 1.0);
        push_poly_cmd(&mut grid_axes, 'M', RADAR_CX, RADAR_CY);
        push_poly_cmd(&mut grid_axes, 'L', x, y);
    }

    // Catalog pool = all rows + pinned models so percentiles always include pinned items.
    let dim_pools: Vec<Vec<f64>> = dims
        .iter()
        .map(|d| {
            let mut vals: Vec<f64> = catalog
                .iter()
                .filter_map(|e| parse_metric_val(e, &d.key))
                .collect();
            for p in pins.iter().flatten() {
                if let Some(v) = parse_metric_val(p, &d.key) {
                    if !vals.iter().any(|x| (*x - v).abs() < 1e-9) {
                        vals.push(v);
                    }
                }
            }
            vals
        })
        .collect();

    let eval_entry = |entry: &Entry, dim_idx: usize| -> (f64, String, String, i32) {
        let d = &dims[dim_idx];
        let Some(v) = parse_metric_val(entry, &d.key) else {
            return (0.10, "无".into(), "未测".into(), 0);
        };
        let (pct, letter, level, rank) = eval_percentile(v, &dim_pools[dim_idx], d.preference);
        let ratio = 0.16 + 0.84 * pct;
        let val_str = entry
            .metrics
            .iter()
            .find(|m| m.key == d.key)
            .map(|m| m.value.to_string())
            .unwrap_or_else(|| format!("{v:.1}"));
        let grade_txt = if dim_pools[dim_idx].len() >= 2 {
            format!("{letter} #{rank}")
        } else {
            letter.to_owned()
        };
        (ratio, grade_txt, val_str, level)
    };

    let mut polys: [String; 5] = Default::default();
    for slot in 0..5 {
        if let Some(entry) = pins[slot].as_ref() {
            let mut p = String::new();
            for i in 0..n {
                let (ratio, ..) = eval_entry(entry, i);
                let (x, y) = radar_point(i, n, ratio);
                push_poly_cmd(&mut p, if i == 0 { 'M' } else { 'L' }, x, y);
            }
            p.push_str(" Z");
            polys[slot] = p;
        }
    }

    let focused = pins[focus_slot].as_ref().unwrap();
    let mut focus_dots = String::new();
    let mut axes = Vec::with_capacity(n);
    let mut badges = Vec::with_capacity(n);
    let mut missing_dims: Vec<String> = Vec::new();

    for (i, d) in dims.iter().enumerate() {
        let angle = -std::f64::consts::FRAC_PI_2 + (i as f64) * std::f64::consts::TAU / (n as f64);
        let cos = angle.cos();
        let sin = angle.sin();
        let (ratio, grade, val_str, level) = eval_entry(focused, i);
        if level == 0 {
            missing_dims.push(d.label.clone());
        }
        let (vx, vy) = radar_point(i, n, ratio);
        // 8-point vertex marker dot (radius 3.4px)
        for k in 0..8 {
            let a = (k as f64) * std::f64::consts::FRAC_PI_4;
            push_poly_cmd(
                &mut focus_dots,
                if k == 0 { 'M' } else { 'L' },
                vx + a.cos() * 3.4,
                vy + a.sin() * 3.4,
            );
        }
        focus_dots.push_str(" Z");

        let lx = (RADAR_CX + cos * (RADAR_R + 36.0)).clamp(58.0, RADAR_W - 58.0);
        let ly = (RADAR_CY + sin * (RADAR_R + 26.0)).clamp(22.0, RADAR_H - 22.0);
        let align_mode = if cos.abs() < 0.25 {
            0
        } else if cos > 0.0 {
            1
        } else {
            -1
        };

        axes.push(RadarAxis {
            x: lx as f32,
            y: ly as f32,
            label: d.label.as_str().into(),
            grade: grade.as_str().into(),
            value: val_str.as_str().into(),
            align_mode,
            grade_level: level,
        });
        badges.push(RadarDimBadge {
            label: d.label.as_str().into(),
            grade: grade.into(),
            value: val_str.into(),
            grade_level: level,
        });
    }

    let legend: Vec<RadarLegendItem> = active_slots
        .iter()
        .map(|&slot| {
            let e = pins[slot].as_ref().unwrap();
            let summary = parse_metric_val(e, "intelligence")
                .map(|v| format!("智能指数 {v:.0}"))
                .or_else(|| {
                    dims.first()
                        .and_then(|d| parse_metric_val(e, &d.key).map(|v| format!("{} {v:.0}", d.label)))
                })
                .unwrap_or_default();
            RadarLegendItem {
                slot: slot as i32,
                name: e.title.clone(),
                color_idx: slot as i32,
                active: slot == focus_slot,
                summary: summary.into(),
            }
        })
        .collect();

    let warning = if missing_dims.is_empty() {
        String::new()
    } else {
        format!("当前聚焦模型缺少 {} 实测数据，相应顶点贴中心显示", missing_dims.join("、"))
    };

    RadarComputed {
        visible: true,
        title: format!("{source_name} 能力维度雷达图"),
        subtitle: "按当前榜单全网实测位次分档 · 点击图例切换聚焦模型".into(),
        focus_slot: focus_slot as i32,
        focus_name: focused.title.to_string(),
        grid_rings,
        grid_axes,
        polys,
        focus_dots,
        axes,
        legend,
        badges,
        warning,
    }
}

pub fn build_compare_dim_rows(pins: &[Option<Entry>; 5], catalog: &[Entry]) -> Vec<CompareDimRow> {
    if !pins.iter().any(Option::is_some) {
        return Vec::new();
    }
    if uses_aa_core_dims(pins) {
        return AA_CORE_DIMS
            .iter()
            .map(|dim| {
                let res: [Option<ResolvedAaDim>; 5] = std::array::from_fn(|slot| {
                    pins[slot].as_ref().and_then(|e| resolve_aa_dim(dim, e, catalog, pins))
                });
                let known_benches: Vec<&str> = res.iter().flatten().map(|r| r.metric_key).collect();
                let same_bench = known_benches.windows(2).all(|w| w[0] == w[1]);
                let best_slot: Option<usize> = if same_bench && known_benches.len() >= 2 {
                    let top = res.iter().flatten().map(|r| r.raw).reduce(f64::max).unwrap();
                    let top_slots: Vec<usize> = res
                        .iter()
                        .enumerate()
                        .filter_map(|(i, r)| r.as_ref().filter(|x| (x.raw - top).abs() < 1e-9).map(|_| i))
                        .collect();
                    if top_slots.len() == 1 { Some(top_slots[0]) } else { None }
                } else {
                    None
                };
                let cell = |slot: usize| -> (SharedString, SharedString, SharedString, bool) {
                    if pins[slot].is_none() {
                        return ("—".into(), Default::default(), Default::default(), false);
                    }
                    match &res[slot] {
                        Some(r) => (
                            r.shown.as_str().into(),
                            r.bench.into(),
                            format!("#{}", r.rank).into(),
                            best_slot == Some(slot),
                        ),
                        None => ("未测".into(), Default::default(), Default::default(), false),
                    }
                };
                let (val_a, bench_a, rank_a, best_a) = cell(0);
                let (val_b, bench_b, rank_b, best_b) = cell(1);
                let (val_c, bench_c, rank_c, best_c) = cell(2);
                let (val_d, bench_d, rank_d, best_d) = cell(3);
                let (val_e, bench_e, rank_e, best_e) = cell(4);
                CompareDimRow {
                    dim_name: dim.label.into(),
                    dim_desc: dim.desc.into(),
                    val_a, bench_a, rank_a, best_a,
                    val_b, bench_b, rank_b, best_b,
                    val_c, bench_c, rank_c, best_c,
                    val_d, bench_d, rank_d, best_d,
                    val_e, bench_e, rank_e, best_e,
                }
            })
            .collect();
    }

    // Dynamic cap:* matrix rows for non-AA sources (Arena / LiveBench / Vals)
    let mut keys: Vec<(String, String, String)> = Vec::new();
    for entry in pins.iter().flatten() {
        for m in entry.metrics.iter() {
            if m.key.starts_with("cap:") && !keys.iter().any(|(k, _, _)| k == m.key.as_str()) {
                keys.push((m.key.to_string(), m.label.to_string(), m.unit.to_string()));
            }
        }
    }
    keys.into_iter()
        .map(|(key, label, unit)| {
            let vals: [Option<f64>; 5] = std::array::from_fn(|s| {
                pins[s].as_ref().and_then(|e| parse_metric_val(e, &key))
            });
            let pool = subpool_for_key(catalog, pins, &key);
            let known_count = vals.iter().flatten().count();
            let best_slot = if known_count >= 2 {
                let top = vals.iter().flatten().copied().reduce(f64::max).unwrap();
                let top_slots: Vec<usize> = vals
                    .iter()
                    .enumerate()
                    .filter_map(|(i, v)| v.filter(|x| (*x - top).abs() < 1e-9).map(|_| i))
                    .collect();
                if top_slots.len() == 1 { Some(top_slots[0]) } else { None }
            } else {
                None
            };
            let cell = |slot: usize| -> (SharedString, SharedString, SharedString, bool) {
                if pins[slot].is_none() {
                    return ("—".into(), Default::default(), Default::default(), false);
                }
                match vals[slot] {
                    Some(v) => {
                        let (_, _, _, rank) = eval_percentile(v, &pool, 1);
                        let shown = format_dim_num(v, &unit);
                        (shown.into(), label.as_str().into(), format!("#{rank}").into(), best_slot == Some(slot))
                    }
                    None => ("未测".into(), Default::default(), Default::default(), false),
                }
            };
            let (val_a, bench_a, rank_a, best_a) = cell(0);
            let (val_b, bench_b, rank_b, best_b) = cell(1);
            let (val_c, bench_c, rank_c, best_c) = cell(2);
            let (val_d, bench_d, rank_d, best_d) = cell(3);
            let (val_e, bench_e, rank_e, best_e) = cell(4);
            CompareDimRow {
                dim_name: label.into(),
                dim_desc: if unit.is_empty() { "榜单能力维度".into() } else { format!("单位：{unit}").into() },
                val_a, bench_a, rank_a, best_a,
                val_b, bench_b, rank_b, best_b,
                val_c, bench_c, rank_c, best_c,
                val_d, bench_d, rank_d, best_d,
                val_e, bench_e, rank_e, best_e,
            }
        })
        .collect()
}

pub fn filter_compare_catalog(ui: &MainWindow, query: &str) {
    let ae = AiEpicState::get(ui);
    let q = query.trim().to_lowercase();
    let rows = ui.get_panel_rows();
    ae.set_compare_catalog_total(rows.row_count() as i32);
    let filtered: Vec<SimpleEntryRef> = rows
        .iter()
        .filter(|r| {
            q.is_empty()
                || r.title.to_lowercase().contains(&q)
                || r.sub.to_lowercase().contains(&q)
                || r.key.to_lowercase().contains(&q)
        })
        .map(|r| SimpleEntryRef {
            key: r.key,
            title: r.title,
            sub: r.sub,
            badge: r.badge,
            rank: r.rank,
            detail: r.detail,
        })
        .collect();
    ae.set_compare_filtered_catalog(filtered.as_slice().into());
}

pub fn sync_compare(ui: &MainWindow, pins: &[Option<Entry>; 5], focus_slot: i32) {
    let ae = AiEpicState::get(ui);
    let rows_rc = ui.get_panel_rows();
    let catalog: Vec<Entry> = rows_rc.iter().collect();

    let mut picker_names = Vec::with_capacity(catalog.len() + 1);
    picker_names.push(SharedString::from("— 选择模型 —"));
    for e in &catalog {
        picker_names.push(e.title.clone());
    }
    ae.set_compare_picker_names(picker_names.as_slice().into());
    filter_compare_catalog(ui, ae.get_compare_filter().as_str());

    let slot_info = |slot: usize| -> CompareSlotInfo {
        match pins[slot].as_ref() {
            Some(e) => {
                let idx = catalog
                    .iter()
                    .position(|r| r.key == e.key)
                    .map(|i| (i + 1) as i32)
                    .unwrap_or(0);
                CompareSlotInfo {
                    name: e.title.clone(),
                    sub: if e.sub.is_empty() { "已选模型".into() } else { e.sub.clone() },
                    active: true,
                    picker_index: idx,
                }
            }
            None => CompareSlotInfo {
                name: Default::default(),
                sub: "点击搜索选择模型".into(),
                active: false,
                picker_index: 0,
            },
        }
    };
    ae.set_compare_slot_a(slot_info(0));
    ae.set_compare_slot_b(slot_info(1));
    ae.set_compare_slot_c(slot_info(2));
    ae.set_compare_slot_d(slot_info(3));
    ae.set_compare_slot_e(slot_info(4));

    let radar = build_compare_radar(pins, &catalog, ui.get_choice(), focus_slot);
    ae.set_radar_visible(radar.visible);
    ae.set_radar_title(radar.title.into());
    ae.set_radar_subtitle(radar.subtitle.into());
    ae.set_radar_focus_slot(radar.focus_slot);
    ae.set_radar_focus_name(radar.focus_name.into());
    ae.set_radar_grid_rings(radar.grid_rings.into());
    ae.set_radar_grid_axes(radar.grid_axes.into());
    ae.set_radar_poly_0(radar.polys[0].as_str().into());
    ae.set_radar_poly_1(radar.polys[1].as_str().into());
    ae.set_radar_poly_2(radar.polys[2].as_str().into());
    ae.set_radar_poly_3(radar.polys[3].as_str().into());
    ae.set_radar_poly_4(radar.polys[4].as_str().into());
    ae.set_radar_focus_dots(radar.focus_dots.into());
    ae.set_radar_axes(radar.axes.as_slice().into());
    ae.set_radar_legend(radar.legend.as_slice().into());
    ae.set_radar_focus_badges(radar.badges.as_slice().into());
    ae.set_radar_warning(radar.warning.into());
    ae.set_compare_dim_rows(build_compare_dim_rows(pins, &catalog).as_slice().into());
}

// ---------- 5. Epic Free Games (Epic 喜加一) ----------

fn parse_epic_end_countdown(detail: &str, now_secs: i64) -> Option<(String, String, String)> {
    for line in detail.lines() {
        let raw = line.trim();
        let ts_str = raw
            .strip_prefix("结束时间")
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(s) = ts_str {
            if let Some(end_ts) = parse_iso_to_unix(s) {
                let rem = end_ts.saturating_sub(now_secs);
                if rem > 0 {
                    let d = rem / 86_400;
                    let h = (rem % 86_400) / 3600;
                    let m = (rem % 3600) / 60;
                    return Some((d.to_string(), format!("{h:02}"), format!("{m:02}")));
                }
            }
        }
    }
    None
}

fn epic_period_line(detail: &str) -> String {
    let lines: Vec<&str> = detail
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.ends_with("未公布"))
        .collect();
    if lines.is_empty() {
        "限时免费活动".into()
    } else {
        lines.join(" · ")
    }
}

fn metric_val(e: &Entry, key: &str) -> String {
    e.metrics
        .iter()
        .find(|m| m.key == key)
        .map(|m| m.value.to_string())
        .unwrap_or_default()
}

fn epic_category_label(cat: &str) -> &'static str {
    match cat {
        "mobile" => "手游限免",
        "dlc" => "礼包·DLC",
        "sale" => "发行商限免",
        _ => "官方周免",
    }
}

fn epic_matches_category(cat: &str, filter: i32) -> bool {
    match filter {
        1 => cat.is_empty() || cat == "weekly",
        2 => cat == "mobile",
        3 => cat == "dlc",
        4 => cat == "sale",
        _ => true,
    }
}

fn build_epic_card(e: &Entry, now_secs: i64) -> EpicGameCard {
    let claimed = e.badge == "已入库";
    let category = {
        let c = metric_val(e, "category");
        if c.is_empty() { "weekly".to_owned() } else { c }
    };
    let cat_label = epic_category_label(&category);
    let original_price = metric_val(e, "original_price");
    let region_hint = metric_val(e, "region_hint") == "1";
    let opt_out = metric_val(e, "opt_out") == "1";
    let skip_reason = metric_val(e, "skip_reason");
    let raw_status = metric_val(e, "raw_status");
    let claimable = e.sub == "当前免费" && !opt_out && matches!(e.badge.as_str(), "待领取" | "可重试");
    let retryable = !claimed && !opt_out && !claimable
        && matches!(raw_status.as_str(), "skip_base" | "skip_region" | "skip_priced" | "abort_price");
    let has_url = e.metrics.iter().any(|m| m.key == "url" && !m.value.is_empty());
    let countdown = parse_epic_end_countdown(&e.detail, now_secs);
    let (days, hours, mins, has_cd) = match countdown {
        Some((d, h, m)) => (d, h, m, true),
        None => (String::new(), String::new(), String::new(), false),
    };
    EpicGameCard {
        key: e.key.clone(),
        title: e.title.clone(),
        badge: if claimed { "已领取".into() } else { cat_label.into() },
        subtitle: epic_period_line(&e.detail).into(),
        status: e.badge.clone(),
        claimed,
        claimable,
        retryable,
        has_url,
        detail: e.detail.clone(),
        days: days.into(),
        hours: hours.into(),
        mins: mins.into(),
        has_countdown: has_cd,
        category: category.into(),
        category_label: cat_label.into(),
        original_price: original_price.into(),
        region_hint,
        opt_out,
        skip_reason: skip_reason.into(),
    }
}

struct EpicListSummary {
    hero: Option<EpicGameCard>,
    second: Option<EpicGameCard>,
    list: Vec<EpicGameCard>,
    count_all: i32,
    count_weekly: i32,
    count_mobile: i32,
    count_dlc: i32,
    count_sale: i32,
    filtered_claimable: i32,
    can_batch_optout: bool,
    can_batch_restore: bool,
}

fn build_epic_list_view(all_rows: &[Entry], cat_filter: i32, now_secs: i64) -> EpicListSummary {
    let current: Vec<&Entry> = all_rows
        .iter()
        .filter(|e| e.sub.starts_with("当前免费"))
        .collect();
    let weekly: Vec<&Entry> = current
        .iter()
        .copied()
        .filter(|e| {
            let c = metric_val(e, "category");
            c.is_empty() || c == "weekly"
        })
        .collect();
    let hero_pool = if weekly.is_empty() { &current } else { &weekly };
    let hero = hero_pool.first().map(|e| build_epic_card(e, now_secs));
    let second = hero_pool.get(1).map(|e| build_epic_card(e, now_secs));

    let all_cards: Vec<EpicGameCard> = current.iter().map(|e| build_epic_card(e, now_secs)).collect();
    let count_all = all_cards.len() as i32;
    let count_weekly = all_cards.iter().filter(|c| c.category == "weekly").count() as i32;
    let count_mobile = all_cards.iter().filter(|c| c.category == "mobile").count() as i32;
    let count_dlc = all_cards.iter().filter(|c| c.category == "dlc").count() as i32;
    let count_sale = all_cards.iter().filter(|c| c.category == "sale").count() as i32;

    let list: Vec<EpicGameCard> = all_cards
        .into_iter()
        .filter(|c| epic_matches_category(c.category.as_str(), cat_filter))
        .collect();
    let filtered_claimable = list.iter().filter(|c| c.claimable).count() as i32;
    let can_batch_optout = list.iter().any(|c| !c.claimed && !c.opt_out);
    let can_batch_restore = list.iter().any(|c| !c.claimed && c.opt_out);

    EpicListSummary {
        hero,
        second,
        list,
        count_all,
        count_weekly,
        count_mobile,
        count_dlc,
        count_sale,
        filtered_claimable,
        can_batch_optout,
        can_batch_restore,
    }
}

pub fn sync_epic(ui: &MainWindow) {
    if ui.get_page() != 6 {
        return;
    }
    let ae = AiEpicState::get(ui);
    let now = now_unix_secs();
    let all_rows: Vec<Entry> = ui.get_epic_rows().iter().collect();
    let view = build_epic_list_view(&all_rows, ae.get_epic_category(), now);

    if let Some(first) = view.hero {
        ae.set_epic_has_hero(true);
        ae.set_epic_hero(first);
    } else {
        ae.set_epic_has_hero(false);
        ae.set_epic_hero(EpicGameCard::default());
    }
    if let Some(second) = view.second {
        ae.set_epic_has_second(true);
        ae.set_epic_second(second);
    } else {
        ae.set_epic_has_second(false);
        ae.set_epic_second(EpicGameCard::default());
    }
    ae.set_epic_count_all(view.count_all);
    ae.set_epic_count_weekly(view.count_weekly);
    ae.set_epic_count_mobile(view.count_mobile);
    ae.set_epic_count_dlc(view.count_dlc);
    ae.set_epic_count_sale(view.count_sale);
    ae.set_epic_filtered_claimable(view.filtered_claimable);
    ae.set_epic_can_batch_optout(view.can_batch_optout);
    ae.set_epic_can_batch_restore(view.can_batch_restore);
    ae.set_epic_list(view.list.as_slice().into());

    let mut upcoming: Vec<EpicUpcomingItem> = all_rows
        .iter()
        .filter(|e| e.sub == "即将上线")
        .take(3)
        .map(|e| EpicUpcomingItem {
            key: e.key.clone(),
            title: e.title.clone(),
            period: epic_period_line(&e.detail).into(),
            sub: e.sub.clone(),
            detail: e.detail.clone(),
            empty: false,
        })
        .collect();
    while upcoming.len() < 3 {
        upcoming.push(EpicUpcomingItem {
            key: Default::default(),
            title: "官方还没公布".into(),
            period: Default::default(),
            sub: Default::default(),
            detail: Default::default(),
            empty: true,
        });
    }
    ae.set_epic_upcoming(upcoming.as_slice().into());

    let history: Vec<EpicHistoryItem> = all_rows
        .iter()
        .filter(|e| e.sub == "领取记录")
        .map(|e| EpicHistoryItem {
            key: e.key.clone(),
            title: e.title.clone(),
            meta: e.detail.replace('\n', " · ").into(),
            detail: e.detail.clone(),
        })
        .collect();
    ae.set_epic_history_count(history.len() as i32);
    ae.set_epic_history(history.as_slice().into());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CompareDatum;

    fn datum(key: &str, label: &str, val: &str, pref: i32, order: i32) -> CompareDatum {
        CompareDatum {
            key: key.into(),
            label: label.into(),
            unit: "%".into(),
            value: val.into(),
            preference: pref,
            order,
        }
    }

    fn model_entry(name: &str, metrics: Vec<CompareDatum>) -> Entry {
        Entry {
            key: name.into(),
            title: name.into(),
            sub: "Org".into(),
            metrics: metrics.as_slice().into(),
            ..Default::default()
        }
    }

    #[test]
    fn briefing_parser_splits_lead_and_sections() {
        let detail = "今日聚焦开源生态。\n\nQwen 发布新版\n\n支持长上下文。\n\nAgent 协议更新\n\n工具调用提速 30%。";
        let (lead, secs) = parse_briefing_parts(detail, "综合");
        assert_eq!(lead, "今日聚焦开源生态。");
        assert_eq!(secs.len(), 2);
        assert_eq!(secs[0].heading.as_str(), "Qwen 发布新版");
        assert_eq!(secs[0].body.as_str(), "支持长上下文。");
        assert_eq!(secs[1].heading.as_str(), "Agent 协议更新");
        // Marked headings and links: safe URLs attach, unsafe URLs are dropped.
        let (lead, secs) = parse_briefing_parts("\u{2063}纯国产的！\n\n\u{2064}https://example.com/a\n\n\u{2063}第二条\n\n\u{2064}javascript:alert(1)\n\n正文一。\n\n正文二", "要闻");
        assert_eq!((lead.as_str(), secs.len()), ("", 2));
        assert_eq!((secs[0].heading.as_str(), secs[0].body.as_str(), secs[0].url.as_str()), ("纯国产的！", "", "https://example.com/a"));
        assert_eq!((secs[1].heading.as_str(), secs[1].body.as_str(), secs[1].url.as_str()), ("第二条", "正文一。\n\n正文二", ""));
    }

    #[test]
    fn radar_computes_polygons_and_inverted_lower_is_better_metrics() {
        let a = model_entry(
            "Model A",
            vec![
                datum("cap:coding", "代码", "95", 1, 16),
                datum("cap:reasoning", "推理", "90", 1, 17),
                datum("price_in", "输入价格", "10.0", -1, 2),
                datum("speed", "速度", "80", 1, 1),
            ],
        );
        let b = model_entry(
            "Model B",
            vec![
                datum("cap:coding", "代码", "70", 1, 16),
                datum("cap:reasoning", "推理", "75", 1, 17),
                datum("price_in", "输入价格", "1.0", -1, 2),
                datum("speed", "速度", "40", 1, 1),
            ],
        );
        let pins = [Some(a.clone()), Some(b.clone()), None, None, None];
        let r_a = build_compare_radar(&pins, &[a.clone(), b.clone()], 0, 0);
        assert!(r_a.visible);
        assert_eq!(r_a.axes.len(), 4);
        assert!(r_a.polys[0].starts_with("M ") && r_a.polys[0].ends_with(" Z"));
        assert!(r_a.polys[1].starts_with("M ") && r_a.polys[1].ends_with(" Z"));
        assert!(r_a.polys[2].is_empty());
        // Model A has highest coding (A #1), while B has lower input price (better).
        let coding_ax = r_a.axes.iter().find(|x| x.label == "代码").unwrap();
        assert!(coding_ax.grade.starts_with("A #1"), "got {}", coding_ax.grade);

        let r_b = build_compare_radar(&pins, &[a, b], 0, 1);
        let price_ax_b = r_b.axes.iter().find(|x| x.label == "输入价格").unwrap();
        assert!(price_ax_b.grade.starts_with("A #1"), "lower price should rank #1, got {}", price_ax_b.grade);
    }

    #[test]
    fn aa_8axis_candidate_fallback_and_subpool_rank_match_webui() {
        let m1 = model_entry(
            "Top Coder",
            vec![
                datum("cap:frontiercode", "FrontierCode", "72.5", 1, 16),
                datum("cap:hle", "HLE", "41.0", 1, 17),
                datum("cap:lcr", "LCR", "88", 1, 18),
                datum("intelligence", "智能指数", "82", 1, 0),
                datum("speed", "输出速度", "120", 1, 1),
                datum("value", "极致性价比", "16.4", 1, 11),
                datum("cap:omni", "Omni", "78", 1, 19),
                datum("cap:briefcase", "Briefcase", "1520", 1, 20),
            ],
        );
        let m2 = model_entry(
            "Fallback Model",
            vec![
                datum("cap:terminal", "Terminal-Bench", "64.0", 1, 16),
                datum("cap:gpqa", "GPQA", "79.0", 1, 17),
                datum("cap:gdppdf", "GDP.pdf", "85", 1, 18),
                datum("intelligence", "智能指数", "75", 1, 0),
                datum("speed", "输出速度", "90", 1, 1),
                datum("value", "极致性价比", "10.0", 1, 11),
                datum("cap:omni", "Omni", "71", 1, 19),
                datum("cap:gdpval", "GDPval", "1410", 1, 20),
            ],
        );
        let catalog = vec![m1.clone(), m2.clone()];
        let pins = [Some(m1.clone()), Some(m2.clone()), None, None, None];
        let radar = build_compare_radar(&pins, &catalog, 0, 0);
        assert!(radar.visible);
        assert_eq!(radar.axes.len(), 8);
        assert_eq!(radar.axes[0].label.as_str(), "代码工程");
        assert_eq!(radar.axes[5].label.as_str(), "极致性价比");

        let dim_rows = build_compare_dim_rows(&pins, &catalog);
        assert_eq!(dim_rows.len(), 8);
        assert_eq!(dim_rows[0].bench_a.as_str(), "FrontierCode 2.0");
        assert_eq!(dim_rows[0].bench_b.as_str(), "Terminal-Bench 4.0");
        // Different benchmarks for 代码工程 -> neither flagged best; shared benchmark 知识准确率 -> m1 wins.
        assert!(!dim_rows[0].best_a && !dim_rows[0].best_b);
        assert!(dim_rows[6].best_a && !dim_rows[6].best_b);
    }

    #[test]
    fn radar_and_dim_rows_support_five_models() {
        let make = |name: &str, score: &str, speed: &str| {
            model_entry(
                name,
                vec![
                    datum("cap:frontiercode", "FrontierCode", score, 1, 16),
                    datum("cap:hle", "HLE", score, 1, 17),
                    datum("cap:lcr", "LCR", score, 1, 18),
                    datum("intelligence", "智能指数", score, 1, 0),
                    datum("speed", "输出速度", speed, 1, 1),
                    datum("value", "极致性价比", "12", 1, 11),
                    datum("cap:omni", "Omni", score, 1, 19),
                    datum("cap:briefcase", "Briefcase", "1500", 1, 20),
                ],
            )
        };
        let m1 = make("M1", "95", "180");
        let m2 = make("M2", "90", "140");
        let m3 = make("M3", "85", "120");
        let m4 = make("M4", "80", "100");
        let m5 = make("M5", "75", "80");
        let catalog = vec![m1.clone(), m2.clone(), m3.clone(), m4.clone(), m5.clone()];
        let pins = [Some(m1), Some(m2), Some(m3), Some(m4), Some(m5)];
        let radar = build_compare_radar(&pins, &catalog, 0, 4);
        assert!(radar.visible);
        assert_eq!(radar.focus_slot, 4);
        assert_eq!(radar.legend.len(), 5);
        for slot in 0..5 {
            assert!(!radar.polys[slot].is_empty(), "poly {slot} missing");
        }
        let dim_rows = build_compare_dim_rows(&pins, &catalog);
        assert!(dim_rows[0].best_a);
        assert_eq!(dim_rows[0].val_d.as_str(), "80%");
        assert_eq!(dim_rows[0].val_e.as_str(), "75%");
    }

    #[test]
    fn epic_category_counts_filtering_and_batch_flags_work() {
        let meta = |k: &str, v: &str| CompareDatum {
            key: k.into(), label: Default::default(), unit: Default::default(), value: v.into(), preference: 0, order: 0,
        };
        let rows = vec![
            Entry {
                key: "w1".into(), title: "Weekly".into(), sub: "当前免费".into(), badge: "待领取".into(),
                metrics: [meta("category", "weekly"), meta("opt_out", "0")].as_slice().into(),
                ..Default::default()
            },
            Entry {
                key: "s1".into(), title: "Sale".into(), sub: "当前免费 · 不可领取".into(), badge: "已跳过".into(),
                metrics: [meta("category", "sale"), meta("opt_out", "1"), meta("original_price", "¥68"), meta("region_hint", "1")].as_slice().into(),
                ..Default::default()
            },
            Entry {
                key: "m1".into(), title: "Mobile".into(), sub: "当前免费 · 不可领取".into(), badge: "已入库".into(),
                metrics: [meta("category", "mobile"), meta("opt_out", "0")].as_slice().into(),
                ..Default::default()
            },
            Entry {
                key: "d1".into(), title: "DLC".into(), sub: "当前免费 · 不可领取".into(), badge: "需本体".into(),
                metrics: [meta("category", "dlc"), meta("opt_out", "0"), meta("raw_status", "skip_base"), meta("skip_reason", "需要先拥有基础游戏")].as_slice().into(),
                ..Default::default()
            },
        ];

        let all_view = build_epic_list_view(&rows, 0, 0);
        assert_eq!((all_view.count_all, all_view.count_weekly, all_view.count_mobile, all_view.count_dlc, all_view.count_sale), (4, 1, 1, 1, 1));
        assert_eq!(all_view.filtered_claimable, 1);
        assert!(all_view.can_batch_optout);
        assert!(all_view.can_batch_restore);
        assert_eq!(all_view.hero.unwrap().key.as_str(), "w1");
        let dlc_card = all_view.list.iter().find(|c| c.key == "d1").unwrap();
        assert!(!dlc_card.claimable && dlc_card.retryable);
        assert_eq!(dlc_card.skip_reason.as_str(), "需要先拥有基础游戏");

        let sale_view = build_epic_list_view(&rows, 4, 0);
        assert_eq!(sale_view.list.len(), 1);
        assert_eq!(sale_view.list[0].original_price.as_str(), "¥68");
        assert!(sale_view.list[0].region_hint);
        assert!(sale_view.list[0].opt_out);
        assert!(!sale_view.can_batch_optout);
        assert!(sale_view.can_batch_restore);
    }
}
