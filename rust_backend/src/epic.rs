//! Free games in the Epic store: weekly giveaways, mobile giveaways, 0-cost sales, extras and claim tracking.
//! Claiming needs a window with the user's Epic login; `set_window` connects it.
use crate::{fetch::{self, Net}, py};
use chrono::{Datelike, DateTime, FixedOffset, NaiveDate, TimeZone, Utc};
use regex::Regex;
use serde_json::{json, Value};
use std::{collections::HashMap, fs, path::{Path, PathBuf}, sync::{Arc, LazyLock, Mutex, MutexGuard}, time::{Duration, Instant}};

pub const PROMOTIONS: &str = "https://store-site-backend-static.ak.epicgames.com/freeGamesPromotions?locale=zh-CN&country=CN&allowCountries=CN";
pub const MOBILE_DISCOVER: &str = "https://egs-platform-service.store.epicgames.com/api/v2/public/discover/home?count=10&country=US&locale=en&platform=android&start=0&store=EGS";
pub const STORE_GRAPHQL: &str = "https://store.epicgames.com/graphql";
pub const EXTRAS_PAGE: &str = "https://store.epicgames.com/zh-CN/sales-and-specials/epic-extras?lang=zh-CN";
pub const STORE_ROOT: &str = "https://store.epicgames.com/";
const STORE_HOST: &str = "https://store.epicgames.com/zh-CN";

const SALES_QUERY: &str = "query searchStoreQuery($count: Int, $start: Int, $country: String!) { Catalog { searchStore(onSale: true, priceRange: \"[0, 0]\", count: $count, start: $start, sortBy: \"currentPrice\", sortDir: \"ASC\", country: $country) { elements { title description offerType productSlug countriesBlacklist categories { path } offerMappings { pageSlug pageType } catalogNs { mappings(pageType: \"productHome\") { pageSlug pageType } } keyImages { type url } price(country: $country) { totalPrice { discountPrice originalPrice currencyCode fmtPrice { originalPrice } } lineOffers { appliedRules { endDate } } } promotions { promotionalOffers { promotionalOffers { startDate endDate discountSetting { discountPercentage } } } } } paging { count total } } } }";

const HEADERS: [(&str, &str); 3] = [
    ("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
    ("Accept", "application/json, text/plain, */*"),
    ("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8"),
];
const STALE_S: f64 = 2.0 * 3600.0;
/// Automatic attempts for one game on one day, and the pause between two automatic runs.
const ATTEMPTS: i64 = 3;
const PAUSE: Duration = Duration::from_secs(600);

static MOBILE_SLUG_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)-(?:android|ios)-[0-9a-f]{6}$").unwrap());
static CN_DATE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d{1,2})\s*月\s*(\d{1,2})\s*日").unwrap());

/// One result per game in the end: `claimed`, `owned`, `skip_region`, `skip_base`, `skip_priced`, `abort_price`, `rate_limited`, or `failed`.
pub type Finish = Box<dyn FnOnce(Vec<String>) + Send>;
/// Opens the claim window for these games; false when it cannot.
pub type Window = Box<dyn Fn(Vec<Value>, Finish) -> bool + Send + Sync>;
#[derive(Default)]
struct Run { running: bool, progress: Vec<(String, String)>, last_auto: Option<Instant> }
pub struct Epic { net: Net, file: PathBuf, writing: Mutex<()>, run: Mutex<Run>, window: Mutex<Option<Window>> }

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> { m.lock().unwrap_or_else(|e| e.into_inner()) }
fn list(v: &Value) -> impl Iterator<Item = &Value> { v.as_array().into_iter().flatten() }
/// Announced mystery games have a slug such as `[]`.
fn slug(v: &Value) -> Option<String> { let s = py::text(v).trim().to_owned(); (!["", "[]", "null", "none", "undefined", "/home"].contains(&s.to_lowercase().as_str())).then_some(s) }

fn is_addon_type(offer_type: &str) -> bool {
    let up = offer_type.to_ascii_uppercase();
    ["DLC", "ADD_ON", "ADDON", "CONSUMABLE", "VIRTUAL", "SUB"].iter().any(|k| up.contains(k))
}

fn encode_slug_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn is_skip_status(status: &str) -> bool {
    matches!(status, "skip_region" | "skip_base" | "skip_priced" | "abort_price")
}

fn skip_reason_text(status: &str) -> &'static str {
    match status {
        "skip_base" => "需要先拥有基础游戏",
        "skip_region" => "当前账号所在地区或平台不可领",
        "skip_priced" => "当前暂不可领或已恢复原价",
        "abort_price" => "结算页无法确认 0 元，已中止下单",
        _ => "",
    }
}

fn opt_out_list(cache: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for s in list(&cache["optOuts"]).filter_map(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if !out.iter().any(|x| x == s) {
            out.push(s.to_owned());
        }
    }
    out
}

fn auto_scope(cache: &Value) -> &str {
    cache["autoScope"].as_str().filter(|s| !s.is_empty()).unwrap_or("weekly_only")
}

fn resolve_slug_and_route(e: &Value, offer_type: &str) -> Option<(String, &'static str)> {
    let addon = is_addon_type(offer_type) || offer_type.eq_ignore_ascii_case("EXTRA");
    let pages = &e["catalogNs"]["mappings"];
    let off_pages = &e["offerMappings"];
    let pick = |arr: &Value, pt: Option<&str>| {
        list(arr).filter(|m| pt.is_none_or(|t| m["pageType"] == t)).find_map(|m| slug(&m["pageSlug"]))
    };
    let s = if addon {
        pick(off_pages, None)
            .or_else(|| pick(pages, Some("productHome")))
            .or_else(|| pick(pages, None))
            .or_else(|| pick(off_pages, Some("productHome")))
    } else {
        pick(pages, Some("productHome"))
            .or_else(|| pick(pages, None))
            .or_else(|| pick(off_pages, Some("productHome")))
            .or_else(|| pick(off_pages, None))
    }
    .or_else(|| slug(&slug(&e["productSlug"])?.split('/').next()?.into()))
    .or_else(|| slug(&e["urlSlug"]))?;
    let is_bundle = list(&e["categories"]).any(|c| c["path"] == "bundles");
    let route = if is_bundle { "bundle" } else { "p" };
    Some((s, route))
}

