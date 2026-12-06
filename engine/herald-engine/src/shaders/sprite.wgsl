// World sprites: one instance per draw, 4-vertex triangle strip.
// Flat sprites are axis-aligned rects; stretched land is a diamond lifted by its corner heights.

const FLAG_STRETCHED: u32 = 0x10000u;
const FLAG_PARTIAL_HUE: u32 = 0x20000u;
const FLAG_TRANSLUCENT: u32 = 0x40000u;
const FLAG_GROUND: u32 = 0x100000u;
const FLAG_RELIEF: u32 = 0x200000u;
const FLAG_FOLIAGE: u32 = 0x400000u;
const FLAG_DECIDUOUS: u32 = 0x800000u;
const FLAG_LAND: u32 = 0x1000000u;
const FLAG_UI: u32 = 0x2000000u;
const FLAG_DEBUG: u32 = 0x4000000u;
const FLAG_MASK: u32 = 0x8000000u;
const FLAG_HOUSE: u32 = 0x10000000u;
const FLAG_HOUSE_LO: u32 = 0x2000u;
const FLAG_PARTICLE: u32 = 0x20000000u;
const FLAG_ROOF: u32 = 0x40000000u;
const FLAG_ROOF_LO: u32 = 0x1000u;
const FLAG_PARTICLE_LO: u32 = 0x8000u;
// Low-16 flags: ground-cover paths (survive VS→FS split).
const FLAG_GRASS: u32 = 0x400u;
const FLAG_CLIFF: u32 = 0x200u;
const FLAG_FOREIGN_GRASS: u32 = 0x800u;
const FLAG_WATER: u32 = 0x80000000u;
// Land-only low copy — see FLAG_WATER_LO in sprites.rs (high bit can drop).
const FLAG_WATER_LO: u32 = 0x80u;
const FLAG_ROCK: u32 = 0x4000u;
const MAX_SCALE: f32 = 1.5;
// One-texel smoothing only at the atlas-rect edge, so neighbouring tiles do not smear into each other.

struct Sprite {
    rect: vec4<f32>,      // x, y, w, h in world pixels
    uv: vec4<f32>,        // u0, v0, u1, v1 in the atlas layer
    lift: vec4<f32>,      // stretched corner lifts: top, right, left, bottom
    normals: vec4<u32>,   // snorm8x4 per corner (top, right, left, bottom): normal xyz, blur
    diag: i32,            // x + y of the tile
    sub: f32,             // priority part of the depth, (127 + priority z) * 0.01
    layer: u32,
    flags_hue: u32,       // hue in the low 16 bits, FLAG_* above
    blend_uv: vec4<f32>,  // foreign neighbour atlas rect (texture↔texture seam); z<=x → none
    blend_layer: u32,
    seam_mask: u32,       // 5×5 foreign bits: i=(dy+2)*5+(dx+2), center=12 unused
    tile_x: u32,
    tile_y: u32,
    blend2_uv: vec4<f32>, // second foreign zone (three-zone junctions); z<=x → none
    blend2_layer: u32,
    seam_mask2: u32,      // bits as seam_mask (cells + ZONE_* draw bits)
    shore_pack: u32,      // smoothed shoreline field at top/right/left/bottom, 8 bits each; 0 = none
    sea_bits: u32,        // f32 bits: local sea level in px of lift
};

struct Camera {
    origin: vec2<f32>,    // world pixel at the top-left of the viewport
    viewport: vec2<f32>,  // viewport size in world pixels
    diag: i32,            // diagonal at the depth range centre
    depth_scale: f32,
    season: f32,          // 0 spring, 1 summer, 2 autumn, 3 winter (this client only)
    weather: f32,         // 0 clear, 1 rain, 2 downpour, 3 snow (this client only)
    hour: f32,            // 0–24, this client only; drives sun and sky
    time: f32,            // seconds, atmosphere + grass wind
    // Character foot positions in the same space as grass UV (screen_px / 22).
    feet0: vec2<f32>,
    feet1: vec2<f32>,
    // 0 = normal land; 1 = blade-only pass drawn after mobiles (grass covers walkers).
    grass_overlay: f32,
    // Shared sea corner lift (px) — cliff waterline melt.
    sea_lift: f32,
    // One screen-Y waterline for all wet cliffs (median shore diagonal).
    shore_waist: f32,
    _pad_sw: f32,
    // Framebuffer pixels — frag→world UV uses viewport/fb (correct under zoom).
    fb_size: vec2<f32>,
    // xy: part of the shadow mask texture the frame was drawn into (uv scale), see gpu.rs.
    mask: vec4<f32>,
};

@group(0) @binding(0) var<storage, read> sprites: array<Sprite>;
@group(1) @binding(0) var<uniform> cam: Camera;
@group(2) @binding(0) var atlas: texture_2d_array<f32>;
@group(2) @binding(1) var hues: texture_2d<f32>;
@group(2) @binding(2) var atlas_sampler: sampler;
// Statics only: normal xy (RG), ambient occlusion (B), brightness scale (A); see relief.rs.
@group(2) @binding(3) var relief: texture_2d_array<f32>;
// Outdoor shadow coverage of the frame, drawn off-screen and blurred when applied.
@group(2) @binding(4) var shadow_mask: texture_2d<f32>;
@group(2) @binding(5) var mask_sampler: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    // Mobiles/statics: atlas UV. Land: procedural / world UV.
    // Keep ≤5 locations — Metal corrupts UV past that (headless sprites).
    @location(0) uv: vec2<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) hsmooth: f32,
    @location(3) world_uv: vec2<f32>,
    // x = atlas layer, y = storage iid (f32 — flat u32 unreliable on Metal).
    @location(4) @interpolate(flat) layer_iid: vec2<f32>,
};

