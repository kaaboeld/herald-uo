//! viewer [x y map] [--x X] [--y Y] [--map M] [--zoom Z] [--shot out.png] [--bench N]: GPU world viewer.
//! Map index is client-specific. Default / Faerham Britain is 1444 1564 on map 0 (not UO map4).
//! Drag with the left mouse button or use WASD / arrows to pan, mouse wheel or +/- to zoom, Esc to quit.
//! 1–4 / [ ] season (spring summer autumn winter, default autumn). 5–8 weather (clear rain downpour snow).
//! L opts out/in of live outdoor weather (saved in Data/herald-player.txt). `--live 0` disables.
//! `--place City` pins live weather. `--play` skips the title screen.
//! `--demo` scripted Britain pass: autumn houses/crowns, winter roof snow, rain, snow (loops).
//! `--shot` renders one offscreen frame once all visible blocks are built; `--bench` also times N frames.

use std::ffi::{CStr, CString};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use herald_engine::fx::{self, Fx};
use herald_engine::sprites::sort_by_atlas_layer;
use herald_engine::life::Life;
use herald_engine::gpu::{CameraUniform, Renderer, sdl_error};
use herald_engine::launch::{self, Launch, Phase};
use herald_engine::scene;
use herald_engine::weather::{self, LiveWeather, PlayerSettings};
use herald_engine::world::{View, World};
use sdl3_sys::everything::*;
use uo_assets::{Facet, Install};

// Britain + human equip frames need headroom; 8 filled fast → atlas reset wiped hair/heads.
const ATLAS_LAYERS: u32 = 16;
const BUILD_BUDGET: Duration = Duration::from_millis(3);
const SPRITE_CAPACITY: u32 = 1 << 19;
const MIN_ZOOM: f32 = 0.25;
const MAX_ZOOM: f32 = 16.0;

fn bump_zoom(zoom: f32, steps: f32) -> f32 {
    (zoom * 1.1f32.powf(steps)).clamp(MIN_ZOOM, MAX_ZOOM)
}

const SEASON_NAMES: [&str; 4] = ["spring", "summer", "autumn", "winter"];

fn parse_season(s: &str) -> f32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "spring" => 0.0,
        "summer" => 1.0,
        "winter" => 3.0,
        _ => 2.0,
    }
}

fn parse_weather(s: &str) -> f32 {
    match s.trim().to_ascii_lowercase().as_str() {
        "rain" => 1.0,
        "downpour" | "storm" | "ливень" => 2.0,
        "snow" => 3.0,
        _ => 0.0,
    }
}

fn season_index(season: f32) -> usize {
    (season.round() as i32).rem_euclid(4) as usize
}

struct Options {
    start: (i32, i32),
    map: u32,
    zoom: f32,
    season: Option<f32>,
    weather: Option<f32>,
    hour: Option<f32>,
    live: Option<bool>,
    lat: Option<f32>,
    lon: Option<f32>,
    place: Option<String>,
    play: bool,
    demo: bool,
    shot: Option<String>,
    bench: u32,
}

