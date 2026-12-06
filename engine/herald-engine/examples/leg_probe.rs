use std::fs::File; use std::io::BufWriter;
use uo_assets::Install;
use herald_engine::sprites::{Key, MobileStackKey, SpriteCache};
fn main() {
    let install = Install::open_default().unwrap();
    let walk = install.anims.walk_group(400);
    let parts = [(400u16, 0u16), (431, 0x21), (480, 0x2c), (434, 0x21), (701, 0x44e)];
    let mut bodies=[0u16;5]; let mut hues=[0u16;5];
    for (i,&(b,h)) in parts.iter().enumerate() { bodies[i]=b; hues[i]=h; }
    let key = MobileStackKey { bodies, hues, n: 5, group: walk, dir: 4, frame: 0 };
    // Use Key::load via compose path
    let art = Key::MobileStack(key).load(&install).expect("stack");
    let img = art.image;
    let w=img.width as usize; let h=img.height as usize;
    let y0=h*2/3; let mut opaque=0u32; let mut black=0u32; let mut bright=0u32;
    for y in y0..h { for x in 0..w {
        let i=(y*w+x)*4; if img.pixels[i+3]<128 {continue}
        opaque+=1;
        if img.pixels[i]<16 && img.pixels[i+1]<16 && img.pixels[i+2]<16 { black+=1; }
        if img.pixels[i].max(img.pixels[i+1]).max(img.pixels[i+2]) > 80 { bright+=1; }
    }}
    println!("composed {}x{} bottom opaque={opaque} black={black} bright={bright}", w, h);
    let f=File::create("/tmp/leg_stack_after.png").unwrap();
    let mut enc=png::Encoder::new(BufWriter::new(f), img.width, img.height);
    enc.set_color(png::ColorType::Rgba); enc.set_depth(png::BitDepth::Eight);
    enc.write_header().unwrap().write_image_data(&img.pixels).unwrap();
}