@vertex
fn vs_main(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> VsOut {
    let s = sprites[iid];
    let c = vec2<f32>(f32(vid & 1u), f32(vid >> 1u));
    var p = s.rect.xy + c * s.rect.zw;
    var normal = vec3<f32>(0.0, 0.0, 1.0);
    var out: VsOut;
    out.hsmooth = 0.0;
    out.layer_iid = vec2<f32>(f32(s.layer), f32(iid));
    // Default atlas UV from the same sprite as rect (heads are at c.y=0).
    out.uv = mix(s.uv.xy, s.uv.zw, c);
    // Rain streaks at world positions: lift.xy is screen fall velocity (not screen spawn).
    if ((s.flags_hue & (FLAG_PARTICLE | FLAG_PARTICLE_LO)) != 0u) && (abs(s.lift.x) + abs(s.lift.y)) > 0.001 {
        let dir = normalize(s.lift.xy);
        let along = dir * s.rect.w;
        let perp = vec2<f32>(-dir.y, dir.x) * (s.rect.z * 0.5);
        p = s.rect.xy + perp * (c.x * 2.0 - 1.0) - along * (1.0 - c.y);
    }
    if (s.flags_hue & FLAG_STRETCHED) != 0u {
        var corners = array<vec2<f32>, 4>(
            vec2<f32>(22.0, -s.lift.x),
            vec2<f32>(44.0, 22.0 - s.lift.y),
            vec2<f32>(0.0, 22.0 - s.lift.z),
            vec2<f32>(22.0, 44.0 - s.lift.w),
        );
        p = s.rect.xy + corners[vid];
        let packed = unpack4x8snorm(s.normals[vid]);
        normal = packed.xyz;
        out.hsmooth = packed.w;
        out.world_uv = tile_uv_corner(s.tile_x, s.tile_y, vid);
        // Screen/22 from absolute welded p — identical on shared edges ⇒ one continuous sheet.
        out.uv = p * (1.0 / 22.0);
    } else if (s.flags_hue & FLAG_FOLIAGE) != 0u && (s.flags_hue & (FLAG_PARTICLE | FLAG_PARTICLE_LO)) == 0u {
        // Soft wind rock: per-tree seed (diag/sub) desyncs neighbours; multi-sin stays smooth.
        let seed = f32(s.diag) * 0.137 + s.sub * 8.7;
        let t = cam.time;
        let sway = sin(seed + t * 0.62) * 4.2
            + sin(seed * 1.41 + t * 1.05 + 0.7) * 1.55
            + sin(seed * 0.53 + t * 0.28 + 2.1) * 0.95;
        // ±~15% amplitude scatter so a grove doesn't breathe as one sheet.
        let amp = 0.9 + fract(seed * 0.21) * 0.35;
        let lean = sway * amp;
        // c.y=0 tip / c.y=1 foot — tip leads, trunk still takes a little so the whole tree rocks.
        let h = 1.0 - c.y;
        let w = 0.22 + h * 0.78;
        p.x += lean * w;
        p.y += lean * 0.18 * w;
        out.world_uv = (s.rect.xy + c * s.rect.zw) * (1.0 / 22.0);
    } else {
        out.world_uv = p * (1.0 / 22.0);
    }
    let ndc = (p - cam.origin) / cam.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    // Absolute-far sea (no diag climb): it can never cover land, so cliffs need no depth bias.
    // A bias here pulled cliff faces in front of the trees and walkers standing at their feet.
    let water_bit = (s.flags_hue & (FLAG_WATER | FLAG_WATER_LO)) != 0u;
    var depth = f32(s.diag - cam.diag) + s.sub;
    if water_bit {
        depth = s.sub - 480.0;
    }
    out.pos = vec4<f32>(ndc, clamp(0.5 - depth * cam.depth_scale, 0.0, 1.0), 1.0);
    // Grass: screen/22. Water UV already set pre-seal above — do not overwrite with warped p.
    if (s.flags_hue & FLAG_LAND) != 0u && (s.flags_hue & FLAG_GRASS) != 0u {
        out.uv = p * (1.0 / 22.0);
    } else if (s.flags_hue & FLAG_LAND) != 0u
        && (s.flags_hue & (FLAG_WATER | FLAG_WATER_LO)) != 0u
    {
        // keep out.uv from pre-seal
    } else if (s.flags_hue & FLAG_STRETCHED) == 0u {
        out.uv = mix(s.uv.xy, s.uv.zw, c);
    }
    out.normal = normal;
    return out;
}

// Shadow proxies. The sun never sees the sprites: every caster is a plain volume standing on the
// ground, and its shadow is the footprint of that volume swept along the sun. Kinds (`lift.x`):
//   1  foot oval of a walker (drawn straight to the screen, fs_shadow);
//   2  cell prism — a building or deck cell, footprint = the tile diamond;
//   3  round — a trunk, post or crown, footprint = a circle whose radius may change with height.
// For 2 and 3: `rect.xy` = centre of the footprint on the ground, `rect.z`..`lift.y` = the span of
// height the volume fills (px), `rect.w`/`lift.w` = radius at the bottom / top of the span (round),
// `uv.x` = reach of the contact shade around the footprint (px, 0 = none).
struct ShadowOut {
    @builtin(position) pos: vec4<f32>,
    // Where the bottom (xy) and the top (zw) of the span land, relative to the footprint centre.
    @location(0) span: vec4<f32>,
    // Proxies: position relative to the footprint centre, px. Foot oval: 0..1 across the quad.
    @location(1) local: vec2<f32>,
    // Kind as f32: flat u32 is unreliable on Metal (same bug as atlas layer).
    // 1 = foot oval, 2 = cell prism, 3 = round trunk/crown.
    @location(2) @interpolate(flat) kind: f32,
    // Radius at the bottom and top of the span, reach of the contact shade.
    @location(3) @interpolate(flat) shape: vec3<f32>,
};

const SHADOW_OVAL: f32 = 1.0;
const SHADOW_CELL: f32 = 2.0;
const SHADOW_ROUND: f32 = 3.0;

// Where the top of something `height` px tall lands on the ground, relative to its foot.
// Short side-lean: long throws read as square stamps sitting away from the wall.
fn shadow_throw(height: f32) -> vec2<f32> {
    let sun = sun_dir(cam.hour);
    // Tiny side lean only — just enough to read as sun, the pad stays under the wall.
    let side = sign(-sun.x + 0.0001);
    return vec2<f32>(side * height * 0.08, height * 0.05);
}

@vertex
fn vs_shadow(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> ShadowOut {
    let s = sprites[iid];
    let c = vec2<f32>(f32(vid & 1u), f32(vid >> 1u));
    var out: ShadowOut;
    out.kind = SHADOW_OVAL;
    out.span = vec4<f32>(0.0);
    out.shape = vec3<f32>(0.0);
    out.local = c;
    var p = s.rect.xy + c * s.rect.zw;
    // Foot oval: two tiles towards the camera, enough to clear the ground the oval lies on but
    // not the roofs and decks above a walker indoors.
    var depth = f32(s.diag - cam.diag) + s.sub + 2.0;
    if s.lift.x >= 1.5 {
        let cell = s.lift.x < 2.5;
        // uv.y ≥ 0.5 → deck over water: no throw, footprint only (must not crawl onto land).
        let deck = cell && s.uv.y >= 0.5;
        let column = deck && s.uv.x < 0.0;
        let near = select(shadow_throw(s.rect.z), vec2<f32>(0.0), deck);
        let far = select(shadow_throw(s.lift.y), vec2<f32>(0.0), deck);
        let reach = select(s.uv.x, 0.0, deck);
        // Deck span ~12; column feet use lift.w soft radius (large so pier pads merge).
        let col_r = max(s.lift.w, 28.0);
        let foot = select(
            max(s.rect.w, s.lift.w),
            select(22.0, select(13.0, col_r, column), deck),
            cell,
        ) + select(4.0, 0.0, deck);
        let base = select(0.0, select(s.rect.w, 22.0, cell) + max(reach, 0.0) * 1.15, reach > 0.0);
        let lo = min(min(near, far) - vec2<f32>(foot), vec2<f32>(-base));
        let hi = max(max(near, far) + vec2<f32>(foot), vec2<f32>(base));
        out.local = mix(lo, hi, c);
        out.span = vec4<f32>(near, far);
        // shape.x ≥ 0.5 deck; shape.y = column soft radius (≥1); rounds: shape.z < 0 water round.
        let water_round = !cell && s.uv.y >= 0.5;
        out.shape = vec3<f32>(
            select(s.rect.w, 1.0, deck),
            select(s.lift.w, col_r, column),
            select(reach, -1.0, water_round),
        );
        out.kind = select(SHADOW_ROUND, SHADOW_CELL, cell);
        p = s.rect.xy + out.local;
        depth = 0.0;
    }
    let ndc = (p - cam.origin) / cam.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    out.pos = vec4<f32>(ndc, clamp(0.5 - depth * cam.depth_scale, 0.0, 1.0), 1.0);
    return out;
}

// Distance from `p` to the segment 0..`d` in the tile-diamond norm (22 = the cell edge):
// below 22 inside the ground diamond swept along the segment.
fn swept_cell(p: vec2<f32>, d: vec2<f32>) -> f32 {
    var best = min(abs(p.x) + abs(p.y), abs(p.x - d.x) + abs(p.y - d.y));
    // The norm is piecewise linear along the segment, so its minimum sits at an end or a kink.
    if abs(d.x) > 0.01 {
        let q = p - d * clamp(p.x / d.x, 0.0, 1.0);
        best = min(best, abs(q.x) + abs(q.y));
    }
    if abs(d.y) > 0.01 {
        let q = p - d * clamp(p.y / d.y, 0.0, 1.0);
        best = min(best, abs(q.x) + abs(q.y));
    }
    return best;
}

// Contact shade `d` px outside a footprint: strongest at the wall, gone at `reach`.
fn contact_shade(d: f32, reach: f32) -> f32 {
    if reach <= 0.0 {
        return 0.0;
    }
    // Narrow band: a wide pad turns each diamond into a soft square on the yard.
    return exp(-d / (reach * 0.35)) * (1.0 - smoothstep(reach * 0.35, reach, d));
}

// The shadow mask, coverage only. R: ground the sun cannot reach. G: contact shade around the
// footprints, there whatever the sun does. MAX blend: the proxies of a building, or a trunk and
// its crown, only ever union — no seams between cells and nothing piles up where they overlap.
@fragment
fn fs_shadow_mask(in: ShadowOut) -> @location(0) vec4<f32> {
    let near = in.span.xy;
    let d = in.span.zw - near;
    let p = in.local - near;
    var sun = 0.0;
    var contact = 0.0;
    if in.kind > 1.5 && in.kind < 2.5 {
        // Soft rim past the tile edge: neighbouring diamonds melt, and the umbra reaches the
        // wall face (the art sits a little outside the geometric diamond).
        sun = 1.0 - smoothstep(18.0, 25.0, swept_cell(p, d));
        let out_px = max(abs(in.local.x) + abs(in.local.y) - 22.0, 0.0) * 0.70710677;
        contact = contact_shade(out_px, in.shape.z);
    } else {
        let t = clamp(dot(p, d) / max(dot(d, d), 0.0001), 0.0, 1.0);
        let r = mix(in.shape.x, in.shape.y, t);
        sun = 1.0 - smoothstep(r - 4.5, r + 4.0, length(p - d * t));
        contact = contact_shade(max(length(in.local) - in.shape.x * 0.85, 0.0), in.shape.z);
    }
    if max(sun, contact) < 0.004 {
        discard;
    }
    return vec4<f32>(sun, contact, 0.0, 1.0);
}

struct ScreenOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_screen(@builtin(vertex_index) vid: u32) -> ScreenOut {
    let c = vec2<f32>(f32(vid & 1u), f32(vid >> 1u));
    var out: ScreenOut;
    out.pos = vec4<f32>(c.x * 2.0 - 1.0, 1.0 - c.y * 2.0, 0.5, 1.0);
    out.uv = c;
    return out;
}

// Mask texels between blur taps; a mask texel is two world pixels at any zoom.
const SHADOW_BLUR_STEP: f32 = 3.0;
const SHADOW_SUN_ALPHA: f32 = 0.36;
const SHADOW_CONTACT_ALPHA: f32 = 0.40;
// Buildings: strongly muted (user: «сильно приглушить»). Decks on water keep a readable band.
const SHADOW_BUILDING_SUN: f32 = 0.16;
const SHADOW_BUILDING_CONTACT: f32 = 0.12;
const SHADOW_DECK_SUN: f32 = 0.34;

// How much of a directional shadow the light of this hour and weather leaves: full under a
// clear day sun, faint under the moon or an overcast sky. The contact shade does not depend on it.
fn sun_shadow_strength() -> f32 {
    let h = cam.hour - floor(cam.hour / 24.0) * 24.0;
    let night = h < 5.5 || h > 18.5;
    let overcast = smoothstep(0.18, 0.85, cam.weather) * (1.0 - smoothstep(3.2, 3.9, cam.weather));
    return select(1.0, 0.45, night) * mix(1.0, 0.3, overcast);
}

// The shadow mask over the whole screen, blurred. The stencil keeps it on plain ground and
// water: buildings are lit by their relief alone and never receive a projected shadow.
@fragment
fn fs_shadow_apply(in: ScreenOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(shadow_mask));
    let uv = in.uv * cam.mask.xy;
    // Past the drawn part the texture holds whatever an earlier, larger frame left there.
    let edge = cam.mask.xy - texel * 0.5;
    var sum = vec2<f32>(0.0);
    var norm = 0.0;
    for (var j = -4; j <= 4; j++) {
        for (var i = -4; i <= 4; i++) {
            let o = vec2<f32>(f32(i), f32(j));
            let w = exp(-dot(o, o) * 0.16);
            let at = min(uv + o * texel * SHADOW_BLUR_STEP, edge);
            sum += w * textureSampleLevel(shadow_mask, mask_sampler, at, 0.0).rg;
            norm += w;
        }
    }
    let shade = sum / norm;
    let sun = SHADOW_SUN_ALPHA * sun_shadow_strength() * smoothstep(0.0, 1.0, shade.x);
    let contact = SHADOW_CONTACT_ALPHA * shade.y;
    let alpha = 1.0 - (1.0 - sun) * (1.0 - contact);
    if alpha < 0.004 {
        discard;
    }
    return vec4<f32>(0.04, 0.03, 0.03, alpha);
}

// Foot oval, or a building/tree proxy drawn straight onto the ground (no offscreen mask:
// Metal was showing the mask's R channel as red squares that slid off the walls).
@fragment
fn fs_shadow(in: ShadowOut) -> @location(0) vec4<f32> {
    if in.kind < 1.5 {
        let o = (in.local - vec2<f32>(0.5, 0.5)) * vec2<f32>(2.0, 2.2);
        let oval = 1.0 - smoothstep(0.0, 1.15, length(o));
        if oval < 0.008 {
            discard;
        }
        return vec4<f32>(0.04, 0.03, 0.03, min(0.66 * oval, 0.58));
    }
    let near = in.span.xy;
    let d = in.span.zw - near;
    let p = in.local - near;
    var sun = 0.0;
    var contact = 0.0;
    if in.kind > 1.5 && in.kind < 2.5 {
        let deck = in.shape.x >= 0.5;
        let column = deck && in.shape.y >= 0.5;
        if deck {
            if column {
                // Soft radial under the pile — wide falloff so neighbouring posts merge.
                let r = length(p);
                let rad = max(in.shape.y, 28.0);
                // Two lobes: dense core + soft skirt (skirt alone was too faint on bright sea).
                let core = 1.0 - smoothstep(rad * 0.02, rad * 0.38, r);
                let skirt = 1.0 - smoothstep(rad * 0.18, rad * 0.98, r);
                sun = max(core * 0.95, skirt * 0.62);
                contact = 0.0;
            } else {
                let edge = 12.0;
                sun = 1.0 - smoothstep(edge - 5.0, edge + 4.0, swept_cell(p, d));
                contact = 0.0;
            }
        } else {
            sun = 1.0 - smoothstep(12.0, 32.0, swept_cell(p, d));
            let out_px = max(abs(in.local.x) + abs(in.local.y) - 22.0, 0.0) * 0.70710677;
            contact = contact_shade(out_px, in.shape.z);
        }
        if column {
            if sun < 0.02 { discard; }
            return vec4<f32>(0.02, 0.02, 0.04, 0.78 * sun);
        }
        let sun_a = select(SHADOW_BUILDING_SUN, SHADOW_DECK_SUN, deck);
        let con_a = select(SHADOW_BUILDING_CONTACT, 0.0, deck);
        let alpha = 1.0 - (1.0 - sun_a * sun_shadow_strength() * sun) * (1.0 - con_a * contact);
        if alpha < 0.006 {
            discard;
        }
        return vec4<f32>(0.04, 0.03, 0.03, min(alpha, select(0.22, 0.50, deck)));
    } else {
        let t = clamp(dot(p, d) / max(dot(d, d), 0.0001), 0.0, 1.0);
        let r0 = abs(in.shape.x);
        let r1 = abs(in.shape.y);
        let r = mix(r0, r1, t);
        sun = 1.0 - smoothstep(r - 4.5, r + 4.0, length(p - d * t));
        let column = in.shape.z < 0.0;
        let reach = select(in.shape.z, 0.0, column);
        contact = contact_shade(max(length(in.local) - r0 * 0.85, 0.0), reach);
        let sun_a = select(SHADOW_SUN_ALPHA, 0.55, column);
        let alpha = 1.0 - (1.0 - sun_a * sun_shadow_strength() * sun)
                        * (1.0 - SHADOW_CONTACT_ALPHA * contact);
        if alpha < 0.008 {
            discard;
        }
        return vec4<f32>(0.04, 0.03, 0.03, min(alpha, select(0.55, 0.42, column)));
    }
}

fn wrap4(s: f32) -> f32 {
    return s - floor(s / 4.0) * 4.0;
}

fn circ_dist(a: f32, b: f32) -> f32 {
    let d = abs(wrap4(a) - wrap4(b));
    return min(d, 4.0 - d);
}

// Blend adjacent season palettes (0 spring … 3 winter, wraps).
fn season_mix(a: vec3<f32>, b: vec3<f32>, c: vec3<f32>, d: vec3<f32>, season: f32) -> vec3<f32> {
    let x = wrap4(season);
    let i = u32(floor(x));
    let t = smoothstep(0.0, 1.0, fract(x));
    let pal = array<vec3<f32>, 4>(a, b, c, d);
    return mix(pal[i], pal[(i + 1u) % 4u], t);
}

fn season_deciduous(rgb: vec3<f32>, season: f32) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let spring = clamp(rgb * vec3<f32>(0.82, 1.14, 0.78), vec3<f32>(0.0), vec3<f32>(1.0));
    let summer = clamp(rgb * vec3<f32>(0.88, 1.12, 0.78), vec3<f32>(0.0), vec3<f32>(1.0));
    let autumn = clamp(rgb * vec3<f32>(1.42, 0.78, 0.16) + vec3<f32>(0.16, 0.06, 0.0) * luma, vec3<f32>(0.0), vec3<f32>(1.0));
    let winter = mix(rgb, vec3<f32>(0.93, 0.95, 0.98), 0.28 + luma * 0.18);
    return season_mix(spring, summer, autumn, winter, season);
}

