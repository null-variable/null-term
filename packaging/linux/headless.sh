#!/bin/sh
# Builds the program for hosts in target/headless, for this computer's architecture. It is linked
# statically, so it runs on any Linux. Needs Docker.
set -eu
cd "$(dirname "$0")/../.."

version=$(cargo pkgid --locked -p headless | sed 's/.*[#@]//')
rm -rf target/headless
mkdir -p target/headless
docker run --rm -v "$PWD:/src:ro" -v "$PWD/target/headless:/out" \
    -e VERSION="$version" -e OWNER="$(id -u):$(id -g)" alpine:3.24 sh -euc '
    apk add -q rustup gcc g++ musl-dev linux-headers cmake make perl
    rustup-init -q -y --profile minimal
    . "$HOME/.cargo/env"
    cd /src
    CARGO_TARGET_DIR=/tmp/target cargo build --release --locked -p headless
    file=/out/null-term-headless-$VERSION-$(uname -m)
    cp /tmp/target/release/null-term-headless "$file"
    chown "$OWNER" "$file"
'
ls -l target/headless