fn pick_image(e: &Value) -> String {
    for want in ["OfferImageWide", "Thumbnail", "OfferImageTall", "DieselStoreFrontWide"] {
        if let Some(url) = list(&e["keyImages"])
            .find(|i| i["type"] == want)
            .map(|i| py::text(&i["url"]))
            .filter(|u| !u.is_empty())
        {
            return url;
        }
    }
    String::new()
}

fn is_blacklisted(e: &Value, visitor_country: Option<&str>) -> bool {
    let target = visitor_country.unwrap_or("CN");
    list(&e["countriesBlacklist"]).any(|c| c.as_str().is_some_and(|s| s.eq_ignore_ascii_case(target)))
}

fn currency_symbol(cur: &str) -> String {
    match cur {
        "" | "CNY" => "¥".into(),
        "USD" => "$".into(),
        "HKD" => "HK$".into(),
        "EUR" => "€".into(),
        "GBP" => "£".into(),
        other => format!("{other} "),
    }
}

fn format_original_price(tp: &Value) -> String {
    let orig = tp["originalPrice"].as_i64().unwrap_or(0);
    if orig <= 0 {
        return String::new();
    }
    let cur = tp["currencyCode"].as_str().unwrap_or("");
    let fmt = tp["fmtPrice"]["originalPrice"].as_str().unwrap_or("").trim();
    if !fmt.is_empty() {
        return if fmt.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            format!("{}{fmt}", currency_symbol(cur))
        } else {
            fmt.to_owned()
        };
    }
    if orig % 100 == 0 {
        format!("{}{}", currency_symbol(cur), orig / 100)
    } else {
        format!("{}{:.2}", currency_symbol(cur), orig as f64 / 100.0)
    }
}

