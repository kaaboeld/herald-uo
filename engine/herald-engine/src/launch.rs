//! Title screen drawn as camera-space sprites over the live world. Visual only.

use uo_assets::Image;

use crate::atlas::AtlasRect;
use crate::sprites::{Blend2, FLAG_TRANSLUCENT, FLAG_UI, GpuSprite};
use crate::weather;
use crate::world::{View, World};

pub const ITEM_ENTER: i32 = 0;
pub const ITEM_HOUR: i32 = 1;
pub const ITEM_SEASON: i32 = 2;
pub const ITEM_WEATHER: i32 = 3;
pub const ITEM_LIVE: i32 = 4;
pub const ITEM_PLACE: i32 = 5;
pub const ITEM_N: i32 = 6;
const CW: u32 = 6;
const CH: u32 = 8;
const COLS: u32 = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Title,
    Play,
}

pub struct Hit {
    pub id: i32,
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

pub struct Launch {
    pub phase: Phase,
    pub focus: i32,
    pub place: String,
    pub editing: bool,
    pub dragging: Option<i32>,
    sheet: Option<AtlasRect>,
    veil: Option<AtlasRect>,
    gold: Option<AtlasRect>,
    pins: Option<(usize, usize, usize)>,
    hits: Vec<Hit>,
    sliders: Vec<Hit>,
}

impl Launch {
    pub fn new(skip_title: bool, place: String) -> Self {
        Self {
            phase: if skip_title { Phase::Play } else { Phase::Title },
            focus: ITEM_ENTER,
            place,
            editing: false,
            dragging: None,
            sheet: None,
            veil: None,
            gold: None,
            pins: None,
            hits: Vec::new(),
            sliders: Vec::new(),
        }
    }

    pub fn ensure(&mut self, world: &mut World) {
        let pins = *self.pins.get_or_insert_with(|| {
            (
                world.pin_image(glyph_sheet()),
                world.pin_image(fill(8, 8, [18, 16, 14, 255])),
                world.pin_image(fill(8, 8, [232, 214, 168, 255])),
            )
        });
        self.sheet = world.pinned_rect(pins.0);
        self.veil = world.pinned_rect(pins.1);
        self.gold = world.pinned_rect(pins.2);
    }

    pub fn hit_at(&self, x: f32, y: f32) -> Option<i32> {
        self.hits.iter().find(|h| x >= h.x0 && x < h.x1 && y >= h.y0 && y < h.y1).map(|h| h.id)
    }

    pub fn slider_value(&self, id: i32, world_x: f32) -> Option<f32> {
        let s = self.sliders.iter().find(|s| s.id == id)?;
        let t = ((world_x - s.x0) / (s.x1 - s.x0).max(1.0)).clamp(0.0, 1.0);
        Some(match id {
            ITEM_HOUR => t * 24.0,
            ITEM_SEASON | ITEM_WEATHER => t * 3.0,
            _ => return None,
        })
    }

