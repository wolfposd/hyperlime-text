//! Checking for a newer release.
//!
//! Hyperlime asks the project's release feed (GitHub's "latest release"
//! API, setting `update_check_url`) at most once a day when `update_check`
//! is on, and whenever Help ▸ Check for Updates is chosen. A newer version
//! is announced; installing it is left to the user (the release page, or
//! the package manager the editor came from): replacing a running binary
//! safely needs signed update archives, which the release pipeline does
//! not produce yet.
//!
//! The request goes through the `curl` program (present on macOS, Windows
//! 10 and later, and practically every Linux), like the git integration
//! uses `git`: no HTTP or TLS stack is linked into the editor.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

/// The default release feed.
pub const DEFAULT_URL: &str =
    "https://api.github.com/repos/wolfposd/hyperlime-text/releases/latest";
/// Automatic checks happen at most this often.
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How long the request may take.
const TIMEOUT_SECS: u32 = 15;

/// A published release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    /// Without a leading `v`, e.g. `0.2.0`.
    pub version: String,
    /// The release's web page.
    pub url: String,
}

/// What a check found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A newer release than this build.
    Available(Release),
    /// This build is the latest (or newer).
    UpToDate,
    /// The check failed (offline, no `curl`, a bad answer).
    Failed(String),
}

/// Reads GitHub's release JSON (`tag_name`, `html_url`; drafts and
/// pre-releases are not offered).
pub fn parse_release(json: &str) -> Result<Release, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("bad release feed: {e}"))?;
    if v.get("draft").and_then(Value::as_bool) == Some(true)
        || v.get("prerelease").and_then(Value::as_bool) == Some(true)
    {
        return Err("the latest release is a pre-release".into());
    }
    let tag = v
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or("the release feed has no tag_name")?;
    let version = tag.trim_start_matches(['v', 'V']).to_owned();
    if parse_version(&version).is_none() {
        return Err(format!("unrecognised release version {tag}"));
    }
    let url = v
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("https://github.com/wolfposd/hyperlime-text/releases")
        .to_owned();
    Ok(Release { version, url })
}

/// `major.minor.patch[-pre]` as comparable parts: numbers, then `true` for
/// a release (sorts after any pre-release of the same numbers), then the
/// pre-release text.
fn parse_version(v: &str) -> Option<(Vec<u64>, bool, String)> {
    let v = v.split('+').next()?;
    let (nums, pre) = match v.split_once('-') {
        Some((n, p)) => (n, p.to_owned()),
        None => (v, String::new()),
    };
    let mut parts = nums
        .split('.')
        .map(|p| p.parse::<u64>().ok())
        .collect::<Option<Vec<u64>>>()?;
    if parts.is_empty() || parts.len() > 4 {
        return None;
    }
    parts.resize(3.max(parts.len()), 0);
    Some((parts, pre.is_empty(), pre))
}

/// True if `candidate` is a later version than `current`.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    match (parse_version(candidate), parse_version(current)) {
        (Some(a), Some(b)) => a > b,
        _ => false,
    }
}

/// Fetches the release feed with `curl`.
fn fetch(url: &str) -> Result<String, String> {
    let out = std::process::Command::new("curl")
        .args(["--silent", "--show-error", "--fail", "--location"])
        .args(["--max-time", &TIMEOUT_SECS.to_string()])
        .args(["--header", "Accept: application/vnd.github+json"])
        .args([
            "--user-agent",
            &format!("Hyperlime/{}", env!("CARGO_PKG_VERSION")),
        ])
        .arg(url)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("cannot run curl: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!("update check failed: {}", err.trim()));
    }
    String::from_utf8(out.stdout).map_err(|_| "the release feed is not UTF-8".into())
}

/// Asks `url` for the latest release and compares it with `current`.
pub fn check(url: &str, current: &str) -> Outcome {
    outcome(fetch(url).and_then(|body| parse_release(&body)), current)
}

fn outcome(release: Result<Release, String>, current: &str) -> Outcome {
    match release {
        Ok(r) if is_newer(&r.version, current) => Outcome::Available(r),
        Ok(_) => Outcome::UpToDate,
        // GitHub answers 404 while no release is published.
        Err(e) if e.contains("error: 404") => Outcome::UpToDate,
        Err(e) => Outcome::Failed(e),
    }
}

/// Where the time of the last automatic check is kept (in `Local`).
pub fn state_path(local: &Path) -> PathBuf {
    local.join("update_check.json")
}

