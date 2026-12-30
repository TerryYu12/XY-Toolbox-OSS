//! Rich view-models for Page 13/14 (`OpenAI` / `Antigravity` stacked wallet decks & dual quota rings)
//! Only allow-listed display metadata and masked email prefixes ever enter UI models.
use crate::{
    MainWindow, ZoneActiveCard, ZoneDeckCard, ZoneQuotaBar, ZoneState,
};
use serde_json::Value;
use slint::{ComponentHandle, Global, Model, Timer};
use std::{cell::RefCell, collections::HashSet, f64::consts::TAU, time::Duration};

pub const HANDOFF_PROMPT_1: &str = "刚才 5h 额度耗尽中断了，现在已切换新凭据，请检查当前代码状态（git status/diff），接着刚才没完成的部分继续。";
pub const HANDOFF_PROMPT_2: &str = "接力上一个任务：上个会话因 5h 额度耗尽中断。请先运行 git status 和 git diff 检查最新的未提交修改与工作区变更，理清当前代码实现进度后，接着把没完成的任务继续做完。";

thread_local! {
    static ZONE_CACHE: RefCell<ZoneCache> = RefCell::new(ZoneCache::default());
}

#[derive(Default)]
struct ZoneCache {
    page: i32,
    snapshot: Value,
    pending_id: String,
    pending_action: String,
    expanded_cards: HashSet<String>,
    shown_active: String,
}

pub fn mask_email(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Some((local, dom)) = trimmed.split_once('@') {
        let head: String = local.chars().take(2).collect();
        return format!("{head}•••@{dom}");
    }
    let head: String = trimmed.chars().take(2).collect();
    format!("{head}•••")
}

pub fn svg_ring_track(cx: f64, cy: f64, r: f64) -> String {
    format!(
        "M {cx:.2} {:.2} A {r:.2} {r:.2} 0 1 1 {cx:.2} {:.2} A {r:.2} {r:.2} 0 1 1 {cx:.2} {:.2} Z",
        cy - r,
        cy + r,
        cy - r
    )
}

pub fn svg_ring_arc(cx: f64, cy: f64, r: f64, pct: f64) -> String {
    let p = pct.clamp(0.0, 100.0);
    if p <= 0.5 {
        return String::new();
    }
    if p >= 99.5 {
        return format!(
            "M {cx:.2} {:.2} A {r:.2} {r:.2} 0 1 1 {cx:.2} {:.2} A {r:.2} {r:.2} 0 1 1 {cx:.2} {:.2}",
            cy - r,
            cy + r,
            cy - r
        );
    }
    let theta = -std::f64::consts::FRAC_PI_2 + TAU * (p / 100.0);
    let x = cx + r * theta.cos();
    let y = cy + r * theta.sin();
    let large = i32::from(p > 50.0);
    format!(
        "M {cx:.2} {:.2} A {r:.2} {r:.2} 0 {large} 1 {x:.2} {y:.2}",
        cy - r
    )
}