    pub fn sprites(
        &mut self,
        view: View,
        season: f32,
        weather: f32,
        hour: f32,
        live: bool,
    ) -> Vec<GpuSprite> {
        self.hits.clear();
        self.sliders.clear();
        let mut out = Vec::new();
        let diag = ((view.y + view.h * 0.5) / 22.0).round() as i32 + 10_000;
        let (Some(sheet), Some(veil), Some(gold)) = (self.sheet, self.veil, self.gold) else {
            return out;
        };

        if self.phase == Phase::Title {
            let scale = (view.h / 280.0).clamp(2.5, 5.0);
            let body = scale.max(2.5);
            let cx = view.x + view.w * 0.5;
            let mut y = view.y + view.h * 0.10;
            push(&mut out, view.x, view.y, view.w, view.h, veil, FLAG_TRANSLUCENT, diag);
            let title_w = text_width("HERALD", scale * 2.0);
            draw_text(&mut out, sheet, cx - title_w * 0.5, y, "HERALD", scale * 2.0, diag);
            y += CH as f32 * scale * 2.0 + 8.0;
            let sub = "THE WORLD IS ALREADY IN MOTION";
            draw_text(&mut out, sheet, cx - text_width(sub, body) * 0.5, y, sub, body, diag);
            y += CH as f32 * body + 22.0;
            let row_h = CH as f32 * body + 22.0;
            let enter = "ENTER BRITANNIA";
            let ew = text_width(enter, body) + 24.0;
            let ex = cx - ew * 0.5;
            self.hits.push(Hit { id: ITEM_ENTER, x0: ex, y0: y, x1: ex + ew, y1: y + row_h });
            if self.focus == ITEM_ENTER {
                push(&mut out, ex, y, ew, row_h, veil, FLAG_TRANSLUCENT, diag);
            }
            draw_text(&mut out, sheet, ex + 12.0, y + 7.0, enter, body, diag);
            y += row_h + 8.0;
            let track_w = (view.w * 0.42).clamp(220.0, 520.0);
            y = draw_sliders(
                &mut out,
                &mut self.hits,
                &mut self.sliders,
                sheet,
                veil,
                gold,
                cx,
                y,
                track_w,
                row_h,
                body,
                diag,
                self.focus,
                hour,
                season,
                weather,
                true,
            );
            let live_s = format!("LIVE OUTDOOR WEATHER  {}", if live { "ON" } else { "OFF" });
            let place_s = format!(
                "WHERE YOU ARE  {}",
                if self.place.is_empty() {
                    if self.editing { "_".into() } else { "YOUR LOCATION".into() }
                } else if self.editing {
                    format!("{}_", self.place.to_ascii_uppercase())
                } else {
                    self.place.to_ascii_uppercase()
                }
            );
            for (id, label) in [(ITEM_LIVE, live_s.as_str()), (ITEM_PLACE, place_s.as_str())] {
                let w = text_width(label, body) + 24.0;
                let x = cx - w * 0.5;
                self.hits.push(Hit { id, x0: x, y0: y, x1: x + w, y1: y + row_h });
                if id == self.focus {
                    push(&mut out, x, y, w, row_h, veil, FLAG_TRANSLUCENT, diag);
                }
                draw_text(&mut out, sheet, x + 12.0, y + 7.0, label, body, diag);
                y += row_h + 6.0;
            }
            y += 10.0;
            let hint = "DRAG SLIDERS   ENTER PLAY   ESC LEAVE";
            draw_text(&mut out, sheet, cx - text_width(hint, body * 0.75) * 0.5, y, hint, body * 0.75, diag);
        } else {
            // In-game HUD: compact stack, top-left, same three controls.
            let body = (view.h / 420.0).clamp(1.8, 2.6);
            let row_h = CH as f32 * body + 14.0;
            let track_w = (view.w * 0.22).clamp(140.0, 280.0);
            let pad = 14.0;
            let panel_w = text_width("WEATHER", body) + 10.0 + track_w + 10.0 + text_width("DOWNPOUR", body) + pad * 2.0;
            let panel_h = row_h * 3.0 + 18.0;
            let hx = view.x + 16.0;
            let hy = view.y + 14.0;
            push(&mut out, hx, hy, panel_w, panel_h, veil, FLAG_TRANSLUCENT, diag);
            draw_sliders(
                &mut out,
                &mut self.hits,
                &mut self.sliders,
                sheet,
                veil,
                gold,
                hx + pad,
                hy + 8.0,
                track_w,
                row_h,
                body,
                diag,
                self.focus,
                hour,
                season,
                weather,
                false,
            );
        }
        out
    }
}

fn hour_label(hour: f32) -> String {
    let h = hour.rem_euclid(24.0);
    let ih = h.floor() as i32;
    let m = ((h - ih as f32) * 60.0).round() as i32;
    let (ih, m) = if m >= 60 { ((ih + 1) % 24, 0) } else { (ih, m) };
    format!("{ih:02}:{m:02}")
}

fn draw_sliders(
    out: &mut Vec<GpuSprite>,
    hits: &mut Vec<Hit>,
    sliders: &mut Vec<Hit>,
    sheet: AtlasRect,
    veil: AtlasRect,
    gold: AtlasRect,
    origin_x: f32,
    mut y: f32,
    track_w: f32,
    row_h: f32,
    body: f32,
    diag: i32,
    focus: i32,
    hour: f32,
    season: f32,
    weather: f32,
    centered: bool,
) -> f32 {
    let rows = [
        (ITEM_HOUR, "TIME", hour_label(hour), hour.rem_euclid(24.0) / 24.0),
        (ITEM_SEASON, "SEASON", season_name(season).to_string(), season.clamp(0.0, 3.0) / 3.0),
        (ITEM_WEATHER, "WEATHER", weather::weather_name(weather).to_ascii_uppercase(), weather.clamp(0.0, 3.0) / 3.0),
    ];
    for (id, label, value, t) in rows {
        y = slider_row(
            out, hits, sliders, sheet, veil, gold, origin_x, y, track_w, row_h, body, diag, id, focus, label, &value, t,
            centered,
        );
    }
    y
}

fn slider_row(
    out: &mut Vec<GpuSprite>,
    hits: &mut Vec<Hit>,
    sliders: &mut Vec<Hit>,
    sheet: AtlasRect,
    veil: AtlasRect,
    gold: AtlasRect,
    origin_x: f32,
    y: f32,
    track_w: f32,
    row_h: f32,
    body: f32,
    diag: i32,
    id: i32,
    focus: i32,
    label: &str,
    value: &str,
    t: f32,
    centered: bool,
) -> f32 {
    let gap = 10.0;
    let lw = text_width(label, body);
    let vw = text_width(value, body);
    let total = lw + gap + track_w + gap + vw;
    let x = if centered { origin_x - total * 0.5 } else { origin_x };
    hits.push(Hit { id, x0: x, y0: y, x1: x + total, y1: y + row_h });
    if id == focus {
        push(out, x - 8.0, y, total + 16.0, row_h, veil, FLAG_TRANSLUCENT, diag);
    }
    draw_text(out, sheet, x, y + 7.0, label, body, diag);
    let tx = x + lw + gap;
    let th = 16.0;
    let ty = y + row_h * 0.5 - th * 0.5;
    sliders.push(Hit { id, x0: tx, y0: y, x1: tx + track_w, y1: y + row_h });
    push(out, tx, ty, track_w, th, veil, 0, diag);
    let filled = (t.clamp(0.0, 1.0) * track_w).max(8.0);
    push(out, tx, ty, filled, th, gold, 0, diag);
    let knob = 22.0;
    push(out, tx + filled - knob * 0.5, ty - 4.0, knob, th + 8.0, gold, 0, diag);
    draw_text(out, sheet, tx + track_w + gap, y + 7.0, value, body, diag);
    y + row_h + 6.0
}

fn season_name(season: f32) -> &'static str {
    match season.round() as i32 {
        0 => "SPRING",
        1 => "SUMMER",
        3 => "WINTER",
        _ => "AUTUMN",
    }
}

