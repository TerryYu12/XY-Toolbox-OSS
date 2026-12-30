//! `/api/weather`: current weather and four days from Open-Meteo. The city is always typed by the user; the exit
//! address of the local proxy would give a wrong one.
use crate::{https, py};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Mutex, time::{Duration, Instant}};

const TEXT: [(i64, &str); 28] = [(0, "晴"), (1, "大部晴"), (2, "多云"), (3, "阴"), (45, "雾"), (48, "雾凇"), (51, "毛毛雨"), (53, "毛毛雨"), (55, "浓毛毛雨"), (56, "冻毛毛雨"), (57, "冻毛毛雨"),
    (61, "小雨"), (63, "中雨"), (65, "大雨"), (66, "冻雨"), (67, "冻雨"), (71, "小雪"), (73, "中雪"), (75, "大雪"), (77, "雪粒"), (80, "阵雨"), (81, "阵雨"), (82, "强阵雨"), (85, "阵雪"), (86, "阵雪"),
    (95, "雷暴"), (96, "雷暴冰雹"), (99, "雷暴冰雹")];
/// Answers per city: half an hour, failures two minutes, so an offline page does not retry on every refresh.
#[derive(Default)]
pub struct Weather(Mutex<HashMap<String, (Instant, Value)>>);

fn fetch(host: &str, path: &str) -> Result<Value, String> {
    let body = https::get(host, path, 8000).map_err(|e| e.to_string())?;
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}
fn load(city: &str) -> Result<Value, String> {
    let found = fetch("geocoding-api.open-meteo.com", &format!("/v1/search?name={}&count=1&language=zh&format=json", https::quote(city)))?;
    let place = &found["results"][0];
    let (Some(lat), Some(lon)) = (place["latitude"].as_f64(), place["longitude"].as_f64()) else { return Ok(json!({"ok": false, "error": format!("找不到城市「{city}」")})) };
    let forecast = fetch("api.open-meteo.com", &format!("/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,relative_humidity_2m,apparent_temperature,is_day,weather_code,wind_speed_10m&daily=weather_code,temperature_2m_max,temperature_2m_min&timezone=auto&forecast_days=4"))?;
    Ok(card(city, place, &forecast))
}
fn card(city: &str, place: &Value, forecast: &Value) -> Value {
    let (now, daily) = (&forecast["current"], &forecast["daily"]);
    let days: Vec<_> = daily["time"].as_array().into_iter().flatten().take(4).enumerate()
        .map(|(i, d)| json!({"date": d, "code": daily["weather_code"][i], "max": daily["temperature_2m_max"][i], "min": daily["temperature_2m_min"][i]})).collect();
    let name = [&place["admin1"], &place["name"]].into_iter().filter(|v| py::truthy(v)).map(py::text).collect::<Vec<_>>().join(" ");
    json!({"ok": true, "city": city, "resolved": name, "text": TEXT.iter().find(|t| now["weather_code"] == t.0).map_or("未知", |t| t.1),
        "current": {"temp": now["temperature_2m"], "feels": now["apparent_temperature"], "humidity": now["relative_humidity_2m"], "wind": now["wind_speed_10m"], "is_day": now.get("is_day").unwrap_or(&json!(1)), "code": now["weather_code"]},
        "daily": days, "fetched_at": py::now() as i64})
}
impl Weather {
    pub fn card(&self, city: &str) -> Value {
        let city = py::head(city.trim(), 40);
        if city.is_empty() { return json!({"ok": false, "error": "未设置城市"}); }
        let cache = || self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, v)) = cache().get(city).filter(|(t, v)| t.elapsed() < Duration::from_secs(if v["ok"] == true { 1800 } else { 120 })) { return v.clone(); }
        let v = load(city).unwrap_or_else(|e| json!({"ok": false, "error": format!("天气获取失败: {}", py::head(&e, 80))}));
        let mut cache = cache();
        cache.insert(city.into(), (Instant::now(), v.clone()));
        while cache.len() > 8 { let Some(oldest) = cache.iter().min_by_key(|c| c.1.0).map(|c| c.0.clone()) else { break }; cache.remove(&oldest); }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn card_keeps_the_python_shape() {
        let v = card("x", &json!({"admin1": "", "name": "甲"}), &json!({"current": {"temperature_2m": 3.5, "weather_code": 61}, "daily": {"time": ["a", "b", "c", "d", "e"], "weather_code": [1]}}));
        assert_eq!((v["resolved"].as_str(), v["text"].as_str(), v["current"]["is_day"].as_i64(), v["current"]["humidity"].is_null()), (Some("甲"), Some("小雨"), Some(1), true));
        assert_eq!((v["daily"].as_array().map(Vec::len), &v["daily"][0]["code"], &v["daily"][1]["code"]), (Some(4), &json!(1), &Value::Null));
        assert_eq!(card("x", &Value::Null, &Value::Null)["text"], "未知");
    }
    #[test] fn city_names_are_encoded_and_empty_ones_refused() {
        assert_eq!(https::quote("昆 a&b"), "%E6%98%86%20a%26b");
        assert_eq!(Weather::default().card("  ")["error"], "未设置城市");
    }
}