fn str_at<'a>(v: &'a Value, keys: &[&str]) -> &'a str {
    keys.iter()
        .filter_map(|k| v.pointer(k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
        .unwrap_or_default()
}

fn num_at(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter()
        .filter_map(|k| v.pointer(k).and_then(Value::as_f64))
        .find(|n| n.is_finite())
}

fn remaining_from_window(w: &Value) -> Option<f64> {
    if let Some(rem) = num_at(w, &["/remaining_percent", "/remainingPercent"]) {
        return Some(rem.clamp(0.0, 100.0));
    }
    if let Some(frac) = num_at(w, &["/remainingFraction"]) {
        return Some((frac * 100.0).clamp(0.0, 100.0));
    }
    num_at(w, &["/used_percent", "/usedPercent"]).map(|u| (100.0 - u).clamp(0.0, 100.0))
}

fn reset_label(w: &Value) -> String {
    let raw = str_at(w, &["/reset_after", "/resetAfter", "/resetTime", "/reset_at"]);
    if !raw.is_empty() {
        if raw.contains('后') || raw.contains("重置") {
            return raw.to_owned();
        }
        if let Some(ts) = crate::dashboard::parse_iso_to_unix(raw) {
            let diff = ts - crate::dashboard::now_unix_secs();
            return fmt_secs_left(diff);
        }
        return format!("{raw} 后重置");
    }
    if let Some(secs) = num_at(w, &["/reset_after_seconds", "/resetAfterSeconds"]) {
        return fmt_secs_left(secs.round() as i64);
    }
    String::new()
}

fn fmt_secs_left(secs: i64) -> String {
    if secs <= 0 {
        return "即将重置".into();
    }
    let m = (secs + 30) / 60;
    let h = m / 60;
    let d = h / 24;
    if d > 0 {
        format!("{d} 天 {} 小时后重置", h % 24)
    } else if h > 0 {
        format!("{h} 小时 {} 分钟后重置", m % 60)
    } else {
        format!("{m} 分钟后重置")
    }
}

fn fmt_ttl(obj: &Value, info: &Value) -> String {
    let is_exp = obj["is_expired"].as_bool().or_else(|| info["is_expired"].as_bool()) == Some(true);
    if is_exp {
        return "已过期".into();
    }
    if let Some(mins) = num_at(obj, &["/exp_minutes"]).or_else(|| num_at(info, &["/exp_minutes"])) {
        let m = mins.round() as i64;
        if m <= 0 {
            return "已过期".into();
        }
        let h = m / 60;
        let d = h / 24;
        return if d > 0 {
            format!("{d} 天 {} 时", h % 24)
        } else if h > 0 {
            format!("{h} 时 {} 分", m % 60)
        } else {
            format!("{m} 分")
        };
    }
    "未报告".into()
}

fn auto_refresh_info(obj: &Value, info: &Value) -> (&'static str, bool) {
    let ok = obj["auto_refresh"]
        .as_bool()
        .or_else(|| obj["has_refresh"].as_bool())
        .or_else(|| info["has_refresh"].as_bool())
        == Some(true);
    if ok { ("正常", true) } else { ("关闭", false) }
}


fn is_active_profile(snap: &Value, p: &Value) -> bool {
    let active_id = str_at(snap, &["/active_profile_id", "/current_active/id"]);
    p["is_active"] == true || p["is_live_active"] == true || (!active_id.is_empty() && str_at(p, &["/id"]) == active_id)
}
/// Id of the card in use; a sign-in that is not saved as a profile has a card too.
fn active_key(snap: &Value) -> String {
    snap["profiles"].as_array().into_iter().flatten().find(|p| is_active_profile(snap, p)).map(|p| str_at(p, &["/id"])).filter(|i| !i.is_empty()).unwrap_or("@active").to_owned()
}

pub fn sync_zone(ui: &MainWindow, snapshot: &Value) {
    let page = ui.get_page();
    ZONE_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        if c.page != page {
            c.pending_id.clear();
            c.pending_action.clear();
            c.expanded_cards.clear();
        }
        // The account in use lies open at first, and again after a switch.
        let active = active_key(snapshot);
        if c.page != page || c.shown_active != active {
            c.expanded_cards = HashSet::from([active.clone()]);
            c.shown_active = active;
        }
        c.page = page;
        c.snapshot = snapshot.clone();
    });
    render_from_cache(ui);
}

/// One card is open at a time; with all of them open, each closes by itself.
pub fn toggle_deck_card(ui: &MainWindow, id: &str) {
    ZONE_CACHE.with(|cell| {
        let open = &mut cell.borrow_mut().expanded_cards;
        if !open.remove(id) {
            if open.len() < 2 { open.clear(); }
            open.insert(id.to_owned());
        }
    });
    render_from_cache(ui);
}

pub fn toggle_deck_all(ui: &MainWindow) {
    ZONE_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        let ids: Vec<String> = ZoneState::get(ui).get_deck_cards().iter().map(|d| d.id.to_string()).collect();
        let all = ids.iter().all(|i| c.expanded_cards.contains(i));
        c.expanded_cards = if all { ids.into_iter().take(1).collect() } else { ids.into_iter().collect() };
    });
    render_from_cache(ui);
}

