//! Client-only ambient creatures and townsfolk from anim.mul (walk cycles).

use uo_assets::Install;

use crate::world::{visible_world, View};

const WALK_ANIMAL: u8 = 0;
/// `PeopleAnimationGroup::Stand`
const STAND_HUMAN: u8 = 4;
/// World-distance per walk frame (~one tile / ~12 frames at typical gait).
const WALK_FRAME_DIST: f32 = 0.08;
const FAUNA: &[u16] = &[];
const PEOPLE: &[u16] = &[0x0190, 0x0191];
/// Body, long pants / skirt, shoes, shirt, hair. Grey equip art is hued.
/// Shoes (480) — boots (477) are near-black even before hue; 0x0901 made them solid black.
const MALE: &[(u16, u8)] = &[(400, 0), (431, 1), (480, 3), (434, 1), (701, 2)];
const FEMALE: &[(u16, u8)] = &[(401, 0), (449, 1), (480, 3), (434, 1), (701, 2)];
const CLOTH: &[u16] = &[0x0021, 0x0026, 0x0035, 0x0058, 0x0084, 0x0142, 0x0481, 0x002c];
const HAIR: &[u16] = &[0x044e, 0x0455, 0x045f, 0x0481, 0x0901];
/// Brown shoe dye (not 0x0901 — that ramp is charcoal/black).
const SHOE_HUE: u16 = 0x02c;

/// ClassicUO `Direction`: N, NE, E, SE, S, SW, W, NW — unit steps in world XY.
const DIR_STEP: [(f32, f32); 8] = [
    (0.0, -1.0),
    (0.70710677, -0.70710677),
    (1.0, 0.0),
    (0.70710677, 0.70710677),
    (0.0, 1.0),
    (-0.70710677, 0.70710677),
    (-1.0, 0.0),
    (-0.70710677, -0.70710677),
];

#[derive(Clone, Copy)]
struct Entity {
    wx: f32,
    wy: f32,
    body: u16,
    hue: u16,
    vwx: f32,
    vwy: f32,
    dir: u8,
    timer: f32,
    gait: f32,
    frame: u8,
    frames: u8,
    moving: bool,
    person: bool,
    cloth: u16,
    hair: u16,
}

pub struct Life {
    ents: Vec<Entity>,
    rng: u32,
    acc: f32,
    walk_human: u8,
    walk_frames: u8,
}

impl Life {
    pub fn new(install: &Install) -> Self {
        let walk_human = install.anims.walk_group(400);
        let n = install.anims.frame_count(400, walk_human, 3);
        Self {
            ents: Vec::new(),
            rng: 7,
            acc: 0.0,
            walk_human,
            walk_frames: n.max(1).min(16) as u8,
        }
    }

    pub fn preload(&self, install: &Install, world: &mut crate::world::World) {
        for &body in FAUNA {
            for dir in 0..8u8 {
                world.preload_mobile(body, WALK_ANIMAL, dir, 0);
            }
        }
        // Bake a few representative stacks (body+clothes+hair) so heads are in the atlas early.
        let walk = install.anims.walk_group(400);
        let cloth = CLOTH[0];
        let hair = HAIR[0];
        for layers in [MALE, FEMALE] {
            let parts: Vec<(u16, u16)> = layers
                .iter()
                .map(|&(body, kind)| {
                    let hue = match kind {
                        1 => cloth,
                        2 => hair,
                        3 => SHOE_HUE,
                        _ => 0,
                    };
                    (body, hue)
                })
                .collect();
            for dir in 0..8u8 {
                let n = install.anims.frame_count(parts[0].0, walk, dir).clamp(1, 16);
                for fi in 0..n as u8 {
                    world.preload_mobile_stack(&parts, walk, dir, fi);
                }
                world.preload_mobile_stack(&parts, STAND_HUMAN, dir, 0);
            }
        }
    }