// Green land / cliff-lip texels. Mountain texmaps bake olive grass that lighting pushes
// near grey-green; the old g>r*1.02 test left those on season_rock (summer green next to
// autumn meadow). Looser gate so cliff fades track crowns/meadow.
fn is_verdant_land(rgb: vec3<f32>) -> bool {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let g = rgb.g;
    return g > rgb.r * 0.90
        && g > rgb.b * 0.80
        && g > 0.09
        && luma > 0.06
        && (g - min(rgb.r, rgb.b)) > 0.015;
}

// Land grass: same seasonal shift as crowns, only on green texels (stone/dirt untouched).
fn season_grass(rgb: vec3<f32>, season: f32) -> vec3<f32> {
    if !is_verdant_land(rgb) {
        return rgb;
    }
    return season_deciduous(rgb, season);
}

// Rock / cliff: mild seasonal grade (not deciduous yellow) so stone stays readable with grass.
fn season_rock(rgb: vec3<f32>, season: f32) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let spring = clamp(rgb * vec3<f32>(0.98, 1.00, 1.03), vec3<f32>(0.0), vec3<f32>(1.0));
    let summer = clamp(rgb * vec3<f32>(1.05, 1.02, 0.96), vec3<f32>(0.0), vec3<f32>(1.0));
    let autumn = clamp(mix(rgb, rgb * vec3<f32>(1.10, 0.94, 0.82), 0.28), vec3<f32>(0.0), vec3<f32>(1.0));
    let winter = clamp(mix(rgb, vec3<f32>(luma, luma, luma) * vec3<f32>(0.96, 0.98, 1.04), 0.16), vec3<f32>(0.0), vec3<f32>(1.0));
    return season_mix(spring, summer, autumn, winter, season);
}

// Water seasons stay blue — autumn must NOT dirt-tint the sea (that made a muddy grey slab).
fn season_water(rgb: vec3<f32>, season: f32) -> vec3<f32> {
    let spring = clamp(rgb * vec3<f32>(0.90, 1.08, 1.10), vec3<f32>(0.0), vec3<f32>(1.0));
    let summer = clamp(rgb * vec3<f32>(0.95, 1.04, 1.12), vec3<f32>(0.0), vec3<f32>(1.0));
    let autumn = clamp(rgb * vec3<f32>(0.98, 1.00, 1.06) + vec3<f32>(0.01, 0.01, 0.03), vec3<f32>(0.0), vec3<f32>(1.0));
    let winter = clamp(mix(rgb, vec3<f32>(0.55, 0.68, 0.82), 0.28), vec3<f32>(0.0), vec3<f32>(1.0));
    return season_mix(spring, summer, autumn, winter, season);
}

// Classic 4×4 Bayer matrix → threshold in [0,1).
fn bayer4(px: vec2<f32>) -> f32 {
    let xi = i32(floor(px.x)) & 3;
    let yi = i32(floor(px.y)) & 3;
    // Row-major: 0 8 2 10 / 12 4 14 6 / 3 11 1 9 / 15 7 13 5
    let row0 = select(select(0, 8, xi == 1), select(2, 10, xi == 3), xi >= 2);
    let row1 = select(select(12, 4, xi == 1), select(14, 6, xi == 3), xi >= 2);
    let row2 = select(select(3, 11, xi == 1), select(1, 9, xi == 3), xi >= 2);
    let row3 = select(select(15, 7, xi == 1), select(13, 5, xi == 3), xi >= 2);
    let v = select(select(row0, row1, yi == 1), select(row2, row3, yi == 3), yi >= 2);
    return f32(v) / 16.0;
}

// Luma dither only — per-channel 5-level quant turned the sea teal/green.
fn water_pixel_dither(rgb: vec3<f32>, px: vec2<f32>) -> vec3<f32> {
    let levels = 10.0;
    let d = bayer4(px);
    let luma = dot(rgb, vec3<f32>(0.25, 0.50, 0.25));
    let q = floor(luma * levels + d) / levels;
    let scale = select(1.0, q / max(luma, 1e-4), luma > 0.02);
    // Keep hue; nudge residual green cast back toward blue.
    var out = clamp(rgb * scale, vec3<f32>(0.0), vec3<f32>(1.0));
    out = vec3<f32>(out.r, out.g * 0.92, min(out.b * 1.06, 1.0));
    return out;
}

// Wave height field in iso sheet space — shared by albedo crest + procedural normal.
fn water_height(p: vec2<f32>, t: f32) -> f32 {
    // Quintic ease on each lobe — soft Bezier shoulders instead of raw sine ramps.
    let w1 = bezier_ease(sin(dot(p, vec2<f32>(0.55, 0.18)) * 2.8 - t * 1.6) * 0.5 + 0.5) * 2.0 - 1.0;
    let w2 = bezier_ease(sin(dot(p, vec2<f32>(0.15, 0.52)) * 3.4 - t * 2.1) * 0.5 + 0.5) * 2.0 - 1.0;
    let w3 = bezier_ease(sin(dot(p, vec2<f32>(0.40, 0.34)) * 4.2 - t * 1.2) * 0.5 + 0.5) * 2.0 - 1.0;
    let w4 = bezier_ease(sin(dot(p, vec2<f32>(0.72, -0.28)) * 5.1 - t * 2.6) * 0.5 + 0.5) * 2.0 - 1.0;
    return w1 * 0.42 + w2 * 0.28 + w3 * 0.18 + w4 * 0.12;
}

// Finite-difference normal from height — “vertical” swell via lighting, not mesh displace.
fn water_normal(p: vec2<f32>, t: f32) -> vec3<f32> {
    let eps = 0.045;
    let hx = water_height(p + vec2<f32>(eps, 0.0), t) - water_height(p - vec2<f32>(eps, 0.0), t);
    let hy = water_height(p + vec2<f32>(0.0, eps), t) - water_height(p - vec2<f32>(0.0, eps), t);
    // Mild amp — strong normals + white spec washed crests pale.
    return normalize(vec3<f32>(-hx * 1.15, -hy * 1.15, 1.0));
}

