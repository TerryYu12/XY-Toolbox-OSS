//! Time based usage views: `/api/stats/pulse`, `/api/stats/rate-series` and `/api/stats/daily-heatmap`.
//! All local agents are read as single calls; Hermes only stores totals per session, which are spread evenly over its active time.
use crate::{http::Query, monitor::{cell, read_only}, py::{int as number, now as clock, round, text}, sources::{Call, Sources}, stats::{each, int, local, model_name, profiles, real, Window}};
use chrono::{Local, NaiveTime, TimeZone};
use serde_json::{json, Map, Value};
use std::{collections::{BTreeMap, HashMap}, fs, path::{Path, PathBuf}, sync::Mutex, time::{Duration, Instant}};

const DAY: i64 = 86400;
/// Window in minutes and bucket width in seconds.
const RANGES: [(i64, i64); 5] = [(60, 60), (180, 60), (360, 120), (720, 240), (1440, 480)];
const SANE_COST: f64 = 1000.0;
type Hold<K> = Mutex<HashMap<K, (Instant, Value)>>;
pub struct Pulse { hermes: PathBuf, zcode: PathBuf, accounts: PathBuf, recent: Mutex<Option<(Instant, Vec<Call>)>>, pulse: Hold<()>, rates: Hold<i64>, heat: Mutex<Option<(Instant, i64, Value)>> }

/// Sums stay floating point because spread sessions add fractions.
#[derive(Clone, Copy, Default)]
struct Sum { requests: i64, input: f64, output: f64, read: f64, write: f64, cost: f64 }
impl Sum {
    fn add(&mut self, o: Sum) { self.requests += o.requests; self.input += o.input; self.output += o.output; self.read += o.read; self.write += o.write; self.cost += o.cost; }
    fn tokens(&self) -> f64 { self.input + self.output + self.read + self.write }
    fn part(self, share: f64, requests: i64) -> Sum { Sum { requests, input: self.input * share, output: self.output * share, read: self.read * share, write: self.write * share, cost: self.cost * share } }
}
impl From<&Call> for Sum { fn from(c: &Call) -> Self { Sum { requests: 1, input: c.input as f64, output: c.output as f64, read: c.read as f64, write: c.write as f64, cost: c.cost } } }
fn num(v: f64) -> Value { if v.fract() == 0.0 && v.abs() < 9e15 { (v as i64).into() } else { json!(v) } }
fn speed(s: &Sum) -> Value { json!({"requests": s.requests, "tokens": num(s.tokens()), "output_tokens": num(s.output), "cost": s.cost}) }
fn hour(s: &Sum) -> Value {
    json!({"input": num(s.input), "output": num(s.output), "cache_read": num(s.read), "cache_creation": num(s.write), "requests": s.requests, "cost": s.cost,
        "input_cost": s.cost, "output_cost": 0.0, "cache_read_cost": 0.0, "cache_creation_cost": 0.0})
}
fn day_start(t: i64) -> i64 { Local.timestamp_opt(t, 0).single().and_then(|d| Local.from_local_datetime(&d.date_naive().and_time(NaiveTime::MIN)).earliest()).map_or(t, |d| d.timestamp()) }
fn date(t: f64) -> String { local(t, "%Y-%m-%d") }
fn stamp() -> String { chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string() }

/// Share of the session `from..to` that falls into each bucket of the grid.
fn spread(from: f64, to: f64, step: i64, grid: i64, buckets: i64) -> Vec<(i64, f64)> {
    let to = if to <= from { from + 60.0 } else { to };
    let (low, high) = (from.max(grid as f64), to.min((grid + buckets * step) as f64));
    if high <= low { return Vec::new(); }
    let first = ((low - grid as f64) / step as f64).floor() as i64;
    (first..buckets).map(|b| (b, (grid + b * step) as f64)).take_while(|(_, start)| *start < high)
        .filter_map(|(b, start)| { let part = (start + step as f64).min(high) - start.max(low); (part > 0.0).then_some((b, part / (to - from))) }).collect()
}
/// Per profile column names that depend on the Hermes version.
fn activity(db: &rusqlite::Connection, table: &str) -> (Vec<String>, String) {
    let mut columns = Vec::new();
    let _ = each(db, "PRAGMA table_info(sessions)", &[0i64; 0], |r| columns.extend(r.get::<_, String>(1)));
    let sql = if columns.iter().any(|c| c == "last_activity_at") { format!("MAX(COALESCE({table}last_activity_at, 0), COALESCE({table}ended_at, 0), COALESCE({table}started_at, 0))") } else { format!("COALESCE({table}ended_at, {table}started_at, 0)") };
    (columns, sql)
}
struct Session { from: f64, to: f64, model: String, sum: Sum }