const CARD: i32 = 236;
const HEAD: i32 = 54;
/// How far a closed card reaches below the one that lies over it, or into the pocket.
const TUCK: i32 = 22;

/// `(top, height)` of every card, and the height of the whole wallet with its pocket.
fn wallet_layout(open: &[bool]) -> (Vec<(i32, i32)>, i32) {
    let mut top = 4;
    let cards = open.iter().map(|o| {
        let at = (top, if *o { CARD } else { HEAD + TUCK });
        top += if *o { CARD + 8 } else { HEAD };
        at
    }).collect();
    (cards, top + 16)
}

type CardWindow = (&'static str, Option<f64>, String);
/// The two allowances printed on a card: 5 hours and week for Codex, the two model groups for Antigravity.
fn card_quota(page: i32, q: &Value) -> [CardWindow; 2] {
    if page == 13 {
        let one = |label, keys: [&str; 3]| { let w = keys.iter().map(|k| &q[*k]).find(|w| w.is_object()).unwrap_or(&Value::Null); (label, remaining_from_window(w), reset_label(w)) };
        return [one("5 小时", ["primary_window", "five_hour", "primary"]), one("本周", ["secondary_window", "weekly", "secondary"])];
    }
    // What the running client reports: one entry per model group.
    if let Some(groups) = q.as_array().filter(|g| !g.is_empty()) {
        let one = |label, second: bool| {
            let w = groups.iter().enumerate().find(|(i, g)| { let n = str_at(g, &["/displayName", "/name"]).to_lowercase(); (n.contains("claude") || n.contains("gpt") || (*i == 1 && !n.contains("gemini"))) == second }).map_or(&Value::Null, |g| &g.1["buckets"][0]);
            (label, remaining_from_window(w), reset_label(w))
        };
        return [one("Gemini", false), one("Claude / GPT", true)];
    }
    let s = &q["summary"];
    // The narrower of the two windows is what holds the account back.
    let group = |label, key: &str, plain: &str| {
        let least = ["5h", "weekly"].iter().filter_map(|w| Some((s[format!("{key}_{w}_pct")].as_f64()?, *w))).min_by(|a, b| a.0.total_cmp(&b.0));
        match least {
            Some((pct, w)) => {
                let reset = s[format!("{key}_{w}_reset_epoch")].as_f64().map(|e| fmt_secs_left(e as i64 - crate::dashboard::now_unix_secs())).unwrap_or_default();
                (label, Some(pct.clamp(0.0, 100.0)), if w == "5h" { reset } else { format!("本周 {reset}").trim().to_owned() })
            }
            None => (label, remaining_from_window(&q[plain]), reset_label(&q[plain])),
        }
    };
    [group("Gemini", "gemini", "primary"), group("Claude / GPT", "tp", "secondary")]
}

pub fn request_action(
    ui: &MainWindow,
    action: &str,
    target_id: &str,
    sub: &str,
    enabled: bool,
) -> Option<(String, String, String, Option<bool>, String)> {
    let needs_confirm = matches!(action, "switch" | "delete" | "toggle");
    if needs_confirm {
        let confirmed_now = ZONE_CACHE.with(|cell| {
            let mut c = cell.borrow_mut();
            if c.pending_id == target_id && c.pending_action == action {
                c.pending_id.clear();
                c.pending_action.clear();
                true
            } else {
                c.pending_id = target_id.to_owned();
                c.pending_action = action.to_owned();
                false
            }
        });
        render_from_cache(ui);
        if !confirmed_now {
            ui.set_panel_status(format!("请再次点击「{action}」确认操作").into());
            return None;
        }
    }
    Some((
        action.to_owned(),
        target_id.to_owned(),
        sub.to_owned(),
        Some(enabled),
        String::new(),
    ))
}

pub fn cancel_confirm(ui: &MainWindow) {
    ZONE_CACHE.with(|cell| {
        let mut c = cell.borrow_mut();
        c.pending_id.clear();
        c.pending_action.clear();
    });
    render_from_cache(ui);
}

pub fn copy_handoff(ui: &MainWindow, idx: i32) {
    let text = match idx {
        1 => HANDOFF_PROMPT_1,
        2 => HANDOFF_PROMPT_2,
        _ => return,
    };
    #[cfg(windows)]
    let ok = crate::selection::write_text(text);
    #[cfg(not(windows))]
    let ok = false;

    let zs = ZoneState::get(ui);
    if ok || ui.get_demo() {
        zs.set_handoff_copied_idx(idx);
        ui.set_panel_status("已复制接力提示词到剪贴板".into());
        let weak = ui.as_weak();
        Timer::single_shot(Duration::from_millis(1800), move || {
            if let Some(u) = weak.upgrade() {
                ZoneState::get(&u).set_handoff_copied_idx(0);
            }
        });
    } else {
        ui.set_panel_status("写入剪贴板失败，请重试".into());
    }
}

fn render_from_cache(ui: &MainWindow) {
    ZONE_CACHE.with(|cell| {
        let cache = cell.borrow();
        let page = cache.page;
        let snap = &cache.snapshot;
        let zs = ZoneState::get(ui);
        zs.set_handoff_prompt_1(HANDOFF_PROMPT_1.into());
        zs.set_handoff_prompt_2(HANDOFF_PROMPT_2.into());
        zs.set_pending_confirm_id(cache.pending_id.as_str().into());
        zs.set_pending_confirm_action(cache.pending_action.as_str().into());

        if matches!(page, 13 | 14) {
            render_account_zone(
                &zs,
                page,
                snap,
                &cache.pending_id,
                &cache.pending_action,
                &cache.expanded_cards,
            );
        }
    });
}

fn render_account_zone(
    zs: &ZoneState,
    page: i32,
    snap: &Value,
    pending_id: &str,
    pending_action: &str,
    expanded_cards: &HashSet<String>,
) {
    let profiles = snap["profiles"].as_array().cloned().unwrap_or_default();
    let active_id = str_at(snap, &["/active_profile_id", "/current_active/id"]).to_owned();

    let cur_obj = &snap["current_active"];
    let active_prof = profiles.iter().find(|p| {
        p["is_active"] == true
            || p["is_live_active"] == true
            || (!active_id.is_empty() && str_at(p, &["/id"]) == active_id)
    });
    let active_prof_info = active_prof.map(|p| &p["info"]).unwrap_or(&Value::Null);

    let active_email = mask_email(
        [
            str_at(cur_obj, &["/email"]),
            active_prof.map_or("", |p| str_at(p, &["/email", "/info/email"])),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default(),
    );
    let active_name = active_prof
        .map(|p| str_at(p, &["/name", "/label", "/nickname"]))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let e = str_at(cur_obj, &["/label", "/name"]);
            (!e.is_empty()).then_some(e)
        })
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if !active_email.is_empty() {
                active_email.clone()
            } else if active_id.is_empty() {
                "未检测到当前登录".to_owned()
            } else {
                "当前激活凭据".to_owned()
            }
        });

    let active_plan = [
        str_at(cur_obj, &["/plan", "/plan_type"]),
        active_prof.map_or("", |p| str_at(p, &["/info/plan_type", "/plan"])),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or(if page == 14 { "Antigravity" } else { "Codex" });

    let token_ttl = fmt_ttl(cur_obj, active_prof_info);
    let (auto_refresh_text, auto_refresh_ok) = auto_refresh_info(cur_obj, active_prof_info);
    let has_active = active_prof.is_some() || cur_obj.is_object();
    zs.set_active_card(ZoneActiveCard { id: active_id.clone().into() });

    let live_quota = if page == 13 && snap["active_quota"].is_object() { &snap["active_quota"] } else if page == 14 && snap["quota"].as_array().is_some_and(|g| !g.is_empty()) { &snap["quota"] } else { active_prof.map_or(&Value::Null, |p| &p["quota"]) };
    let shown = |[a, b]: [CardWindow; 2], card: ZoneDeckCard| {
        let text = |v: Option<f64>| v.map_or("未知".to_owned(), |v| format!("剩 {v:.0}%"));
        let part = |v: Option<f64>| (v.unwrap_or(0.0) / 100.0) as f32;
        ZoneDeckCard {
            hint: a.1.map(|v| format!("{} 剩 {v:.0}%", if page == 13 { "5h" } else { "Gemini" })).unwrap_or_default().into(),
            q1_label: a.0.into(), q1: part(a.1), q1_text: text(a.1).into(), q1_reset: a.2.into(),
            q2_label: b.0.into(), q2: part(b.1), q2_text: text(b.1).into(), q2_reset: b.2.into(),
            ..card
        }
    };
    let mut deck = vec![shown(card_quota(page, live_quota), ZoneDeckCard {
        id: active_key(snap).into(),
        name: active_name.into(),
        masked_email: if active_email.is_empty() { "未读取邮箱".into() } else { active_email.into() },
        plan: active_plan.to_uppercase().into(),
        is_active: has_active,
        token_ttl: token_ttl.into(),
        auto_refresh_text: auto_refresh_text.into(),
        auto_refresh_ok,
        note: if has_active { Default::default() } else { "先在本机 CLI / IDE 登录，再点击右上角「保存当前登录」".into() },
        ..Default::default()
    })];
    for (idx, p) in profiles.iter().enumerate().filter(|(_, p)| !is_active_profile(snap, p)) {
        let id = str_at(p, &["/id"]);
        let masked = mask_email(str_at(p, &["/email", "/info/email"]));
        let name = [str_at(p, &["/name", "/label", "/nickname"]), masked.as_str()].into_iter().find(|s| !s.is_empty()).map_or_else(|| format!("备用账号 {}", idx + 1), str::to_owned);
        let plan = str_at(p, &["/info/plan_type", "/plan", "/site", "/quota/tier"]);
        let (refresh, refresh_ok) = auto_refresh_info(p, &p["info"]);
        deck.push(shown(card_quota(page, &p["quota"]), ZoneDeckCard {
            confirm_switch: pending_id == id && pending_action == "switch",
            confirm_delete: pending_id == id && pending_action == "delete",
            // By place in the list, so a card keeps its colour when another account is in use.
            tone: (idx % 5) as i32,
            token_ttl: fmt_ttl(p, &p["info"]).into(),
            auto_refresh_text: refresh.into(),
            auto_refresh_ok: refresh_ok,
            id: id.into(),
            name: name.into(),
            masked_email: if masked.is_empty() { "未标注邮箱".into() } else { masked.into() },
            plan: if plan.is_empty() { "预设".into() } else { plan.to_uppercase().into() },
            ..Default::default()
        }));
    }
    for c in &mut deck { c.open = expanded_cards.contains(c.id.as_str()); }
    let (places, height) = wallet_layout(&deck.iter().map(|c| c.open).collect::<Vec<_>>());
    for (c, (top, tall)) in deck.iter_mut().zip(places) { (c.top, c.tall) = (top, tall); }
    zs.set_deck_total_count(profiles.len() as i32);
    zs.set_deck_backups(deck.len() as i32 - 1);
    zs.set_deck_all_expanded(deck.len() > 1 && deck.iter().all(|c| c.open));
    zs.set_deck_height(height);
    // The same cards are changed in place: only then do they slide instead of being drawn anew.
    let held = zs.get_deck_cards();
    if held.row_count() == deck.len() && held.iter().zip(&deck).all(|(a, b)| a.id == b.id) {
        for (i, c) in deck.into_iter().enumerate() { held.set_row_data(i, c); }
    } else {
        zs.set_deck_cards(deck.as_slice().into());
    }

    // Concentric Dual Quota Rings (Outer = 5h / Gemini; Inner = 7d / Claude)
    let mut bars: Vec<ZoneQuotaBar> = Vec::new();
    let (mut outer_pct, mut inner_pct) = (0.0f64, 0.0f64);
    let (mut outer_lbl, mut inner_lbl) = ("5h 窗口", "7d 周配额");

    if page == 13 {
        let aq = &snap["active_quota"];
        let fallback_q = active_prof.map(|p| &p["quota"]).unwrap_or(&Value::Null);
        let five = if aq["primary_window"].is_object() {
            &aq["primary_window"]
        } else if aq["five_hour"].is_object() {
            &aq["five_hour"]
        } else {
            &fallback_q["primary"]
        };
        let week = if aq["secondary_window"].is_object() {
            &aq["secondary_window"]
        } else if aq["weekly"].is_object() {
            &aq["weekly"]
        } else {
            &fallback_q["secondary"]
        };
        let five_val = remaining_from_window(five);
        let week_val = remaining_from_window(week);
        outer_pct = five_val.unwrap_or(0.0);
        inner_pct = week_val.unwrap_or(0.0);
        let r5 = reset_label(five);
        let r7 = reset_label(week);
        bars.push(ZoneQuotaBar {
            label: "5 小时短期窗口".into(),
            pct: (outer_pct / 100.0) as f32,
            pct_text: if five_val.is_some() { format!("{outer_pct:.0}% 剩余").into() } else { "未知".into() },
            reset_text: r5.into(),
            is_secondary: false,
        });
        bars.push(ZoneQuotaBar {
            label: "7 天周配额窗口".into(),
            pct: (inner_pct / 100.0) as f32,
            pct_text: if week_val.is_some() { format!("{inner_pct:.0}% 剩余").into() } else { "未知".into() },
            reset_text: r7.into(),
            is_secondary: true,
        });
    } else {
        outer_lbl = "Gemini";
        inner_lbl = "Claude / GPT";
        let groups = snap["quota"].as_array().cloned().unwrap_or_default();
        for (i, g) in groups.iter().enumerate() {
            let name = str_at(g, &["/displayName", "/name"]);
            let bucket = g["buckets"].as_array().and_then(|b| b.first()).unwrap_or(&Value::Null);
            let pct = remaining_from_window(bucket).unwrap_or(0.0);
            let rst = reset_label(bucket);
            let lower_name = name.to_lowercase();
            if lower_name.contains("claude") || lower_name.contains("gpt") || i == 1 {
                inner_pct = pct;
            } else {
                outer_pct = pct;
            }
            bars.push(ZoneQuotaBar {
                label: if name.is_empty() { format!("模型组 {}", i + 1) } else { name.to_owned() }.into(),
                pct: (pct / 100.0) as f32,
                pct_text: format!("{pct:.0}% 剩余").into(),
                reset_text: rst.into(),
                is_secondary: i > 0,
            });
        }
        if bars.is_empty() {
            outer_pct = remaining_from_window(&active_prof.map(|p| &p["quota"]["primary"]).unwrap_or(&Value::Null)).unwrap_or(0.0);
            inner_pct = remaining_from_window(&active_prof.map(|p| &p["quota"]["secondary"]).unwrap_or(&Value::Null)).unwrap_or(0.0);
            bars.push(ZoneQuotaBar {
                label: "Gemini 模型配额".into(),
                pct: (outer_pct / 100.0) as f32,
                pct_text: format!("{outer_pct:.0}% 剩余").into(),
                reset_text: Default::default(),
                is_secondary: false,
            });
            bars.push(ZoneQuotaBar {
                label: "Claude / GPT-OSS 配额".into(),
                pct: (inner_pct / 100.0) as f32,
                pct_text: format!("{inner_pct:.0}% 剩余").into(),
                reset_text: Default::default(),
                is_secondary: true,
            });
        }
    }

    zs.set_outer_track_cmd(svg_ring_track(70.0, 70.0, 54.0).into());
    zs.set_inner_track_cmd(svg_ring_track(70.0, 70.0, 38.0).into());
    zs.set_outer_arc_cmd(svg_ring_arc(70.0, 70.0, 54.0, outer_pct).into());
    zs.set_inner_arc_cmd(svg_ring_arc(70.0, 70.0, 38.0, inner_pct).into());
    zs.set_outer_pct_text(format!("{outer_pct:.0}%").into());
    zs.set_inner_pct_text(format!("{inner_pct:.0}%").into());
    zs.set_outer_label(outer_lbl.into());
    zs.set_inner_label(inner_lbl.into());
    zs.set_ring_center_val(format!("{outer_pct:.0}%").into());
    zs.set_ring_center_sub(if page == 14 { "Gemini 剩余".into() } else { "5h 剩余".into() });
    zs.set_quota_bars(bars.as_slice().into());
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_emails_and_computes_concentric_arcs() {
        assert_eq!(mask_email("alice.wang@example.com"), "al•••@example.com");
        assert_eq!(mask_email(""), "");
        assert_eq!(svg_ring_arc(70.0, 70.0, 54.0, 0.0), "");
        assert!(svg_ring_arc(70.0, 70.0, 54.0, 100.0).starts_with("M 70.00 16.00 A 54.00 54.00 0 1 1 70.00 124.00"));
        assert!(svg_ring_arc(70.0, 70.0, 54.0, 75.0).contains(" 0 1 1 "));
        assert!(svg_ring_arc(70.0, 70.0, 54.0, 25.0).contains(" 0 0 1 "));
    }


    #[test]
    fn wallet_shows_heads_and_one_whole_card() {
        assert_eq!(wallet_layout(&[true, false, false]), (vec![(4, 236), (248, 76), (302, 76)], 372));
        // Opening the second one closes the first: only heads lie above it.
        assert_eq!(wallet_layout(&[false, true, false]).0, [(4, 76), (58, 236), (302, 76)]);
        assert_eq!(wallet_layout(&[true, true]).1, 4 + 2 * 244 + 16);
    }

    #[test]
    fn card_quota_reads_both_zones() {
        let codex = card_quota(13, &json!({"primary_window": {"used_percent": 36}, "secondary": {"remaining_percent": 50}}));
        assert_eq!((codex[0].1, codex[1].1), (Some(64.0), Some(50.0)));
        let agy = card_quota(14, &json!({"summary": {"gemini_5h_pct": null, "gemini_weekly_pct": 80, "tp_5h_pct": 10, "tp_weekly_pct": 60}}));
        assert_eq!((agy[0].1, agy[1].1), (Some(80.0), Some(10.0)));
        assert!(agy[0].2.starts_with("本周"));
        let live = card_quota(14, &json!([{"displayName": "Gemini Models", "buckets": [{"remainingFraction": 0.86}]}, {"displayName": "Claude", "buckets": [{"remainingFraction": 0.62}]}]));
        assert_eq!((live[0].1, live[1].1), (Some(86.0), Some(62.0)));
        assert_eq!(card_quota(14, &Value::Null)[0].1, None);
    }

    #[test]
    fn parses_live_codex_windows_info_email_and_ttl() {
        let q = json!({
            "ok": true,
            "primary_window": {"used_percent": 22, "reset_after_seconds": 3900},
            "secondary_window": {"used_percent": 40, "reset_after_seconds": 172800}
        });
        assert_eq!(remaining_from_window(&q["primary_window"]), Some(78.0));
        assert_eq!(remaining_from_window(&q["secondary_window"]), Some(60.0));
        assert_eq!(reset_label(&q["primary_window"]), "1 小时 5 分钟后重置");
        assert_eq!(reset_label(&q["secondary_window"]), "2 天 0 小时后重置");

        let prof = json!({"id": "p1", "info": {"email": "bob@example.com", "exp_minutes": 1500, "has_refresh": true}});
        assert_eq!(mask_email(str_at(&prof, &["/email", "/info/email"])), "bo•••@example.com");
        assert_eq!(fmt_ttl(&prof, &prof["info"]), "1 天 1 时");
        assert_eq!(auto_refresh_info(&prof, &prof["info"]), ("正常", true));
    }
}