fn now_secs(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// True if no check was recorded in `state` within [`INTERVAL`] of `now`.
pub fn due(state: &Path, now: SystemTime) -> bool {
    let last = std::fs::read_to_string(state)
        .ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("last_check").and_then(Value::as_u64));
    match last {
        // A clock set back counts as due too.
        Some(t) => {
            let now = now_secs(now);
            now < t || now - t >= INTERVAL.as_secs()
        }
        None => true,
    }
}

/// Records a check at `now`.
pub fn record(state: &Path, now: SystemTime) {
    if let Some(dir) = state.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(state, json!({ "last_check": now_secs(now) }).to_string());
}

/// The message announcing `outcome`; `manual` checks also report "up to
/// date" and failures.
pub fn message(outcome: &Outcome, manual: bool) -> Option<String> {
    match outcome {
        Outcome::Available(r) => Some(format!(
            "Hyperlime {} is available (this is {}): Help \u{25b8} Check for Updates opens the download page",
            r.version,
            env!("CARGO_PKG_VERSION")
        )),
        Outcome::UpToDate if manual => Some(format!(
            "Hyperlime {} is the latest version",
            env!("CARGO_PKG_VERSION")
        )),
        Outcome::Failed(e) if manual => Some(e.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_numerically_and_releases_beat_prereleases() {
        assert!(is_newer("0.2.0", "0.1.9"));
        assert!(is_newer("0.10.0", "0.9.0"));
        assert!(is_newer("1.0", "0.99.99"));
        assert!(!is_newer("0.1.0", "0.1.0"));
        assert!(!is_newer("0.1.0", "0.2.0"));
        assert!(is_newer("0.2.0", "0.2.0-beta.1"));
        assert!(!is_newer("0.2.0-beta.1", "0.2.0"));
        assert!(is_newer("0.2.0-beta.2", "0.2.0-beta.1"));
        assert!(!is_newer("garbage", "0.1.0"));
        assert!(!is_newer("0.2.0", "garbage"));
        assert!(!is_newer("0.1.0+build5", "0.1.0"));
    }

    #[test]
    fn the_release_feed_is_read_and_drafts_are_skipped() {
        let r = parse_release(
            r#"{"tag_name": "v0.3.1", "html_url": "https://example.org/r/0.3.1", "draft": false, "prerelease": false}"#,
        )
        .unwrap();
        assert_eq!(
            r,
            Release {
                version: "0.3.1".into(),
                url: "https://example.org/r/0.3.1".into()
            }
        );
        assert!(parse_release(r#"{"tag_name": "v0.4.0", "prerelease": true}"#).is_err());
        assert!(parse_release(r#"{"tag_name": "nightly"}"#).is_err());
        assert!(parse_release("not json").is_err());
    }

    #[test]
    fn no_published_release_counts_as_up_to_date() {
        let e = "update check failed: curl: (22) The requested URL returned error: 404";
        assert_eq!(outcome(Err(e.into()), "0.1.0"), Outcome::UpToDate);
        let e = "update check failed: curl: (6) Could not resolve host";
        assert!(matches!(
            outcome(Err(e.into()), "0.1.0"),
            Outcome::Failed(_)
        ));
        let r = Release {
            version: "0.1.0".into(),
            url: String::new(),
        };
        assert_eq!(outcome(Ok(r), "0.1.0"), Outcome::UpToDate);
    }

    #[test]
    fn checks_are_due_once_a_day() {
        let t = tempfile::tempdir().unwrap();
        let state = state_path(t.path());
        let now = SystemTime::now();
        assert!(due(&state, now));
        record(&state, now);
        assert!(!due(&state, now));
        assert!(!due(&state, now + Duration::from_secs(3600)));
        assert!(due(&state, now + INTERVAL));
        // A clock set back.
        assert!(due(&state, now - Duration::from_secs(60)));
    }

    #[test]
    fn manual_checks_report_everything_automatic_ones_only_news() {
        let r = Outcome::Available(Release {
            version: "9.0.0".into(),
            url: String::new(),
        });
        assert!(message(&r, false).unwrap().contains("9.0.0"));
        assert_eq!(message(&Outcome::UpToDate, false), None);
        assert!(message(&Outcome::UpToDate, true).is_some());
        assert_eq!(message(&Outcome::Failed("x".into()), false), None);
        assert_eq!(
            message(&Outcome::Failed("x".into()), true).as_deref(),
            Some("x")
        );
    }
}
