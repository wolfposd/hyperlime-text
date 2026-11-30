//! Large-buffer timing. Run with `cargo test -p hl-buffer --release -- --ignored --nocapture`.

use std::time::Instant;

use hl_buffer::{Buffer, io};

fn big_ascii() -> String {
    let line = "The quick brown fox jumps over the lazy dog 0123456789 abcdef\n";
    line.repeat(100 * 1024 * 1024 / line.len())
}

#[test]
#[ignore]
fn build_100mb() {
    let s = big_ascii();
    let t = Instant::now();
    let b = Buffer::from_str(&s);
    let el = t.elapsed();
    println!(
        "Buffer::from_str({} MB ASCII): {el:?}",
        s.len() / (1024 * 1024)
    );
    assert_eq!(b.len(), s.len());

    let t = Instant::now();
    let (b2, _) = io::load_bytes(s.as_bytes(), io::default_fallback());
    println!("io::load_bytes (validate+detect+build): {:?}", t.elapsed());
    assert_eq!(b2.len(), s.len());

    let crlf = s.replace('\n', "\r\n");
    let t = Instant::now();
    let (b3, _) = io::load_bytes(crlf.as_bytes(), io::default_fallback());
    println!("io::load_bytes CRLF (normalise): {:?}", t.elapsed());
    assert_eq!(b3.len(), s.len());
}
