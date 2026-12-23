#!/bin/sh
# Prints the Homebrew cask of a release: cask.sh <version> <arm64 .dmg> <x86_64 .dmg>
set -eu
version=$1
arm=$(shasum -a 256 "$2" | cut -d ' ' -f 1)
intel=$(shasum -a 256 "$3" | cut -d ' ' -f 1)

# It must not quit the app, as an upgrade would then end the sessions.
cat <<EOF
cask "null-term" do
  arch arm: "arm64", intel: "x86_64"

  version "$version"
  sha256 arm:   "$arm",
         intel: "$intel"

  url "https://github.com/null-variable/null-term/releases/download/v#{version}/null-term-#{version}-#{arch}.dmg"
  name "null-term"
  desc "GPU-native terminal"
  homepage "https://github.com/null-variable/null-term"

  depends_on :macos

  app "null-term.app"

  zap trash: [
    "~/.config/null-term",
    "~/.local/state/null-term",
  ]
end
EOF
