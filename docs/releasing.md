# Releasing Hyperlime

## Packages

| Platform | Script | Output (`target/dist/`) |
| --- | --- | --- |
| macOS | `scripts/bundle-macos.sh [--universal] [--dmg]` | `Hyperlime.app`, `Hyperlime-VERSION-macos[-universal].dmg` |
| Windows | `scripts/package-windows.ps1` | `hyperlime-VERSION-windows-x86_64.zip`, `.msi` (needs WiX v4) |
| Linux | `scripts/package-linux.sh [--flatpak]` | `.tar.gz`, `.deb`, `.rpm` (needs `rpmbuild`), `.AppImage` (needs `appimagetool`), the Flatpak manifest |

All of them build with the `dist-release` Cargo profile (release, stripped,
no debug info) and ship two programs:

- `hyperlime`: the editor. It forwards its arguments to a running instance
  (see the README's command-line section).
- `subl`: a small launcher (crate `hl-subl`) that runs `hyperlime` with its
  arguments and waits. When no instance is running, `hyperlime` starts the
  app as a separate process, so the terminal is free again. On Windows the
  launcher is the console program, and `hyperlime.exe` is a GUI program.

Where they go:

- **macOS:** `Hyperlime.app/Contents/MacOS/hyperlime`, with the launcher at
  `Contents/SharedSupport/bin/subl`. Users link it into their `PATH`:
  `ln -s /Applications/Hyperlime.app/Contents/SharedSupport/bin/subl /usr/local/bin/subl`.
- **Windows:** `Program Files\Hyperlime\`, which the MSI adds to `PATH` so
  `subl` works in new terminals. The MSI also adds a Start menu entry and an
  "Open with Hyperlime" context-menu entry.
- **Linux:** `/usr/lib/hyperlime/{hyperlime,subl}`, with `/usr/bin/hyperlime`
  linking to the launcher. No `/usr/bin/subl` is installed, because Sublime
  Text's own packages use that name.

## Making a release

1. Set `version` in the root `Cargo.toml` and commit.
2. Tag `vVERSION` and push the tag. The **Release** workflow checks that the
   tag matches `Cargo.toml`, builds every package, and attaches them with
   `SHA256SUMS.txt` to a *draft* GitHub release.
3. Check the draft and publish it. Editors with `update_check` on see the new
   version within a day (Help ▸ Check for Updates sees it at once).
4. Optional: submit the winget manifests (`packaging/windows/winget/`) and the
   Flatpak manifest (the release's `org.hyperlime.Hyperlime.yml`, version and
   checksum already filled in) to winget-pkgs and Flathub.

Running the workflow by hand (`workflow_dispatch`) builds everything and
uploads the packages as workflow artifacts without making a release.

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
