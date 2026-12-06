//! mapdump [x y radius map out.png]: software-render a square of the world around (x, y).

use std::time::Instant;

use anyhow::Result;
use herald_engine::{cpu, scene};
use uo_assets::Install;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let arg = |i: usize, d: i32| args.get(i).and_then(|s| s.parse().ok()).unwrap_or(d);
    let (cx, cy, r, map) = (arg(0, 5213), arg(1, 410), arg(2, 24), arg(3, 0));
    let out = args.get(4).cloned().unwrap_or_else(|| "mapdump.png".into());
    let unlocked = std::env::var("UO_MAP_X").is_ok_and(|v| v == "1");

    let t = Instant::now();
    let install = Install::open_default()?;
    let facet = install.facet(map as u32, unlocked)?;
    println!(
        "opened in {:?}: {} land, {} static tiles, {} hues",
        t.elapsed(),
        install.tiledata.land.len(),
        install.tiledata.statics.len(),
        install.hues.ramps.len()
    );

    let t = Instant::now();
    let draws = scene::build(&install, &facet, cx - r, cy - r, cx + r, cy + r);
    let stretched = draws.iter().filter(|d| matches!(d.kind, scene::DrawKind::Stretched { .. })).count();
    let statics = draws.iter().filter(|d| matches!(d.kind, scene::DrawKind::Static { .. })).count();
    println!("{} draws ({stretched} stretched land, {statics} statics) in {:?}", draws.len(), t.elapsed());

    let (ox, oy) = scene::screen_pos(cx, cy, 0);
    let (w, h) = (1600u32, 1000u32);
    let mut canvas = cpu::Canvas::new(w, h, (ox - w as i32 / 2, oy - h as i32 / 2));
    let t = Instant::now();
    cpu::render(&install, &draws, &mut canvas);
    canvas.save_png(out.as_ref())?;
    println!("rendered {out} in {:?}", t.elapsed());
    Ok(())
}
