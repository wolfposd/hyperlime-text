# Homebrew cask for Hyperlime. Generated from packaging/macos/hyperlime.rb by
# scripts/bundle-macos.sh --cask (the release workflow attaches it to the
# release); copy it to Casks/hyperlime.rb in a tap. See docs/releasing.md.
cask "hyperlime" do
  version "@VERSION@"
  sha256 "@SHA256@"

  url "https://github.com/wolfposd/hyperlime-text/releases/download/v#{version}/Hyperlime-#{version}-@SUFFIX@.dmg"
  name "Hyperlime"
  desc "Fast, native text editor compatible with Sublime Text packages"
  homepage "https://github.com/wolfposd/hyperlime-text"

  livecheck do
    url :url
    strategy :github_latest
  end

  depends_on arch: :@ARCH@
  depends_on :macos

  app "Hyperlime.app"
  # The terminal launcher, like Sublime's subl.
  binary "#{appdir}/Hyperlime.app/Contents/SharedSupport/bin/hlime"

  # unsigned-begin
  # The app is signed ad hoc, not with a Developer ID and not notarized, so
  # Gatekeeper refuses a quarantined copy. Homebrew quarantines everything it
  # downloads; clear the flag on the installed app. (bundle-macos.sh drops this
  # block from the cask once a release is notarized.)
  postflight_steps do
    run "/usr/bin/xattr",
        args:           ["-dr", "com.apple.quarantine", "{{appdir}}/Hyperlime.app"],
        must_succeed:   false,
        writable_paths: ["{{appdir}}/Hyperlime.app"]
  end
  # unsigned-end

  zap trash: [
    "~/Library/Application Support/Hyperlime",
    "~/Library/Caches/org.hyperlime.Hyperlime",
    "~/Library/Preferences/org.hyperlime.Hyperlime.plist",
    "~/Library/Saved Application State/org.hyperlime.Hyperlime.savedState",
  ]
end