// One continuous sea sheet. `uv` MUST be screen/22 from welded `p` (identical on shared edges).
// Never shape foam with raw bilinear shore — that paints every diamond as its own tile.
fn procedural_water(uv_in: vec2<f32>, geo_n: vec3<f32>, shore: f32) -> vec3<f32> {
    // Color on 4×4 world-px cells; normals from continuous uv (smooth swell lighting).
    let px = floor(uv_in * 22.0);
    let uv = floor(px / 4.0) * 4.0 / 22.0;
    let dither_px = floor(px * 0.5);
    let t = cam.time;
    let u_pix = vec2<f32>(uv.x + uv.y, uv.y - uv.x);
    let u_cont = vec2<f32>(uv_in.x + uv_in.y, uv_in.y - uv_in.x);
    let warp = vec2<f32>(
        grass_fbm(u_pix * 0.35 + vec2<f32>(0.2, 1.1)) - 0.5,
        grass_fbm(u_pix * 0.35 + vec2<f32>(2.7, -0.4)) - 0.5,
    );
    let p = u_pix + warp * 1.2;
    let p_n = u_cont + warp * 0.6;

    let h = water_height(p, t);
    let crest = h * 0.5 + 0.5;
    let hexp = hour_exposure(cam.hour);
    let htint = hour_tint(cam.hour);
    // 0 at night → 1 at noon. Foam/wash used to paint after hour and keep the sea day-bright.
    let dayness = smoothstep(0.38, 0.92, hexp);

    // Night: deep ink blue (still readable), not a black void and not day-bright.
    let deep = mix(vec3<f32>(0.02, 0.055, 0.14), vec3<f32>(0.02, 0.14, 0.40), dayness);
    let shallow = mix(vec3<f32>(0.03, 0.09, 0.20), vec3<f32>(0.05, 0.24, 0.48), dayness);
    // Soft crest lift — stay close to base blue (no pale peaks).
    var rgb = mix(deep, shallow, crest * 0.10 + 0.40);
    rgb = mix(rgb * 0.96, rgb * 1.02, crest);

    let n_wave = water_normal(p_n, t);
    let n_geo = normalize(geo_n + vec3<f32>(0.0, 0.0, 0.001));
    let n = normalize(mix(n_geo, n_wave, 0.68));
    let sun = sun_dir(cam.hour);
    let view = normalize(vec3<f32>(0.05, 0.55, 0.83));
    let lit = land_light(n);
    let half_v = normalize(sun + view);
    let spec = pow(max(dot(n, half_v), 0.0), 80.0) * mix(0.12, 1.0, dayness);
    let fres = pow(1.0 - max(dot(n, view), 0.0), 3.0);
    let sky = mix(vec3<f32>(0.12, 0.14, 0.22), vec3<f32>(0.40, 0.62, 0.88), dayness);
    rgb = rgb * mix(0.92, 1.04, clamp(lit, 0.0, 1.25) / 1.25);
    rgb = mix(rgb, sky, fres * 0.04 * mix(0.25, 1.0, dayness));
    // Soft blue specular only.
    rgb += vec3<f32>(0.28, 0.48, 0.72) * spec * 0.12;

    // --- Прибой: белый у стыка; спад волны — Bezier по shore (без per-tile flatten).
    let tide = 0.5 + 0.5 * sin(t * 0.55);
    let s0 = clamp(shore, 0.0, 1.0);
    let snake = (grass_fbm(p * 0.85 + vec2<f32>(0.4, -1.1)) - 0.5) * 0.12;
    let s_raw = clamp(s0 + snake, 0.0, 1.0);
    let s = bezier_ease(s_raw);
    let s2 = bezier_ease(bezier_ease(s_raw));
    let roll = bezier_ease(0.5 + 0.5 * sin(s * 6.5 - t * 1.85 + tide + snake * 3.0));
    let wash = s * (0.55 + roll * 0.20);
    let foam = s2 * mix(0.70, 1.0, roll);
    let foam_n = grass_fbm(p * 1.6 + vec2<f32>(2.0, -1.0));

    rgb = season_water(rgb, cam.season);
    rgb = water_pixel_dither(rgb, dither_px);
    // Shore accents follow dayness — night foam used to glow full-bright over a dark world.
    let wash_c = mix(vec3<f32>(0.06, 0.14, 0.26), vec3<f32>(0.14, 0.42, 0.68), dayness);
    let foam_c = mix(vec3<f32>(0.28, 0.34, 0.45), vec3<f32>(0.95, 0.97, 1.0), dayness);
    rgb = mix(rgb, wash_c, clamp(wash * 0.45 * mix(0.28, 1.0, dayness), 0.0, 1.0));
    rgb = mix(rgb, foam_c, clamp(foam * (0.32 + foam_n * 0.02) * mix(0.18, 1.0, dayness), 0.0, 1.0));
    // Hour last. Night uses a soft floor so the sheet stays ink-blue, not crushed to black.
    let water_exp = mix(0.62, 0.97, dayness) * mix(0.70, hexp, dayness);
    rgb = min(rgb * water_exp * htint, vec3<f32>(1.0));
    return clamp(rgb, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn season_house(rgb: vec3<f32>, season: f32) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let lift = 0.42 + luma;
    let spring = mix(rgb, vec3<f32>(0.40, 0.58, 0.34) * lift, 0.46);
    let summer = mix(rgb, rgb * vec3<f32>(1.14, 1.06, 0.86), 0.40);
    let autumn = mix(rgb, vec3<f32>(0.82, 0.40, 0.14) * lift, 0.70);
    let winter = mix(rgb, vec3<f32>(0.88, 0.91, 0.96), 0.18 + luma * 0.10);
    return clamp(season_mix(spring, summer, autumn, winter, season), vec3<f32>(0.0), vec3<f32>(1.0));
}

fn local_uv(uv: vec2<f32>, bounds: vec4<f32>) -> vec2<f32> {
    let d = max(bounds.zw - bounds.xy, vec2<f32>(1e-5));
    return (uv - bounds.xy) / d;
}

// Snow sits on the art — never replaces it. Roofs get an even coat (no UV cap, or castle
// slopes look patchy). Walls only frost at the top of the sprite.
fn roof_snow(rgb: vec3<f32>, local: vec2<f32>, snow: f32, roof: bool) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let flake = vec3<f32>(0.94, 0.96, 0.99);
    if roof {
        let amt = snow * mix(0.48, 0.62, 1.0 - luma);
        return mix(rgb, flake, clamp(amt, 0.0, 0.68));
    }
    let cover = 1.0 - smoothstep(0.08, 0.28, local.y);
    return mix(rgb, flake, clamp(snow * cover * 0.40, 0.0, 0.48));
}

fn season_cold() -> f32 {
    return 1.0 - smoothstep(0.18, 1.05, circ_dist(cam.season, 3.0));
}

fn rain_amt() -> f32 {
    let wx = smoothstep(0.18, 0.85, cam.weather) * (1.0 - smoothstep(2.15, 2.75, cam.weather));
    return wx * (1.0 - season_cold());
}

fn snow_amt() -> f32 {
    let wx_snow = smoothstep(2.15, 2.85, cam.weather);
    let wx_rain = smoothstep(0.18, 0.85, cam.weather) * (1.0 - smoothstep(2.15, 2.75, cam.weather));
    let cold = season_cold();
    let se = cold;
    return max(wx_snow, max(wx_rain * cold, se * 0.55));
}

fn hash21(p: vec2<f32>) -> f32 {
    return fract(sin(dot(p, vec2<f32>(127.1, 311.7))) * 43758.5453);
}

fn hash22(p: vec2<f32>) -> vec2<f32> {
    return vec2<f32>(hash21(p), hash21(p + vec2<f32>(17.0, 41.0)));
}

// Soft value noise — carpet variation without stripes.
fn grass_fbm(p: vec2<f32>) -> f32 {
    let a = hash21(floor(p) + hash22(floor(p)));
    let b = hash21(floor(p + vec2<f32>(1.0, 0.0)) + vec2<f32>(3.0, 1.0));
    let c = hash21(floor(p + vec2<f32>(0.0, 1.0)) + vec2<f32>(5.0, 2.0));
    let d = hash21(floor(p + vec2<f32>(1.0, 1.0)) + vec2<f32>(7.0, 4.0));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// --- Sector join: one-pass 3×3 SDF (CPU still packs 5×5 mask; ring-2 rarely moves the local lip) ---
// Hot path was sector_edge → 5× sector_delta × 25 seeds × 3 fbm warps ≈ hundreds of ops/pixel.
const VORONOI_BAND_GRASS: f32 = 0.40;
const VORONOI_BAND_TEX: f32 = 1.15;
const SECTOR_SOFT_K: f32 = 0.50;

fn tile_uv_corner(tx: u32, ty: u32, vid: u32) -> vec2<f32> {
    var corners = array<vec2<f32>, 4>(
        vec2<f32>(f32(tx), f32(ty)),
        vec2<f32>(f32(tx) + 1.0, f32(ty)),
        vec2<f32>(f32(tx), f32(ty) + 1.0),
        vec2<f32>(f32(tx) + 1.0, f32(ty) + 1.0),
    );
    return corners[vid];
}

fn voronoi_seed(id: vec2<f32>) -> vec2<f32> {
    let rnd = hash22(id);
    return id + vec2<f32>(0.5) + (rnd - vec2<f32>(0.5)) * 0.45;
}

fn bezier_ease(t: f32) -> f32 {
    let x = clamp(t, 0.0, 1.0);
    return x * x * x * (x * (x * 6.0 - 15.0) + 10.0);
}

fn smin(a: f32, b: f32, k: f32) -> f32 {
    let h = clamp(0.5 + 0.5 * (b - a) / k, 0.0, 1.0);
    return mix(b, a, h) - k * h * (1.0 - h);
}

fn voronoi_seam_band(p: vec2<f32>, band: f32) -> f32 {
    let cell = floor(p);
    var d1 = 1e9;
    var d2 = 1e9;
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let id = cell + vec2<f32>(f32(i), f32(j));
            let d = distance(p, voronoi_seed(id));
            if d < d1 {
                d2 = d1;
                d1 = d;
            } else if d < d2 {
                d2 = d;
            }
        }
    }
    return 1.0 - smoothstep(0.0, band, d2 - d1);
}

