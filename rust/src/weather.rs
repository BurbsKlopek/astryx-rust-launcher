use crate::theme::WeatherScene;
use chrono::Local;
use egui::ColorImage;
use serde::Deserialize;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_CITY_QUERY_BYTES: usize = 120;
const MAX_WEATHER_JSON_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_WALLPAPER_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_IMAGE_DIM: u32 = 8192;
pub const MAX_IMAGE_PIXELS: u64 = 33_554_432;
const MAX_IMAGE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;

fn weather_agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(5))
        .timeout_read(Duration::from_secs(10))
        .timeout_write(Duration::from_secs(5))
        .timeout(Duration::from_secs(15))
        .build()
}

fn read_bounded<R: Read>(mut reader: R, max_bytes: usize) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    reader
        .by_ref()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

fn fetch_bounded_url(url: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if !url.trim().starts_with("https://") {
        return None;
    }
    let resp = weather_agent().get(url).call().ok()?;
    if let Some(cl) = resp.header("Content-Length").and_then(|s| s.parse::<usize>().ok()) {
        if cl > max_bytes {
            return None;
        }
    }
    read_bounded(resp.into_reader(), max_bytes)
}

/// Verifies `path` resolves cleanly inside `cache_dir` and is a regular file within size limits.
pub fn is_confined_regular_file(path: &str, cache_dir: &str) -> bool {
    let p_trimmed = path.trim();
    let c_trimmed = cache_dir.trim();
    if p_trimmed.is_empty() || c_trimmed.is_empty() {
        return false;
    }
    let Ok(canon_cache) = fs::canonicalize(c_trimmed) else {
        return false;
    };
    let Ok(canon_target) = fs::canonicalize(p_trimmed) else {
        return false;
    };
    if !canon_target.starts_with(&canon_cache) {
        return false;
    }
    let Ok(meta) = fs::metadata(&canon_target) else {
        return false;
    };
    meta.is_file() && meta.len() <= MAX_WALLPAPER_BYTES as u64
}

/// Reads a regular file only if confined inside `cache_dir` and within `max_bytes`.
fn read_confined_file(path: &str, cache_dir: &str, max_bytes: usize) -> Option<Vec<u8>> {
    if !is_confined_regular_file(path, cache_dir) {
        return None;
    }
    let canon = fs::canonicalize(path.trim()).ok()?;
    let file = File::open(canon).ok()?;
    read_bounded(file, max_bytes)
}

/// Validates image format and decoded dimensions without allocating full pixel buffers.
pub fn validate_image_header(bytes: &[u8]) -> Result<(u32, u32), String> {
    if bytes.is_empty() || bytes.len() > MAX_WALLPAPER_BYTES {
        return Err("Image payload size out of bounds".to_string());
    }
    let reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|_| "Unsupported image container".to_string())?;
    let (w, h) = reader
        .into_dimensions()
        .map_err(|_| "Invalid or corrupted image header".to_string())?;
    if w == 0 || h == 0 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM || (w as u64) * (h as u64) > MAX_IMAGE_PIXELS {
        return Err(format!("Image dimensions {w}x{h} exceed safety limits"));
    }
    Ok((w, h))
}

#[derive(Debug, Clone)]
pub struct HourlyItem {
    pub hour: String,
    pub temp_c: i32,
    pub precip_prob: i32,
    #[allow(dead_code)]
    pub icon: &'static str,
}

#[derive(Debug, Clone)]
pub struct DailyItem {
    pub day: String,
    pub condition: &'static str,
    #[allow(dead_code)]
    pub icon: &'static str,
    pub low_c: i32,
    pub high_c: i32,
    pub precip_prob: i32,
}

#[derive(Debug, Clone)]
pub struct WeatherData {
    pub temp_c: i32,
    pub feels_like_c: i32,
    #[allow(dead_code)]
    pub high_c: i32,
    #[allow(dead_code)]
    pub low_c: i32,
    pub humidity: i32,
    pub wind_kmh: i32,
    pub precip_prob: i32,
    pub condition: &'static str,
    #[allow(dead_code)]
    pub icon: &'static str,
    pub scene: WeatherScene,
    pub sunrise: String,
    pub sunset: String,
    #[allow(dead_code)]
    pub updated_hm: String,
    pub hourly: Vec<HourlyItem>,
    pub daily: Vec<DailyItem>,
}

