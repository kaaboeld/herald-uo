use uo_assets::Install;
fn main() {
    let install = Install::open_default().unwrap();
    let facet = install.facet(0, true).unwrap();
    println!("x,y graphic tex_id has name");
    for y in 1558..=1572 {
        for x in 1438..=1452 {
            let Some(c) = facet.cell(x, y) else { continue };
            let land = &install.tiledata.land[c.graphic as usize];
            let has = !(land.tex_id == 0 && land.is(uo_assets::tiledata::flags::WET)) && install.texmaps.has(land.tex_id);
            println!("{x},{y} g={} tex={} has={has} z={} name={:?}", c.graphic, land.tex_id, c.z, land.name);
        }
    }
}