fn game(e: &Value) -> Option<Value> {
    let offer_type = py::text(&e["offerType"]);
    let (slug, route) = resolve_slug_and_route(e, &offer_type)?;
    let or_slug = |v: &Value| if py::truthy(v) { v.clone() } else { json!(slug) };
    Some(json!({
        "id": or_slug(&e["id"]),
        "title": or_slug(&e["title"]),
        "slug": slug,
        "image": pick_image(e),
        "url": format!("{STORE_HOST}/{route}/{}", encode_slug_segment(&slug)),
        "source": "weekly",
        "category": "weekly",
        "offerType": offer_type,
        "official": true,
        "regionHint": false,
        "originalPrice": "",
    }))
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

/// Parses Epic mobile `discover/home` shelf (`freeGame`) into unified items.
pub fn parse_mobile_discover(answer: &Value, now_us: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(shelf) = list(&answer["data"]).find(|m| m["type"] == "freeGame") else { return out };
    for offer in list(&shelf["offers"]) {
        let c = &offer["content"];
        let Some(slug) = slug(&c["mapping"]["slug"]) else { continue };
        let title = py::text(&c["title"]).trim().to_owned();
        if title.is_empty() { continue; }
        let mut purchases: Vec<&Value> = list(&c["purchase"]).collect();
        if purchases.is_empty() { continue; }
        purchases.sort_by_key(|p| py::time(&p["purchaseStateEffectiveDate"]).map_or(0, |t| t.timestamp_micros()));
        let started = purchases.iter()
            .filter(|p| py::time(&p["purchaseStateEffectiveDate"]).is_some_and(|t| t.timestamp_micros() <= now_us))
            .count();
        let idx = started.saturating_sub(1);
        let Some(cur) = purchases.get(idx).copied() else { continue };
        if cur["purchaseType"] != "Claim" { continue; }
        let next = purchases.get(idx + 1).copied();
        let end = if cur["discount"]["discountEndDate"].as_str().is_some_and(|s| !s.is_empty()) {
            cur["discount"]["discountEndDate"].clone()
        } else if let Some(n) = next {
            n["purchaseStateEffectiveDate"].clone()
        } else {
            Value::Null
        };
        let image = ["card16x9", "appIcon"].iter()
            .filter_map(|k| c["media"][k]["imageSrc"].as_str())
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_owned();
        out.push(json!({
            "id": format!("mobile:{}", encode_slug_segment(&slug)),
            "title": format!("{title}（Android）"),
            "slug": slug,
            "image": image,
            "url": format!("{STORE_HOST}/p/{}", encode_slug_segment(&slug)),
            "start": cur["purchaseStateEffectiveDate"],
            "end": end,
            "source": "mobile",
            "category": "mobile",
            "offerType": "MOBILE",
            "official": true,
            "regionHint": false,
            "originalPrice": "",
        }));
    }
    out
}

/// Parses GraphQL `searchStore(onSale: true, priceRange: "[0, 0]")` into `(items, total)`.
pub fn parse_zero_sales(answer: &Value, now_us: i64, visitor_country: Option<&str>) -> (Vec<Value>, usize) {
    let ss = &answer["data"]["Catalog"]["searchStore"];
    let elems = list(&ss["elements"]).collect::<Vec<_>>();
    let total = ss["paging"]["total"].as_u64().map(|n| n as usize).unwrap_or(elems.len());
    let mut out = Vec::new();
    for el in elems {
        let tp = &el["price"]["totalPrice"];
        let orig = tp["originalPrice"].as_i64().unwrap_or(0);
        let disc = tp["discountPrice"].as_i64().unwrap_or(-1);
        if orig <= 0 || disc != 0 { continue; }
        let offer_type = py::text(&el["offerType"]);
        let Some((slug, route)) = resolve_slug_and_route(el, &offer_type) else { continue };
        if MOBILE_SLUG_RE.is_match(&slug) { continue; }
        let category = if offer_type == "BASE_GAME" { "sale" } else { "dlc" };
        let mut start = Value::Null;
        let mut end = Value::Null;
        for grp in list(&el["promotions"]["promotionalOffers"]) {
            if let Some(off) = free(grp).find(|o| py::time(&o["endDate"]).is_none_or(|t| t.timestamp_micros() > now_us)) {
                start = off["startDate"].clone();
                end = off["endDate"].clone();
                break;
            }
        }
        if end.is_null() {
            let rule_end = &el["price"]["lineOffers"][0]["appliedRules"][0]["endDate"];
            if rule_end.as_str().is_some_and(|s| !s.is_empty()) {
                end = rule_end.clone();
            }
        }
        let title = py::text(&el["title"]).trim().to_owned();
        let title = if title.is_empty() { slug.clone() } else { title };
        out.push(json!({
            "id": format!("sale:{}", encode_slug_segment(&slug)),
            "title": title,
            "slug": slug,
            "image": pick_image(el),
            "url": format!("{STORE_HOST}/{route}/{}", encode_slug_segment(&slug)),
            "start": start,
            "end": end,
            "source": "sale",
            "category": category,
            "offerType": offer_type,
            "official": false,
            "regionHint": is_blacklisted(el, visitor_country),
            "originalPrice": format_original_price(tp),
        }));
    }
    (out, total)
}

fn extras_end_iso(hint: &str, now_us: i64) -> Option<String> {
    let caps = CN_DATE_RE.captures(hint)?;
    let mo: u32 = caps.get(1)?.as_str().parse().ok()?;
    let da: u32 = caps.get(2)?.as_str().parse().ok()?;
    let cst = FixedOffset::east_opt(8 * 3600)?;
    let now_utc = DateTime::<Utc>::from_timestamp_micros(now_us)?;
    let now_bj = now_utc.with_timezone(&cst);
    let yr = now_bj.year();
    let make = |y: i32| NaiveDate::from_ymd_opt(y, mo, da)?.and_hms_opt(0, 0, 0).and_then(|nd| cst.from_local_datetime(&nd).earliest());
    let mut target = make(yr)?;
    if target <= now_bj {
        target = make(yr + 1)?;
    }
    Some(target.with_timezone(&Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string())
}

/// Parses `epic-extras` HTML embedded `window.__REACT_QUERY_INITIAL_QUERIES__` offers.
pub fn parse_extras_html(html: &str, now_us: i64, visitor_country: Option<&str>) -> Option<Vec<Value>> {
    const MARKER: &str = "window.__REACT_QUERY_INITIAL_QUERIES__ = ";
    let idx = html.find(MARKER)?;
    let (root, _) = fetch::json_at(html, idx + MARKER.len())?;
    let queries = root["queries"].as_array()?;
    let mut end_hint = String::new();
    let mut raw_offers: Vec<Value> = Vec::new();
    for q in queries {
        let Some(modules) = q["state"]["data"]["Storefront"]["discoverLayout"]["modules"].as_array() else { continue };
        for m in modules {
            if m["type"] == "PageHeader" && end_hint.is_empty() {
                if let Some(desc) = m["description"].as_str() {
                    end_hint = desc.to_owned();
                }
            }
            for o in list(&m["offers"]) {
                let eo = if o["offer"].is_object() { &o["offer"] } else { o };
                if !eo["title"].as_str().unwrap_or("").trim().is_empty() {
                    raw_offers.push(eo.clone());
                }
            }
        }
    }
    let start_iso = DateTime::<Utc>::from_timestamp_micros(now_us)
        .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string());
    let end_iso = extras_end_iso(&end_hint, now_us);
    let mut out = Vec::new();
    let mut seen = Vec::<String>::new();
    for eo in raw_offers {
        let title = py::text(&eo["title"]).trim().to_owned();
        let Some((slug, route)) = resolve_slug_and_route(&eo, "EXTRA") else { continue };
        if seen.iter().any(|s| s == &slug) { continue; }
        seen.push(slug.clone());
        out.push(json!({
            "id": format!("extra:{}", encode_slug_segment(&slug)),
            "title": title,
            "slug": slug,
            "image": pick_image(&eo),
            "url": format!("{STORE_HOST}/{route}/{}", encode_slug_segment(&slug)),
            "start": start_iso,
            "end": end_iso,
            "source": "extra",
            "category": "dlc",
            "offerType": "EXTRA",
            "official": false,
            "regionHint": is_blacklisted(&eo, visitor_country),
            "originalPrice": "",
        }));
    }
    Some(out)
}

/// Merges all sources with priority `weekly > mobile > sale > extra` and retains unexpired cached entries when a source fails.
pub fn merge_sources(
    weekly: Vec<Value>,
    mobile: Vec<Value>,
    sales: Vec<Value>,
    extras: Vec<Value>,
    prev_current: &[Value],
    failed_sources: &[&str],
    now_us: i64,
) -> Vec<Value> {
    let keep_prev = |src: &str| -> Vec<Value> {
        if !failed_sources.contains(&src) {
            return Vec::new();
        }
        prev_current.iter().filter(|item| {
            item["source"] == src
                && py::time(&item["end"]).is_some_and(|t| t.timestamp_micros() > now_us)
        }).cloned().collect()
    };
    let mobile_items = if failed_sources.contains(&"mobile") { keep_prev("mobile") } else { mobile };
    let sale_items = if failed_sources.contains(&"sale") { keep_prev("sale") } else { sales };
    let extra_items = if failed_sources.contains(&"extra") { keep_prev("extra") } else { extras };

    let mut out: Vec<Value> = Vec::new();
    let mut index_by_key: HashMap<String, usize> = HashMap::new();
    for item in weekly.into_iter().chain(mobile_items).chain(sale_items).chain(extra_items) {
        let key = {
            let s = py::text(&item["slug"]).trim().to_lowercase();
            if s.is_empty() { py::text(&item["id"]).to_lowercase() } else { s }
        };
        if let Some(&pos) = index_by_key.get(&key) {
            if item["regionHint"] == true {
                out[pos]["regionHint"] = json!(true);
            }
        } else {
            index_by_key.insert(key, out.len());
            out.push(item);
        }
    }
    out
}

fn active_skip_status<'a>(cache: &'a Value, g: &Value) -> Option<&'a str> {
    let rec = cache["skips"].get(py::text(&g["id"]))?;
    let st = rec["status"].as_str().filter(|s| !s.is_empty())?;
    let until = rec["until"].as_str().unwrap_or("");
    let end = g["end"].as_str().unwrap_or("");
    if until.is_empty() || end.is_empty() || until == end {
        Some(st)
    } else {
        None
    }
}

