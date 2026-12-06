use herald_engine::sprites::{is_water_land, is_water_name};
use uo_assets::Install;
fn main() {
    let install = Install::open_default().unwrap();
    let facet = install.facet(0, false).unwrap();
    let mut static_water = 0u32;
    let mut samples = vec![];
    for y in 1710..1740 {
        for x in 1630..1680 {
            let Some(c) = facet.cell(x, y) else { continue };
            let land_water = install.tiledata.land.get(c.graphic as usize).is_some_and(is_water_land);
            for s in facet.statics_on(x, y) {
                let Some(st) = install.tiledata.statics.get(s.graphic as usize) else { continue };
                let n = st.name.to_ascii_lowercase();
                let wet = st.is(uo_assets::tiledata::flags::WET) || is_water_name(&st.name)
                    || n.contains("water") || n.contains("wave");
                if wet || land_water {
                    static_water += 1;
                    if samples.len() < 20 {
                        samples.push((x, y, c.z, s.graphic, s.z, st.name.clone(), st.flags, land_water));
                    }
                }
            }
        }
    }
    println!("static water-ish count={static_water}");
    for s in samples {
        println!("{:?}", s);
    }
}