#[derive(Deserialize)]
struct OpenMeteoResp {
    current: Option<CurrentBlock>,
    hourly: Option<HourlyBlock>,
    daily: Option<DailyBlock>,
}

#[derive(Deserialize)]
struct CurrentBlock {
    time: Option<String>,
    temperature_2m: Option<f64>,
    apparent_temperature: Option<f64>,
    relative_humidity_2m: Option<f64>,
    wind_speed_10m: Option<f64>,
    weather_code: Option<i32>,
    is_day: Option<i32>,
}

#[derive(Deserialize)]
struct HourlyBlock {
    time: Option<Vec<String>>,
    temperature_2m: Option<Vec<f64>>,
    precipitation_probability: Option<Vec<f64>>,
    weather_code: Option<Vec<i32>>,
}

#[derive(Deserialize)]
struct DailyBlock {
    time: Option<Vec<String>>,
    weather_code: Option<Vec<i32>>,
    temperature_2m_max: Option<Vec<f64>>,
    temperature_2m_min: Option<Vec<f64>>,
    precipitation_probability_max: Option<Vec<f64>>,
    sunrise: Option<Vec<String>>,
    sunset: Option<Vec<String>>,
}

pub fn decode_code(code: i32) -> (&'static str, &'static str) {
    match code {
        0 => ("Clear Sky", "☀"),
        1 => ("Mainly Clear", "🌤"),
        2 => ("Partly Cloudy", "⛅"),
        3 => ("Overcast", "☁"),
        4..=48 => ("Foggy", "🌫"),
        49..=57 => ("Light Drizzle", "🌦"),
        58..=67 => ("Rain", "🌧"),
        68..=77 => ("Snow", "❄"),
        78..=82 => ("Rain Showers", "🌧"),
        _ => ("Thunderstorm", "⛈"),
    }
}

fn hm_from_iso(s: &str) -> String {
    if let Some(idx) = s.find('T') {
        s.get(idx + 1..idx + 6).unwrap_or("--:--").to_string()
    } else {
        s.chars().take(5).collect()
    }
}

fn to_mins(hm: &str) -> i32 {
    let mut parts = hm.split(':');
    let h: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    let m: i32 = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    h * 60 + m
}

#[derive(Deserialize)]
struct GeoResp {
    results: Option<Vec<GeoItem>>,
}

#[derive(Deserialize)]
struct GeoItem {
    name: String,
    country_code: Option<String>,
    latitude: f64,
    longitude: f64,
}

pub fn geocode_city(query: &str) -> Option<(String, f64, f64)> {
    let q: String = query
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_CITY_QUERY_BYTES)
        .collect();
    let q = q.trim();
    if q.is_empty() || q.len() > MAX_CITY_QUERY_BYTES {
        return None;
    }
    let encoded: String = q
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{:02X}", b),
        })
        .collect();
    let url = format!(
        "https://geocoding-api.open-meteo.com/v1/search?name={encoded}&count=1&language=en&format=json"
    );
    let raw = fetch_bounded_url(&url, MAX_WEATHER_JSON_BYTES)?;
    let resp: GeoResp = serde_json::from_slice(&raw).ok()?;
    let item = resp.results?.into_iter().next()?;
    let label = match item.country_code {
        Some(cc) if !cc.is_empty() => format!("{} · {}", item.name, cc),
        _ => item.name,
    };
    Some((label, item.latitude, item.longitude))
}

