#!/bin/sh
# Builds a .deb and an .rpm in target/linux, for this computer's architecture. They need at least
# the glibc of the system they are built on. Needs cargo-deb, cargo-generate-rpm,
# and rpm's find-requires (package rpm on Debian and Ubuntu, rpm-build on Fedora).
set -eu
cd "$(dirname "$0")/../.."

cargo build --release --locked -p null-term
target=${CARGO_TARGET_DIR:-target}
out=target/linux
rm -rf "$out"
mkdir -p "$out"
cargo deb --locked --no-build -p null-term --output "$out/"
cargo generate-rpm -p crates/null-term --target-dir "$target" --auto-req find-requires --output "$out/"
ls "$out"/*
