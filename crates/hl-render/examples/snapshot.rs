//! Render a sample frame offscreen and save it as a PNG:
//! `cargo run -p hl-render --example snapshot -- out.png`

mod common;

fn main() {
    let path = std::env::args().nth(1).unwrap_or("snapshot.png".into());
    let scale = 2.0;
    let frame = common::sample_frame((1100, 470), scale, 0.0);
    let Some(img) = hl_render::headless::render_to_rgba(&frame) else {
        eprintln!("no GPU adapter available");
        std::process::exit(1);
    };
    let file = std::io::BufWriter::new(std::fs::File::create(&path).expect("create output"));
    let mut enc = png::Encoder::new(file, img.width, img.height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header()
        .and_then(|mut w| w.write_image_data(&img.data))
        .expect("write png");
    println!("wrote {path}");
}
