//! Live outdoor weather → in-game atmosphere. Visual only; never written into the world.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use uo_assets::Install;

/// Per-player visual prefs. Stored under the client Data folder; not a gameplay flag.
#[derive(Clone, Debug)]
pub struct PlayerSettings {
    pub live_weather: bool,
    pub weather: f32,
    pub season: f32,
    pub hour: f32,
    /// City or region the player typed; empty means IP / pinned lat-lon.
    pub place: String,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self { live_weather: true, weather: 0.0, season: 2.0, hour: 12.0, place: String::new() }
    }
}

fn settings_path(install: &Install) -> PathBuf {
    install.dir.join("Data").join("herald-player.txt")
}

pub fn load_settings(install: &Install) -> PlayerSettings {
    let mut s = PlayerSettings::default();
    let Ok(text) = std::fs::read_to_string(settings_path(install)) else {
        return s;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "live_weather" => s.live_weather = v.trim() == "1" || v.trim().eq_ignore_ascii_case("true"),
            "weather" => s.weather = v.trim().parse().unwrap_or(s.weather),
            "season" => s.season = v.trim().parse().unwrap_or(s.season),
            "hour" => s.hour = v.trim().parse().unwrap_or(s.hour),
            "place" => s.place = v.trim().to_string(),
            _ => {}
        }
    }
    s
}

pub fn save_settings(install: &Install, s: PlayerSettings) {
    let path = settings_path(install);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(
        path,
        format!(
            "# Herald client visuals (this install / this player). Does not affect gameplay.\nlive_weather={}\nweather={}\nseason={}\nhour={:.2}\nplace={}\n",
            if s.live_weather { 1 } else { 0 },
            s.weather.round() as i32,
            s.season.round() as i32,
            s.hour.rem_euclid(24.0),
            s.place.trim()
        ),
    );
}

/// 0 clear, 1 rain, 2 downpour, 3 snow.
pub fn map_wmo(code: i32) -> f32 {
    match code {
        0..=49 => 0.0,
        65 | 82 | 95..=99 => 2.0,
        71..=77 | 85 | 86 => 3.0,
        _ => 1.0,
    }
}

fn curl(url: &str) -> Option<String> {
    let out = std::process::Command::new("curl").args(["-fsS", "--max-time", "8", url]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn num_after(hay: &str, key: &str) -> Option<f32> {
    let i = hay.find(key)?;
    let rest = hay[i + key.len()..].trim_start_matches([':', ' ', '"']);
    let end = rest.find(|c: char| !(c.is_ascii_digit() || c == '-' || c == '.')).unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.trim().as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// Open-Meteo geocoding: "Bangkok" → lat/lon. None if the name does not resolve.
pub fn geocode(place: &str) -> Option<(f32, f32)> {
    let q = percent_encode(place);
    if q.is_empty() {
        return None;
    }
    let body = curl(&format!("https://geocoding-api.open-meteo.com/v1/search?name={q}&count=1"))?;
    let lat = num_after(&body, "\"latitude\"").or_else(|| num_after(&body, "latitude"))?;
    let lon = num_after(&body, "\"longitude\"").or_else(|| num_after(&body, "longitude"))?;
    Some((lat, lon))
}

pub fn locate(lat: Option<f32>, lon: Option<f32>, place: &str) -> (f32, f32) {
    if let (Some(la), Some(lo)) = (lat, lon) {
        return (la, lo);
    }
    if let Some(p) = geocode(place) {
        return p;
    }
    if let (Ok(la), Ok(lo)) = (std::env::var("HERALD_LAT"), std::env::var("HERALD_LON")) {
        if let (Ok(la), Ok(lo)) = (la.parse(), lo.parse()) {
            return (la, lo);
        }
    }
    let body = curl("http://ip-api.com/json/?fields=lat,lon").unwrap_or_default();
    let lat = num_after(&body, "\"lat\"").or_else(|| num_after(&body, "lat")).unwrap_or(51.5);
    let lon = num_after(&body, "\"lon\"").or_else(|| num_after(&body, "lon")).unwrap_or(-0.12);
    (lat, lon)
}

fn fetch_code(lat: f32, lon: f32) -> Option<i32> {
    let url = format!(
        "https://api.open-meteo.com/v1/forecast?latitude={lat:.3}&longitude={lon:.3}&current=weather_code"
    );
    let body = curl(&url)?;
    num_after(&body, "weather_code").map(|v| v as i32)
}

/// Background poller. Fetching runs only while `enabled` is true.
pub struct LiveWeather {
    latest: Arc<Mutex<Option<f32>>>,
    enabled: Arc<AtomicBool>,
    kick: Arc<AtomicBool>,
    loc: Arc<Mutex<(f32, f32)>>,
}

impl LiveWeather {
    pub fn start(lat: Option<f32>, lon: Option<f32>, place: &str, enabled: bool) -> Self {
        let loc = locate(lat, lon, place);
        let latest = Arc::new(Mutex::new(None));
        let enabled = Arc::new(AtomicBool::new(enabled));
        let kick = Arc::new(AtomicBool::new(true));
        let loc = Arc::new(Mutex::new(loc));
        let slot = latest.clone();
        let on = enabled.clone();
        let nudge = kick.clone();
        let pos = loc.clone();
        thread::spawn(move || {
            loop {
                if on.load(Ordering::Relaxed) {
                    let (la, lo) = *pos.lock().unwrap();
                    if let Some(code) = fetch_code(la, lo) {
                        *slot.lock().unwrap() = Some(map_wmo(code));
                    }
                    for _ in 0..150 {
                        thread::sleep(Duration::from_secs(2));
                        if nudge.swap(false, Ordering::Relaxed) || !on.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                } else {
                    thread::sleep(Duration::from_secs(2));
                    let _ = nudge.swap(false, Ordering::Relaxed);
                }
            }
        });
        Self { latest, enabled, kick, loc }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if !on {
            *self.latest.lock().unwrap() = None;
        } else {
            self.kick.store(true, Ordering::Relaxed);
        }
    }

    pub fn set_location(&self, lat: f32, lon: f32) {
        *self.loc.lock().unwrap() = (lat, lon);
        self.kick.store(true, Ordering::Relaxed);
    }

    pub fn location(&self) -> (f32, f32) {
        *self.loc.lock().unwrap()
    }

    pub fn take(&self) -> Option<f32> {
        *self.latest.lock().unwrap()
    }
}

pub fn weather_name(w: f32) -> &'static str {
    match w.round() as i32 {
        1 => "rain",
        2 => "downpour",
        3 => "snow",
        _ => "clear",
    }
}
