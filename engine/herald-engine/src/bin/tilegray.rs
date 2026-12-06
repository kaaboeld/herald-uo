//! Decode every land, static, and texmap tile to grayscale + a height mask for normal-map input.
//! Writes copies under derived/tiles/; never touches the client install.

use std::fs;
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use uo_assets::{Image, Install};

fn main() -> Result<()> {
    let out = PathBuf::from(std::env::var("TILE_OUT").unwrap_or_else(|_| "derived/tiles".into()));
    let install = Install::open_default()?;
    for sub in ["gray/land", "gray/static", "gray/tex", "mask/land", "mask/static", "mask/tex"] {
        fs::create_dir_all(out.join(sub))?;
    }

    let workers = thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 8);
    let (tx, rx) = mpsc::sync_channel::<Job>(workers * 4);
    let rx = Arc::new(Mutex::new(rx));
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let rx = rx.clone();
            thread::spawn(move || {
                loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok(job) = job else { break };
                    let _ = write_png(&job.path, job.w, job.h, &job.px);
                }
            })
        })
        .collect();

    let t = Instant::now();
    let mut land = 0u32;
    let mut stat = 0u32;
    let mut tex = 0u32;

    for id in 0u16..0x4000 {
        if let Some(img) = install.art.land(id) {
            enqueue(&tx, &out, "land", id, &img)?;
            land += 1;
        }
    }
    let n_static = install.tiledata.statics.len().min(u16::MAX as usize) as u16;
    for id in 0..n_static {
        if let Some(img) = install.art.statik(id) {
            enqueue(&tx, &out, "static", id, &img)?;
            stat += 1;
        }
    }
    let n_tex = install.texmaps.len().min(u16::MAX as usize) as u16;
    for id in 0..n_tex {
        if let Some(img) = install.texmaps.get(id) {
            enqueue(&tx, &out, "tex", id, &img)?;
            tex += 1;
        }
    }

    drop(tx);
    for h in handles {
        let _ = h.join();
    }

    println!(
        "tiles: {land} land, {stat} static, {tex} tex ({} total) → {} in {:?}",
        land + stat + tex,
        out.display(),
        t.elapsed()
    );
    println!("gray:  {{land,static,tex}}/XXXX.png");
    println!("mask:  {{land,static,tex}}/XXXX.png  (BT.601 luma height, a<128 → 0)");
    Ok(())
}

struct Job {
    path: PathBuf,
    w: u32,
    h: u32,
    px: Vec<u8>,
}

fn enqueue(tx: &mpsc::SyncSender<Job>, out: &Path, kind: &str, id: u16, img: &Image) -> Result<()> {
    let (gray, mask) = gray_and_mask(img);
    let name = format!("{id:04x}.png");
    tx.send(Job { path: out.join("gray").join(kind).join(&name), w: img.width, h: img.height, px: gray })?;
    tx.send(Job { path: out.join("mask").join(kind).join(&name), w: img.width, h: img.height, px: mask })?;
    Ok(())
}

/// Rec.601 luma. Gray keeps original alpha. Mask is height (luma) with transparent pixels zeroed.
fn gray_and_mask(img: &Image) -> (Vec<u8>, Vec<u8>) {
    let n = img.pixels.len() / 4;
    let mut gray = vec![0u8; img.pixels.len()];
    let mut mask = vec![0u8; img.pixels.len()];
    for i in 0..n {
        let p = i * 4;
        let (r, g, b, a) = (img.pixels[p], img.pixels[p + 1], img.pixels[p + 2], img.pixels[p + 3]);
        let y = (0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32).round() as u8;
        gray[p] = y;
        gray[p + 1] = y;
        gray[p + 2] = y;
        gray[p + 3] = a;
        let h = if a < 128 { 0 } else { y };
        mask[p] = h;
        mask[p + 1] = h;
        mask[p + 2] = h;
        mask[p + 3] = a;
    }
    (gray, mask)
}

fn write_png(path: &Path, w: u32, h: u32, px: &[u8]) -> Result<()> {
    let file = BufWriter::new(fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.set_compression(png::Compression::Fast);
    enc.write_header()?.write_image_data(px)?;
    Ok(())
}
