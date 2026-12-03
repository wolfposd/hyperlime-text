//! Compiles the vendored syntaxes (`assets/Packages`, from sublimehq/Packages)
//! into a binary dump that `Syntaxes::with_defaults` loads, and lists the
//! vendored `.tmPreferences` files for `include_str!`.

use std::path::{Path, PathBuf};

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            walk(&p, out);
        } else {
            out.push(p);
        }
    }
}

fn main() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/Packages");
    println!("cargo:rerun-if-changed={}", root.display());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    let mut files = Vec::new();
    walk(&root, &mut files);
    let packages_path = |p: &Path| {
        let rel = p.strip_prefix(&root).unwrap_or(p);
        let parts: Vec<_> = rel.iter().map(|c| c.to_string_lossy()).collect();
        format!("Packages/{}", parts.join("/"))
    };

    let mut builder = syntect::parsing::SyntaxSetBuilder::new();
    builder.add_plain_text_syntax();
    let mut prefs = String::from("&[\n");
    for p in &files {
        println!("cargo:rerun-if-changed={}", p.display());
        match p.extension().and_then(|e| e.to_str()) {
            Some("sublime-syntax") => {
                let yaml = std::fs::read_to_string(p).expect("read syntax");
                builder.add_source(yaml, packages_path(p), true);
            }
            Some("tmPreferences") => {
                prefs.push_str(&format!(
                    "    ({:?}, include_str!({:?})),\n",
                    packages_path(p),
                    p.display().to_string()
                ));
            }
            _ => {}
        }
    }
    prefs.push(']');

    let (set, errors) = builder.build_with_errors();
    for (path, e) in errors {
        println!("cargo:warning=bundled syntax {path} failed to load: {e}");
    }
    // Uncompressed: the lazily loaded contexts inside are compressed
    // already; compressing the whole set again only slows start-up.
    syntect::dumps::dump_to_uncompressed_file(&set, out_dir.join("defaults.packdump"))
        .expect("write dump");
    std::fs::write(out_dir.join("tm_preferences.rs"), prefs).expect("write prefs list");
}