    pub fn tick(&mut self, dt: f32, view: View, blocked: impl Fn(i32, i32) -> bool) {
        // First frame: drop a few townsfolk on-screen immediately for Britain testing.
        if self.ents.is_empty() {
            for _ in 0..4 {
                self.seed_one(view, &blocked);
            }
        }
        self.acc += dt;
        while self.ents.len() < 16 && self.acc >= 0.25 {
            self.acc -= 0.25;
            self.seed_one(view, &blocked);
        }
        let n = self.ents.len();
        for i in 0..n {
            self.ents[i].timer -= dt;
            if self.ents[i].timer <= 0.0 {
                let person = self.ents[i].person;
                self.ents[i].timer = 1.5 + self.unit() * 4.0;
                // Idle pauses so Stand (group 4) is actually visible.
                if person && self.unit() < 0.4 {
                    self.ents[i].vwx = 0.0;
                    self.ents[i].vwy = 0.0;
                } else {
                    let speed = if person { 0.55 + self.unit() * 0.35 } else { 0.7 + self.unit() * 0.5 };
                    let facing = (self.unit() * 8.0) as u8 & 7;
                    let (vwx, vwy) = DIR_STEP[facing as usize];
                    self.ents[i].vwx = vwx * speed;
                    self.ents[i].vwy = vwy * speed;
                    self.ents[i].dir = facing;
                }
            }

            let speed = (self.ents[i].vwx * self.ents[i].vwx + self.ents[i].vwy * self.ents[i].vwy).sqrt();
            if speed > 0.05 {
                self.ents[i].dir = dir_from_vel(self.ents[i].vwx, self.ents[i].vwy);
            }

            let nx = self.ents[i].wx + self.ents[i].vwx * dt;
            let ny = self.ents[i].wy + self.ents[i].vwy * dt;
            let (tx, ty) = (nx.floor() as i32, ny.floor() as i32);
            let mut stepped = 0.0f32;
            if speed <= 0.05 {
                // Standing still — hold position.
            } else if !blocked(tx, ty) {
                stepped = ((nx - self.ents[i].wx).hypot(ny - self.ents[i].wy)).max(0.0);
                self.ents[i].wx = nx;
                self.ents[i].wy = ny;
            } else {
                // Bounce into a new facing instead of crawling backwards.
                let person = self.ents[i].person;
                let speed = if person { 0.55 + self.unit() * 0.35 } else { 0.7 + self.unit() * 0.5 };
                let facing = (self.ents[i].dir.wrapping_add(3 + ((self.unit() * 3.0) as u8))) & 7;
                let (vwx, vwy) = DIR_STEP[facing as usize];
                self.ents[i].vwx = vwx * speed;
                self.ents[i].vwy = vwy * speed;
                self.ents[i].dir = facing;
                self.ents[i].timer = 0.6 + self.unit();
            }

            // Walk frames advance from distance traveled; idle uses Stand frame 0.
            let n = self.ents[i].frames.max(1);
            if stepped > 1e-5 {
                self.ents[i].moving = true;
                self.ents[i].gait += stepped;
                while self.ents[i].gait >= WALK_FRAME_DIST {
                    self.ents[i].gait -= WALK_FRAME_DIST;
                    self.ents[i].frame = (self.ents[i].frame + 1) % n;
                }
            } else {
                self.ents[i].moving = false;
                self.ents[i].frame = 0;
                self.ents[i].gait = 0.0;
            }
        }
        self.ents.retain(|e| in_view(e.wx, e.wy, view, 10.0));
    }

