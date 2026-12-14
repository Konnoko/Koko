use serde_json::Value;

pub const WEATHER_PROVIDERS: [(&str, &str); 5] = [
    ("wttr", "wttr.in"),
    ("open_meteo", "Open-Meteo"),
    ("met_no", "MET Norway"),
    ("7timer", "7Timer!"),
    ("ecmwf", "ECMWF"),
];

pub fn weather_provider_label(key: &str) -> &'static str {
    WEATHER_PROVIDERS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, v)| *v)
        .unwrap_or("wttr.in")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeatherIconKind {
    Clear,
    PartlyCloudy,
    Cloudy,
    Rain,
    Snow,
    Storm,
    Fog,
}

#[derive(Debug, Clone)]
pub struct WeatherData {
    pub temp_c: f32,
    pub condition: String,
    pub city: String,
    pub provider: String,
}

impl WeatherData {
    pub fn short_temp(&self, unit: &str) -> String {
        if unit.eq_ignore_ascii_case("F") {
            format!("{}°F", (self.temp_c * 9.0 / 5.0 + 32.0).round() as i32)
        } else {
            format!("{}°C", self.temp_c.round() as i32)
        }
    }

    pub fn icon_kind(&self) -> WeatherIconKind {
        let c = self.condition.to_ascii_lowercase();
        if c.contains("thunder") || c.contains("storm") {
            WeatherIconKind::Storm
        } else if c.contains("snow") || c.contains("sleet") || c.contains("ice") {
            WeatherIconKind::Snow
        } else if c.contains("rain") || c.contains("shower") || c.contains("drizzle") {
            WeatherIconKind::Rain
        } else if c.contains("fog") || c.contains("mist") || c.contains("haze") {
            WeatherIconKind::Fog
        } else if c.contains("partly") || c.contains("mostly clear") || c.contains("fair") {
            WeatherIconKind::PartlyCloudy
        } else if c.contains("cloud") || c.contains("overcast") {
            WeatherIconKind::Cloudy
        } else {
            WeatherIconKind::Clear
        }
    }

    pub fn format_line(&self, unit: &str, show_city: bool) -> String {
        let (val, unit_str) = if unit.eq_ignore_ascii_case("F") {
            ((self.temp_c * 9.0 / 5.0 + 32.0).round() as i32, "°F")
        } else {
            (self.temp_c.round() as i32, "°C")
        };
        let city_part = if show_city && !self.city.is_empty() {
            format!(" in {}", self.city)
        } else {
            String::new()
        };
        if self.condition.is_empty() {
            format!("Right now it's {val}{unit_str}{city_part}")
        } else {
            format!("Right now it's {val}{unit_str}{city_part} · {}", self.condition)
        }
    }
}

pub fn fetch_weather(city: &str, provider: &str) -> Option<WeatherData> {
    match provider {
        "open_meteo" => fetch_open_meteo(city, false).or_else(|| fetch_wttr(city)),
        "met_no" => fetch_met_no(city).or_else(|| fetch_open_meteo(city, false)),
        "7timer" => fetch_7timer(city).or_else(|| fetch_open_meteo(city, false)),
        "ecmwf" => fetch_open_meteo(city, true).or_else(|| fetch_open_meteo(city, false)),
        _ => fetch_wttr(city).or_else(|| fetch_open_meteo(city, false)),
    }
}

fn resolve_coords(city: &str) -> Option<(f64, f64, String)> {
    if !city.trim().is_empty() {
        let url = format!(
            "https://geocoding-api.open-meteo.com/v1/search?name={}&count=1&language=en&format=json",
            city.trim().replace(' ', "%20")
        );
        let resp = ureq::get(&url)
            .set("User-Agent", "KokoLauncher/2.0")
            .timeout(std::time::Duration::from_secs(6))
            .call()
            .ok()?;
        let g: Value = resp.into_json().ok()?;
        let first = g.get("results")?.as_array()?.first()?;
        return Some((
            first.get("latitude")?.as_f64()?,
            first.get("longitude")?.as_f64()?,
            first
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(city.trim())
                .to_string(),
        ));
    }

    if let Ok(resp) = ureq::get("https://ipapi.co/json/")
        .set("User-Agent", "KokoLauncher/2.0")
        .timeout(std::time::Duration::from_secs(5))
        .call()
    {
        if let Ok(g) = resp.into_json::<Value>() {
            if let (Some(lat), Some(lon)) = (
                g.get("latitude").and_then(|v| v.as_f64()),
                g.get("longitude").and_then(|v| v.as_f64()),
            ) {
                let c = g.get("city").and_then(|v| v.as_str()).unwrap_or("").to_string();
                return Some((lat, lon, c));
            }
        }
    }

    let resp = ureq::get("http://ip-api.com/json/?fields=status,city,lat,lon")
        .timeout(std::time::Duration::from_secs(5))
        .call()
        .ok()?;
    let g: Value = resp.into_json().ok()?;
    if g.get("status").and_then(|v| v.as_str()) != Some("success") {
        return None;
    }
    Some((
        g.get("lat")?.as_f64()?,
        g.get("lon")?.as_f64()?,
        g.get("city").and_then(|v| v.as_str()).unwrap_or("").to_string(),
    ))
}

fn wmo_code_label(code: i64) -> String {
    match code {
        0 => "Clear",
        1 => "Mostly Clear",
        2 => "Partly Cloudy",
        3 => "Overcast",
        45 | 48 => "Foggy",
        51..=55 => "Drizzle",
        61..=67 => "Rain",
        71..=77 => "Snow",
        80..=82 => "Showers",
        95..=99 => "Thunderstorm",
        _ => "Clear",
    }
    .to_string()
}