impl Epic {
    pub fn new(dir: &Path, replay: Option<&Path>) -> Self { Self { net: Net::new(replay), file: dir.join("epic_claimer_cache.json"), writing: Mutex::default(), run: Mutex::default(), window: Mutex::default() } }
    pub fn set_window(&self, window: Window) { *guard(&self.window) = Some(window); }
    fn cache(&self) -> Value { fs::read(&self.file).ok().and_then(|b| serde_json::from_slice(&b).ok()).filter(Value::is_object).unwrap_or_else(|| json!({})) }
    /// Reads, changes and writes the cache; one at a time, as pages, schedule and window all do this.
    fn change<T>(&self, edit: impl FnOnce(&mut Value) -> T) -> T {
        let _one = guard(&self.writing);
        let mut cache = self.cache();
        for key in ["claims", "attempts", "skips", "sourceErrors"] {
            if cache.get(key).is_some_and(|v| !v.is_object()) {
                cache[key] = json!({});
            }
        }
        if cache.get("optOuts").is_some_and(|v| !v.is_array()) {
            cache["optOuts"] = json!([]);
        }
        let out = edit(&mut cache);
        if let Err(e) = py::write_json(&self.file, &cache) { eprintln!("[epic] record not saved: {e}"); }
        out
    }
    fn second(&self) -> String { self.net.now().format("%Y-%m-%dT%H:%M:%S").to_string() }
    fn tries(&self, cache: &Value, id: &Value) -> i64 { py::int(&cache["attempts"][self.today_of(id)]) }
    fn today_of(&self, id: &Value) -> String { format!("{}|{}", self.net.today(), py::text(id)) }

    fn fetch_sales(&self, now_us: i64, visitor_country: Option<&str>) -> Result<Vec<Value>, String> {
        let mut all = Vec::new();
        let mut fetched = 0usize;
        let headers: [(&str, &str); 4] = [
            HEADERS[0],
            HEADERS[1],
            HEADERS[2],
            ("Content-Type", "application/json"),
        ];
        for page in 0..3usize {
            let start = page * 40;
            let req_body = json!({
                "query": SALES_QUERY,
                "variables": {"count": 40, "start": start, "country": "CN"},
            })
            .to_string();
            let raw = self.net.post_json(STORE_GRAPHQL, 15, &headers, req_body.as_bytes()).map_err(|e| e.to_string())?;
            let v: Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
            let elem_len = v["data"]["Catalog"]["searchStore"]["elements"].as_array().map_or(0, Vec::len);
            if elem_len == 0 && !v["data"]["Catalog"]["searchStore"]["elements"].is_array() {
                let err = v["errors"][0]["message"].as_str().unwrap_or("返回格式异常");
                return Err(err.to_owned());
            }
            let (mut items, total) = parse_zero_sales(&v, now_us, visitor_country);
            all.append(&mut items);
            fetched += elem_len;
            if elem_len == 0 || fetched >= total { break; }
        }
        Ok(all)
    }

    /// `/api/games/epic/refresh`
    pub fn refresh(&self, force: bool) -> Value {
        let now = self.net.now();
        let now_us = now.timestamp_micros();
        let seconds = now_us as f64 / 1e6;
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
                let (weekly_cur, coming) = games(&v, now_us);
                let visitor_country = self.net
                    .head_header(STORE_ROOT, 5, &HEADERS, "x-egs-edge-ip-country")
                    .map(|s| s.trim().to_ascii_uppercase())
                    .filter(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_uppercase()));

                let mut source_errors = serde_json::Map::new();
                let mut failed_sources: Vec<&str> = Vec::new();

