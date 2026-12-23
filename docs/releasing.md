# Releasing Hyperlime

## Packages

| Platform | Script | Output (`target/dist/`) |
| --- | --- | --- |
| macOS | `scripts/bundle-macos.sh [--universal] [--dmg [--cask]]` (releases: Apple silicon only) | `Hyperlime.app`, `Hyperlime-VERSION-macos-arm64.dmg` (`-universal` with `--universal`), `hyperlime.rb` (the Homebrew cask) |
| Windows | `scripts/package-windows.ps1` | `hyperlime-VERSION-windows-x86_64.zip`, `.msi` (needs WiX v4) |
| Linux | `scripts/package-linux.sh [--flatpak]` | `.tar.gz`, `.deb`, `.rpm` (needs `rpmbuild`), `.AppImage` (needs `appimagetool`), the Flatpak manifest |

All of them build with the `dist-release` Cargo profile (release, stripped,
no debug info) and ship two programs:

- `hyperlime`: the editor. It forwards its arguments to a running instance
  (see the README's command-line section).
- `hlime`: a small launcher (crate `hl-hlime`) that runs `hyperlime` with its
  arguments and waits. When no instance is running, `hyperlime` starts the
  app as a separate process, so the terminal is free again. On Windows the
  launcher is the console program, and `hyperlime.exe` is a GUI program.

The macOS app also carries its own Python 3.8 (`Contents/Resources/python`,
a [python-build-standalone](https://github.com/astral-sh/python-build-standalone)
build with OpenSSL), so plugins don't depend on the system's Python.
`scripts/fetch-python.sh` downloads it, checked against a pinned SHA-256, and
`bundle-macos.sh` signs every Mach-O file in it. 3.8.20 from release 20241002 is
the last build of 3.8 python-build-standalone made; bump the pins in the script
together. Universal builds, `--no-python`, Windows and Linux don't bundle it
yet and fall back to `python3` on `PATH`.

### Install Python

The command palette's **Install Python…** offers Python 3.8 or 3.15 on every
platform, bundled or not. It downloads the matching python-build-standalone
`install_only_stripped` archive with `curl`, checks it against a SHA-256
pinned in `crates/hyperlime/src/python_install.rs`, unpacks it into
`Local/Python/VERSION/`, runs it once to check its version, and restarts the
plugin hosts.

Packages run on the Python their `.python-version` asks for: 3.8 (or older,
or no file) on the first host, 3.9 and newer (a package for 3.13 or 3.14, say)
on a second host running 3.15, as soon as 3.15 is installed. The first host
runs on `python_interpreter`, else `$HL_PYTHON`, else the installed 3.8, the
bundled 3.8, or `python3`. The second needs `python_interpreter_modern`, else
`$HL_PYTHON_MODERN`, else the installed 3.15. Without a second Python
everything runs on the first (as before), and the editor says which packages
asked for a newer one. A `python_interpreter` setting or `HL_PYTHON` set by
hand keeps running everything, unless the second is set by hand too.
`HL_PYTHON_BASE_URL` points the download at a mirror (the pins still apply).

The pins come from each release's `SHA256SUMS` (3.8.20 is in release
20241002, the last 3.8 build; 3.15.3 in 20261215). When bumping, change the
release, version and every platform's hash together, and
`scripts/fetch-python.sh` with them. 3.8 has no Windows-on-ARM build.
`cargo test -p hyperlime -- --ignored real_pythons` downloads and runs both for
the current machine.

Where they go:

- **macOS:** `Hyperlime.app/Contents/MacOS/hyperlime`, with the launcher at
  `Contents/SharedSupport/bin/hlime`. Users link it into their `PATH`:
  `ln -s /Applications/Hyperlime.app/Contents/SharedSupport/bin/hlime /usr/local/bin/hlime`.
- **Windows:** `Program Files\Hyperlime\`, which the MSI adds to `PATH` so
  `hlime` works in new terminals. The MSI also adds a Start menu entry and an
  "Open with Hyperlime" context-menu entry.
- **Linux:** `/usr/lib/hyperlime/{hyperlime,hlime}`, with `/usr/bin/hyperlime`
  and `/usr/bin/hlime` linking to the launcher.

## Making a release

1. Run `scripts/release.sh VERSION` (for example `scripts/release.sh 0.1.4`;
   `--dry-run` only checks). It needs a clean `main` that is level with
   `origin` and a tag that doesn't exist yet. It sets `version` in the root
   `Cargo.toml` (and the workspace crates' versions in `Cargo.lock`), commits
   "Bump version to VERSION", pushes `main`, then tags `vVERSION` and pushes
   the tag. By hand, that is: edit `Cargo.toml`, commit and push, tag, push the
   tag.
2. The tag starts the **Release** workflow. It checks that the tag matches
   `Cargo.toml`, builds every package, and attaches them with
   `SHA256SUMS.txt` to a *draft* GitHub release.
3. Check the draft and publish it. Editors with `update_check` on see the new
   version within a day (Help ▸ Check for Updates sees it at once).
4. Optional: run `scripts/publish-homebrew.sh` to put the release's cask into the
   Homebrew tap (see below).
5. Optional: submit the winget manifests (`packaging/windows/winget/`) and the
   Flatpak manifest (the release's `org.hyperlime.Hyperlime.yml`, version and
   checksum already filled in) to winget-pkgs and Flathub.

Running the workflow by hand (`workflow_dispatch`) builds everything and
uploads the packages as workflow artifacts without making a release.

## Homebrew

`brew install --cask wolfposd/tap/hyperlime` installs the Apple silicon `.dmg`
and links `hlime` into Homebrew's `bin`. The cask lives in a tap, the
repository `wolfposd/homebrew-tap`, as `Casks/hyperlime.rb`.

The release workflow runs `scripts/bundle-macos.sh --dmg --cask`,
which fills the version and the `.dmg`'s SHA-256 into
`packaging/macos/hyperlime.rb` and attaches the result to the release as
`hyperlime.rb`. After publishing the release, run `scripts/publish-homebrew.sh`: it
downloads the latest release's `hyperlime.rb`, commits it to the tap and pushes
(`--dry-run` stops before the push; a tag argument publishes an older
release). Nothing else changes between releases, and `brew livecheck hyperlime`
reports when the tap is behind.

Homebrew puts the quarantine flag on everything it downloads, and the app is
not notarized (it is ad-hoc signed, see below), so Gatekeeper would refuse it
as "damaged" or from an unidentified developer. Until releases are notarized
the cask therefore clears the flag in a `postflight_steps` block
(`xattr -dr com.apple.quarantine`). The script drops that block from the cask
by itself when it notarizes the `.dmg`. Homebrew's own `homebrew-cask`
repository does not accept un-notarized apps, so a personal tap is the way
until then. The cask needs a Homebrew with `postflight_steps` (7.x).

Test a cask change without publishing anything: create a throwaway tap
(`brew tap-new --no-git local/test`), copy the cask into its `Casks/`, point
the `url` at a local `.dmg` with a `file://` URL, and run
`brew install --cask local/test/hyperlime --appdir=/some/tmp/dir`. Then check
that `xattr -lr` on the installed app shows no `com.apple.quarantine`.

## Signing (repository secrets)

Without these secrets the workflow still works, and the packages are
unsigned (macOS ad-hoc signs the app). macOS Gatekeeper and Windows
SmartScreen then warn on first launch.

| Secret | What |
| --- | --- |
| `MACOS_CERTIFICATE` | base64 of the "Developer ID Application" certificate exported as `.p12` |
| `MACOS_CERTIFICATE_PASSWORD` | the `.p12` password |
| `MACOS_SIGN_IDENTITY` | e.g. `Developer ID Application: Your Name (TEAMID)` |
| `MACOS_NOTARY_APPLE_ID` | Apple ID used for notarization |
| `MACOS_NOTARY_TEAM_ID` | the team ID |
| `MACOS_NOTARY_PASSWORD` | an app-specific password for that Apple ID |
| `WINDOWS_CERTIFICATE` | base64 of the code-signing certificate as `.pfx` |
| `WINDOWS_CERTIFICATE_PASSWORD` | the `.pfx` password |

## Update checks

The editor asks `update_check_url` (by default GitHub's latest-release API
for this repository) at most once a day when `update_check` is on (the
default), and whenever Help ▸ Check for Updates is chosen. The request goes
through the `curl` program. Drafts and pre-releases are not offered. A newer
version is announced in the status bar, and Check for Updates opens its
release page. Nothing is downloaded or installed automatically: in-place
updates would need signed update archives and a key pair the release
pipeline does not have yet.