    /// World-tile foot positions of active mobiles (for grass crush, etc.).
    pub fn feet(&self) -> impl Iterator<Item = (f32, f32)> + '_ {
        self.ents.iter().map(|e| (e.wx, e.wy))
    }

    /// One baked stack per entity: `Vec<(body, hue)>` + anim + foot.
    pub fn stacks(&self) -> impl Iterator<Item = (Vec<(u16, u16)>, u8, u8, u8, f32, f32)> + '_ {
        self.ents.iter().map(|e| {
            let group = if e.person {
                if e.moving { self.walk_human } else { STAND_HUMAN }
            } else {
                WALK_ANIMAL
            };
            let frame = if e.moving { e.frame } else { 0 };
            let layers: &[(u16, u8)] = if e.body == 0x0191 { FEMALE } else { MALE };
            let parts: Vec<(u16, u16)> = layers
                .iter()
                .map(|&(body, kind)| {
                    let hue = match kind {
                        1 => e.cloth,
                        2 => e.hair,
                        3 => SHOE_HUE,
                        _ => 0,
                    };
                    (body, hue)
                })
                .collect();
            (parts, group, e.dir, frame, e.wx, e.wy)
        })
    }

    pub fn draws(&self) -> impl Iterator<Item = (u16, u16, u8, u8, u8, f32, f32, u8)> + '_ {
        self.stacks().flat_map(|(parts, group, dir, frame, wx, wy)| {
            parts.into_iter().enumerate().map(move |(i, (body, hue))| {
                (body, hue, group, dir, frame, wx, wy, i as u8)
            })
        })
    }

    fn seed_one(&mut self, view: View, blocked: &impl Fn(i32, i32) -> bool) {
        let (x0, x1, y0, y1) = visible_world(view);
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        for attempt in 0..12 {
            // Bias first attempts near view center so an NPC is obviously on-screen.
            let (wx, wy) = if attempt < 4 {
                let r = 2.0 + self.unit() * 4.0;
                let a = self.unit() * std::f32::consts::TAU;
                (cx + a.cos() * r, cy + a.sin() * r)
            } else {
                (x0 + self.unit() * (x1 - x0), y0 + self.unit() * (y1 - y0))
            };
            let (tx, ty) = (wx.floor() as i32, wy.floor() as i32);
            if blocked(tx, ty) {
                continue;
            }
            let person = FAUNA.is_empty() || self.unit() < 0.78;
            let body = if person {
                PEOPLE[(self.unit() * PEOPLE.len() as f32) as usize % PEOPLE.len()]
            } else {
                FAUNA[(self.unit() * FAUNA.len() as f32) as usize % FAUNA.len()]
            };
            let facing = (self.unit() * 8.0) as u8 & 7;
            let (vwx, vwy) = DIR_STEP[facing as usize];
            let speed = if person { 0.55 + self.unit() * 0.35 } else { 0.7 + self.unit() * 0.5 };
            let timer = 1.5 + self.unit() * 3.0;
            let cloth = CLOTH[(self.unit() * CLOTH.len() as f32) as usize % CLOTH.len()];
            let hair = HAIR[(self.unit() * HAIR.len() as f32) as usize % HAIR.len()];
            self.ents.push(Entity {
                wx,
                wy,
                body,
                hue: 0,
                vwx: vwx * speed,
                vwy: vwy * speed,
                dir: facing,
                timer,
                gait: 0.0,
                frame: 0,
                frames: self.walk_frames,
                moving: true,
                person,
                cloth,
                hair,
            });
            return;
        }
    }

    fn unit(&mut self) -> f32 {
        self.rng = self.rng.wrapping_add(0x9E3779B9);
        let mut z = self.rng;
        z = (z ^ (z >> 16)).wrapping_mul(0x85EBCA6B);
        z ^= z >> 16;
        z as f32 / 4294967296.0
    }
}

/// ClassicUO `DirectionHelper.CalculateDirection` for a velocity in world XY.
fn dir_from_vel(vwx: f32, vwy: f32) -> u8 {
    let eps = 1e-4;
    if vwx.abs() + vwy.abs() < eps {
        return 0;
    }
    if vwx > eps {
        if vwy > eps {
            3 // Down / SE
        } else if vwy < -eps {
            1 // Right / NE
        } else {
            2 // East
        }
    } else if vwx < -eps {
        if vwy > eps {
            5 // Left / SW
        } else if vwy < -eps {
            7 // Up / NW
        } else {
            6 // West
        }
    } else if vwy > eps {
        4 // South
    } else {
        0 // North
    }
}

fn in_view(wx: f32, wy: f32, view: View, margin: f32) -> bool {
    let (x0, x1, y0, y1) = visible_world(view);
    wx >= x0 - margin && wx <= x1 + margin && wy >= y0 - margin && wy <= y1 + margin
}
