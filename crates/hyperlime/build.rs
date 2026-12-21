//! Embeds the plugin host's Python files (`plugin_host/*.py` and the
//! built-in packages `plugin_host/Default/*.py` and `plugin_host/Hyperlime
//! Agents/**.py`, not the tests) as a generated table,
//! `$OUT_DIR/plugin_host_files.rs`.

use std::fmt::Write as _;
use std::path::Path;

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugin_host");
    let mut names = Vec::new();
    for sub in [
        "",
        "Default",
        "Hyperlime Agents",
        "Hyperlime Agents/backends",
    ] {
        let d = dir.join(sub);
        println!("cargo:rerun-if-changed={}", d.display());
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for n in rd
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().into_string().ok())
        {
            if n.ends_with(".py") {
                names.push(if sub.is_empty() {
                    n
                } else {
                    format!("{sub}/{n}")
                });
            }
        }
    }
    names.sort();
    let mut out = String::from("&[\n");
    for n in &names {
        let path = dir.join(n);
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(
            out,
            "    ({n:?}, include_str!({:?})),",
            path.display().to_string()
        )
        .unwrap();
    }
    out.push(']');
    let dest = Path::new(&std::env::var("OUT_DIR").unwrap()).join("plugin_host_files.rs");
    std::fs::write(dest, out).unwrap();
}