                let mobile = match self.net.get_as(MOBILE_DISCOVER, 15, &HEADERS)
                    .map_err(|e| e.to_string())
                    .and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string()))
                {
                    Ok(mv) => parse_mobile_discover(&mv, now_us),
                    Err(e) => {
                        source_errors.insert("mobile".into(), json!(e));
                        failed_sources.push("mobile");
                        Vec::new()
                    }
                };

                let sales = match self.fetch_sales(now_us, visitor_country.as_deref()) {
                    Ok(sv) => sv,
                    Err(e) => {
                        source_errors.insert("sale".into(), json!(e));
                        failed_sources.push("sale");
                        Vec::new()
                    }
                };

                let extras = match self.net.get_as(EXTRAS_PAGE, 15, &HEADERS).map_err(|e| e.to_string()) {
                    Ok(bytes) => {
                        let html = String::from_utf8_lossy(&bytes);
                        match parse_extras_html(&html, now_us, visitor_country.as_deref()) {
                            Some(ev) => ev,
                            None => {
                                source_errors.insert("extra".into(), json!("页面数据缺失"));
                                failed_sources.push("extra");
                                Vec::new()
                            }
                        }
                    }
                    Err(e) => {
                        source_errors.insert("extra".into(), json!(e));
                        failed_sources.push("extra");
                        Vec::new()
                    }
                };

                self.change(|c| {
                    let prev_current = c["current"].as_array().cloned().unwrap_or_default();
                    let merged = merge_sources(weekly_cur, mobile, sales, extras, &prev_current, &failed_sources, now_us);
                    let out = json!({"ok": true, "current": merged.len(), "upcoming": coming.len()});
                    c["current"] = json!(merged);
                    c["upcoming"] = json!(coming);
                    c["sourceErrors"] = Value::Object(source_errors);
                    c["visitorCountry"] = visitor_country.as_deref().map(|s| json!(s)).unwrap_or(Value::Null);
                    c["lastCheckAt"] = json!(at);
                    c["lastCheckOkAt"] = json!(seconds);
                    c["lastCheckError"] = Value::Null;
                    out
                })
            }
        }
    }

    /// `/api/games/epic`
    pub fn state(&self) -> Value {
        let cache = self.cache();
        let or_empty = |key: &str| if py::truthy(&cache[key]) { cache[key].clone() } else { json!([]) };
        let opt_outs = opt_out_list(&cache);
        let current = list(&cache["current"]).map(|g| {
            let mut out = g.clone();
            let id = py::text(&g["id"]);
            let claim = &cache["claims"][&id];
            let skip_st = active_skip_status(&cache, g);
            out["status"] = if py::truthy(claim) {
                "claimed".into()
            } else if let Some(st) = skip_st {
                st.into()
            } else if self.tries(&cache, &g["id"]) >= ATTEMPTS {
                "attempted".into()
            } else {
                "unclaimed".into()
            };
            if py::truthy(claim) { out["claimedAt"] = claim["claimedAt"].clone(); }
            if out.get("category").is_none_or(|v| !v.is_string()) { out["category"] = json!("weekly"); }
            if out.get("source").is_none_or(|v| !v.is_string()) { out["source"] = json!("weekly"); }
            if !out["regionHint"].is_boolean() { out["regionHint"] = json!(false); }
            if out.get("originalPrice").is_none_or(|v| !v.is_string()) { out["originalPrice"] = json!(""); }
            out["optOut"] = json!(opt_outs.iter().any(|x| x == &id));
            out["skipReason"] = json!(if py::truthy(claim) { "" } else { skip_st.map(skip_reason_text).unwrap_or("") });
            out
        }).collect::<Vec<_>>();
        let mut history = cache["claims"].as_object().into_iter().flatten().map(|(id, claim)| { let mut out = claim.clone(); if out.is_object() { out["offerId"] = json!(id); } out }).filter(Value::is_object).collect::<Vec<_>>();
        history.sort_by_key(|c| std::cmp::Reverse(py::text(&c["claimedAt"])));
        let visitor_country = cache["visitorCountry"].as_str().filter(|s| !s.is_empty()).map(|s| json!(s)).unwrap_or(Value::Null);
        let source_errors = if cache["sourceErrors"].is_object() { cache["sourceErrors"].clone() } else { json!({}) };
        let run = guard(&self.run);
        json!({"ok": true, "current": current, "upcoming": or_empty("upcoming"), "lastCheck": cache["lastCheckAt"], "lastCheckError": cache["lastCheckError"], "auto": cache.get("auto").is_none_or(py::truthy),
            "autoScope": auto_scope(&cache), "optOuts": opt_outs, "visitorCountry": visitor_country, "sourceErrors": source_errors,
            "claiming": {"running": run.running, "progress": run.progress.iter().map(|(t, s)| json!({"title": t, "status": s})).collect::<Vec<_>>()}, "history": history})
    }
    /// `/api/games/epic/auto`
    pub fn set_auto(&self, on: bool) -> Value { self.change(|c| c["auto"] = on.into()); json!({"ok": true, "auto": on}) }
    /// `/api/games/epic/optout`: marks or restores per-item opt-out entries.
    pub fn set_opt_out(&self, ids: &[String], opt_out: bool) -> Value {
        let updated = self.change(|c| {
            let mut list = opt_out_list(c);
            for raw in ids {
                let id = raw.trim();
                if id.is_empty() { continue; }
                if opt_out {
                    if !list.iter().any(|x| x == id) {
                        list.push(id.to_owned());
                    }
                } else {
                    list.retain(|x| x != id);
                }
            }
            c["optOuts"] = json!(list);
            list
        });
        json!({"ok": true, "optOuts": updated})
    }
    /// What the window is doing with the game at this place, for the page.
    pub fn progress(&self, place: usize, status: &str) { if let Some(p) = guard(&self.run).progress.get_mut(place) { p.1 = status.into(); } }

    /// `/api/games/epic/claim`: the given games, or all that have not been claimed.
    pub fn claim(self: &Arc<Self>, ids: Option<&[Value]>, automatic: bool) -> Value {
        let no = |reason: &str| json!({"ok": false, "started": false, "reason": reason});
        let cache = self.cache();
        let opt_outs = opt_out_list(&cache);
        let weekly_only = automatic && auto_scope(&cache) == "weekly_only";
        let ids = ids.filter(|i| !i.is_empty());
        let items = list(&cache["current"]).filter(|g| match ids {
            Some(ids) => ids.contains(&g["id"]),
            None => {
                let gid = py::text(&g["id"]);
                let scope_ok = !weekly_only || g["category"].as_str().unwrap_or("weekly") == "weekly";
                scope_ok
                    && cache["claims"].get(&gid).is_none()
                    && !opt_outs.iter().any(|x| x == &gid)
                    && active_skip_status(&cache, g).is_none()
                    && (!automatic || self.tries(&cache, &g["id"]) < ATTEMPTS)
            }
        }).cloned().collect::<Vec<_>>();
        if items.is_empty() { return no(if automatic { "没有可领取的游戏（已领取或今日尝试已达上限）" } else { "没有可领取的游戏（所有游戏已在库中）" }); }
        {
            let mut run = guard(&self.run);
            if run.running { return no("领取正在进行中"); }
            if automatic && run.last_auto.is_some_and(|t| t.elapsed() < PAUSE) { return no("距上次自动领取不足冷却时间"); }
            run.running = true;
            run.progress = items.iter().map(|g| (py::text(&g["title"]), "pending".into())).collect();
        }
        // Asked for by the user: earlier automatic failures and skips of today no longer count.
        if !automatic {
            self.change(|c| for g in &items {
                if let Some(a) = c["attempts"].as_object_mut() { a.shift_remove(&self.today_of(&g["id"])); }
                if let Some(s) = c["skips"].as_object_mut() { s.shift_remove(&py::text(&g["id"])); }
            });
        }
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
            let id = py::text(&g["id"]);
            let res = results.get(i).map(String::as_str).unwrap_or("failed");
            if res == "claimed" || res == "owned" {
                c["claims"][&id] = json!({"title": g["title"], "claimedAt": self.second(), "method": "window"});
                if let Some(s) = c["skips"].as_object_mut() { s.shift_remove(&id); }
            } else if is_skip_status(res) {
                c["skips"][&id] = json!({"status": res, "until": g["end"], "at": self.second()});
            } else {
                let tries = self.tries(c, &g["id"]) + 1;
                c["attempts"][self.today_of(&g["id"])] = tries.into();
            }
        });
        let mut run = guard(&self.run);
        run.running = false;
        run.last_auto = Some(Instant::now());
    }
    /// Every ten minutes: looks for games when the last look is two hours old, and claims what is new when that is switched on.
    /// Exits cleanly when the module is uninstalled or `wait` returns true.
    pub fn schedule(self: Arc<Self>, wanted: impl Fn() -> bool, wait: impl Fn(Duration) -> bool) {
        loop {
            if !wanted() || wait(PAUSE) || !wanted() { break; }
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if self.net.now().timestamp() as f64 - self.cache()["lastCheckOkAt"].as_f64().unwrap_or(0.0) > STALE_S { self.refresh(false); }
                let state = self.state();
                if state["auto"] == true && list(&state["current"]).any(|g| g["status"] == "unclaimed" && g["category"].as_str().unwrap_or("weekly") == "weekly") {
                    let r = self.claim(None, true);
                    eprintln!("[epic] automatic claim: {}", if r["started"] == true { r["items"].to_string() } else { py::text(&r["reason"]) });
                }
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
    fn dlc_bundle_and_non_ascii_slug_urls_are_built_accurately() {
        let dlc = json!({
            "id": "d1",
            "title": "Pack",
            "offerType": "DLC",
            "offerMappings": [{"pageSlug": "pack-dlc", "pageType": "offer"}],
            "catalogNs": {"mappings": [{"pageSlug": "base-game", "pageType": "productHome"}]}
        });
        let g = game(&dlc).unwrap();
        assert_eq!(g["url"], "https://store.epicgames.com/zh-CN/p/pack-dlc");
        assert_eq!(g["official"], true);

        let bundle = json!({
            "id": "b1",
            "title": "Bundle",
            "offerType": "BUNDLE",
            "categories": [{"path": "bundles"}],
            "catalogNs": {"mappings": [{"pageSlug": "mega—bundle", "pageType": "productHome"}]}
        });
        let gb = game(&bundle).unwrap();
        assert_eq!(gb["url"], "https://store.epicgames.com/zh-CN/bundle/mega%E2%80%94bundle");

        let mystery = json!({"id": "m1", "title": "Mystery", "productSlug": "[]", "urlSlug": "[]"});
        assert!(game(&mystery).is_none());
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

    #[test]
    fn terminal_skips_persist_until_promo_ends_and_manual_retry_clears_them() {
        let e = epic("skips", json!({
            "current": [
                {"id": "r1", "title": "Region", "end": "2026-12-31T00:00:00Z"},
                {"id": "b1", "title": "Base", "end": "2026-12-31T00:00:00Z"},
                {"id": "p1", "title": "Price", "end": "2026-12-31T00:00:00Z"}
            ]
        }));
        let open: Arc<Mutex<Vec<(usize, Finish)>>> = Arc::default();
        let seen = open.clone();
        e.set_window(Box::new(move |items, done| { guard(&seen).push((items.len(), done)); true }));
        assert_eq!(e.claim(None, true)["started"], true);
        let (n, done) = guard(&open).pop().unwrap();
        assert_eq!(n, 3);
        done(vec!["skip_region".into(), "skip_base".into(), "abort_price".into()]);

        let s = e.state();
        assert_eq!(s["current"][0]["status"], "skip_region");
        assert_eq!(s["current"][1]["status"], "skip_base");
        assert_eq!(s["current"][2]["status"], "abort_price");
        assert!(s["history"].as_array().unwrap().is_empty());

        // Auto claim skips all three without cooldown error if cooldown cleared.
        guard(&e.run).last_auto = None;
        assert_eq!(e.claim(None, true)["started"], false);

        // Manual retry of r1 clears its skip and runs it; if claimed, skip is removed.
        assert_eq!(e.claim(Some(&[json!("r1")]), false)["started"], true);
        let (n2, done2) = guard(&open).pop().unwrap();
        assert_eq!(n2, 1);
        done2(vec!["claimed".into()]);
        assert_eq!(e.state()["current"][0]["status"], "claimed");

        // When promotion end changes, old skip expires automatically.
        e.change(|c| c["current"][1]["end"] = json!("2027-01-07T00:00:00Z"));
        assert_eq!(e.state()["current"][1]["status"], "unclaimed");
        let _ = fs::remove_dir_all(e.file.parent().unwrap());
    }

    #[test]
    fn opt_out_toggles_and_filters_claim_queue() {
        let e = epic("optout", json!({
            "visitorCountry": "HK",
            "current": [
                {"id": "g1", "title": "Game 1", "category": "sale", "source": "sale", "regionHint": true, "originalPrice": "¥68"},
                {"id": "g2", "title": "Game 2", "end": "2026-12-31T00:00:00Z"}
            ],
            "skips": {"g2": {"status": "skip_base", "until": "2026-12-31T00:00:00Z"}}
        }));
        let open: Arc<Mutex<Vec<(Vec<String>, Finish)>>> = Arc::default();
        let seen = open.clone();
        e.set_window(Box::new(move |items, done| {
            guard(&seen).push((items.iter().map(|i| py::text(&i["id"])).collect(), done));
            true
        }));

        let s0 = e.state();
        assert_eq!(s0["visitorCountry"], "HK");
        assert_eq!((&s0["current"][0]["category"], &s0["current"][0]["regionHint"], &s0["current"][0]["originalPrice"], &s0["current"][0]["optOut"]),
            (&json!("sale"), &json!(true), &json!("¥68"), &json!(false)));
        assert_eq!(s0["current"][1]["skipReason"], "需要先拥有基础游戏");

        let r1 = e.set_opt_out(&["g1".into(), "g1".into(), "".into()], true);
        assert_eq!(r1, json!({"ok": true, "optOuts": ["g1"]}));
        assert_eq!(e.state()["current"][0]["optOut"], true);
        assert_eq!(e.claim(None, false)["started"], false);
        assert_eq!(e.claim(None, true)["started"], false);

        assert_eq!(e.claim(Some(&[json!("g1")]), false)["started"], true);
        let (picked, done) = guard(&open).pop().unwrap();
        assert_eq!(picked, vec!["g1".to_string()]);
        done(vec!["failed".into()]);

        assert_eq!(e.set_opt_out(&["g1".into()], false)["optOuts"], json!([]));
        assert_eq!(e.set_opt_out(&["g1".into(), "g2".into()], true)["optOuts"], json!(["g1", "g2"]));
        assert_eq!(e.set_opt_out(&["g1".into()], false)["optOuts"], json!(["g2"]));
        assert_eq!(e.claim(None, false)["started"], true);
        let (picked2, done2) = guard(&open).pop().unwrap();
        assert_eq!(picked2, vec!["g1".to_string()]);
        done2(vec!["claimed".into()]);
        let _ = fs::remove_dir_all(e.file.parent().unwrap());
    }

    #[test]
    fn mobile_discover_picks_active_claim_state() {
        let now_us = py::time(&json!("2026-12-27T12:00:00Z")).unwrap().timestamp_micros();
        let data = json!({
            "data": [
                {"type": "banner", "offers": []},
                {"type": "freeGame", "offers": [
                    {"content": {
                        "title": "Calico",
                        "mapping": {"slug": "calico-android-a1b2c3"},
                        "media": {"card16x9": {"imageSrc": "https://cdn/wide.jpg"}},
                        "purchase": [
                            {"purchaseType": "Purchase", "purchaseStateEffectiveDate": "2027-01-01T16:00:00Z"},
                            {"purchaseType": "Claim", "purchaseStateEffectiveDate": "2026-12-25T16:00:00Z", "discount": {"discountEndDate": ""}}
                        ]
                    }},
                    {"content": {
                        "title": "PaidMobile",
                        "mapping": {"slug": "paid-android-001122"},
                        "purchase": [
                            {"purchaseType": "Claim", "purchaseStateEffectiveDate": "2026-12-10T00:00:00Z"},
                            {"purchaseType": "Purchase", "purchaseStateEffectiveDate": "2026-12-20T00:00:00Z"}
                        ]
                    }}
                ]}
            ]
        });
        let items = parse_mobile_discover(&data, now_us);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["id"], "mobile:calico-android-a1b2c3");
        assert_eq!(items[0]["title"], "Calico（Android）");
        assert_eq!(items[0]["category"], "mobile");
        assert_eq!(items[0]["official"], true);
        assert_eq!(items[0]["end"], "2027-01-01T16:00:00Z");
    }

    #[test]
    fn zero_sales_filters_paid_original_excludes_mobile_and_marks_region_hint() {
        let now_us = py::time(&json!("2026-12-27T12:00:00Z")).unwrap().timestamp_micros();
        let data = json!({
            "data": {"Catalog": {"searchStore": {"paging": {"total": 4}, "elements": [
                {
                    "title": "Free2Play", "offerType": "BASE_GAME", "productSlug": "f2p",
                    "price": {"totalPrice": {"originalPrice": 0, "discountPrice": 0, "currencyCode": "CNY"}}
                },
                {
                    "title": "MobileDup", "offerType": "BASE_GAME", "productSlug": "calico-android-a1b2c3",
                    "price": {"totalPrice": {"originalPrice": 1800, "discountPrice": 0, "currencyCode": "CNY"}}
                },
                {
                    "title": "PublisherSale", "offerType": "BASE_GAME", "countriesBlacklist": ["CN", "RU"],
                    "catalogNs": {"mappings": [{"pageSlug": "pub-sale", "pageType": "productHome"}]},
                    "price": {"totalPrice": {"originalPrice": 6800, "discountPrice": 0, "currencyCode": "CNY", "fmtPrice": {"originalPrice": "68.00"}},
                              "lineOffers": [{"appliedRules": [{"endDate": "2027-01-02T00:00:00Z"}]}]}
                },
                {
                    "title": "HolidayDLC", "offerType": "DLC",
                    "offerMappings": [{"pageSlug": "holiday-dlc", "pageType": "offer"}],
                    "catalogNs": {"mappings": [{"pageSlug": "base-train", "pageType": "productHome"}]},
                    "price": {"totalPrice": {"originalPrice": 1800, "discountPrice": 0, "currencyCode": "CNY", "fmtPrice": {"originalPrice": "¥18"}}}
                }
            ]}}}
        });
        let (items, total) = parse_zero_sales(&data, now_us, Some("CN"));
        assert_eq!(total, 4);
        assert_eq!(items.len(), 2);
        assert_eq!((&items[0]["category"], &items[0]["regionHint"], &items[0]["originalPrice"], &items[0]["official"]),
            (&json!("sale"), &json!(true), &json!("¥68.00"), &json!(false)));
        assert_eq!((&items[1]["category"], &items[1]["slug"], &items[1]["originalPrice"], &items[1]["regionHint"]),
            (&json!("dlc"), &json!("holiday-dlc"), &json!("¥18"), &json!(false)));
    }

    #[test]
    fn extras_html_extracts_offers_and_beijing_end_date() {
        let now_us = py::time(&json!("2026-12-27T12:00:00Z")).unwrap().timestamp_micros();
        let payload = json!({
            "queries": [{
                "state": {"data": {"Storefront": {"discoverLayout": {"modules": [
                    {"type": "PageHeader", "description": "活动持续至北京时间 1 月 8 日凌晨 12 点"},
                    {"type": "OfferGrid", "offers": [
                        {"offer": {
                            "title": "Endfield Pack",
                            "offerMappings": [{"pageSlug": "endfield-pack"}],
                            "countriesBlacklist": ["CN"],
                            "keyImages": [{"type": "Thumbnail", "url": "https://cdn/ef.jpg"}]
                        }},
                        {"offer": {
                            "title": "World of Warships—Epic",
                            "offerMappings": [{"pageSlug": "wows—epic"}],
                            "countriesBlacklist": []
                        }}
                    ]}
                ]}}}}
            }]
        });
        let html = format!("<html><script>window.__REACT_QUERY_INITIAL_QUERIES__ = {};</script></html>", payload);
        let items = parse_extras_html(&html, now_us, Some("CN")).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!((&items[0]["id"], &items[0]["category"], &items[0]["source"], &items[0]["regionHint"], &items[0]["official"]),
            (&json!("extra:endfield-pack"), &json!("dlc"), &json!("extra"), &json!(true), &json!(false)));
        // Beijing 2027-01-08 00:00 CST == 2027-01-07 16:00 UTC.
        assert_eq!(items[0]["end"], "2027-01-07T16:00:00Z");
        assert_eq!(items[1]["id"], "extra:wows%E2%80%94epic");
        assert_eq!(items[1]["url"], "https://store.epicgames.com/zh-CN/p/wows%E2%80%94epic");
    }

    #[test]
    fn merge_sources_dedups_by_priority_and_keeps_unexpired_from_failed_source() {
        let now_us = py::time(&json!("2026-12-27T12:00:00Z")).unwrap().timestamp_micros();
        let weekly = vec![json!({"id": "w1", "slug": "same-game", "source": "weekly", "regionHint": false})];
        let sales = vec![json!({"id": "sale:same-game", "slug": "SAME-GAME", "source": "sale", "regionHint": true})];
        let prev = vec![
            json!({"id": "mobile:m1", "slug": "m1", "source": "mobile", "end": "2026-12-30T00:00:00Z"}),
            json!({"id": "mobile:expired", "slug": "expired", "source": "mobile", "end": "2026-12-26T00:00:00Z"}),
        ];
        let merged = merge_sources(weekly, vec![], sales, vec![], &prev, &["mobile"], now_us);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0]["id"], "w1");
        assert_eq!(merged[0]["regionHint"], true);
        assert_eq!(merged[1]["id"], "mobile:m1");
    }

    #[test]
    fn auto_claim_respects_weekly_only_scope() {
        let e = epic("scope", json!({
            "current": [
                {"id": "s1", "title": "Sale", "category": "sale"},
                {"id": "m1", "title": "Mobile", "category": "mobile"},
                {"id": "w1", "title": "Weekly", "category": "weekly"}
            ]
        }));
        let open: Arc<Mutex<Vec<(Vec<String>, Finish)>>> = Arc::default();
        let seen = open.clone();
        e.set_window(Box::new(move |items, done| {
            guard(&seen).push((items.iter().map(|i| py::text(&i["id"])).collect(), done));
            true
        }));

        // Automatic claim defaults to weekly_only: skips sale and mobile.
        assert_eq!(e.claim(None, true)["started"], true);
        let (auto_ids, done1) = guard(&open).pop().unwrap();
        assert_eq!(auto_ids, vec!["w1".to_string()]);
        done1(vec!["claimed".into()]);

        // Manual claim-all includes sale and mobile too.
        assert_eq!(e.claim(None, false)["started"], true);
        let (manual_ids, done2) = guard(&open).pop().unwrap();
        assert_eq!(manual_ids, vec!["s1".to_string(), "m1".to_string()]);
        done2(vec!["claimed".into(), "claimed".into()]);
        assert_eq!(e.state()["autoScope"], "weekly_only");
        let _ = fs::remove_dir_all(e.file.parent().unwrap());
    }
}