fn voronoi_zone_mix(world_uv: vec2<f32>, zone_gate: f32) -> f32 {
    return clamp(zone_gate * voronoi_seam_band(world_uv, VORONOI_BAND_GRASS), 0.0, 1.0);
}

// Cheap absolute warp (2 taps) — same on both sides of a seam.
fn sector_warp(p: vec2<f32>) -> vec2<f32> {
    let n1 = grass_fbm(p * 2.1) - 0.5;
    let n2 = grass_fbm(p * 4.3 + vec2<f32>(3.7, -2.1)) - 0.5;
    return vec2<f32>(n1, n2) * 0.30 + vec2<f32>(n2, -n1) * 0.12;
}

// Mask index for dx,dy ∈ [-2,2] (matches Neighbors::foreign_mask). 3×3 uses |d|≤1.
fn sector_mask_bit(mask: u32, dx: i32, dy: i32) -> bool {
    let i = (dy + 2) * 5 + (dx + 2);
    return ((mask >> u32(i)) & 1u) == 1u;
}

// Kernel radius (tiles) of the smooth foreign-fraction field. With the warp below it never reaches
// ring-3 centres from inside the tile, so every tile sharing a pixel sees the same 5×5 support.
const SECTOR_KERNEL_R: f32 = 2.2;

// Seam masks: bits 0..24 = 5×5 cells of the zone; high bits say how that zone is drawn.
const ZONE_CELLS: u32 = 0x1FFFFFFu;
const ZONE_GRASS: u32 = 0x80000000u;     // procedural grass
const ZONE_ATLAS_LIT: u32 = 0x40000000u; // rock / grass cliff: lit texmap, no ground carpet
const ZONE_WATER: u32 = 0x20000000u;     // procedural water / shore

// Kernel fractions of zone A and zone B at p (own = the rest) over 5×5 cell centres, with a
// shared warp and no per-side jitter. Every cell covering p sees the same cells in the same
// zones, so all of them derive identical weights: no step at the tile line, staircases become
// curves, lone cells become round blobs, and three-zone junctions stay continuous.
fn zone_fractions(p: vec2<f32>, tile: vec2<f32>, ma: u32, mb: u32) -> vec2<f32> {
    let q = p + sector_warp(p) * 0.45;
    let inv_r2 = 1.0 / (SECTOR_KERNEL_R * SECTOR_KERNEL_R);
    var w_sum = 0.0;
    var w_a = 0.0;
    var w_b = 0.0;
    for (var dy = -2; dy <= 2; dy++) {
        for (var dx = -2; dx <= 2; dx++) {
            let c = tile + vec2<f32>(f32(dx) + 0.5, f32(dy) + 0.5);
            let v = c - q;
            let k = max(1.0 - dot(v, v) * inv_r2, 0.0);
            let w = k * k;
            w_sum += w;
            if !(dx == 0 && dy == 0) {
                if sector_mask_bit(ma, dx, dy) {
                    w_a += w;
                } else if sector_mask_bit(mb, dx, dy) {
                    w_b += w;
                }
            }
        }
    }
    let inv = 1.0 / max(w_sum, 1e-5);
    return vec2<f32>(w_a * inv, w_b * inv);
}

// Shaded texmap of a plain land zone (dirt, sand, roads…) — the look its own cells produce.
fn land_tex_shaded(bounds: vec4<f32>, st: vec2<f32>, layer: u32, n: vec3<f32>, screen_uv: vec2<f32>) -> vec3<f32> {
    var rgb = land_sample_atlas(bounds, st, layer);
    rgb = min(rgb * land_light(n), vec3<f32>(1.0));
    rgb = mix(rgb, procedural_ground_carpet(screen_uv, rgb), 0.42);
    rgb = min(rgb * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
    rgb = season_rock(rgb, cam.season);
    let snow_f = snow_amt();
    if snow_f > 0.001 {
        rgb = mix(rgb, ground_snow(rgb), snow_f * 0.55);
    }
    return rgb;
}

// Local tile frame (p relative to tile origin) → continuous [0,1]² along boundary tangent/normal.
fn land_orient_st(p: vec2<f32>, tile: vec2<f32>, n: vec2<f32>) -> vec2<f32> {
    let local = p - tile;
    let t = vec2<f32>(-n.y, n.x);
    let along = dot(local, t);
    let across = dot(local, n);
    return land_cont_st(vec2<f32>(along, across) * 2.0);
}

// 0 at feet, 1 far away — used to flatten / part blades under characters.
fn grass_foot_crush(uv: vec2<f32>) -> f32 {
    let d = min(distance(uv, cam.feet0), distance(uv, cam.feet1));
    // ~12px radius soft bowl; invalid/far feet (0,0) barely affect distant grass.
    return smoothstep(0.55, 0.06, d);
}

// Upright spike stems on the tile (no extra geometry). Height in world UV
// (uv = screen_px / 22). `wind_px` is VS tip lean in screen pixels → world UV.
// Returns coverage, along-blade 0..1, tint.
fn grass_blades(uv: vec2<f32>, density: f32, stem_scale: f32, wind_px: f32) -> vec3<f32> {
    let crush = grass_foot_crush(uv);
    // Mild skew breaks iso-axis banding without creating new stripes.
    let p = mat2x2<f32>(1.0, 0.12, -0.10, 1.0) * uv;
    let cell = floor(p * density);
    var best = 0.0;
    var best_h = 0.0;
    var best_t = 0.0;
    let inv = 1.0 / density;
    // Away from the nearer foot so blades part under the character.
    var away = uv - cam.feet0;
    if distance(uv, cam.feet1) < distance(uv, cam.feet0) {
        away = uv - cam.feet1;
    }
    let away_n = away / max(length(away), 1e-3);
    // Per-blade chaotic sway: phase/freq from blade seed (world cell id), not a global wind.
    // wind_px reserved (VS no longer displaces grass mesh — that cracked shared edges black).
    let gust = wind_px * 0.0;
    for (var j = -1; j <= 1; j++) {
        for (var i = -1; i <= 1; i++) {
            let id = cell + vec2<f32>(f32(i), f32(j));
            let rnd = hash22(id);
            let rnd2 = hash22(id + vec2<f32>(13.7, 31.1));
            let base = (id + vec2<f32>(0.18, 0.20) + rnd * vec2<f32>(0.64, 0.55)) * inv;
            var d = p - base;
            let phase = rnd.x * 6.2832 + rnd2.y * 6.2832;
            // Tip bend in world UV (~5–9 px at tip) + fast micro-vibrate so motion reads.
            let freq = 1.55 + rnd.y * 2.4 + rnd2.x * 0.95;
            let sway = sin(cam.time * freq + phase) * 0.28
                + sin(cam.time * (freq * 1.9) + phase * 2.3) * 0.13
                + sin(cam.time * (freq * 0.52 + 1.2) + rnd2.x * 5.0) * 0.07
                + sin(cam.time * (6.8 + rnd2.y * 4.2) + phase * 3.1) * 0.045
                + gust;
            // Mid height −25%: ~4–7px at stem_scale 1.
            let tall = (0.20 + rnd.y * 0.22) * stem_scale * 0.75 * (1.0 - crush * 0.92);
            let h = -d.y;
            if h <= 0.0 || h > tall {
                continue;
            }
            let along = h / max(tall, 1e-4);
            d.x -= sway * along * along;
            d.x += away_n.x * crush * 0.22 * along;
            d.y += away_n.y * crush * 0.10 * along;
            let width = mix(0.030, 0.008, along * along);
            let ear = smoothstep(0.55, 0.78, along) * (1.0 - smoothstep(0.90, 1.0, along));
            let w = width + ear * 0.012;
            let cov = exp(-abs(d.x) / max(w, 1e-4));
            let opaque = smoothstep(0.15, 0.65, cov) * (1.0 - crush * 0.55);
            if opaque > best {
                best = opaque;
                best_h = along;
                best_t = rnd.x;
            }
        }
    }
    return vec3<f32>(best, best_h, best_t);
}

fn procedural_grass(world_uv: vec2<f32>, geo_n: vec3<f32>, wind_px: f32, zone_edge: f32, atlas_rgb: vec3<f32>) -> vec4<f32> {
    // Skew carpet UVs so floor-cell value noise does not read as axis-aligned squares.
    let carpet_uv = mat2x2<f32>(1.0, 0.18, -0.14, 1.0) * world_uv;
    // Patchy carpet: large blotches + mid clumps + fine grain (less uniform wash).
    let blotch = grass_fbm(carpet_uv * 1.35);
    let clump = grass_fbm(carpet_uv * 3.8 + vec2<f32>(9.1, -3.4));
    let grain = grass_fbm(carpet_uv * 12.0 + vec2<f32>(-2.2, 5.7));
    let carpet = blotch * 0.50 + clump * 0.35 + grain * 0.15;
    let patchiness = smoothstep(0.28, 0.72, blotch * 0.65 + clump * 0.35);
    // Toned greens (pre-texture “good” look) — not neon, not muddy.
    let soil = mix(vec3<f32>(0.14, 0.19, 0.10), vec3<f32>(0.24, 0.36, 0.14), carpet);
    let lush = mix(vec3<f32>(0.16, 0.26, 0.11), vec3<f32>(0.26, 0.40, 0.14), carpet);
    var ground = mix(soil, lush, patchiness);

    let crush = grass_foot_crush(world_uv);
    ground = mix(ground, soil * 0.85, crush * 0.65);

    let short_b = grass_blades(world_uv, 2.8, 1.0, wind_px);
    let tall_b = grass_blades(world_uv + vec2<f32>(1.7, -0.9), 1.7, 1.35, wind_px);

    let short_col = mix(vec3<f32>(0.18, 0.42, 0.12), vec3<f32>(0.28, 0.52, 0.14), short_b.z);
    let tall_stem = mix(vec3<f32>(0.19, 0.44, 0.12), vec3<f32>(0.30, 0.54, 0.14), tall_b.z);
    let tall_ear = mix(vec3<f32>(0.52, 0.56, 0.17), vec3<f32>(0.70, 0.62, 0.20), tall_b.z);
    let tall_col = mix(tall_stem, tall_ear, smoothstep(0.50, 0.88, tall_b.y));

    var rgb = ground;
    let blade_w = 0.55 + patchiness * 0.70;
    let short_a = clamp(short_b.x * 1.20 * blade_w, 0.0, 1.0);
    let tall_a = clamp(tall_b.x * 1.40 * blade_w, 0.0, 1.0);
    rgb = mix(rgb, short_col, short_a);
    rgb = mix(rgb, tall_col, tall_a);
    rgb *= 0.88 + max(short_b.x * short_b.y, tall_b.x * tall_b.y) * 0.38;
    let blade_a = max(short_a, tall_a);

    // Stable ground lighting — avoid near-zero normals at diamond edges (black cracks).
    let n0 = normalize(geo_n + vec3<f32>(0.0, -0.08, 0.45));
    let n_flat = select(n0, vec3<f32>(0.0, 0.0, 1.0), dot(n0, n0) < 1e-4);
    rgb = min(rgb * land_light(n_flat) * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
    // Soft zone nudge only — keep weight low so carpet doesn't reintroduce a square grid.
    let edge_w = voronoi_zone_mix(carpet_uv, zone_edge) * 0.18;
    let seam_col = mix(soil, lush * 0.92, 0.40);
    rgb = mix(rgb, seam_col, edge_w);
    rgb = mix(rgb, atlas_rgb, 0.0);

    // Shared global season tint (`cam.season` → season_deciduous / season_mix) — same as crowns
    // and cliff-lip atlas fades, so meadow↔cliff seams track spring/summer/autumn/winter together.
    rgb = season_deciduous(rgb, cam.season);

    let snow = snow_amt();
    if snow > 0.001 {
        rgb = mix(rgb, ground_snow(rgb), snow * 0.55);
    }
    let rain = rain_amt();
    if rain > 0.001 {
        rgb = mix(rgb, rgb * vec3<f32>(0.70, 0.74, 0.80), rain * 0.40);
    }
    return vec4<f32>(rgb, blade_a);
}

fn snow_cap(rgb: vec3<f32>) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let a = 0.25 + luma * 0.45;
    return mix(rgb, vec3<f32>(0.93, 0.95, 0.98), a);
}

fn ground_snow(rgb: vec3<f32>) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    return mix(rgb, vec3<f32>(0.93, 0.95, 0.98), 0.62 + luma * 0.22);
}

