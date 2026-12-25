//! Hyperlime's own default `.sublime-build` files, embedded in the binary.

use crate::system::BuildSystem;

/// The default Rust build system (`assets/Rust.sublime-build`).
pub const RUST_BUILD: &str = include_str!("../assets/Rust.sublime-build");

/// The default Python build system (`assets/Python.sublime-build`).
pub const PYTHON_BUILD: &str = include_str!("../assets/Python.sublime-build");

/// The generic Make build system (`assets/Make.sublime-build`).
pub const MAKE_BUILD: &str = include_str!("../assets/Make.sublime-build");

/// The default Maven build system (`assets/Maven.sublime-build`).
pub const MAVEN_BUILD: &str = include_str!("../assets/Maven.sublime-build");

/// Hyperlime's built-in build systems: Rust, Python, Make and Maven, parsed.
///
/// The embedded files are compile-time constants covered by tests, so the
/// `expect` cannot fire at runtime.
pub fn default_build_systems() -> Vec<BuildSystem> {
    [RUST_BUILD, PYTHON_BUILD, MAKE_BUILD, MAVEN_BUILD]
        .into_iter()
        .map(|text| BuildSystem::parse(text).expect("embedded .sublime-build assets are valid"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse_and_are_sane() {
        let systems = default_build_systems();
        assert_eq!(systems.len(), 4);
        let names: Vec<_> = systems.iter().filter_map(|s| s.name.as_deref()).collect();
        assert_eq!(names, vec!["Rust", "Python", "Make", "Maven"]);

        let rust = &systems[0];
        assert_eq!(rust.selector.as_deref(), Some("source.rust"));
        assert_eq!(
            rust.cmd.as_deref(),
            Some(&["cargo".to_owned(), "build".to_owned()][..])
        );
        assert_eq!(
            rust.variant_names(),
            vec!["Run", "Test", "Check", "Build (release)"]
        );
        let run = rust.variant("Run").unwrap();
        assert_eq!(
            run.cmd.as_deref(),
            Some(&["cargo".to_owned(), "run".to_owned()][..])
        );
        // Variants inherit the base's result regex:
        assert_eq!(run.file_regex, rust.file_regex);
        // The rustc file_regex compiles and matches a real diagnostic line:
        let re = regex::Regex::new(rust.file_regex.as_deref().unwrap()).unwrap();
        let caps = re.captures("  --> src/main.rs:3:14").unwrap();
        assert_eq!(caps.name("file").unwrap().as_str(), "src/main.rs");
        assert_eq!(caps.name("line").unwrap().as_str(), "3");
        assert_eq!(caps.name("column").unwrap().as_str(), "14");

        let python = &systems[1];
        assert_eq!(python.selector.as_deref(), Some("source.python"));
        assert_eq!(python.file_patterns, vec!["*.py"]);
        assert_eq!(
            python.cmd.as_deref(),
            Some(&["python3".to_owned(), "-u".to_owned(), "$file".to_owned()][..])
        );

        let make = &systems[2];
        assert_eq!(make.keyfiles, vec!["Makefile", "makefile", "GNUmakefile"]);
        assert_eq!(make.variant_names(), vec!["Clean", "Run"]);
        let clean = make.variant("Clean").unwrap();
        assert_eq!(
            clean.cmd.as_deref(),
            Some(&["make".to_owned(), "clean".to_owned()][..])
        );
        // The make/gcc file_regex matches both gcc and bare make errors:
        let re = regex::Regex::new(make.file_regex.as_deref().unwrap()).unwrap();
        let caps = re.captures("src/main.c:12:5: error: boom").unwrap();
        assert_eq!(caps.name("file").unwrap().as_str(), "src/main.c");
        assert_eq!(caps.name("line").unwrap().as_str(), "12");
        assert_eq!(caps.name("column").unwrap().as_str(), "5");
        assert_eq!(caps.name("message").unwrap().as_str(), "error: boom");
        let caps = re
            .captures("Makefile:4: *** missing target.  Stop.")
            .unwrap();
        assert_eq!(caps.name("file").unwrap().as_str(), "Makefile");
        assert_eq!(caps.name("line").unwrap().as_str(), "4");
        assert!(caps.name("column").is_none());
        assert_eq!(
            caps.name("message").unwrap().as_str(),
            "*** missing target.  Stop."
        );
    }

    #[test]
    fn maven_errors_are_found_on_every_platform() {
        let maven = BuildSystem::parse(MAVEN_BUILD).unwrap();
        assert_eq!(maven.keyfiles, vec!["pom.xml"]);
        let re = regex::Regex::new(maven.file_regex.as_deref().unwrap()).unwrap();
        for (line, file, at) in [
            (
                "[ERROR] /p/my app/App.java:[12,34] cannot find symbol",
                "/p/my app/App.java",
                ("12", "34"),
            ),
            (
                "[ERROR] /C:/p/App.java:[3,5] cannot find symbol",
                "C:/p/App.java",
                ("3", "5"),
            ),
            (
                "[ERROR] /p/App.kt: (7, 1) cannot find symbol",
                "/p/App.kt",
                ("7", "1"),
            ),
        ] {
            let caps = re.captures(line).unwrap_or_else(|| panic!("{line}"));
            assert_eq!(&caps["file"], file);
            assert_eq!((&caps["line"], &caps["column"]), at);
            assert_eq!(&caps["message"], "cannot find symbol");
        }
        assert!(!re.is_match("[ERROR] COMPILATION ERROR : "));
        assert!(!re.is_match("[INFO] Total time:  0.5 s"));
    }

    #[test]
    fn default_systems_select_by_scope() {
        let systems = default_build_systems();
        let sel = |selector: &str, scope: &str| scope == selector;
        let picked = crate::select_build_system(&systems, None, Some("source.rust"), &sel);
        assert_eq!(picked.unwrap().name.as_deref(), Some("Rust"));
        let picked = crate::select_build_system(&systems, None, Some("source.python"), &sel);
        // Python also requires file_patterns, so without a file it cannot match:
        assert!(picked.is_none());
        let picked = crate::select_build_system(
            &systems,
            Some(std::path::Path::new("/p/x.py")),
            Some("source.python"),
            &sel,
        );
        assert_eq!(picked.unwrap().name.as_deref(), Some("Python"));
    }
}