pub fn fetch_weather_for(lat: f64, lon: f64) -> Option<WeatherData> {
    if !lat.is_finite() || !lon.is_finite() || !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        return None;
    }
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.4}&longitude={lon:.4}\
        &current=temperature_2m,apparent_temperature,relative_humidity_2m,wind_speed_10m,weather_code,is_day\
        &hourly=temperature_2m,precipitation_probability,weather_code\
        &daily=weather_code,temperature_2m_max,temperature_2m_min,precipitation_probability_max,sunrise,sunset\
        &timezone=auto&forecast_days=5"
    );

    let raw = fetch_bounded_url(&url, MAX_WEATHER_JSON_BYTES)?;
    let resp: OpenMeteoResp = serde_json::from_slice(&raw).ok()?;
    let cur = resp.current?;
    let temp_c = cur.temperature_2m?.round() as i32;
    let feels_like_c = cur.apparent_temperature.unwrap_or(temp_c as f64).round() as i32;
    let humidity = cur.relative_humidity_2m.unwrap_or(0.0).round() as i32;
    let wind_kmh = cur.wind_speed_10m.unwrap_or(0.0).round() as i32;
    let wcode = cur.weather_code.unwrap_or(0);
    let is_day = cur.is_day.unwrap_or(1) == 1;
    let (condition, icon) = decode_code(wcode);

    let daily = resp.daily.as_ref();
    let high_c = daily
        .and_then(|d| d.temperature_2m_max.as_ref()?.first().copied())
        .unwrap_or(temp_c as f64)
        .round() as i32;
    let low_c = daily
        .and_then(|d| d.temperature_2m_min.as_ref()?.first().copied())
        .unwrap_or(temp_c as f64)
        .round() as i32;
    let precip_prob = daily
        .and_then(|d| d.precipitation_probability_max.as_ref()?.first().copied())
        .unwrap_or(0.0)
        .round() as i32;
    let sunrise = daily
        .and_then(|d| d.sunrise.as_ref()?.first())
        .map(|s| hm_from_iso(s))
        .unwrap_or_else(|| "07:30".to_string());
    let sunset = daily
        .and_then(|d| d.sunset.as_ref()?.first())
        .map(|s| hm_from_iso(s))
        .unwrap_or_else(|| "16:05".to_string());

    let updated_hm = Local::now().format("%H:%M").to_string();
    let city_now_hm = cur
        .time
        .as_deref()
        .map(hm_from_iso)
        .filter(|s| s.len() == 5 && s.contains(':'))
        .unwrap_or_else(|| updated_hm.clone());
    let now_m = to_mins(&city_now_hm);
    let cyclic_close = |a: i32, b: i32| {
        let diff = (a - b).abs();
        diff.min(1440 - diff) <= 45
    };
    let is_golden = cyclic_close(now_m, to_mins(&sunrise)) || cyclic_close(now_m, to_mins(&sunset));

    let scene = match wcode {
        83..=99 => WeatherScene::Storm,
        49..=67 | 78..=82 => WeatherScene::Rain,
        68..=77 => WeatherScene::Snow,
        4..=48 => WeatherScene::Fog,
        3 => {
            if !is_day {
                WeatherScene::ClearNight
            } else {
                WeatherScene::Cloudy
            }
        }
        _ => {
            if is_golden {
                WeatherScene::Golden
            } else if is_day {
                WeatherScene::ClearDay
            } else {
                WeatherScene::ClearNight
            }
        }
    };

    // Hourly (next 8 hours)
    let mut hourly = Vec::new();
    if let Some(hb) = resp.hourly.as_ref() {
        let times = hb.time.as_deref().unwrap_or(&[]);
        let temps = hb.temperature_2m.as_deref().unwrap_or(&[]);
        let probs = hb.precipitation_probability.as_deref().unwrap_or(&[]);
        let codes = hb.weather_code.as_deref().unwrap_or(&[]);
        let prefix = cur.time.as_deref().and_then(|t| t.get(0..13)).unwrap_or("");
        let start = times
            .iter()
            .position(|t| !prefix.is_empty() && t.starts_with(prefix))
            .unwrap_or(0);
        for i in start..(start + 8).min(times.len()) {
            let (_, ic) = decode_code(*codes.get(i).unwrap_or(&0));
            hourly.push(HourlyItem {
                hour: if i == start {
                    "Now".to_string()
                } else {
                    hm_from_iso(&times[i])
                },
                temp_c: temps.get(i).copied().unwrap_or(temp_c as f64).round() as i32,
                precip_prob: probs.get(i).copied().unwrap_or(0.0).round() as i32,
                icon: ic,
            });
        }
    }

    // 5-day forecast
    let mut daily_items = Vec::new();
    if let Some(db) = daily {
        let times = db.time.as_deref().unwrap_or(&[]);
        let highs = db.temperature_2m_max.as_deref().unwrap_or(&[]);
        let lows = db.temperature_2m_min.as_deref().unwrap_or(&[]);
        let probs = db.precipitation_probability_max.as_deref().unwrap_or(&[]);
        let codes = db.weather_code.as_deref().unwrap_or(&[]);
        for i in 0..5.min(times.len()) {
            let (cond, ic) = decode_code(*codes.get(i).unwrap_or(&0));
            let day = match i {
                0 => "Today".to_string(),
                1 => "Tomorrow".to_string(),
                _ => {
                    chrono::NaiveDate::parse_from_str(&times[i], "%Y-%m-%d")
                        .map(|d| d.format("%a %d %b").to_string())
                        .unwrap_or_else(|_| times[i].clone())
                }
            };
            daily_items.push(DailyItem {
                day,
                condition: cond,
                icon: ic,
                low_c: lows.get(i).copied().unwrap_or(low_c as f64).round() as i32,
                high_c: highs.get(i).copied().unwrap_or(high_c as f64).round() as i32,
                precip_prob: probs.get(i).copied().unwrap_or(0.0).round() as i32,
            });
        }
    }

    Some(WeatherData {
        temp_c,
        feels_like_c,
        high_c,
        low_c,
        humidity,
        wind_kmh,
        precip_prob,
        condition,
        icon,
        scene,
        sunrise,
        sunset,
        updated_hm,
        hourly,
        daily: daily_items,
    })
}