// Rain darkens stone; downpour pushes further toward wet mud without flooding the tile.
fn ground_wet(rgb: vec3<f32>, heavy: f32) -> vec3<f32> {
    let luma = dot(rgb, vec3<f32>(0.30, 0.59, 0.11));
    let wet = rgb * vec3<f32>(0.70, 0.73, 0.80);
    let mud = vec3<f32>(0.26, 0.22, 0.17);
    let slush = mix(wet, mud, mix(0.08, 0.18, heavy));
    let a = mix(0.30, 0.48, heavy);
    return mix(rgb, slush * (0.86 + luma * 0.12), a);
}

fn is_terrain(flags: u32) -> bool {
    let ground = (flags & (FLAG_STRETCHED | FLAG_LAND | FLAG_GROUND)) != 0u;
    let skip = (flags & (FLAG_FOLIAGE | FLAG_RELIEF | FLAG_UI)) != 0u;
    return ground && !skip;
}

// ClassicUO land lighting: half-lambert from the bottom of the screen, normalised so flat ground is unlit.
fn land_light(n: vec3<f32>) -> f32 {
    let base = max(dot(normalize(n), normalize(vec3<f32>(0.0, 1.0, 1.0))), 0.0) * 0.5 + 0.5;
    return min(base / (0.70710677 * 0.5 + 0.5), 1.25);
}

// 6 dawn, 12 noon (classic UO sun), 18 dusk. Night uses a low moon.
fn sun_dir(hour: f32) -> vec3<f32> {
    let h = hour - floor(hour / 24.0) * 24.0;
    if h < 5.5 || h > 18.5 {
        return normalize(vec3<f32>(-0.18, -0.22, 0.55));
    }
    let day = clamp((h - 6.0) / 12.0, 0.0, 1.0);
    let elev = sin(day * 3.14159265);
    // Left bias keeps a side light at noon (≈ relief.rs SUN); overhead sun lit both wall faces alike.
    let x = mix(0.55, -0.75, day) - 0.30;
    let y = mix(-0.28, -0.52, elev);
    let z = mix(0.38, 0.80, elev);
    return normalize(vec3<f32>(x, y, z));
}

fn hour_exposure(hour: f32) -> f32 {
    let h = hour - floor(hour / 24.0) * 24.0;
    if h < 5.5 || h > 18.5 {
        return 0.40;
    }
    let elev = sin(clamp((h - 6.0) / 12.0, 0.0, 1.0) * 3.14159265);
    return mix(0.58, 1.0, elev);
}

fn hour_tint(hour: f32) -> vec3<f32> {
    let h = hour - floor(hour / 24.0) * 24.0;
    if h < 5.5 || h > 18.5 {
        return vec3<f32>(0.52, 0.60, 0.88);
    }
    let elev = sin(clamp((h - 6.0) / 12.0, 0.0, 1.0) * 3.14159265);
    return mix(vec3<f32>(1.15, 0.78, 0.52), vec3<f32>(1.0, 1.0, 1.0), elev);
}

// Static relief: half-lambert sun on the baked normal times baked occlusion, rescaled so the sprite
// keeps its original average brightness, and clamped so no pixel goes darker than 60%.
fn relief_light(uv: vec2<f32>, layer: u32) -> f32 {
    let r = textureSample(relief, atlas_sampler, uv, layer);
    let xy = r.rg * 2.0 - 1.0;
    let n = vec3<f32>(xy, sqrt(max(1.0 - dot(xy, xy), 0.0)));
    let sun = sun_dir(cam.hour);
    let lit = (dot(n, sun) * 0.5 + 0.5) / (sun.z * 0.5 + 0.5);
    let scale = mix(1.0 / MAX_SCALE, MAX_SCALE, r.a);
    return clamp(lit * r.b * scale, 0.55, 1.3);
}

// Detail bump from a height-derived relief map, in the same screen space as land vertex normals.
fn bump_normal(geo: vec3<f32>, uv: vec2<f32>, layer: u32) -> vec3<f32> {
    let r = textureSample(relief, atlas_sampler, uv, layer);
    let xy = r.rg * 2.0 - 1.0;
    return normalize(geo + vec3<f32>(xy * 0.65, 0.0));
}

// Continuous iso UV → [0,1] without a square texmap lattice.
// Domain-warp first, then soft mirror; crease is blurred so tile periods don't read as a grid.
// One world tile (Δuv = 1) = one texmap period. (An older `fract(uv*0.5)` made period 2 → floors 2× large.)
fn land_cont_st(iso_uv: vec2<f32>) -> vec2<f32> {
    let w1 = grass_fbm(iso_uv * 0.90) - 0.5;
    let w2 = grass_fbm(iso_uv * 0.90 + vec2<f32>(5.1, -3.3)) - 0.5;
    let w3 = grass_fbm(iso_uv * 2.6 + vec2<f32>(-2.7, 4.8)) - 0.5;
    let warped = iso_uv + vec2<f32>(w1, w2) * 0.60 + vec2<f32>(w2, -w1) * 0.28 + vec2<f32>(w3, -w3) * 0.14;
    let fx = fract(warped.x);
    let fy = fract(warped.y);
    // Triangle fold + soften near the crease (fx/fy ≈ 0.5) so the period join dissolves.
    var ux = 1.0 - abs(fx * 2.0 - 1.0);
    var uy = 1.0 - abs(fy * 2.0 - 1.0);
    let crease_x = 1.0 - smoothstep(0.42, 0.50, abs(fx - 0.5) * 2.0);
    let crease_y = 1.0 - smoothstep(0.42, 0.50, abs(fy - 0.5) * 2.0);
    ux = mix(ux, 0.5, crease_x * 0.35);
    uy = mix(uy, 0.5, crease_y * 0.35);
    return vec2<f32>(ux, uy);
}

fn land_screen_st(screen_uv: vec2<f32>) -> vec2<f32> {
    return land_cont_st(screen_uv);
}

fn land_sample_atlas(bounds: vec4<f32>, st: vec2<f32>, layer: u32) -> vec3<f32> {
    let half = 0.5 / vec2<f32>(textureDimensions(atlas).xy);
    let lo = min(bounds.xy, bounds.zw) + half;
    let hi = max(bounds.xy, bounds.zw) - half;
    let uv = clamp(mix(bounds.xy, bounds.zw, st), lo, hi);
    return textureSample(atlas, atlas_sampler, uv, layer).rgb;
}

fn land_lit_n(n_in: vec3<f32>) -> vec3<f32> {
    let n = normalize(n_in + vec3<f32>(0.0, -0.08, 0.45));
    return select(n, vec3<f32>(0.0, 0.0, 1.0), dot(n, n) < 1e-4);
}

// Continuous procedural ground (no tile grid) — breaks residual atlas period / diamond reads.
fn procedural_ground_carpet(cont_uv: vec2<f32>, base: vec3<f32>) -> vec3<f32> {
    let skew = mat2x2<f32>(1.0, 0.17, -0.13, 1.0) * cont_uv;
    let a = grass_fbm(skew * 1.15);
    let b = grass_fbm(skew * 3.2 + vec2<f32>(8.0, -3.5));
    let c = grass_fbm(skew * 7.5 + vec2<f32>(-4.0, 6.0));
    let g = a * 0.50 + b * 0.32 + c * 0.18;
    let cool = base * vec3<f32>(0.92, 0.95, 1.02);
    let warm = base * vec3<f32>(1.08, 1.02, 0.94);
    return mix(cool * 0.88, warm * 1.10, g);
}

