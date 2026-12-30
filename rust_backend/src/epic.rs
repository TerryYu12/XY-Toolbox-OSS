//! Free games of the week in the Epic store: finding them and the record of claims (`epic_claimer.py`).
//! Claiming needs a window with the user's Epic login; `set_window` connects it.
use crate::{fetch::Net, py};
use serde_json::{json, Value};
use std::{fs, path::{Path, PathBuf}, sync::{Arc, Mutex, MutexGuard}, thread, time::{Duration, Instant}};

pub const PROMOTIONS: &str = "https://store-site-backend-static.ak.epicgames.com/freeGamesPromotions?locale=zh-CN&country=CN&allowCountries=CN";
const STORE: &str = "https://store.epicgames.com/zh-CN/p/";
const HEADERS: [(&str, &str); 3] = [("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36"), ("Accept", "application/json, text/plain, */*"), ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")];
const STALE_S: f64 = 2.0 * 3600.0;
/// Automatic attempts for one game on one day, and the pause between two automatic runs.
const ATTEMPTS: i64 = 3;
const PAUSE: Duration = Duration::from_secs(600);

/// One result per game in the end: `claimed`, `owned` or `failed`.
pub type Finish = Box<dyn FnOnce(Vec<String>) + Send>;
/// Opens the claim window for these games; false when it cannot.
pub type Window = Box<dyn Fn(Vec<Value>, Finish) -> bool + Send + Sync>;
#[derive(Default)]
struct Run { running: bool, progress: Vec<(String, String)>, last_auto: Option<Instant> }
pub struct Epic { net: Net, file: PathBuf, writing: Mutex<()>, run: Mutex<Run>, window: Mutex<Option<Window>> }

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
fn list(v: &Value) -> impl Iterator<Item = &Value> { v.as_array().into_iter().flatten() }
/// Announced mystery games have a slug such as `[]`.
fn slug(v: &Value) -> Option<String> { let s = py::text(v).trim().to_owned(); (!["", "[]", "null", "none", "undefined"].contains(&s.to_lowercase().as_str())).then_some(s) }

fn game(e: &Value) -> Option<Value> {
    let pages = &e["catalogNs"]["mappings"];
    let slug = list(pages).filter(|m| m["pageType"] == "productHome").find_map(|m| slug(&m["pageSlug"])).or_else(|| list(pages).find_map(|m| slug(&m["pageSlug"])))
        .or_else(|| slug(&slug(&e["productSlug"])?.split('/').next()?.into())).or_else(|| slug(&e["urlSlug"]))?;
    let or_slug = |v: &Value| if py::truthy(v) { v.clone() } else { json!(slug) };
    let image = list(&e["keyImages"]).find(|i| i["type"] == "OfferImageWide").map(|i| py::text(&i["url"])).unwrap_or_default();
    Some(json!({"id": or_slug(&e["id"]), "title": or_slug(&e["title"]), "slug": slug, "image": image, "url": format!("{STORE}{slug}")}))
}
/// The free offers of one promotion.
fn free(promotion: &Value) -> impl Iterator<Item = &Value> { list(&promotion["promotionalOffers"]).filter(|o| o["discountSetting"]["discountPercentage"].as_f64() == Some(0.0)) }
fn games(answer: &Value, now: i64) -> (Vec<Value>, Vec<Value>) {
    let (mut current, mut coming, mut seen) = (Vec::new(), Vec::new(), Vec::new());
    for e in list(&answer["data"]["Catalog"]["searchStore"]["elements"]) {
        let Some(mut item) = game(e) else { continue };
        let time = |v: &Value| py::time(v).map(|t| t.timestamp_micros());
        let open = |o: &&Value| time(&o["startDate"]).is_none_or(|t| t <= now) && time(&o["endDate"]).is_none_or(|t| now <= t);
        // With several promotions the first open offer of the last one counts.
        let active = list(&e["promotions"]["promotionalOffers"]).filter_map(|p| free(p).find(open)).last();
        let Some(offer) = active.or_else(|| list(&e["promotions"]["upcomingPromotionalOffers"]).flat_map(free).next()) else { continue };
        if seen.contains(&item["id"]) { continue; }
        seen.push(item["id"].clone());
        item["start"] = offer["startDate"].clone();
        item["end"] = offer["endDate"].clone();
        if active.is_some() { current.push(item) } else { coming.push(item) }
    }
    coming.sort_by_key(|g| py::text(&g["start"]));
    (current, coming)
}

impl Epic {
    pub fn new(dir: &Path, replay: Option<&Path>) -> Self { Self { net: Net::new(replay), file: dir.join("epic_claimer_cache.json"), writing: Mutex::default(), run: Mutex::default(), window: Mutex::default() } }
    #[allow(dead_code, reason = "the claim window is the next step of phase 3")]
    pub fn set_window(&self, window: Window) { *guard(&self.window) = Some(window); }
    fn cache(&self) -> Value { fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({})) }
    /// Reads, changes and writes the cache; one at a time, as pages, schedule and window all do this.
    fn change<T>(&self, edit: impl FnOnce(&mut Value) -> T) -> T {
        let _one = guard(&self.writing);
        let mut cache = self.cache();
        for key in ["claims", "attempts"] { if cache.get(key).is_some_and(|v| !v.is_object()) { cache[key] = json!({}); } }
        let out = edit(&mut cache);
        if let Err(e) = py::write_json(&self.file, &cache) { eprintln!("[epic] record not saved: {e}"); }
        out
    }
    fn second(&self) -> String { self.net.now().format("%Y-%m-%dT%H:%M:%S").to_string() }
    fn tries(&self, cache: &Value, id: &Value) -> i64 { py::int(&cache["attempts"][self.today_of(id)]) }
    fn today_of(&self, id: &Value) -> String { format!("{}|{}", self.net.today(), py::text(id)) }

    /// `/api/games/epic/refresh`
    pub fn refresh(&self, force: bool) -> Value {
        let now = self.net.now();
        let seconds = now.timestamp_micros() as f64 / 1e6;
        if !force && seconds - self.cache()["lastCheckOkAt"].as_f64().unwrap_or(0.0) < 60.0 { return json!({"ok": true, "cached": true}); }
        let mut answer = Err(String::new());
        for attempt in 0..3 {
            if attempt > 0 { self.net.pause(Duration::from_millis(1500)); }
            answer = self.net.get_as(PROMOTIONS, 15, &HEADERS).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string()));
            if answer.is_ok() { break; }
        }
        let at = self.second();
        match answer {
            Err(e) => self.change(|c| { c["lastCheckAt"] = json!(at); c["lastCheckError"] = json!(e); json!({"ok": false, "error": e}) }),
            Ok(v) => {
                let (current, coming) = games(&v, now.timestamp_micros());
                self.change(|c| {
                    let out = json!({"ok": true, "current": current.len(), "upcoming": coming.len()});
                    for (k, v) in [("current", json!(current)), ("upcoming", json!(coming)), ("lastCheckAt", json!(at)), ("lastCheckOkAt", json!(seconds)), ("lastCheckError", Value::Null)] { c[k] = v; }
                    out
                })
            }
        }
    }
    /// `/api/games/epic`
    pub fn state(&self) -> Value {
        let cache = self.cache();
        let or_empty = |key: &str| if py::truthy(&cache[key]) { cache[key].clone() } else { json!([]) };
        let current = list(&cache["current"]).map(|g| {
            let mut out = g.clone();
            let claim = &cache["claims"][py::text(&g["id"])];
            out["status"] = if py::truthy(claim) { "claimed" } else if self.tries(&cache, &g["id"]) >= ATTEMPTS { "attempted" } else { "unclaimed" }.into();
            if py::truthy(claim) { out["claimedAt"] = claim["claimedAt"].clone(); }
            out
        }).collect::<Vec<_>>();
        let mut history = cache["claims"].as_object().into_iter().flatten().map(|(id, claim)| { let mut out = claim.clone(); if out.is_object() { out["offerId"] = json!(id); } out }).filter(Value::is_object).collect::<Vec<_>>();
        history.sort_by_key(|c| std::cmp::Reverse(py::text(&c["claimedAt"])));
        let run = guard(&self.run);
        json!({"ok": true, "current": current, "upcoming": or_empty("upcoming"), "lastCheck": cache["lastCheckAt"], "lastCheckError": cache["lastCheckError"], "auto": cache.get("auto").is_none_or(py::truthy),
            "claiming": {"running": run.running, "progress": run.progress.iter().map(|(t, s)| json!({"title": t, "status": s})).collect::<Vec<_>>()}, "history": history})
    }
    /// `/api/games/epic/auto`
    pub fn set_auto(&self, on: bool) -> Value { self.change(|c| c["auto"] = on.into()); json!({"ok": true, "auto": on}) }
    /// What the window is doing with the game at this place, for the page.
    #[allow(dead_code, reason = "the claim window is the next step of phase 3")]
    pub fn progress(&self, place: usize, status: &str) { if let Some(p) = guard(&self.run).progress.get_mut(place) { p.1 = status.into(); } }

    /// `/api/games/epic/claim`: the given games, or all that have not been claimed.
    pub fn claim(self: &Arc<Self>, ids: Option<&[Value]>, automatic: bool) -> Value {
        let no = |reason: &str| json!({"ok": false, "started": false, "reason": reason});
        let cache = self.cache();
        let ids = ids.filter(|i| !i.is_empty());
        let items = list(&cache["current"]).filter(|g| match ids {
            Some(ids) => ids.contains(&g["id"]),
            None => cache["claims"].get(py::text(&g["id"])).is_none() && (!automatic || self.tries(&cache, &g["id"]) < ATTEMPTS),
        }).cloned().collect::<Vec<_>>();
        if items.is_empty() { return no(if automatic { "没有可领取的游戏（已领取或今日尝试已达上限）" } else { "没有可领取的游戏（所有游戏已在库中）" }); }
        {
            let mut run = guard(&self.run);
            if run.running { return no("领取正在进行中"); }
            if automatic && run.last_auto.is_some_and(|t| t.elapsed() < PAUSE) { return no("距上次自动领取不足冷却时间"); }
            run.running = true;
            run.progress = items.iter().map(|g| (py::text(&g["title"]), "pending".into())).collect();
        }
        // Asked for by the user: earlier automatic failures of today no longer count.
        if !automatic { self.change(|c| for g in &items { if let Some(a) = c["attempts"].as_object_mut() { a.shift_remove(&self.today_of(&g["id"])); } }); }
        let (me, claimed) = (self.clone(), items.clone());
        let done: Finish = Box::new(move |results| me.finish(&claimed, &results));
        let started = guard(&self.window).as_ref().map(|open| open(items.clone(), done));
        if started == Some(true) { return json!({"ok": true, "started": true, "items": items.iter().map(|g| g["title"].clone()).collect::<Vec<_>>()}); }
        let mut run = guard(&self.run);
        run.running = false;
        run.progress.clear();
        no(if started.is_none() { "领取窗口未就绪（原生窗口不可用）" } else { "领取窗口未能启动" })
    }
    fn finish(&self, items: &[Value], results: &[String]) {
        self.change(|c| for (i, g) in items.iter().enumerate() {
            if results.get(i).is_some_and(|r| r == "claimed" || r == "owned") { c["claims"][py::text(&g["id"])] = json!({"title": g["title"], "claimedAt": self.second(), "method": "window"}); }
            else { let tries = self.tries(c, &g["id"]) + 1; c["attempts"][self.today_of(&g["id"])] = tries.into(); }
        });
        let mut run = guard(&self.run);
        run.running = false;
        run.last_auto = Some(Instant::now());
    }
    /// Every ten minutes: looks for games when the last look is two hours old, and claims what is new when that is switched on.
    pub fn schedule(self: Arc<Self>, wanted: impl Fn() -> bool) {
        loop {
            thread::sleep(PAUSE);
            if !wanted() { continue; }
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if self.net.now().timestamp() as f64 - self.cache()["lastCheckOkAt"].as_f64().unwrap_or(0.0) > STALE_S { self.refresh(false); }
                let state = self.state();
                if state["auto"] == true && list(&state["current"]).any(|g| g["status"] == "unclaimed") { let r = self.claim(None, true); eprintln!("[epic] automatic claim: {}", if r["started"] == true { r["items"].to_string() } else { py::text(&r["reason"]) }); }
            }));
            if ended.is_err() { eprintln!("[epic] the schedule ended abnormally once"); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn epic(name: &str, cache: Value) -> Arc<Epic> {
        let dir = std::env::temp_dir().join(format!("xy-epic-{name}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("epic_claimer_cache.json"), cache.to_string()).unwrap();
        Arc::new(Epic::new(&dir, None))
    }
    #[test]
    fn claims_are_recorded_and_limited() {
        let e = epic("claims", json!({"current": [{"id": "o1", "title": "一"}, {"id": "o2", "title": "二"}], "other": 1}));
        assert_eq!(e.claim(None, false)["reason"], "领取窗口未就绪（原生窗口不可用）");
        let open: Arc<Mutex<Vec<(usize, Finish)>>> = Arc::default();
        let seen = open.clone();
        e.set_window(Box::new(move |items, done| { guard(&seen).push((items.len(), done)); true }));
        let finish = |results: &[&str]| { let (n, done) = guard(&open).pop().unwrap(); done(results.iter().map(|r| r.to_string()).collect()); n };
        assert_eq!(e.claim(None, false)["started"], true);
        assert_eq!(e.claim(None, false)["reason"], "领取正在进行中");
        e.progress(1, "获取中");
        e.progress(9, "x");
        assert_eq!(e.state()["claiming"], json!({"running": true, "progress": [{"title": "一", "status": "pending"}, {"title": "二", "status": "获取中"}]}));
        assert_eq!(finish(&["owned", "failed"]), 2);
        let s = e.state();
        assert_eq!((&s["current"][0]["status"], &s["current"][1]["status"], &s["history"][0]["offerId"], &s["claiming"]["running"]), (&json!("claimed"), &json!("unclaimed"), &json!("o1"), &json!(false)));
        assert_eq!(e.claim(None, true)["reason"], "距上次自动领取不足冷却时间");
        for _ in 0..2 { guard(&e.run).last_auto = None; assert_eq!(e.claim(None, true)["started"], true); finish(&[]); }
        assert_eq!(e.state()["current"][1]["status"], "attempted");
        assert!(py::text(&e.claim(None, true)["reason"]).contains("上限"));
        // The user may try again, which also resets the count; a chosen game can be claimed once more.
        assert_eq!(e.claim(None, false)["started"], true);
        assert_eq!(e.state()["current"][1]["status"], "unclaimed");
        assert_eq!(finish(&["claimed"]), 1);
        assert!(py::text(&e.claim(None, false)["reason"]).contains("已在库中"));
        assert_eq!(e.claim(Some(&[json!("o2")]), false)["started"], true);
        finish(&["claimed"]);
        e.set_window(Box::new(|_, _| false));
        assert_eq!(e.claim(Some(&[json!("o1")]), false)["reason"], "领取窗口未能启动");
        assert_eq!((e.cache()["other"].as_i64(), e.state()["claiming"]["running"].as_bool()), (Some(1), Some(false)));
        let _ = fs::remove_dir_all(e.file.parent().unwrap());
    }
}