fn fetch_wttr(city: &str) -> Option<WeatherData> {
    let encoded: String = city
        .trim()
        .bytes()
        .map(|b| if b == b' ' { "%20".to_string() } else { (b as char).to_string() })
        .collect();
    let url = format!("https://wttr.in/{encoded}?format=j1");
    let resp = ureq::get(&url)
        .set("User-Agent", "KokoLauncher/2.0")
        .timeout(std::time::Duration::from_secs(7))
        .call()
        .ok()?;
    let json: Value = resp.into_json().ok()?;
    let cur = json.get("current_condition")?.as_array()?.first()?;
    let temp_c = cur.get("temp_C")?.as_str()?.parse::<f32>().ok()?;
    let cond = cur
        .get("weatherDesc")
        .and_then(|v| v.as_array())
        .and_then(|a| a.first())
        .and_then(|o| o.get("value"))
        .and_then(|v| v.as_str())
        .unwrap_or("Clear")
        .trim()
        .to_string();

    let resolved_city = if !city.trim().is_empty() {
        city.trim().to_string()
    } else {
        json.get("nearest_area")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|o| o.get("areaName"))
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .and_then(|o| o.get("value"))
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };

    Some(WeatherData {
        temp_c,
        condition: cond,
        city: resolved_city,
        provider: "wttr".to_string(),
    })
}

fn fetch_open_meteo(city: &str, ecmwf: bool) -> Option<WeatherData> {
    let (lat, lon, resolved_city) = resolve_coords(city)?;
    let model_param = if ecmwf { "&models=ecmwf_ifs025" } else { "" };
    let wx_url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat}&longitude={lon}&current=temperature_2m,weather_code{model_param}&timezone=auto"
    );
    let resp = ureq::get(&wx_url)
        .set("User-Agent", "KokoLauncher/2.0")
        .timeout(std::time::Duration::from_secs(7))
        .call()
        .ok()?;
    let json: Value = resp.into_json().ok()?;
    let cur = json.get("current")?;
    let temp_c = cur.get("temperature_2m")?.as_f64()? as f32;
    let code = cur.get("weather_code").and_then(|v| v.as_i64()).unwrap_or(0);

    Some(WeatherData {
        temp_c,
        condition: wmo_code_label(code),
        city: resolved_city,
        provider: if ecmwf { "ecmwf" } else { "open_meteo" }.to_string(),
    })
}

fn fetch_met_no(city: &str) -> Option<WeatherData> {
    let (lat, lon, resolved_city) = resolve_coords(city)?;
    let wx_url = format!(
        "https://api.met.no/weatherapi/locationforecast/2.0/compact?lat={lat:.4}&lon={lon:.4}"
    );
    let resp = ureq::get(&wx_url)
        .set("User-Agent", "KokoLauncher/2.0 (+https://github.com)")
        .timeout(std::time::Duration::from_secs(7))
        .call()
        .ok()?;
    let json: Value = resp.into_json().ok()?;
    let entry = json
        .get("properties")?
        .get("timeseries")?
        .as_array()?
        .first()?
        .get("data")?;
    let temp_c = entry
        .get("instant")?
        .get("details")?
        .get("air_temperature")?
        .as_f64()? as f32;
    let sym = entry
        .get("next_1_hours")
        .or_else(|| entry.get("next_6_hours"))
        .and_then(|o| o.get("summary"))
        .and_then(|o| o.get("symbol_code"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let condition = if sym.contains("thunder") {
        "Thunderstorm"
    } else if sym.contains("snow") || sym.contains("sleet") {
        "Snow"
    } else if sym.contains("heavyrain") {
        "Heavy rain"
    } else if sym.contains("rain") || sym.contains("drizzle") {
        "Rain"
    } else if sym.contains("fog") {
        "Foggy"
    } else if sym.contains("partlycloudy") {
        "Partly Cloudy"
    } else if sym.contains("cloudy") {
        "Cloudy"
    } else if sym.contains("fair") {
        "Mostly Clear"
    } else {
        "Clear"
    }
    .to_string();

    Some(WeatherData {
        temp_c,
        condition,
        city: resolved_city,
        provider: "met_no".to_string(),
    })
}

fn fetch_7timer(city: &str) -> Option<WeatherData> {
    let (lat, lon, resolved_city) = resolve_coords(city)?;
    let wx_url = format!(
        "https://www.7timer.info/bin/api.pl?lon={lon:.4}&lat={lat:.4}&product=civil&output=json"
    );
    let resp = ureq::get(&wx_url)
        .set("User-Agent", "KokoLauncher/2.0")
        .timeout(std::time::Duration::from_secs(8))
        .call()
        .ok()?;
    let json: Value = resp.into_json().ok()?;
    let first = json.get("dataseries")?.as_array()?.first()?;
    let temp_c = first.get("temp2m")?.as_f64()? as f32;
    if temp_c <= -100.0 {
        return None;
    }
    let w = first
        .get("weather")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let condition = if w.contains("tstorm") || w.starts_with("ts") {
        "Thunderstorm"
    } else if w.contains("snow") || w.contains("mixed") {
        "Snow"
    } else if w.contains("lightrain") || w.contains("shower") {
        "Showers"
    } else if w.contains("rain") {
        "Rain"
    } else if w.contains("humid") {
        "Foggy"
    } else if w.contains("pcloudy") {
        "Partly Cloudy"
    } else if w.contains("mcloudy") {
        "Mostly Cloudy"
    } else if w.contains("cloudy") {
        "Cloudy"
    } else if w.contains("windy") {
        "Windy"
    } else {
        "Clear"
    }
    .to_string();

    Some(WeatherData {
        temp_c,
        condition,
        city: resolved_city,
        provider: "7timer".to_string(),
    })
}