pub fn scene_photo_url(scene: WeatherScene) -> &'static str {
    match scene {
        WeatherScene::ClearDay | WeatherScene::Auto => {
            "https://images.unsplash.com/photo-1513002749550-c59d786b8e6c?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Golden => {
            "https://images.unsplash.com/photo-1495616811223-4d98c6e9c869?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::ClearNight => {
            "https://images.unsplash.com/photo-1519681393784-d120267933ba?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Cloudy => {
            "https://images.unsplash.com/photo-1534088568595-a066f410bcda?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Fog => {
            "https://images.unsplash.com/photo-1487621167305-5d248087c724?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Rain => {
            "https://images.unsplash.com/photo-1515694346937-94d85e41e6f0?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Storm => {
            "https://images.unsplash.com/photo-1605727216801-e27ce1d0cc28?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::Snow => {
            "https://images.unsplash.com/photo-1491002052546-bf38f186af56?auto=format&fit=crop&w=2560&q=90"
        }
        WeatherScene::LiveUkSat => {
            "https://view.eumetsat.int/geoserver/wms?service=WMS&version=1.3.0&request=GetMap&layers=mtg_fd:rgb_geocolour&bbox=35,-16,61,30&width=2560&height=1440&crs=EPSG:4326&format=image/png"
        }
        WeatherScene::LiveEarth => {
            "https://cdn.star.nesdis.noaa.gov/GOES19/ABI/FD/GEOCOLOR/1808x1808.jpg"
        }
        WeatherScene::AuroraBorealis
        | WeatherScene::LiquidMesh
        | WeatherScene::DeepSpace
        | WeatherScene::OceanCaustics
        | WeatherScene::SolarPlasma
        | WeatherScene::CyberGrid
        | WeatherScene::BiolumWave
        | WeatherScene::CustomLocal => "",
    }
}

