#!/bin/sh
# Builds a .deb, an .rpm and an AppImage in target/linux, for this computer's architecture. They
# need at least the glibc of the system they are built on. Needs cargo-deb, cargo-generate-rpm, curl,
# and rpm's find-requires (package rpm on Debian and Ubuntu, rpm-build on Fedora).
set -eu
cd "$(dirname "$0")/../.."

cargo build --release --locked -p null-term
target=${CARGO_TARGET_DIR:-target}
version=$(cargo pkgid --locked -p null-term | sed 's/.*[#@]//')
out=$PWD/target/linux
rm -rf "$out"
mkdir -p "$out"
cargo deb --locked --no-build -p null-term --output "$out/"
cargo generate-rpm -p crates/null-term --target-dir "$target" --auto-req find-requires --output "$out/"

arch=$(uname -m)
case $arch in
    x86_64)
        linuxdeploy_sha=c20cd71e3a4e3b80c3483cef793cda3f4e990aca14014d23c544ca3ce1270b4d
        runtime_sha=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d
        ;;
    aarch64)
        linuxdeploy_sha=620095110d693282b8ebeb244a95b5e911cf8f65f76c88b4b47d16ae6346fcff
        runtime_sha=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444
        ;;
    *)
        echo "no AppImage tools for $arch" >&2
        exit 1
        ;;
esac
tools=$out/tools
mkdir "$tools"
curl -sSfL -o "$tools/linuxdeploy" \
    "https://github.com/linuxdeploy/linuxdeploy/releases/download/1-alpha-20251107-1/linuxdeploy-$arch.AppImage"
curl -sSfL -o "$tools/runtime" \
    "https://github.com/AppImage/type2-runtime/releases/download/20251108/runtime-$arch"
sha256sum -c - <<EOF
$linuxdeploy_sha  $tools/linuxdeploy
$runtime_sha  $tools/runtime
EOF
chmod +x "$tools/linuxdeploy"

id=com.null-variable.null-term
mkdir -p "$tools/AppDir/usr/share/licenses/null-term"
cp LICENSE NOTICE "$tools/AppDir/usr/share/licenses/null-term/"
# The first variable runs the tool where there is no FUSE, such as in a container.
APPIMAGE_EXTRACT_AND_RUN=1 LDAI_RUNTIME_FILE="$tools/runtime" \
    LDAI_OUTPUT="$out/null-term-$version-$arch.AppImage" \
    "$tools/linuxdeploy" --appdir "$tools/AppDir" --executable "$target/release/null-term" \
    --desktop-file "packaging/linux/$id.desktop" \
    --icon-file assets/icons/png/null-term-512.png --icon-filename "$id" --output appimage
rm -rf "$tools"
ls "$out"/*
