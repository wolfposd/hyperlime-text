//! Run with `cargo test -p hl-search --release --test bench -- --ignored --nocapture`.
use hl_buffer::Buffer;
use hl_search::FindOptions;
use hl_search::files::{FilesRequest, search_files_collect};
use hl_search::find::{find_all, find_next};
use std::time::Instant;

#[test]
#[ignore]
fn bench_million_lines() {
    let mut s = String::with_capacity(60_000_000);
    for i in 0..1_000_000 {
        s.push_str(&format!(
            "fn function_{i}(arg: u32) -> u32 {{ arg + {i} }} // héllo\n"
        ));
    }
    let buf = Buffer::from_str(&s);
    let lit = FindOptions {
        case_sensitive: true,
        ..Default::default()
    };
    let rx = FindOptions {
        regex: true,
        case_sensitive: true,
        ..Default::default()
    };
    let t = Instant::now();
    let n = find_all(&buf, "function_99999 ", &lit, None).len();
    println!("literal find_all (rare): {n} matches in {:?}", t.elapsed());
    let t = Instant::now();
    let n = find_all(&buf, "arg", &lit, None).len();
    println!(
        "literal find_all (2M hits): {n} matches in {:?}",
        t.elapsed()
    );
    let t = Instant::now();
    let n = find_all(&buf, r"function_\d+7\(", &rx, None).len();
    println!("regex find_all: {n} matches in {:?}", t.elapsed());
    let t = Instant::now();
    let n = find_all(&buf, r"(?<=fn )function_(\d)\d*\(", &rx, None).len();
    println!(
        "fancy regex (lookbehind) find_all: {n} matches in {:?}",
        t.elapsed()
    );
    let t = Instant::now();
    let m = find_next(&buf, "function_999999(", 0, &lit, false);
    println!("find_next near end: {m:?} in {:?}", t.elapsed());
}

#[test]
#[ignore]
fn bench_file_tree() {
    let d = tempfile::tempdir().unwrap();
    for i in 0..5000 {
        let dir = d.path().join(format!("d{}/e{}", i % 50, i % 7));
        std::fs::create_dir_all(&dir).unwrap();
        let mut body = String::new();
        for l in 0..200 {
            body.push_str(&format!(
                "let value_{l} = compute({i}, {l}); // needle_{}\n",
                l % 97
            ));
        }
        std::fs::write(dir.join(format!("f{i}.rs")), body).unwrap();
    }
    let r = FilesRequest::new(
        "needle_42",
        FindOptions::default(),
        vec![d.path().to_path_buf()],
    );
    let t = Instant::now();
    let (res, sum) = search_files_collect(&r).unwrap();
    println!(
        "find in files: {} files, {} matches in {:?}",
        sum.files_searched,
        res.iter().map(|r| r.matches.len()).sum::<usize>(),
        t.elapsed()
    );
}
