#!/bin/sh
# Builds target/macos/null-term.app and a .dmg with it, for this computer's architecture.
# The signature is ad hoc: enough to run here, but other computers need a notarized build. For that,
# set SIGNING_IDENTITY to a Developer ID in the keychain, and NOTARY_KEY (a file), NOTARY_KEY_ID and
# NOTARY_ISSUER to an App Store Connect API key.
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

identity=${SIGNING_IDENTITY:-}
if [ -n "$identity" ]; then
    : "${NOTARY_KEY:?}" "${NOTARY_KEY_ID:?}" "${NOTARY_ISSUER:?}"
    codesign --force --options runtime --timestamp --sign "$identity" "$app"
else
    codesign --force --sign - "$app"
fi
codesign --verify --strict "$app"

# The disk image shows the app next to a link to drag it to.
image=$out/image
mkdir "$image"
cp -R "$app" "$image/"
ln -s /Applications "$image/Applications"
dmg=$out/null-term-$version-$(uname -m).dmg
hdiutil create -quiet -volname null-term -srcfolder "$image" -format UDZO "$dmg"
rm -rf "$image"
if [ -n "$identity" ]; then
    codesign --timestamp --sign "$identity" "$dmg"
    xcrun notarytool submit "$dmg" --wait \
        --key "$NOTARY_KEY" --key-id "$NOTARY_KEY_ID" --issuer "$NOTARY_ISSUER"
    # Fails when the notarization was refused.
    xcrun stapler staple "$dmg"
fi
ls -d "$out"/*