// Lit land atlas (texmap) — used when procedural grass is skipped on frontal cliffs / for rock.
fn land_atlas_lit(bounds: vec4<f32>, st: vec2<f32>, layer: u32, n: vec3<f32>, flags: u32) -> vec3<f32> {
    var rgb = land_sample_atlas(bounds, st, layer);
    if (flags & FLAG_MASK) != 0u {
        let half = 0.5 / vec2<f32>(textureDimensions(atlas).xy);
        let lo = min(bounds.xy, bounds.zw) + half;
        let hi = max(bounds.xy, bounds.zw) - half;
        let buv = clamp(mix(bounds.xy, bounds.zw, st), lo, hi);
        rgb = min(rgb * land_light(bump_normal(n, buv, layer)), vec3<f32>(1.0));
    } else {
        rgb = min(rgb * land_light(n), vec3<f32>(1.0));
    }
    rgb = min(rgb * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
    // Per-texel: green cliff-lip / mountain fringe → same deciduous as meadow; grey rock → mild
    // season_rock. Do not full-tile deciduous on FLAG_GRASS cliffs (stone in the same texmap
    // would go orange in autumn).
    if is_verdant_land(rgb) {
        rgb = season_deciduous(rgb, cam.season);
    } else {
        rgb = season_rock(rgb, cam.season);
    }
    let snow_f = snow_amt();
    if snow_f > 0.001 {
        rgb = mix(rgb, ground_snow(rgb), snow_f * 0.55);
    }
    return rgb;
}

// Value at local (u, v) of a quad drawn as triangles top-right-left and right-left-bottom.
// q = (top, right, left, bottom). Outside the cell it extends the nearer triangle's plane.
fn quad_tri(q: vec4<f32>, u: f32, v: f32) -> f32 {
    if u + v <= 1.0 {
        return q.x + u * (q.y - q.x) + v * (q.z - q.x);
    }
    return q.w + (1.0 - u) * (q.z - q.w) + (1.0 - v) * (q.y - q.w);
}

// Shoreline: land ends on the 0.35 contour of the Gaussian-smoothed shore field instead of on
// the tile diamonds, which removes the sawtooth along the water. Only the lower boundary: a
// fragment standing above the sea is also tested at the point of the sea plane right behind it
// and survives if that point is ashore, so cliff faces and crests are never cut — the line
// always lies at sea level. The flat sea sheet under coastal land shows where land is dropped.
const SHORE_CUT: f32 = 0.35;

fn shore_cut(in: VsOut, spr: Sprite) -> bool {
    if spr.shore_pack == 0u {
        return false;
    }
    let d = unpack4x8unorm(spr.shore_pack);
    let l = in.world_uv - vec2<f32>(f32(spr.tile_x), f32(spr.tile_y));
    let here = quad_tri(d, l.x, l.y);
    if here > SHORE_CUT {
        return false;
    }
    let above = max(quad_tri(spr.lift, l.x, l.y) - bitcast<f32>(spr.sea_bits), 0.0);
    let s = above / 44.0;
    return quad_tri(d, l.x - s, l.y - s) <= SHORE_CUT;
}

// Single land path: grass + roads (+ rock).
// in.uv = screen/22 (procedural grass, carpet). Texmaps: continuous warped iso from world_uv.
// Seams: kernel fractions of own + up to two foreign zones over the 5×5.
fn land_cover(in: VsOut, spr: Sprite, flags: u32, layer: u32) -> vec4<f32> {
    let bounds = spr.uv;
    let tile = vec2<f32>(f32(spr.tile_x), f32(spr.tile_y));
    // One texmap period per land tile (world_uv spans 1 across a cell).
    let st = land_cont_st(in.world_uv);
    let n = land_lit_n(in.normal);
    var rgb: vec3<f32>;
    let atlas_uv = mix(bounds.xy, bounds.zw, vec2<f32>(0.5));
    let is_rock = (flags & FLAG_ROCK) != 0u;
    let is_water = (flags & (FLAG_WATER | FLAG_WATER_LO)) != 0u;
    if !is_water && shore_cut(in, spr) {
        discard;
    }
    // Hard CPU cliff bit.
    let on_cliff = (flags & FLAG_CLIFF) != 0u;
    let has_a = spr.blend_uv.z > spr.blend_uv.x + 1e-6 && (spr.seam_mask & ZONE_CELLS) != 0u;
    let has_b = spr.blend2_uv.z > spr.blend2_uv.x + 1e-6 && (spr.seam_mask2 & ZONE_CELLS) != 0u;
    let ma0 = select(0u, spr.seam_mask, has_a);
    let mb0 = select(0u, spr.seam_mask2, has_b);
    // Foreign kernel weight — land cells only. Water never reads Voronoi/hsmooth shore:
    // that field is diamond-interpolated and paints liquid into squares.
    let fr0 = select(vec2<f32>(0.0), zone_fractions(in.world_uv, tile, ma0, mb0), has_a || has_b);
    let shore = select(0.0, clamp(fr0.x + fr0.y, 0.0, 1.0), !is_water);
    var water_surf = is_water;
    // Cliff / rock: atlas only, solid over the whole face. The waterline is `shore_cut`.
    if on_cliff || is_rock {
        let face_st = select(land_cont_st(in.world_uv * vec2<f32>(0.50, 0.28)), st, !on_cliff);
        rgb = land_atlas_lit(bounds, face_st, layer, n, flags);
        if on_cliff {
            let carpet = procedural_ground_carpet(in.world_uv * 0.55, rgb);
            rgb = mix(rgb, carpet, 0.14);
            // Narrow grass lip at the plateau join — do not paint down the face.
            let loc = in.world_uv - tile;
            let tip = loc.x + loc.y;
            let snake = (grass_fbm(in.world_uv * 0.55 + vec2<f32>(1.3, -0.4)) - 0.5) * 0.05;
            let cut = 0.18 + snake;
            var g_amt = 1.0 - bezier_ease(smoothstep(cut - 0.10, cut + 0.08, tip));
            if has_a || has_b {
                if (ma0 & ZONE_GRASS) != 0u {
                    g_amt = max(g_amt, bezier_ease(clamp(fr0.x * 1.35, 0.0, 1.0)));
                }
                if (mb0 & ZONE_GRASS) != 0u {
                    g_amt = max(g_amt, bezier_ease(clamp(fr0.y * 1.35, 0.0, 1.0)));
                }
            }
            g_amt = clamp(g_amt, 0.0, 1.0);
            if g_amt > 0.01 {
                let atlas_rgb = textureSample(atlas, atlas_sampler, atlas_uv, layer).rgb;
                let grass_rgb = procedural_grass(in.uv, in.normal, 0.0, 0.0, atlas_rgb).rgb;
                rgb = mix(rgb, grass_rgb, g_amt);
            }
        }
        water_surf = false;
    } else if (flags & FLAG_GRASS) != 0u {
        let atlas_rgb = textureSample(atlas, atlas_sampler, atlas_uv, layer).rgb;
        rgb = procedural_grass(in.uv, in.normal, 0.0, clamp(in.hsmooth, 0.0, 1.0), atlas_rgb).rgb;
    } else if is_water {
        // Screen/22 from welded p — identical on shared edges ⇒ one sheet, no tile split.
        rgb = procedural_water(in.uv, in.normal, clamp(in.hsmooth, 0.0, 1.0));
    } else {
        // Roads / dirt / other — land-cover atlas path.
        // Faerham open water is often nameless texmap-76 land that still hits this branch if the
        // CPU water bit is missing; never run the dirt carpet on deep-blue atlas (brown glitch).
        let sampled = land_sample_atlas(bounds, st, layer);
        // Never promote cliff-adjacent scrap to water — that painted blue sectors onto rock feet.
        let near_fence = clamp(in.hsmooth, 0.0, 1.0) > 0.28;
        let waterish = !near_fence
            && sampled.b > sampled.r + 0.07 && sampled.b > sampled.g * 0.92 && sampled.b > 0.14
            && sampled.r < 0.12;
        if (waterish || is_water) && !near_fence {
            water_surf = true;
            rgb = procedural_water(in.uv, in.normal, 0.0);
        } else {
            rgb = sampled;
            if (flags & FLAG_MASK) != 0u {
                let half = 0.5 / vec2<f32>(textureDimensions(atlas).xy);
                let lo = min(bounds.xy, bounds.zw) + half;
                let hi = max(bounds.xy, bounds.zw) - half;
                let buv = clamp(mix(bounds.xy, bounds.zw, st), lo, hi);
                rgb = min(rgb * land_light(bump_normal(n, buv, layer)), vec3<f32>(1.0));
            } else {
                rgb = min(rgb * land_light(n), vec3<f32>(1.0));
            }
            let carpet = procedural_ground_carpet(in.uv, rgb);
            rgb = mix(rgb, carpet, 0.42);
            rgb = min(rgb * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
            rgb = season_rock(rgb, cam.season);
            let snow_f = snow_amt();
            if snow_f > 0.001 {
                rgb = mix(rgb, ground_snow(rgb), snow_f * 0.55);
            }
        }
    }
    var alpha = 1.0;
    if water_surf {
        // Always opaque — liquid body has no lip mix (that re-squared the sea).
        alpha = 1.0;
    } else if (has_a || has_b) && !on_cliff && !is_rock {
        // Land↔land Voronoi only. Never paint ZONE_WATER onto land diamonds — that re-squared the sea.
        // Cliff lip uses bezier_ease so meadow↔rock crest snakes instead of diamond stairs.
        let ma = ma0 & ~ZONE_WATER;
        let mb = mb0 & ~ZONE_WATER;
        let fr = fr0;
        // Bezier on every land join — power kernels still left diamond sector edges.
        let cliff_a = (ma & ZONE_ATLAS_LIT) != 0u;
        let cliff_b = (mb & ZONE_ATLAS_LIT) != 0u;
        // Meadow never takes cliff foreign — that stamped tan pickets into the grass crest.
        let soft_a = bezier_ease(clamp(fr.x * 1.35, 0.0, 1.0));
        let soft_b = bezier_ease(clamp(fr.y * 1.35, 0.0, 1.0));
        let nwarp = (grass_fbm(in.world_uv * 1.15 + vec2<f32>(2.2, -0.8)) - 0.5) * 0.18;
        var w_a = select(
            0.0,
            clamp(soft_a + nwarp, 0.0, 1.0),
            (ma & ZONE_CELLS) != 0u && (ma & ZONE_GRASS) != 0u && !cliff_a,
        );
        var w_b = select(
            0.0,
            clamp(soft_b - nwarp, 0.0, 1.0),
            (mb & ZONE_CELLS) != 0u && (mb & ZONE_GRASS) != 0u && !cliff_b,
        );
        var w_own = max(1.0 - w_a - w_b, 0.0);
        let w_sum = w_own + w_a + w_b;
        if w_sum > 1e-6 && (w_a + w_b) > 1e-4 * w_sum {
            var acc = rgb * w_own;
            if w_a > 0.0 {
                acc += land_zone_rgb(in, spr.blend_uv, spr.blend_layer, ma, st, n, atlas_uv, layer) * w_a;
            }
            if w_b > 0.0 {
                acc += land_zone_rgb(in, spr.blend2_uv, spr.blend2_layer, mb, st, n, atlas_uv, layer) * w_b;
            }
            rgb = acc / w_sum;
        }
    }
    return vec4<f32>(rgb, alpha);
}

// A foreign zone drawn the way its own cells draw themselves (see `ZONE_*` bits).
fn land_zone_rgb(in: VsOut, uv: vec4<f32>, zl: u32, mask: u32, st: vec2<f32>, n: vec3<f32>, atlas_uv: vec2<f32>, layer: u32) -> vec3<f32> {
    if (mask & ZONE_GRASS) != 0u {
        let atlas_rgb = textureSample(atlas, atlas_sampler, atlas_uv, layer).rgb;
        return procedural_grass(in.uv, in.normal, 0.0, clamp(in.hsmooth, 0.0, 1.0), atlas_rgb).rgb;
    }
    if (mask & ZONE_WATER) != 0u {
        // Should not run — callers strip ZONE_WATER. Keep atlas so a leak stays land, not liquid tiles.
        return land_atlas_lit(uv, st, min(zl, textureNumLayers(atlas) - 1u), n, 0u);
    }
    let bl = min(zl, textureNumLayers(atlas) - 1u);
    if (mask & ZONE_ATLAS_LIT) != 0u {
        // flags=0: verdant cliff-lip texels still take season_deciduous; grey rock → season_rock.
        return land_atlas_lit(uv, st, bl, n, 0u);
    }
    return land_tex_shaded(uv, st, bl, n, in.uv);
}

// Meadow-only (not cliff): used to stencil-mark visible grass before mobiles, and to redraw blades after.
fn is_meadow_grass(flags: u32) -> bool {
    return (flags & FLAG_GRASS) != 0u && (flags & FLAG_CLIFF) == 0u;
}

// Color writes off — stamps stencil=1 where meadow grass won the depth buffer (not water/roads).
@fragment
fn fs_grass_mark(in: VsOut) -> @location(0) vec4<f32> {
    let spr = sprites[u32(in.layer_iid.y + 0.5)];
    if !is_meadow_grass(spr.flags_hue) || shore_cut(in, spr) {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}

// Color writes off — stamps stencil bit 0x10 on visible water so deck/column shadows stay wet.
@fragment
fn fs_water_mark(in: VsOut) -> @location(0) vec4<f32> {
    let spr = sprites[u32(in.layer_iid.y + 0.5)];
    let flags = spr.flags_hue;
    if (flags & (FLAG_WATER | FLAG_WATER_LO)) == 0u {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}

// Stencil-only: keep opaque atlas texels (roof receivers for late projection shadows).
@fragment
fn fs_alpha_mark(in: VsOut) -> @location(0) vec4<f32> {
    let layer = min(u32(in.layer_iid.x + 0.5), textureNumLayers(atlas) - 1u);
    let a = textureSample(atlas, atlas_sampler, in.uv, layer).a;
    if a < 0.5 {
        discard;
    }
    return vec4<f32>(0.0, 0.0, 0.0, 0.0);
}

// Depth off + stencil==meadow: blade alpha over walkers; water/roads stay clear (stencil 0).
@fragment
fn fs_grass_blades(in: VsOut) -> @location(0) vec4<f32> {
    let spr = sprites[u32(in.layer_iid.y + 0.5)];
    let flags = spr.flags_hue;
    if !is_meadow_grass(flags) || shore_cut(in, spr) {
        discard;
    }
    var layer = min(u32(in.layer_iid.x + 0.5), textureNumLayers(atlas) - 1u);
    let atlas_uv = mix(spr.uv.xy, spr.uv.zw, vec2<f32>(0.5));
    let atlas_rgb = textureSample(atlas, atlas_sampler, atlas_uv, layer).rgb;
    let g = procedural_grass(in.uv, in.normal, 0.0, clamp(in.hsmooth, 0.0, 1.0), atlas_rgb);
    // Soften threshold + boost: carpet look is mostly ground color; blades alone were nearly invisible.
    let a = clamp(smoothstep(0.02, 0.22, g.a) * 1.55, 0.0, 0.92);
    if a < 0.04 {
        discard;
    }
    return vec4<f32>(g.rgb, a);
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let spr = sprites[u32(in.layer_iid.y + 0.5)];
    let flags = spr.flags_hue;
    var layer = u32(in.layer_iid.x + 0.5);
    if layer >= textureNumLayers(atlas) {
        layer = spr.layer;
    }
    layer = min(layer, textureNumLayers(atlas) - 1u);
    let bounds = spr.uv;
    if (flags & FLAG_DEBUG) != 0u {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }
    // Grass/water/roads stretched land. Never route house statics here via hue∩low land bits.
    if (flags & FLAG_STRETCHED) != 0u
        || ((flags & FLAG_LAND) != 0u && (flags & (FLAG_GRASS | FLAG_WATER | FLAG_WATER_LO)) != 0u)
    {
        return land_cover(in, spr, flags, layer);
    }
    var uv = in.uv;
    var local = vec2<f32>(0.5);
    // Mobiles/statics/UI: atlas UV interpolated from VS (same sprite as position).
    uv = in.uv;
    local = vec2<f32>(0.5);
    let texel = textureSample(atlas, atlas_sampler, uv, layer);
    // Particles use soft atlas + flags alpha — hard 0.5 discard killed rain streaks.
    if texel.a < 0.5
        && (flags & FLAG_UI) == 0u
        && (flags & (FLAG_PARTICLE | FLAG_PARTICLE_LO)) == 0u
    {
        discard;
    }
    var rgb = texel.rgb;
    // No multi-tap edge blur — atlas sampler is nearest (crisp classic UO pixels).
    let hue = flags & 0xFFFu;
    let gray = texel.r == texel.g && texel.g == texel.b;
    if hue != 0u && (flags & (FLAG_PARTICLE | FLAG_PARTICLE_LO)) == 0u && ((flags & FLAG_PARTIAL_HUE) == 0u || gray) {
        let index = u32(round(texel.r * 31.0));
        rgb = textureLoad(hues, vec2<u32>(index, hue - 1u), 0).rgb;
    }
    if (flags & (FLAG_RELIEF | FLAG_MASK)) != 0u {
        rgb = min(rgb * relief_light(uv, layer), vec3<f32>(1.0));    }
    // Seasonal grade: crowns, houses, rock, and ground (not only grass/trees).
    let house = (flags & (FLAG_HOUSE | FLAG_HOUSE_LO)) != 0u;
    let roof = (flags & (FLAG_ROOF | FLAG_ROOF_LO)) != 0u;
    if (flags & FLAG_FOLIAGE) != 0u {
        rgb = season_deciduous(rgb, cam.season);
    } else if house {
        rgb = season_house(rgb, cam.season);
    } else if (flags & FLAG_ROCK) != 0u {
        rgb = season_rock(rgb, cam.season);
    } else if is_terrain(flags) {
        // Green land → deciduous shift; dirt/road/stone → mild cool rock grade.
        if is_verdant_land(rgb) {
            rgb = season_deciduous(rgb, cam.season);
        } else {
            rgb = season_rock(rgb, cam.season);
        }
    }
    if (flags & (FLAG_UI | FLAG_PARTICLE | FLAG_PARTICLE_LO)) == 0u {
        rgb = min(rgb * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
    }
    let snow = snow_amt();
    if snow > 0.001 {
        if (flags & FLAG_FOLIAGE) != 0u {
            rgb = mix(rgb, snow_cap(rgb), snow);
        } else if house {
            let loc = select(local, local_uv(uv, bounds), (flags & FLAG_STRETCHED) == 0u);
            rgb = roof_snow(rgb, loc, snow, roof);
        } else if is_terrain(flags) {
            rgb = mix(rgb, ground_snow(rgb), snow * 0.55);
        }
    }
    var alpha = 1.0;
    if (flags & (FLAG_PARTICLE | FLAG_PARTICLE_LO)) != 0u {
        alpha = f32(flags & 0xFFu) / 255.0 * max(texel.a, 0.40);
    } else if (flags & FLAG_TRANSLUCENT) != 0u {
        alpha = 0.5;
    }
    return vec4<f32>(rgb, alpha);
}

// --- Mobiles: tiny VsOut so Metal cannot trash atlas UV (coloured-tile flicker on heads). ---
struct MobileOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) local: vec2<f32>,
    @location(1) @interpolate(flat) uv_rect: vec4<f32>,
    @location(2) @interpolate(flat) layer: f32,
    @location(3) @interpolate(flat) flags_bits: f32,
};

@vertex
fn vs_mobile(@builtin(vertex_index) vid: u32, @builtin(instance_index) iid: u32) -> MobileOut {
    let s = sprites[iid];
    let c = vec2<f32>(f32(vid & 1u), f32(vid >> 1u));
    let p = s.rect.xy + c * s.rect.zw;
    let ndc = (p - cam.origin) / cam.viewport * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0);
    // Same depth scale as world statics — do not bias farther (that + a wall redraw hid all life).
    let depth = f32(s.diag - cam.diag) + s.sub;
    var out: MobileOut;
    out.pos = vec4<f32>(ndc, clamp(0.5 - depth * cam.depth_scale, 0.0, 1.0), 1.0);
    out.local = c;
    out.uv_rect = s.uv;
    out.layer = f32(s.layer);
    out.flags_bits = bitcast<f32>(s.flags_hue);
    return out;
}

@fragment
fn fs_mobile(in: MobileOut) -> @location(0) vec4<f32> {
    let flags = bitcast<u32>(in.flags_bits);
    let layer = min(u32(in.layer + 0.5), textureNumLayers(atlas) - 1u);
    // No half-texel inset: inset + nearest was pulling empty atlas pad (black opaque feet).
    let uv = mix(in.uv_rect.xy, in.uv_rect.zw, in.local);
    let texel = textureSample(atlas, atlas_sampler, uv, layer);
    if texel.a < 0.5 {
        discard;
    }
    var rgb = texel.rgb;
    let hue = flags & 0xFFFu;
    let gray = texel.r == texel.g && texel.g == texel.b;
    if hue != 0u && ((flags & FLAG_PARTIAL_HUE) == 0u || gray) {
        let index = u32(round(texel.r * 31.0));
        rgb = textureLoad(hues, vec2<u32>(index, hue - 1u), 0).rgb;
    }
    rgb = min(rgb * hour_exposure(cam.hour) * hour_tint(cam.hour), vec3<f32>(1.0));
    return vec4<f32>(rgb, 1.0);
}
