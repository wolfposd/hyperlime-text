//! Runs Sublime Text syntax test files against Hyperlime's syntax engine.
//!
//! ```sh
//! cargo run -p hl-syntax --release --example syntax_tests -- PACKAGES_DIR [FILTER] [-v] [--min-pass=N]
//! ```
//!
//! Loads every `.sublime-syntax` under `PACKAGES_DIR` (as
//! `Packages/<relative path>`), runs every `syntax_test_*` file whose path
//! contains `FILTER`, and prints one line per file plus a summary. `-v`
//! prints the failing assertions (the first 20 per file). With
//! `--min-pass=N` the exit status is 1 when fewer than N files pass or a
//! syntax fails to load.

use std::path::{Path, PathBuf};
use std::time::Instant;

use hl_syntax::Syntaxes;
use hl_syntax::syntax_test::run;

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != ".git") {
                walk(&p, out);
            }
        } else {
            out.push(p);
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let verbose = args.iter().any(|a| a == "-v");
    let min_pass: Option<usize> = args
        .iter()
        .find_map(|a| a.strip_prefix("--min-pass="))
        .and_then(|n| n.parse().ok());
    let pos: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let Some(root) = pos.first() else {
        eprintln!("usage: syntax_tests PACKAGES_DIR [FILTER] [-v] [--min-pass=N]");
        std::process::exit(2);
    };
    let filter = pos.get(1).map(|s| s.as_str()).unwrap_or("");
    let root = Path::new(root.as_str());
    let mut files = Vec::new();
    walk(root, &mut files);

    let rel = |p: &Path| {
        let r = p.strip_prefix(root).unwrap_or(p);
        let parts: Vec<_> = r.iter().map(|c| c.to_string_lossy()).collect();
        format!("Packages/{}", parts.join("/"))
    };

    let t0 = Instant::now();
    let items: Vec<(String, String)> = files
        .iter()
        .filter(|p| p.extension().is_some_and(|e| e == "sublime-syntax"))
        .filter_map(|p| Some((std::fs::read_to_string(p).ok()?, rel(p))))
        .collect();
    let mut syntaxes = Syntaxes::empty();
    let errors = syntaxes.add_sublime_syntaxes(&items);
    println!(
        "loaded {} of {} syntaxes in {:.2?}",
        items.len() - errors.len(),
        items.len(),
        t0.elapsed()
    );
    for (hint, e) in &errors {
        println!("  load error: {hint}: {e}");
    }

    let (mut files_ok, mut files_run, mut cols_ok, mut cols) = (0, 0, 0usize, 0usize);
    let t1 = Instant::now();
    for p in &files {
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if !name.starts_with("syntax_test_") || !rel(p).contains(filter) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(p) else {
            continue;
        };
        files_run += 1;
        match run(&syntaxes, &text) {
            Ok(o) => {
                let failed = o.failures.len();
                cols += o.checked;
                cols_ok += o.checked - failed.min(o.checked);
                if failed == 0 {
                    files_ok += 1;
                    println!("PASS {}", rel(p));
                } else {
                    println!("FAIL {} ({failed} of {} columns)", rel(p), o.checked);
                    if verbose {
                        for f in o.failures.iter().take(20) {
                            println!(
                                "    line {} col {}: expected `{}`, got `{}`",
                                f.tested_line + 1,
                                f.column,
                                f.selector,
                                f.actual.trim_end()
                            );
                        }
                    }
                }
            }
            Err(e) => println!("ERR  {}: {e}", rel(p)),
        }
    }
    println!(
        "\n{files_ok} / {files_run} files pass; {cols_ok} / {cols} asserted columns ({:.1}%) in {:.2?}",
        if cols == 0 {
            0.0
        } else {
            100.0 * cols_ok as f64 / cols as f64
        },
        t1.elapsed()
    );
    if let Some(min) = min_pass
        && (files_ok < min || !errors.is_empty())
    {
        eprintln!("expected at least {min} passing files and no load errors");
        std::process::exit(1);
    }
}
