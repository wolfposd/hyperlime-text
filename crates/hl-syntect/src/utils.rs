//! Private library utilities that are not exposed to clients since we don't
//! want to make semver guarantees about them

use std::path::Path;

use walkdir::WalkDir;

/// Private helper to walk a dir and also follow symbolic links.
pub fn walk_dir<P: AsRef<Path>>(folder: P) -> WalkDir {
    WalkDir::new(folder).follow_links(true)
}

#[cfg(all(test, feature = "parsing"))]
pub mod testdata {
    use std::sync::LazyLock;

    use crate::parsing::SyntaxSet;

    /// Where the vendored sublimehq/Packages syntaxes live (hl-syntax's assets).
    pub const PACKAGES_DIR: &str = "../hl-syntax/assets/Packages";

    /// The vendored syntaxes, for lines without newlines (upstream syntect
    /// used its own `testdata/Packages` snapshot)
    ///
    /// Shared here to avoid re-doing a particularly costly construction in various tests
    pub static PACKAGES_SYN_SET: LazyLock<SyntaxSet> =
        LazyLock::new(|| SyntaxSet::load_from_folder(PACKAGES_DIR).unwrap());

    /// The vendored syntaxes, for lines with newlines.
    pub static PACKAGES_SYN_SET_NEWLINES: LazyLock<SyntaxSet> = LazyLock::new(|| {
        let mut b = crate::parsing::SyntaxSetBuilder::new();
        b.add_plain_text_syntax();
        b.add_from_folder(PACKAGES_DIR, true).unwrap();
        b.build()
    });
}