fn parse_args() -> Options {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut flag = |name: &str| {
        let i = args.iter().position(|a| a == name)?;
        let v = args.get(i + 1).cloned();
        args.drain(i..(i + 2).min(args.len()));
        v
    };
    let shot = flag("--shot");
    let zoom = flag("--zoom").and_then(|v| v.parse().ok()).unwrap_or(1.0);
    let season = flag("--season").map(|s| parse_season(&s));
    let hour = flag("--hour").and_then(|s| s.parse().ok());
    let weather_flag = flag("--weather");
    let live_flag = flag("--live");
    let lat = flag("--lat").and_then(|s| s.parse().ok());
    let lon = flag("--lon").and_then(|s| s.parse().ok());
    let place = flag("--place");
    // Named position flags (preferred over confusing leftover tokens after other flags).
    let flag_x = flag("--x").and_then(|v| v.parse().ok());
    let flag_y = flag("--y").and_then(|v| v.parse().ok());
    let flag_map = flag("--map").and_then(|v| v.parse().ok());
    let live = match live_flag.as_deref() {
        Some("0") | Some("off") | Some("false") => Some(false),
        Some(_) => Some(true),
        None if weather_flag.as_deref().is_some_and(|w| !w.eq_ignore_ascii_case("live")) => Some(false),
        None => None,
    };
    let weather = weather_flag.filter(|w| !w.eq_ignore_ascii_case("live")).map(|s| parse_weather(&s));
    let bench = flag("--bench").and_then(|v| v.parse().ok()).unwrap_or(0);
    let play = args.iter().position(|a| a == "--play").is_some_and(|i| {
        args.remove(i);
        true
    });
    let demo = args.iter().position(|a| a == "--demo").is_some_and(|i| {
        args.remove(i);
        true
    });
    // Positional: viewer X Y MAP. Defaults: Faerham Britain.
    let arg = |i: usize, d: i32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let start_x = flag_x.unwrap_or_else(|| arg(0, 1444));
    let start_y = flag_y.unwrap_or_else(|| arg(1, 1564));
    let map = flag_map.unwrap_or_else(|| arg(2, 0)) as u32;
    Options {
        start: (start_x, start_y),
        map,
        zoom,
        season,
        weather,
        hour,
        live,
        lat,
        lon,
        place,
        play: play || demo,
        demo,
        shot,
        bench,
    }
}

fn main() -> Result<()> {
    let opts = parse_args();
    let unlocked = std::env::var("UO_MAP_X").is_ok_and(|v| v == "1");
    let install = Arc::new(Install::open_default()?);
    let facet = Arc::new(install.facet(opts.map, unlocked)?);

    unsafe {
        SDL_SetMainReady();
        if !SDL_Init(SDL_INIT_VIDEO) {
            bail!(sdl_error());
        }
        let title = CString::new("Herald")?;
        // No HIGH_PIXEL_DENSITY: drawable stays 1:1 with the window (Retina would 4× pixel fill).
        let window = SDL_CreateWindow(title.as_ptr(), 1600, 1000, SDL_WINDOW_RESIZABLE);
        if window.is_null() {
            bail!(sdl_error());
        }
        let result = run(window, &install, &facet, &opts);
        SDL_DestroyWindow(window);
        SDL_Quit();
        result
    }
}

fn camera_uniform(
    view: View,
    season: f32,
    weather: f32,
    hour: f32,
    time: f32,
    feet0: [f32; 2],
    feet1: [f32; 2],
    fb_size: [f32; 2],
    sea_lift: f32,
    shore_waist: f32,
) -> CameraUniform {
    CameraUniform {
        origin: [view.x, view.y],
        viewport: [view.w, view.h],
        diag: ((view.y + view.h / 2.0) / 22.0).round() as i32,
        depth_scale: 0.5 / 4096.0,
        season,
        weather,
        hour,
        time,
        feet0,
        feet1,
        grass_overlay: 0.0,
        sea_lift,
        shore_waist,
        _pad_sw: 0.0,
        fb_size,
        mask: [0.0; 4],
    }
}

/// Ease `shown` toward `target` on the 0..4 season/weather ring (~1.2s).
fn approach_ring(shown: f32, target: f32, dt: f32) -> f32 {
    let mut d = target - shown;
    if d > 2.0 {
        d -= 4.0;
    }
    if d < -2.0 {
        d += 4.0;
    }
    let t = (1.0 - (-dt / 0.55).exp()).min(1.0);
    let mut s = shown + d * t;
    if s < 0.0 {
        s += 4.0;
    }
    if s >= 4.0 {
        s -= 4.0;
    }
    s
}

fn view_at(center: (f32, f32), w: f32, h: f32) -> View {
    View { x: center.0 - w / 2.0, y: center.1 - h / 2.0, w, h }
}

fn tile_at(center: (f32, f32)) -> (i32, i32) {
    let (a, b) = (center.0 / 22.0, center.1 / 22.0);
    (((a + b) / 2.0).round() as i32, ((b - a) / 2.0).round() as i32)
}