pub fn fetch_wallpaper_image(
    scene: WeatherScene,
    blur_level: u8,
    custom_path: &str,
    cache_dir: &str,
    lightweight: bool,
) -> Option<ColorImage> {
    if scene.is_procedural_shader() {
        return None;
    }
    let resolved_cache = if cache_dir.trim().is_empty() {
        crate::bridge::get_cache_dir()
    } else {
        cache_dir.trim().to_string()
    };
    let is_live_sat = matches!(scene, WeatherScene::LiveUkSat | WeatherScene::LiveEarth);
    let cache_path: PathBuf = Path::new(&resolved_cache).join(format!("wp_{scene:?}.bin"));

    let bytes = if scene == WeatherScene::CustomLocal {
        read_confined_file(custom_path, &resolved_cache, MAX_WALLPAPER_BYTES)?
    } else if !is_live_sat {
        let cached = if let Ok(meta) = fs::metadata(&cache_path) {
            if meta.is_file() && meta.len() > 0 && meta.len() <= MAX_WALLPAPER_BYTES as u64 {
                File::open(&cache_path)
                    .ok()
                    .and_then(|f| read_bounded(f, MAX_WALLPAPER_BYTES))
                    .filter(|b| validate_image_header(b).is_ok())
            } else {
                None
            }
        } else {
            None
        };
        match cached {
            Some(c) if !c.is_empty() => c,
            _ => {
                let _ = fs::remove_file(&cache_path);
                let b = fetch_bounded_url(scene_photo_url(scene), MAX_WALLPAPER_BYTES)?;
                validate_image_header(&b).ok()?;
                let _ = fs::create_dir_all(&resolved_cache);
                let tmp_path = Path::new(&resolved_cache).join(format!("wp_{scene:?}.bin.tmp"));
                if fs::write(&tmp_path, &b).is_ok() {
                    if fs::rename(&tmp_path, &cache_path).is_err() {
                        let _ = fs::remove_file(&tmp_path);
                    }
                }
                b
            }
        }
    } else {
        fetch_bounded_url(scene_photo_url(scene), MAX_WALLPAPER_BYTES)?
    };

    validate_image_header(&bytes).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC_BYTES);

    let mut reader = image::ImageReader::new(Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?;
    reader.limits(limits);
    let mut img = reader.decode().ok()?;

    let (max_w, max_h, filt) = if lightweight {
        // Lightweight mode for older TVs / 1GB streaming sticks: ~60% lower VRAM & faster decode
        (1280, 720, image::imageops::FilterType::Triangle)
    } else {
        // Supersample 4K/QHD source cleanly with CatmullRom to crisp native 1920x1080
        (1920, 1080, image::imageops::FilterType::CatmullRom)
    };
    if img.width() > max_w || img.height() > max_h {
        img = img.resize(max_w, max_h, filt);
    }
    let blur_clamped = blur_level.min(5);
    if blur_clamped > 0 {
        let w = (img.width() / 4).max(1);
        let h = (img.height() / 4).max(1);
        let small = img.resize(w, h, image::imageops::FilterType::Triangle);
        let sigma = (blur_clamped as f32) * 1.4;
        let blurred = small.blur(sigma);
        let out_w = (img.width() / 2).max(1);
        let out_h = (img.height() / 2).max(1);
        img = blurred.resize_exact(out_w, out_h, image::imageops::FilterType::Triangle);
    }
    let mut rgba = img.to_rgba8();
    let w = rgba.width() as usize;
    let h = rgba.height() as usize;
    let raw = rgba.as_mut();
    if scene == WeatherScene::LiveUkSat {
        // Gentle edge vignette only so MTG-I1 1km clouds & city lights stay vivid and razor-sharp
        for y in 0..h {
            let t = y as f32 / (h.max(1) as f32);
            let mul = 0.88 - t * 0.20;
            let row = y * w * 4;
            for x in 0..w {
                let idx = row + x * 4;
                raw[idx] = (raw[idx] as f32 * mul) as u8;
                raw[idx + 1] = (raw[idx + 1] as f32 * mul) as u8;
                raw[idx + 2] = (raw[idx + 2] as f32 * mul) as u8;
                raw[idx + 3] = 255;
            }
        }
    } else if scene != WeatherScene::LiveEarth {
        // Pre-bake atmospheric contrast vignette into sky wallpapers once off-thread
        for y in 0..h {
            let t = y as f32 / (h.max(1) as f32);
            let mul = 0.64 - t * 0.28;
            let row = y * w * 4;
            for x in 0..w {
                let idx = row + x * 4;
                raw[idx] = (raw[idx] as f32 * mul + 5.0) as u8;
                raw[idx + 1] = (raw[idx + 1] as f32 * mul + 7.0) as u8;
                raw[idx + 2] = (raw[idx + 2] as f32 * mul + 14.0) as u8;
                raw[idx + 3] = 255;
            }
        }
    }
    Some(ColorImage::from_rgba_unmultiplied([w, h], raw))
}