fn push(out: &mut Vec<GpuSprite>, x: f32, y: f32, w: f32, h: f32, rect: AtlasRect, flags: u32, diag: i32) {
    out.push(GpuSprite {
        rect: [x, y, w, h],
        uv: rect.uv(),
        lift: [0.0; 4],
        normals: [0; 4],
        diag,
        sub: 8.0,
        layer: rect.layer,
        flags_hue: flags | FLAG_UI,
        blend_uv: [0.0; 4],
        blend_layer: 0,
        seam_mask: 0,
        tile_x: 0,
        tile_y: 0,
        blend2: Blend2::NONE,
    });
}

fn text_width(s: &str, scale: f32) -> f32 {
    s.chars().count() as f32 * CW as f32 * scale
}

fn draw_text(out: &mut Vec<GpuSprite>, sheet: AtlasRect, mut x: f32, y: f32, s: &str, scale: f32, diag: i32) {
    let cell_u = (CW as f32) / 2048.0;
    let cell_v = (CH as f32) / 2048.0;
    let su = sheet.uv();
    for ch in s.chars() {
        let i = glyph_index(ch);
        let col = (i % COLS) as f32;
        let row = (i / COLS) as f32;
        let u0 = su[0] + col * cell_u;
        let v0 = su[1] + row * cell_v;
        out.push(GpuSprite {
            rect: [x, y, CW as f32 * scale, CH as f32 * scale],
            uv: [u0, v0, u0 + cell_u * 5.0 / CW as f32, v0 + cell_v * 7.0 / CH as f32],
            lift: [0.0; 4],
            normals: [0; 4],
            diag,
            sub: 8.1,
            layer: sheet.layer,
            flags_hue: FLAG_UI,
            blend_uv: [0.0; 4],
            blend_layer: 0,
            seam_mask: 0,
            tile_x: 0,
            tile_y: 0,
            blend2: Blend2::NONE,
        });
        x += CW as f32 * scale;
    }
}

