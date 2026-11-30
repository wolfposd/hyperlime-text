//! Merging of layered `.sublime-settings` files.

use crate::{Error, PackageSet, format};
use serde_json::{Map, Value};

/// Target platform, selecting the `(<Platform>)` settings variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    /// macOS (`OSX`).
    Osx,
    /// Windows.
    Windows,
    /// Linux.
    Linux,
}

impl Platform {
    /// The name used in file names, e.g. `Preferences (OSX).sublime-settings`.
    pub fn name(self) -> &'static str {
        match self {
            Platform::Osx => "OSX",
            Platform::Windows => "Windows",
            Platform::Linux => "Linux",
        }
    }
}

/// A settings file that could not be loaded or parsed.
#[derive(Debug)]
pub struct SettingsError {
    /// Virtual path of the offending resource.
    pub resource: String,
    /// What went wrong.
    pub error: Error,
}

/// Result of [`merged_settings`].
#[derive(Debug, Default)]
pub struct MergedSettings {
    /// The merged top-level settings.
    pub settings: Map<String, Value>,
    /// Files that were skipped because they failed to load or parse.
    pub errors: Vec<SettingsError>,
}

/// Merges `<base>.sublime-settings` then `<base> (<Platform>).sublime-settings`
/// for each package in overlay order (only files at the package root are
/// considered). Merging is shallow: later top-level keys overwrite earlier
/// ones. Files that fail to load/parse (or whose top level is not an object)
/// are skipped and reported in [`MergedSettings::errors`].
pub fn merged_settings(set: &PackageSet, base_name: &str, platform: Platform) -> MergedSettings {
    let names = [
        format!("{base_name}.sublime-settings"),
        format!("{base_name} ({}).sublime-settings", platform.name()),
    ];
    let mut out = MergedSettings::default();
    let pkgs: Vec<String> = set.package_names().map(str::to_owned).collect();
    for pkg in pkgs {
        for name in &names {
            let has = set
                .package_files(&pkg)
                .is_some_and(|mut f| f.any(|r| r == name));
            if !has {
                continue;
            }
            let res = format!("Packages/{pkg}/{name}");
            let parsed = set
                .load_binary_resource(&res)
                .and_then(|b| format::load_value(name, &b))
                .and_then(|v| match v {
                    Value::Object(m) => Ok(m),
                    _ => Err(Error::Parse {
                        format: "json",
                        line: 1,
                        column: 1,
                        message: "settings must be an object".into(),
                    }),
                });
            match parsed {
                Ok(m) => out.settings.extend(m),
                Err(error) => out.errors.push(SettingsError {
                    resource: res,
                    error,
                }),
            }
        }
    }
    out
}
