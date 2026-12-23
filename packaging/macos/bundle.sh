#!/bin/sh
# Builds target/macos/null-term.app and a .dmg with it, for this computer's architecture.
# The signature is ad hoc: enough to run here, but other computers need a notarized build.
set -eu
cd "$(dirname "$0")/../.."

cargo build --release --locked -p null-term
binary=target/release/null-term
version=$(cargo pkgid --locked -p null-term | sed 's/.*[#@]//')
# What the binary was linked for, so that the two cannot disagree.
min_macos=$(otool -l "$binary" | awk '$1 == "minos" { print $2; exit }')

out=target/macos
app=$out/null-term.app
rm -rf "$out"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp "$binary" "$app/Contents/MacOS/"
cp assets/icons/null-term.icns LICENSE NOTICE "$app/Contents/Resources/"

plist=$app/Contents/Info.plist
cp packaging/macos/Info.plist "$plist"
plutil -insert CFBundleShortVersionString -string "$version" "$plist"
plutil -insert CFBundleVersion -string "$version" "$plist"
plutil -insert LSMinimumSystemVersion -string "$min_macos" "$plist"

codesign --force --sign - "$app"
codesign --verify --strict "$app"

# The disk image shows the app next to a link to drag it to.
image=$out/image
mkdir "$image"
cp -R "$app" "$image/"
ln -s /Applications "$image/Applications"
hdiutil create -quiet -volname null-term -srcfolder "$image" -format UDZO \
    "$out/null-term-$version-$(uname -m).dmg"
rm -rf "$image"
ls -d "$out"/*