fn fill(w: u32, h: u32, c: [u8; 4]) -> Image {
    Image { width: w, height: h, pixels: c.as_slice().repeat((w * h) as usize) }
}

fn glyph_index(ch: char) -> u32 {
    let u = ch.to_ascii_uppercase() as u8;
    if (32..96).contains(&u) { (u - 32) as u32 } else { 0 }
}

fn glyph_sheet() -> Image {
    let w = COLS * CW;
    let h = 4 * CH;
    let mut pixels = vec![0u8; (w * h * 4) as usize];
    for code in 32u8..96 {
        let i = (code - 32) as u32;
        let ox = (i % COLS) * CW;
        let oy = (i / COLS) * CH;
        let rows = glyph(code);
        for (ry, row) in rows.iter().enumerate() {
            for rx in 0..5u32 {
                if row & (1 << (4 - rx)) != 0 {
                    let p = (((oy + ry as u32) * w + ox + rx) * 4) as usize;
                    pixels[p..p + 4].copy_from_slice(&[232, 214, 168, 255]);
                }
            }
        }
    }
    Image { width: w, height: h, pixels }
}

fn glyph(c: u8) -> [u8; 7] {
    match c {
        b'!' => [0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0, 0b00100],
        b',' => [0, 0, 0, 0, 0b00100, 0b00100, 0b01000],
        b'-' => [0, 0, 0, 0b11111, 0, 0, 0],
        b'.' => [0, 0, 0, 0, 0, 0, 0b00100],
        b'/' => [0b00001, 0b00010, 0b00010, 0b00100, 0b01000, 0b01000, 0b10000],
        b'0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        b'1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'2' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
        b'3' => [0b11111, 0b00010, 0b00100, 0b00010, 0b00001, 0b10001, 0b01110],
        b'4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        b'5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        b'6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        b'7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        b'8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        b'9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        b':' => [0, 0b00100, 0, 0, 0, 0b00100, 0],
        b'?' => [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0, 0b00100],
        b'A' => [0b01110, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'B' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10001, 0b10001, 0b11110],
        b'C' => [0b01110, 0b10001, 0b10000, 0b10000, 0b10000, 0b10001, 0b01110],
        b'D' => [0b11110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b11110],
        b'E' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b11111],
        b'F' => [0b11111, 0b10000, 0b10000, 0b11110, 0b10000, 0b10000, 0b10000],
        b'G' => [0b01110, 0b10001, 0b10000, 0b10111, 0b10001, 0b10001, 0b01110],
        b'H' => [0b10001, 0b10001, 0b10001, 0b11111, 0b10001, 0b10001, 0b10001],
        b'I' => [0b01110, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        b'J' => [0b00111, 0b00010, 0b00010, 0b00010, 0b00010, 0b10010, 0b01100],
        b'K' => [0b10001, 0b10010, 0b10100, 0b11000, 0b10100, 0b10010, 0b10001],
        b'L' => [0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b10000, 0b11111],
        b'M' => [0b10001, 0b11011, 0b10101, 0b10101, 0b10001, 0b10001, 0b10001],
        b'N' => [0b10001, 0b11001, 0b10101, 0b10011, 0b10001, 0b10001, 0b10001],
        b'O' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'P' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10000, 0b10000, 0b10000],
        b'Q' => [0b01110, 0b10001, 0b10001, 0b10001, 0b10101, 0b10010, 0b01101],
        b'R' => [0b11110, 0b10001, 0b10001, 0b11110, 0b10100, 0b10010, 0b10001],
        b'S' => [0b01111, 0b10000, 0b10000, 0b01110, 0b00001, 0b00001, 0b11110],
        b'T' => [0b11111, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00100],
        b'U' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01110],
        b'V' => [0b10001, 0b10001, 0b10001, 0b10001, 0b10001, 0b01010, 0b00100],
        b'W' => [0b10001, 0b10001, 0b10001, 0b10101, 0b10101, 0b10101, 0b01010],
        b'X' => [0b10001, 0b10001, 0b01010, 0b00100, 0b01010, 0b10001, 0b10001],
        b'Y' => [0b10001, 0b10001, 0b01010, 0b00100, 0b00100, 0b00100, 0b00100],
        b'Z' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b10000, 0b11111],
        b'_' => [0, 0, 0, 0, 0, 0, 0b11111],
        _ => [0; 7],
    }
}