unsafe fn run(window: *mut SDL_Window, install: &Arc<Install>, facet: &Arc<Facet>, opts: &Options) -> Result<()> {
    let mut renderer = Renderer::new(window, ATLAS_LAYERS, SPRITE_CAPACITY, &install.hues)?;
    eprintln!("herald gpu: {} (MSL / Metal-first)", renderer.driver);
    let mut world = World::new(install.clone(), facet.clone(), ATLAS_LAYERS, SPRITE_CAPACITY);
    let (sx, sy) = scene::screen_pos(opts.start.0, opts.start.1, facet.z(opts.start.0, opts.start.1) as i32);
    let mut center = (sx as f32 + 22.0, sy as f32 + 22.0);
    let mut zoom = opts.zoom;
    let saved = weather::load_settings(install);
    let demo = opts.demo;
    let mut demo_t = 0.0f32;
    let mut season = if demo { 2.0 } else { opts.season.unwrap_or(saved.season) };
    let mut weather = if demo { 0.0 } else { opts.weather.unwrap_or(saved.weather) };
    let mut season_shown = season;
    let mut weather_shown = weather;
    let mut fx_time = 0.0f32;
    let mut hour = if demo { 12.0 } else { opts.hour.unwrap_or(saved.hour).rem_euclid(24.0) };
    let mut live = if demo { false } else { opts.live.unwrap_or(saved.live_weather) };
    let mut fx = Fx::new();
    let mut life = Life::new(&install);
    life.preload(&install, &mut world);
    let mut atlas_resets_seen = world.stats.atlas_resets;
    let mut launch = Launch::new(opts.play || opts.shot.is_some() || opts.bench > 0, opts.place.clone().unwrap_or(saved.place.clone()));
    let live_wx = LiveWeather::start(opts.lat, opts.lon, &launch.place, live);
    let persist = |live: bool, weather: f32, season: f32, hour: f32, place: &str| {
        if demo {
            return;
        }
        weather::save_settings(
            install,
            PlayerSettings { live_weather: live, weather, season, hour, place: place.to_string() },
        );
    };
    persist(live, weather, season, hour, &launch.place);
    if launch.phase == Phase::Title {
        unsafe { SDL_StartTextInput(window) };
    }
    let mut last_translucent: Vec<herald_engine::sprites::GpuSprite> = Vec::new();
    // Static tree/building casters (GPU upload only when this list changes).
    let mut last_shadows: Vec<herald_engine::sprites::GpuSprite> = Vec::new();
    let mut last_roof_marks: Vec<herald_engine::sprites::GpuSprite> = Vec::new();
    let mut shadows_gpu_dirty = true;
    // Lock backing scale to 1.0 even if the display is Retina (matches CreateWindow above).
    let density = 1.0_f32;
    let mut window_px = (1600.0, 1000.0);
    let mut translucent_count = 0usize;

    let mut last = Instant::now();
    let (mut frames, mut fps_timer) = (0u32, Instant::now());
    let mut worst_update = Duration::ZERO;
    let mut pending_click: Option<(f32, f32)> = None;

    'main: loop {
        let mut ev = SDL_Event::default();
        while unsafe { SDL_PollEvent(&mut ev) } {
            let ty = SDL_EventType(unsafe { ev.r#type });
            if ty == SDL_EVENT_QUIT {
                break 'main;
            } else if ty == SDL_EVENT_TEXT_INPUT {
                if launch.phase == Phase::Title && (launch.editing || launch.focus == launch::ITEM_PLACE) {
                    launch.editing = true;
                    launch.focus = launch::ITEM_PLACE;
                    let t = unsafe { CStr::from_ptr(ev.text.text) }.to_string_lossy();
                    for ch in t.chars() {
                        if launch.place.len() < 40 && (ch.is_ascii_alphanumeric() || ch == ' ' || ch == '-' || ch == ',') {
                            launch.place.push(ch);
                        }
                    }
                }
            } else if ty == SDL_EVENT_KEY_DOWN {
                let key = unsafe { ev.key.scancode };
                if key == SDL_SCANCODE_ESCAPE {
                    if launch.phase == Phase::Play && !opts.play {
                        launch.phase = Phase::Title;
                        launch.editing = false;
                        unsafe { SDL_StartTextInput(window) };
                    } else if launch.editing {
                        launch.editing = false;
                    } else {
                        break 'main;
                    }
                } else if launch.phase == Phase::Title && launch.editing && key == SDL_SCANCODE_BACKSPACE {
                    launch.place.pop();
                } else if launch.phase == Phase::Title && key == SDL_SCANCODE_UP {
                    launch.editing = false;
                    launch.focus = (launch.focus + launch::ITEM_N - 1) % launch::ITEM_N;
                } else if launch.phase == Phase::Title && key == SDL_SCANCODE_DOWN {
                    launch.editing = false;
                    launch.focus = (launch.focus + 1) % launch::ITEM_N;
                } else if launch.phase == Phase::Title && (key == SDL_SCANCODE_LEFT || key == SDL_SCANCODE_RIGHT) {
                    let dir = if key == SDL_SCANCODE_LEFT { -1.0 } else { 1.0 };
                    match launch.focus {
                        launch::ITEM_HOUR => {
                            hour = (hour + dir * 0.5).rem_euclid(24.0);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        launch::ITEM_SEASON => {
                            season = (season + dir * 0.25).clamp(0.0, 3.0);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        launch::ITEM_WEATHER => {
                            live = false;
                            weather = (weather + dir * 0.25).clamp(0.0, 3.0);
                            live_wx.set_enabled(false);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        _ => {}
                    }
                } else if launch.phase == Phase::Title && (key == SDL_SCANCODE_RETURN || key == SDL_SCANCODE_KP_ENTER) {
                    match launch.focus {
                        launch::ITEM_ENTER => {
                            launch.phase = Phase::Play;
                            launch.editing = false;
                            unsafe { SDL_StopTextInput(window) };
                        }
                        launch::ITEM_HOUR => {
                            hour = (hour + 1.0).rem_euclid(24.0);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        launch::ITEM_SEASON => {
                            season = ((season_index(season) + 1) % 4) as f32;
                            persist(live, weather, season, hour, &launch.place);
                        }
                        launch::ITEM_WEATHER => {
                            live = false;
                            weather = (weather.round() as i32 + 1).rem_euclid(4) as f32;
                            live_wx.set_enabled(false);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        launch::ITEM_LIVE => {
                            live = !live;
                            live_wx.set_enabled(live);
                            persist(live, weather, season, hour, &launch.place);
                        }
                        _ => {
                            if launch.editing {
                                launch.editing = false;
                                if let Some((la, lo)) = weather::geocode(&launch.place) {
                                    live_wx.set_location(la, lo);
                                }
                                persist(live, weather, season, hour, &launch.place);
                            } else {
                                launch.editing = true;
                            }
                        }
                    }
                } else if key == SDL_SCANCODE_EQUALS || key == SDL_SCANCODE_KP_PLUS {
                    zoom = bump_zoom(zoom, 1.0);
                } else if key == SDL_SCANCODE_MINUS || key == SDL_SCANCODE_KP_MINUS {
                    zoom = bump_zoom(zoom, -1.0);
                } else if key == SDL_SCANCODE_1 {
                    season = 0.0;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_2 {
                    season = 1.0;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_3 {
                    season = 2.0;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_4 {
                    season = 3.0;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_RIGHTBRACKET {
                    season = ((season_index(season) + 1) % 4) as f32;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_LEFTBRACKET {
                    season = ((season_index(season) + 3) % 4) as f32;
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_5 {
                    live = false;
                    weather = 0.0;
                    live_wx.set_enabled(false);
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_6 {
                    live = false;
                    weather = 1.0;
                    live_wx.set_enabled(false);
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_7 {
                    live = false;
                    weather = 2.0;
                    live_wx.set_enabled(false);
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_8 {
                    live = false;
                    weather = 3.0;
                    live_wx.set_enabled(false);
                    persist(live, weather, season, hour, &launch.place);
                } else if key == SDL_SCANCODE_L {
                    live = !live;
                    live_wx.set_enabled(live);
                    persist(live, weather, season, hour, &launch.place);
                }
            } else if ty == SDL_EVENT_MOUSE_WHEEL {
                if launch.phase == Phase::Play {
                    zoom = bump_zoom(zoom, unsafe { ev.wheel.y });
                }
            } else if ty == SDL_EVENT_MOUSE_BUTTON_DOWN {
                let b = unsafe { ev.button };
                if b.button == 1 {
                    pending_click = Some((b.x, b.y));
                }
            } else if ty == SDL_EVENT_MOUSE_MOTION {
                let m = unsafe { ev.motion };
                if launch.phase == Phase::Play && m.state.0 & SDL_BUTTON_LMASK.0 != 0 && launch.dragging.is_none() {
                    let vw = window_px.0 / (zoom * density);
                    let vh = window_px.1 / (zoom * density);
                    let view = view_at(center, vw, vh);
                    let (wx, wy) = (view.x + m.x / zoom, view.y + m.y / zoom);
                    let on_hud = launch.hit_at(wx, wy).is_some_and(|id| {
                        id == launch::ITEM_HOUR || id == launch::ITEM_SEASON || id == launch::ITEM_WEATHER
                    });
                    if !on_hud {
                        center.0 -= m.xrel / zoom;
                        center.1 -= m.yrel / zoom;
                    }
                }
            }
        }

        let dt = last.elapsed().as_secs_f32();
        last = Instant::now();
        fx_time += dt;
        if demo {
            demo_t += dt;
            live = false;
            let t = demo_t % 22.0;
            if t < 5.5 {
                season = 2.0;
                weather = 0.0;
            } else if t < 11.0 {
                season = 3.0;
                weather = 0.0;
            } else if t < 16.5 {
                season = 3.0;
                weather = 1.0;
            } else {
                season = 3.0;
                weather = 3.0;
            }
        }
        season_shown = approach_ring(season_shown, season, dt);
        weather_shown = approach_ring(weather_shown, weather, dt);
        let keys = unsafe {
            std::slice::from_raw_parts(SDL_GetKeyboardState(std::ptr::null_mut()), SDL_SCANCODE_COUNT.0 as usize)
        };
        let down = |s: SDL_Scancode| keys[s.0 as usize];
        if launch.phase == Phase::Play {
            let speed = 900.0 * dt / zoom;
            if down(SDL_SCANCODE_A) || down(SDL_SCANCODE_LEFT) {
                center.0 -= speed;
            }
            if down(SDL_SCANCODE_D) || down(SDL_SCANCODE_RIGHT) {
                center.0 += speed;
            }
            if down(SDL_SCANCODE_W) || down(SDL_SCANCODE_UP) {
                center.1 -= speed;
            }
            if down(SDL_SCANCODE_S) || down(SDL_SCANCODE_DOWN) {
                center.1 += speed;
            }
        } else {
            center.0 += 12.0 * dt;
            center.1 += 6.0 * dt;
        }

        let offscreen = opts.shot.is_some() || opts.bench > 0;
        let (vw, vh) = if offscreen {
            (1600.0 / zoom, 1000.0 / zoom)
        } else {
            (window_px.0 / (zoom * density), window_px.1 / (zoom * density))
        };
        let view = view_at(center, vw, vh);
        if let Some((mx, my)) = pending_click.take() {
            let (wx, wy) = (view.x + mx / zoom, view.y + my / zoom);
            if let Some(id) = launch.hit_at(wx, wy) {
                launch.focus = id;
                match id {
                    launch::ITEM_ENTER if launch.phase == Phase::Title => {
                        launch.phase = Phase::Play;
                        launch.editing = false;
                        unsafe { SDL_StopTextInput(window) };
                    }
                    launch::ITEM_HOUR | launch::ITEM_SEASON | launch::ITEM_WEATHER => {
                        launch.dragging = Some(id);
                        if let Some(v) = launch.slider_value(id, wx) {
                            match id {
                                launch::ITEM_HOUR => hour = v,
                                launch::ITEM_SEASON => season = v,
                                _ => {
                                    live = false;
                                    weather = v;
                                    live_wx.set_enabled(false);
                                }
                            }
                        }
                    }
                    launch::ITEM_LIVE if launch.phase == Phase::Title => {
                        live = !live;
                        live_wx.set_enabled(live);
                        persist(live, weather, season, hour, &launch.place);
                    }
                    launch::ITEM_PLACE if launch.phase == Phase::Title => {
                        launch.editing = true;
                    }
                    _ => {}
                }
            }
        }
        {
            let mut mx = 0.0f32;
            let mut my = 0.0f32;
            let buttons = unsafe { SDL_GetMouseState(&mut mx, &mut my) };
            if buttons.0 & SDL_BUTTON_LMASK.0 != 0 {
                if let Some(id) = launch.dragging {
                    let wx = view.x + mx / zoom;
                    if let Some(v) = launch.slider_value(id, wx) {
                        match id {
                            launch::ITEM_HOUR => hour = v,
                            launch::ITEM_SEASON => season = v,
                            launch::ITEM_WEATHER => {
                                live = false;
                                weather = v;
                                live_wx.set_enabled(false);
                            }
                            _ => {}
                        }
                    }
                }
            } else if launch.dragging.take().is_some() {
                persist(live, weather, season, hour, &launch.place);
            }
        }
        if live {
            if let Some(w) = live_wx.take() {
                weather = w;
            }
        }
        let t = Instant::now();
        launch.ensure(&mut world);
        let changes = world.update(view, BUILD_BUDGET, offscreen);
        // Atlas reset drops the SpriteCache — re-pack body/hair before draws or NPCs stay headless.
        if world.stats.atlas_resets != atlas_resets_seen {
            atlas_resets_seen = world.stats.atlas_resets;
            life.preload(&install, &mut world);
            eprintln!("herald atlas reset → re-preload mobiles (resets={atlas_resets_seen})");
        }
        launch.ensure(&mut world);
        let art = world.particle_art();
        renderer.upload_atlas(&changes.atlas)?;
        renderer.write_sprites(&changes.sprites)?;
        if let Some(t) = changes.translucent {
            last_translucent = t;
        }
        if let Some(s) = changes.shadows {
            last_shadows = s;
            shadows_gpu_dirty = true;
        }
        if let Some(m) = changes.roof_marks {
            last_roof_marks = m;
            shadows_gpu_dirty = true;
        }
        let mut drawn = last_translucent.clone();
        life.tick(dt, view, |x, y| world.mobile_blocked(x, y));
        // Up to two feet → grass crush uniform (same UV space as procedural grass).
        let mut foot_uvs = life.feet().map(|(wx, wy)| world.foot_world_uv(wx, wy));
        let feet0 = foot_uvs.next().unwrap_or([0.0, 0.0]);
        let feet1 = foot_uvs.next().unwrap_or(feet0);
        let mut mobiles = Vec::new();
        let mut mobile_shadows = Vec::new();
        let mut life_skip = 0u32;
        let (shadow_cx, shadow_cy) = (view.x + view.w * 0.5, view.y + view.h * 0.5);
        let shadow_r2 = (view.w * 0.55).powi(2) + (view.h * 0.55).powi(2);
        for (parts, group, dir, frame, wx, wy) in life.stacks() {
            let Some(spr) = world.mobile_stack(&parts, group, dir, frame, wx, wy) else {
                life_skip += 1;
                continue;
            };
            // Soft foot oval only — cheap blob in fs_shadow (no atlas taps). Skip far off-view.
            let foot_x = spr.rect[0] + spr.rect[2] * 0.5;
            let foot_y = spr.rect[1] + spr.rect[3];
            if (foot_x - shadow_cx).powi(2) + (foot_y - shadow_cy).powi(2) <= shadow_r2 {
                mobile_shadows.push(herald_engine::sprites::SpriteCache::mobile_foot_shadow(&spr));
            }
            mobiles.push(spr);
        }
        static mut LIFE_LOG: u32 = 0;
        unsafe {
            LIFE_LOG += 1;
            if LIFE_LOG % 90 == 1 {
                let (bw, bh) = mobile_shadows
                    .first()
                    .map(|s| (s.rect[2], s.rect[3]))
                    .unwrap_or((0.0, 0.0));
                eprintln!(
                    "herald mobiles={} skip={life_skip} mobile_shadows={} shadow_rect={bw:.1}x{bh:.1} lift0={}",
                    mobiles.len(),
                    mobile_shadows.len(),
                    mobile_shadows.first().map(|s| s.lift[0]).unwrap_or(0.0),
                );
            }
        }
        // Depth order among mobiles (atlas layer batching not needed — flat UV/layer in vs_mobile).
        let depth_key = |s: &herald_engine::sprites::GpuSprite| s.diag as f64 + s.sub as f64;
        mobiles.sort_by(|a, b| depth_key(a).total_cmp(&depth_key(b)));
        let life_atlas = world.drain_atlas_pending();
        if !life_atlas.is_empty() {
            renderer.upload_atlas(&life_atlas)?;
        }
        // Proxy volumes into the outdoor shadow mask (buildings, decks, trees).
        if shadows_gpu_dirty {
            last_roof_marks.clear();
            renderer.set_shadow_casters(&last_shadows)?;
            renderer.set_roof_marks(&[])?;
            shadows_gpu_dirty = false;
        }
        static mut SHADOW_Z_LOG: u32 = 0;
        unsafe {
            SHADOW_Z_LOG += 1;
            if SHADOW_Z_LOG % 90 == 1 {
                eprintln!(
                    "herald shadow_proxies={} mobile_shadows={} (static GPU cached)",
                    last_shadows.len(),
                    mobile_shadows.len(),
                );
            }
        }
        renderer.set_mobile_shadows(&mobile_shadows)?;
        renderer.set_mobiles(&mobiles)?;
        if let Some(art) = art {
            drawn.extend(fx.tick(dt, view, season_shown, weather_shown, &world.deciduous_crowns(), |x, y| (world.terrain_z(x, y), world.ground_z(x, y)), art));
        }
        let depth = |s: &herald_engine::sprites::GpuSprite| s.diag as f64 + s.sub as f64;
        drawn.sort_by(|a, b| depth(a).total_cmp(&depth(b)));
        let overlay = launch.sprites(view, season, weather, hour, live);
        renderer.set_translucent(&drawn)?;
        renderer.set_overlay(&overlay)?;
        translucent_count = drawn.len();
        renderer.set_clear(fx::sky_clear(season_shown, weather_shown, hour));
        let opaque = changes
            .land_ranges
            .iter()
            .chain(&changes.static_ranges)
            .chain(&changes.floor_ranges)
            .chain(&changes.roof_ranges)
            .chain(&changes.foliage_ranges)
            .map(|r| r.1 as usize)
            .sum::<usize>();
        let sprite_count = opaque + translucent_count;
        renderer.set_draw_ranges(
            changes.land_ranges,
            changes.static_ranges,
            changes.floor_ranges,
            changes.roof_ranges,
            changes.foliage_ranges,
        );
        worst_update = worst_update.max(t.elapsed());

        if offscreen {
            if world.stats.missing_blocks > 0 {
                continue;
            }
            if opts.shot.is_some() {
                for _ in 0..70 {
                    fx_time += 0.05;
                    let mut fallen = last_translucent.clone();
                    if let Some(art) = world.particle_art() {
                        fallen.extend(fx.tick(
                            0.05,
                            view,
                            season_shown,
                            weather_shown,
                            &world.deciduous_crowns(),
                            |x, y| (world.terrain_z(x, y), world.ground_z(x, y)),
                            art,
                        ));
                    }
                    renderer.set_translucent(&fallen)?;
                    translucent_count = fallen.len();
                }
            }
            let (w, h) = (1600u32, 1000u32);
            let (tx, ty) = tile_at(center);
            let sea_lift = scene::view_sea_lift(install, facet, tx - 48, ty - 48, tx + 48, ty + 48);
            let shore_waist = scene::view_shore_waist(install, facet, tx - 48, ty - 48, tx + 48, ty + 48, sea_lift);
            let cam = camera_uniform(
                view,
                season_shown,
                weather_shown,
                hour,
                fx_time,
                feet0,
                feet1,
                [w as f32, h as f32],
                sea_lift,
                shore_waist,
            );
            let t = Instant::now();
            let px = renderer.capture(w, h, &cam)?;
            let first = t.elapsed();
            if opts.bench > 0 {
                let t = Instant::now();
                for _ in 0..opts.bench {
                    renderer.capture(w, h, &cam)?;
                }
                let per = t.elapsed() / opts.bench;
                println!("bench: {} frames, {per:?}/frame including readback", opts.bench);
            }
            if let Some(path) = &opts.shot {
                let mut canvas = herald_engine::cpu::Canvas::new(w, h, (0, 0));
                canvas.pixels = px;
                canvas.save_png(path.as_ref())?;
            }
            let s = world.stats;
            println!(
                "{sprite_count} sprites, {} blocks, atlas {}/{} layers, initial build {worst_update:?}, first frame {first:?}",
                s.visible_blocks,
                s.atlas_layers,
                world.max_atlas_layers()
            );
            break 'main;
        }

        if let Some((w, h)) = renderer.frame(|fw, fh| {
            let (tx, ty) = tile_at(center);
            let sea_lift = scene::view_sea_lift(install, facet, tx - 48, ty - 48, tx + 48, ty + 48);
            let shore_waist = scene::view_shore_waist(install, facet, tx - 48, ty - 48, tx + 48, ty + 48, sea_lift);
            camera_uniform(
                view,
                season_shown,
                weather_shown,
                hour,
                fx_time,
                feet0,
                feet1,
                [fw as f32, fh as f32],
                sea_lift,
                shore_waist,
            )
        })? {
            window_px = (w as f32, h as f32);
        }

        frames += 1;
        if fps_timer.elapsed().as_secs_f32() >= 0.5 {
            let fps = frames as f32 / fps_timer.elapsed().as_secs_f32();
            let s = world.stats;
            let tile = tile_at(center);
            let live_tag = if live { "live" } else { "manual" };
            let phase = if launch.phase == Phase::Title { "TITLE" } else { "PLAY" };
            eprintln!(
                "herald overlay: {phase} sprites={} view={:.0}x{:.0} zoom={zoom:.2} fps={fps:.0}",
                overlay.len(),
                view.w,
                view.h
            );
            let title = CString::new(format!(
                "Herald [{phase}] {}  {fps:.0} fps  tile {},{}  zoom {zoom:.2}  {} {} {hour:.0}h ({live_tag})  {sprite_count} sprites  blocks {}/{} (+{})  atlas {}/{}  tex-runs {}  worst update {:.1} ms",
                renderer.driver,
                tile.0,
                tile.1,
                SEASON_NAMES[season_index(season)],
                weather::weather_name(weather),
                s.visible_blocks - s.missing_blocks,
                s.visible_blocks,
                s.cached_blocks,
                s.atlas_layers,
                world.max_atlas_layers(),
                s.layer_runs,
                worst_update.as_secs_f64() * 1000.0
            ))?;
            unsafe { SDL_SetWindowTitle(window, title.as_ptr()) };
            frames = 0;
            fps_timer = Instant::now();
            worst_update = Duration::ZERO;
        }
    }
    Ok(())
}
