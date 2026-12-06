
fn main() {
  let dir = &uo_assets::default_install_dir();
  let a = uo_assets::Anims::open(dir).unwrap();
  for &(body, name) in &[(400u16,"body"),(401,"bodyf"),(701,"hair"),(431,"pants"),(434,"shirt"),(477,"boots")] {
    for &frame in &[0usize, 4, 8] {
      match a.frame(body, 0, 3, frame) {
        None => println!("{name} {body} f{frame}: NONE"),
        Some(f) => {
          let (w,h)=(f.image.width as usize, f.image.height as usize);
          let mut top=0usize; let mut mid=0; let mut bot=0;
          for y in 0..h.min(12) { for x in 0..w { if f.image.pixels[(y*w+x)*4+3]>0 { top+=1; } } }
          for y in (h/3)..(h/3+12).min(h) { for x in 0..w { if f.image.pixels[(y*w+x)*4+3]>0 { mid+=1; } } }
          for y in h.saturating_sub(12)..h { for x in 0..w { if f.image.pixels[(y*w+x)*4+3]>0 { bot+=1; } } }
          println!("{name} {body} f{frame} {w}x{h} cx={} cy={} top12={top} mid12={mid} bot12={bot} opq={}",
            f.center_x, f.center_y, f.opaque_pixels());
          // write png-ish ppm
          let path = format!("/tmp/{name}_{body}_f{frame}.ppm");
          let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
          for i in 0..w*h {
            let o=i*4; let a=f.image.pixels[o+3];
            if a>0 { out.extend_from_slice(&f.image.pixels[o..o+3]); }
            else { out.extend_from_slice(&[30,30,40]); }
          }
          std::fs::write(path, out).ok();
        }
      }
    }
    println!("stand {body}: count={}", a.frame_count(body, 4, 3));
  }
}