impl Pulse {
    pub fn new(user: &Path, data: &Path) -> Self {
        Self { hermes: crate::homes::hermes(user), zcode: crate::homes::zcode(user).join("db").join("db.sqlite"), accounts: data.join("cc_quota_snapshot.json"),
            recent: Mutex::default(), pulse: Mutex::default(), rates: Mutex::default(), heat: Mutex::default() }
    }
    fn hermes(&self) -> Vec<(String, PathBuf)> { profiles(&self.hermes).into_iter().filter(|p| p.1.exists()).collect() }
    /// Sessions active between the two times. Older Hermes versions without activity times are left out, as in Python.
    fn sessions(&self, path: &Path, from: i64, to: i64, now: i64) -> Vec<Session> {
        let mut out = Vec::new();
        let _ = read_only(path).and_then(|db| each(&db, "SELECT started_at, last_activity_at, ended_at, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, estimated_cost_usd FROM sessions
            WHERE started_at <= ? AND COALESCE(last_activity_at, ended_at, started_at) >= ?", &[to, from], |r| {
            let or = |a: f64, b: f64| if a == 0.0 { b } else { a };
            let cost = real(r, 8);
            out.push(Session { from: real(r, 0), to: or(or(real(r, 1), real(r, 2)), real(r, 0)).min(now as f64), model: cell(r, 3).map(|v| text(&v)).unwrap_or_default(),
                sum: Sum { requests: 0, input: real(r, 4), output: real(r, 5), read: real(r, 6), write: real(r, 7), cost: if cost > SANE_COST { 0.0 } else { cost } } });
        }));
        out
    }
    fn zcode(&self, since: i64) -> Vec<Call> {
        let mut out = Vec::new();
        if self.zcode.exists() {
            let _ = read_only(&self.zcode).and_then(|db| each(&db, "SELECT started_at/1000, model_id, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens FROM model_usage WHERE started_at >= ?", &[since * 1000],
                |r| out.push(Call { ts: real(r, 0), model: cell(r, 1).map(|v| text(&v)).unwrap_or_default(), input: int(r, 2), output: int(r, 3), read: int(r, 4), write: int(r, 5), ..Default::default() })));
        }
        out
    }
    /// Calls of the agents that have to be read again each time, kept for a minute; always covers 49 hours.
    fn agents(&self, s: &Sources, since: i64) -> Vec<Call> {
        let mut held = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if held.as_ref().is_none_or(|h| h.1.is_empty() || h.0.elapsed() >= Duration::from_secs(60)) {
            let from = clock() - 49.0 * 3600.0;
            let mut calls = s.codex_calls(from);
            // A trace that only knows its total counts as input here.
            let traces = s.workbuddy_calls(from).into_iter().map(|c| if c.input + c.output + c.read + c.write == 0 { Call { input: c.total, ..c } } else { c }).collect();
            for (_, more) in s.agents.all(from) { calls.extend(more); }
            for more in [s.pi_calls(from), s.opencode_calls(from), s.mimo_calls(from), traces,
            ] { calls.extend(more); }
            *held = Some((Instant::now(), calls));
        }
        held.iter().flat_map(|h| &h.1).filter(|c| c.ts >= since as f64).cloned().collect()
    }
    fn speeds(&self, s: &Sources, now: i64, minutes: i64, width: i64) -> (Vec<Sum>, Vec<BTreeMap<String, Sum>>) {
        let count = minutes * 60 / width;
        let (first, since) = (now / width - count + 1, now - minutes * 60);
        let (mut all, mut models) = (vec![Sum::default(); count as usize], vec![BTreeMap::<String, Sum>::new(); count as usize]);
        let mut add = |bucket: i64, model: &str, sum: Sum| {
            let Some(i) = usize::try_from(bucket).ok().filter(|i| *i < all.len()) else { return };
            all[i].add(sum);
            if !model.is_empty() { let short = model_name(model); models[i].entry(if short.is_empty() { model.into() } else { short }).or_default().add(sum); }
        };
        for (_, path) in self.hermes() { for x in self.sessions(&path, since, now, now) {
            for (b, share) in spread(x.from, x.to, width, first * width, count) { add(b, &x.model, x.sum.part(share, (first + b == (x.from / width as f64).floor() as i64) as i64)); }
        } }
        let two_weeks = (now - 14 * DAY) as f64;
        let recent = |c: &Call| c.ts >= since as f64;
        let calls = self.zcode(since).into_iter().chain(s.claude_calls(two_weeks).into_iter().map(|c| c.1).filter(recent)).chain(s.dsh_calls(two_weeks).into_iter().filter(recent))
            .chain(self.agents(s, since)).chain(s.antigravity_calls(since as f64).into_iter().map(|c| Call { cost: 0.0, ..c }));
        for c in calls { add(c.ts as i64 / width - first, &c.model, Sum { cost: 0.0, ..(&c).into() }); }
        (all, models)
    }
    fn series((all, models): (Vec<Sum>, Vec<BTreeMap<String, Sum>>)) -> (Value, Value, Value) {
        let mut names: Vec<_> = models.iter().flat_map(|m| m.keys().cloned()).collect();
        names.sort();
        names.dedup();
        let minutes = all.iter().zip(&models).map(|(s, m)| { let mut v = speed(s); v["by_model"] = m.iter().map(|(k, s)| (k.clone(), speed(s))).collect::<Map<_, _>>().into(); v }).collect::<Vec<_>>();
        let by = names.iter().map(|n| (n.clone(), models.iter().map(|m| speed(&m.get(n).copied().unwrap_or_default())).collect::<Vec<_>>().into())).collect::<Map<_, _>>();
        (minutes.into(), by.into(), names.into())
    }
    /// Several pages poll at once; answers are computed one at a time and reused for two seconds.
    pub fn rates(&self, s: &Sources, q: &Query) -> (u16, Value) {
        let asked = q.get("range").map_or("60", |v| if v.is_empty() { "60" } else { v });
        let Some((range, width)) = asked.trim().parse().ok().and_then(|n: i64| RANGES.into_iter().find(|r| r.0 == n)) else {
            return (400, json!({"error": "invalid range", "allowed": RANGES.map(|r| r.0)}));
        };
        let mut held = self.rates.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = held.get(&range).filter(|h| h.0.elapsed() < Duration::from_secs(2)) { return (200, v.clone()); }
        let now = clock() as i64;
        let (minutes, by, names) = Self::series(self.speeds(s, now, range, width));
        let v = json!({"generated_at": stamp(), "now": now, "range_min": range, "bucket_sec": width, "available": true, "minutes": minutes, "minutes_by_model": by, "models": names});
        held.insert(range, (Instant::now(), v.clone()));
        (200, v)
    }
    pub fn pulse(&self, s: &Sources) -> Value {
        let mut held = self.pulse.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = held.get(&()).filter(|h| h.0.elapsed() < Duration::from_secs(2)) { return v.clone(); }
        let mut v = self.compute(s, clock() as i64);
        if let Some(w) = self.account_window() { v["cc_window"] = w; }
        held.insert((), (Instant::now(), v.clone()));
        v
    }
    /// The running five hour window that ends last, from the account check that runs every two minutes.
    fn account_window(&self) -> Option<Value> {
        let v: Value = serde_json::from_slice(&fs::read(&self.accounts).ok()?).ok()?;
        let (now, length) = (clock() * 1000.0, 5.0 * 3_600_000.0);
        let (id, a) = v["accounts"].as_object()?.iter().filter(|a| a.1["fiveHourResetAt"].as_f64().unwrap_or(0.0) > now)
            .max_by(|a, b| a.1["fiveHourResetAt"].as_f64().unwrap_or(0.0).total_cmp(&b.1["fiveHourResetAt"].as_f64().unwrap_or(0.0)).then_with(|| a.0.cmp(b.0)))?;
        let reset = a["fiveHourResetAt"].as_f64()?;
        Some(json!({"account_id": id, "start_ms": num(reset - length), "reset_at_ms": a["fiveHourResetAt"], "elapsed_ms": (now - reset + length).clamp(0.0, length) as i64, "window_ms": length as i64,
            "used": a["fiveHourUsed"], "cap": a["fiveHourCap"], "exceeded": a["fiveHourExceeded"], "checked_at": a["checked_at"]}))
    }
    fn compute(&self, s: &Sources, now: i64) -> Value {
        let speeds = self.speeds(s, now, 60, 60);
        let total = |part: &[Sum]| part.iter().fold(Sum::default(), |mut a, b| { a.add(*b); a });
        let (ten, sixty) = (total(&speeds.0[50..]), total(&speeds.0));
        let (minutes, by_model, models) = Self::series(speeds);
        let (today, two_weeks, month) = (day_start(now), (now - 14 * DAY) as f64, (now - 30 * DAY) as f64);
        let grid = today - DAY;
        let claude: Vec<(&str, Call)> = s.claude_calls(two_weeks).into_iter().map(|(app, c)| (app, c)).collect();
        let dsh = s.dsh_calls(two_weeks);
        let anti = s.antigravity_calls(two_weeks);
        let codex: Vec<_> = s.codex_calls(two_weeks).into_iter().filter(|c| c.ts >= two_weeks).collect();
        let pi = s.pi_calls(two_weeks);
        let further = s.agents.all(two_weeks);
        // Per agent calls that carry their own name in the page; the other agents only count in the totals.
        let named = || claude.iter().map(|(a, c)| (*a, c)).chain(dsh.iter().map(|c| ("dsh", c))).chain(anti.iter().map(|c| ("antigravity", c))).chain(codex.iter().map(|c| ("codex", c))).chain(pi.iter().map(|c| ("pi", c))).chain(further.iter().flat_map(|(a, l)| l.iter().map(|c| (*a, c))));

        let mut hours = vec![Sum::default(); 48];
        let mut by_app = BTreeMap::<String, Vec<Sum>>::new();
        let slot = |t: f64| Some(((t - grid as f64) / 3600.0).floor()).filter(|b| (0.0..48.0).contains(b)).map(|b| b as usize);
        for (name, path) in self.hermes() {
            for x in self.sessions(&path, grid, grid + 2 * DAY, now) {
                let start = ((x.from - grid as f64) / 3600.0).floor() as i64;
                for (b, share) in spread(x.from, x.to, 3600, grid, 48) {
                    let part = x.sum.part(share, (b == start) as i64);
                    hours[b as usize].add(part);
                    if b >= 24 && x.from < (today + DAY) as f64 { by_app.entry(format!("hermes:{name}")).or_insert_with(|| vec![Sum::default(); 24])[b as usize - 24].add(part); }
                }
            }
        }
        let zcode = self.zcode(now - 30 * DAY);
        let agents = self.agents(s, grid);
        for c in zcode.iter().chain(claude.iter().map(|c| &c.1)).chain(&dsh).chain(&agents).chain(&anti) { if let Some(b) = slot(c.ts) { hours[b].add(Sum { cost: 0.0, ..c.into() }); } }
        for (app, c) in zcode.iter().map(|c| ("zcode", c)).chain(named()) {
            if let Some(b) = slot(c.ts).filter(|b| *b >= 24) { by_app.entry(app.into()).or_insert_with(|| vec![Sum::default(); 24])[b - 24].add(c.into()); }
        }

        let half_hour = (now - 1800) as f64;
        let mut requests = self.newest(now);
        let groups = [(claude.iter().map(|(a, c)| (*a, c)).collect::<Vec<_>>(), None), (dsh.iter().map(|c| ("dsh", c)).collect(), Some("call")), (anti.iter().map(|c| ("antigravity", c)).collect(), None),
            (codex.iter().map(|c| ("codex", c)).collect(), Some("call")), (pi.iter().map(|c| ("pi", c)).collect(), Some("call"))];
        for (group, kind) in groups.into_iter().chain(further.iter().map(|(a, l)| (l.iter().map(|c| (*a, c)).collect(), Some("call")))) {
            let mut group = group;
            group.sort_by(|a, b| b.1.ts.total_cmp(&a.1.ts));
            let shown = group.iter().filter(|c| c.1.ts >= half_hour).count().max(30);
            for (app, c) in group.into_iter().take(shown) {
                let model = if c.model.is_empty() && app == "dsh" { "deepseek" } else { &c.model };
                let mut v = request(c.ts, app, model, [c.input, c.output, c.read, c.write], c.cost, if c.failed { 500 } else { 200 }, c.latency);
                if let Some(k) = kind { v["kind"] = k.into(); }
                requests.push((c.ts, v));
            }
        }
        requests.sort_by(|a, b| b.0.total_cmp(&a.0));
        let ripple: Vec<_> = requests.iter().filter(|r| r.0 >= half_hour).map(|r| r.1.clone()).collect();
        // Up to 40 rows, taken from each agent in turn, so a busy one does not hide the others.
        let mut lanes = Vec::<(String, Vec<&(f64, Value)>)>::new();
        for r in &requests { let app = text(&r.1["app"]); match lanes.iter_mut().find(|l| l.0 == app) { Some(l) => l.1.push(r), None => lanes.push((app, vec![r])) } }
        let mut recent: Vec<_> = (0..60).flat_map(|i| lanes.iter().filter_map(move |l| l.1.get(i).copied())).take(40).collect();
        recent.sort_by(|a, b| b.0.total_cmp(&a.0));

        let five = now - 18000;
        let mut window = Sum::default();
        for c in claude.iter().map(|c| &c.1).chain(&dsh).chain(&agents).chain(&anti).chain(&zcode).filter(|c| c.ts >= five as f64) { window.add(c.into()); }
        let mut last = Map::new();
        let mut mark = |app: &str, t: f64| if t as i64 > last.get(app).map_or(0, number) { last.insert(app.into(), (t as i64).into()); };
        for (name, path) in self.hermes() {
            let _ = read_only(&path).and_then(|db| {
                let act = activity(&db, "").1;
                each(&db, &format!("SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_tokens FROM sessions WHERE {act} >= ?"), &[five], |r| window.add(Sum { requests: 1, input: real(r, 0), output: real(r, 1), read: real(r, 2), write: real(r, 3), cost: 0.0 }))?;
                each(&db, &format!("SELECT MAX({act}) FROM sessions WHERE {act} >= ?"), &[month as i64], |r| mark(&format!("hermes:{name}"), real(r, 0)))
            });
        }

        let mut days = BTreeMap::<&str, HashMap<String, Sum>>::new();
        for (app, c) in named() { days.entry(app).or_default().entry(date(c.ts)).or_default().add(c.into()); }
        let dates: Vec<_> = (0..14).rev().map(|i| date((now - i * DAY) as f64)).collect();
        let tools: Map<_, _> = days.iter().map(|(app, d)| (app.to_string(), dates.iter().map(|k| { let s = d.get(k).copied().unwrap_or_default();
            json!({"tokens": num(s.tokens()), "requests": s.requests, "cost": s.cost, "input": num(s.input), "output": num(s.output), "cache_read": num(s.read), "cache_creation": num(s.write)}) }).collect::<Vec<_>>().into())).collect();

        for c in &zcode { mark("zcode", c.ts); }
        for (app, c) in &claude { mark(app, c.ts); }
        for c in s.dsh_calls(month) { mark("dsh", c.ts); }
        for c in s.antigravity_calls(month) { mark("antigravity", c.ts); }
        for (app, l) in s.agents.all(month) { for c in l { mark(app, c.ts); } }
        for (app, t) in s.last_writes() { mark(app, t); }
        let hour_list = |h: &[Sum]| h.iter().map(hour).collect::<Vec<_>>();
        json!({"generated_at": stamp(), "now": now, "available": true, "minutes": minutes, "minutes_by_model": by_model, "models_60m": models,
            "rate10": {"tokens": num(ten.tokens()), "output_tokens": num(ten.output), "per_minute": num((ten.tokens() / 10.0).floor()), "per_second": round(ten.tokens() / 600.0, 1),
                "output_per_minute": num((ten.output / 10.0).floor()), "output_per_second": round(ten.output / 600.0, 1), "requests": ten.requests},
            "rate60": {"tokens": num(sixty.tokens()), "output_tokens": num(sixty.output), "requests": sixty.requests},
            "hours_yesterday": hour_list(&hours[..24]), "hours_today": hour_list(&hours[24..]), "day0": today, "ripple": ripple, "recent": recent.into_iter().map(|r| r.1.clone()).collect::<Vec<_>>(),
            "window5h": {"tokens": num(window.tokens()), "cost": 0.0, "requests": window.requests}, "tools_series": tools, "tools_dates": dates, "tools_last": last,
            "hours_today_by_app": by_app.iter().map(|(k, h)| (k.clone(), hour_list(h).into())).collect::<Map<_, _>>(), "cache_saved_usd_30d": null})
    }
    /// Newest Hermes sessions and ZCode calls of the last 30 days.
    fn newest(&self, now: i64) -> Vec<(f64, Value)> {
        let mut out = Vec::new();
        for (name, path) in self.hermes() {
            let _ = read_only(&path).and_then(|db| {
                let act = activity(&db, "").1;
                each(&db, &format!("SELECT {act} AS act_ts, model, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, estimated_cost_usd FROM sessions WHERE {act} >= ? ORDER BY act_ts DESC LIMIT 6"), &[now - 30 * DAY], |r| {
                    let mut v = request(real(r, 0), &format!("hermes:{name}"), &cell(r, 1).map(|v| text(&v)).unwrap_or_default(), std::array::from_fn(|i| int(r, i + 2)), round(real(r, 6), 6), 200, 0);
                    v["kind"] = "sess".into();
                    out.push((real(r, 0), v));
                })
            });
        }
        if self.zcode.exists() {
            let _ = read_only(&self.zcode).and_then(|db| each(&db, "SELECT started_at/1000, model_id, input_tokens, output_tokens, cache_read_input_tokens, cache_creation_input_tokens, status, duration_ms FROM model_usage WHERE started_at >= ? ORDER BY started_at DESC LIMIT 25", &[(now - 30 * DAY) * 1000], |r| {
                let done = r.get::<_, String>(6).is_ok_and(|s| s == "completed");
                let mut v = request(real(r, 0).trunc(), "zcode", &cell(r, 1).map(|v| text(&v)).unwrap_or_default(), std::array::from_fn(|i| int(r, i + 2)), 0.0, if done { 200 } else { 500 }, int(r, 7));
                v["kind"] = "call".into();
                out.push((real(r, 0).trunc(), v));
            }));
        }
        out
    }

    /// A year is computed once a minute; shorter ranges are cut from it.
    pub fn heatmap(&self, s: &Sources, q: &Query) -> Value {
        let days = q.get("days").filter(|v| !v.is_empty()).map_or(365, |v| v.trim().parse::<i64>().unwrap_or(365)).clamp(7, 366);
        let mut held = self.heat.lock().unwrap_or_else(|e| e.into_inner());
        let force = matches!(q.get("force"), Some("1" | "true"));
        if force || held.as_ref().is_none_or(|h| h.0.elapsed() >= Duration::from_secs(60) || h.1 < days) {
            let span = days.max(365);
            *held = Some((Instant::now(), span, self.year(s, span)));
        }
        let (_, span, mut v) = held.clone().expect("filled above");
        if span != days {
            let first = date((day_start(clock() as i64) - (days - 1) * DAY) as f64);
            if let Some(e) = v["entries"].as_array_mut() { e.retain(|e| e["date"].as_str() >= Some(&first)); }
            v["days"] = days.into();
            v["start_date"] = first.into();
        }
        v
    }
    fn year(&self, s: &Sources, days: i64) -> Value {
        let now = clock() as i64;
        let start = day_start(now) - (days - 1) * DAY;
        let since = start as f64;
        let dates: Vec<_> = (0..days).map(|i| date((start + i * DAY) as f64)).collect();
        let mut out = BTreeMap::<String, BTreeMap<&str, [i64; 6]>>::new(); // total, input, output, read, write, requests
        // Every value is rounded on its own before it is added; `None` means the total is the sum of its parts.
        let mut add = |day: &str, app: &'static str, v: Sum, requests: f64, total: Option<f64>| {
            if day < dates[0].as_str() || day > dates[dates.len() - 1].as_str() { return; }
            let r = |x: f64| x.round_ties_even() as i64;
            let parts = [r(v.input), r(v.output), r(v.read), r(v.write)];
            let row = [total.map_or(parts.iter().sum(), r), parts[0], parts[1], parts[2], parts[3], r(requests)];
            if row != [0; 6] { for (a, b) in out.entry(day.into()).or_default().entry(app).or_default().iter_mut().zip(row) { *a += b; } }
        };
        for (app, c) in s.claude_calls(since) { if c.ts >= since { add(&date(c.ts), if app == "cc_haha" { app } else { "claude" }, (&c).into(), 1.0, None); } }
        for (app, calls) in [("dsh", s.dsh_calls(since)), ("pi", s.pi_calls(since)), ("opencode", s.opencode_calls(since)), ("xiaomi_mimo", s.mimo_calls(since)), ("workbuddy", s.workbuddy_calls(since)),
        ] {
            for c in calls.iter().filter(|c| c.ts >= since) { add(&date(c.ts), app, c.into(), 1.0, (c.total != 0).then_some(c.total as f64)); }
        }
        for (app, calls) in s.agents.all(since) { for c in &calls { add(&date(c.ts), app, c.into(), 1.0, None); } }
        for (_, path) in self.hermes() {
            let _ = read_only(&path).and_then(|db| {
                let (columns, act) = activity(&db, "s.");
                let mut per_model = Vec::new();
                each(&db, "PRAGMA table_info(session_model_usage)", &[0i64; 0], |r| per_model.extend(r.get::<_, String>(1)))?;
                let has = |list: &[String], name: &str| list.iter().any(|c| c == name);
                let (from, to, table, calls) = if per_model.is_empty() {
                    ("COALESCE(s.started_at, 0)", act, "sessions s", if has(&columns, "api_call_count") { "COALESCE(s.api_call_count, 1)" } else { "1" })
                } else {
                    (if has(&per_model, "first_seen") { "COALESCE(u.first_seen, s.started_at, 0)" } else { "COALESCE(s.started_at, 0)" }, if has(&per_model, "last_seen") { format!("COALESCE(u.last_seen, {act})") } else { act },
                        "session_model_usage u JOIN sessions s ON u.session_id = s.id", "COALESCE(u.api_call_count, 1)")
                };
                let t = if per_model.is_empty() { "s" } else { "u" };
                each(&db, &format!("SELECT {from}, {to}, {t}.input_tokens, {t}.output_tokens, {t}.cache_read_tokens, {t}.cache_write_tokens, {calls} FROM {table} WHERE {to} >= ? AND {from} <= ?"), &[start, now], |r| {
                    let from = real(r, 0);
                    if from <= 0.0 { return; }
                    let to = if real(r, 1) == 0.0 { from } else { real(r, 1) }.min(now as f64);
                    let sum = Sum { requests: 0, input: real(r, 2), output: real(r, 3), read: real(r, 4), write: real(r, 5), cost: 0.0 };
                    let parts = spread(from, to, DAY, start, days);
                    let calls = int(r, 6);
                    for (i, (b, share)) in parts.iter().enumerate() { add(&dates[*b as usize], "hermes", sum.part(*share, 0), if calls > 1 { calls as f64 * share } else { (i + 1 == parts.len()) as i64 as f64 }, None); }
                })
            });
        }
        for (modified, c) in s.rollouts(Window { since: Some(since), until: None }) {
            let Some([requests, input, cached, write, output]) = c.total else { continue };
            let whole: i64 = c.events.iter().map(|e| e.input + e.output + e.read + e.write).sum();
            let mut parts = Vec::<(String, f64, i64)>::new();
            if whole > 0 {
                let mut by = Vec::<(String, i64, i64)>::new();
                for e in c.events.iter().filter(|e| e.ts >= since) { let (d, w) = (date(e.ts), e.input + e.output + e.read + e.write); match by.iter_mut().find(|b| b.0 == d) { Some(b) => { b.1 += w; b.2 += 1; } None => by.push((d, w, 1)) } }
                parts.extend(by.into_iter().map(|(d, w, n)| (d, w as f64 / whole as f64, n)));
            } else if modified as f64 >= since { parts.push((date(modified as f64), 1.0, requests)); }
            for (day, share, n) in parts {
                let [input, cached, write, output] = [input, cached, write, output].map(|x| x as f64 * share);
                let separate = cached > input;
                let pure = if separate { input } else { (input - cached - write).max(0.0) };
                add(&day, "codex", Sum { requests: 0, input: pure, output, read: cached, write, cost: 0.0 }, n as f64, Some(if separate { input + cached + output } else { input + output }));
            }
        }
        if self.zcode.exists() {
            let _ = read_only(&self.zcode).and_then(|db| each(&db, "SELECT date(started_at / 1000, 'unixepoch', 'localtime') AS d, COUNT(*), SUM(input_tokens), SUM(output_tokens), SUM(cache_read_input_tokens), SUM(cache_creation_input_tokens), SUM(computed_total_tokens) FROM model_usage WHERE started_at >= ? GROUP BY d", &[start * 1000], |r| {
                let [input, output, read, write, total] = std::array::from_fn(|i| real(r, i + 2));
                add(&cell(r, 0).map(|v| text(&v)).unwrap_or_default(), "zcode", Sum { requests: 0, input: (input - read - write).max(0.0), output, read, write, cost: 0.0 }, real(r, 1), Some(if total == 0.0 { input + output } else { total }));
            }));
        }
        for (day, [n, input, output, read]) in s.antigravity_days(&dates[0]) { add(&day, "antigravity", Sum { requests: 0, input: input as f64, output: output as f64, read: read as f64, write: 0.0, cost: 0.0 }, n as f64, None); }
        let entries: Vec<_> = out.iter().map(|(d, apps)| json!({"date": d, "sources": apps.iter().map(|(app, [total, input, output, read, write, requests])|
            (app.to_string(), json!({"total": total, "input": input, "output": output, "cache_read": read, "cache_write": write, "requests": requests}))).collect::<Map<_, _>>()})).collect();
        json!({"generated_at": stamp(), "available": true, "days": days, "start_date": dates[0], "end_date": dates[dates.len() - 1], "entries": entries})
    }
}
fn request(ts: f64, app: &str, model: &str, [input, output, read, write]: [i64; 4], cost: f64, status: i64, latency: i64) -> Value {
    let short = model_name(model);
    json!({"ts": num(ts), "app": app, "model": if short.is_empty() { model } else { &short }, "input": input, "output": output, "cache_read": read, "cache_creation": write, "cost": cost, "status": status, "latency_ms": latency})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn sessions_are_spread_over_their_active_time() {
        assert_eq!(spread(30.0, 150.0, 60, 0, 10), [(0, 0.25), (1, 0.5), (2, 0.25)]);
        assert_eq!(spread(-60.0, 60.0, 60, 0, 10), [(0, 0.5)]);
        assert_eq!(spread(100.0, 0.0, 60, 0, 2), [(1, 1.0 / 3.0)]);
        assert!(spread(700.0, 800.0, 60, 0, 10).is_empty());
    }
}
