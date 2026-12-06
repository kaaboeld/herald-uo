use herald_engine::tile_blend::{Neighbors, Sector};
use uo_assets::Install;
fn main() {
    let install = Install::open_default().unwrap();
    let facet = install.facet(0, true).unwrap();
    let mut n = 0;
    for y in 1540..1560 {
        for x in 1420..1440 {
            let Some(cell) = facet.cell(x, y) else { continue };
            let Some(land) = install.tiledata.land.get(cell.graphic as usize) else { continue };
            if land.name.to_ascii_lowercase() != "dirt" { continue; }
            let Some(nb) = Neighbors::lookup(&install, &facet, x, y) else { continue };
            let f = nb.preferred_foreign();
            if f.is_some_and(|c| c.sector == Sector::Grass) {
                n += 1;
                if n <= 5 {
                    println!("dirt ({x},{y}) → grass foreign mask={:#011b}", nb.foreign_mask());
                }
            }
        }
    }
    println!("dirt→grass preferred count={n}");
}
