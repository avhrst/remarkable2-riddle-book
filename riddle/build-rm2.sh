#!/bin/sh
# Cross-builds riddle for the reMarkable 2 (32-bit ARM) in Docker and stages
# an AppLoad app folder in dist-rm2/riddle/. Copy that folder to
# /home/root/xovi/exthome/appload/riddle/ on the tablet.
set -e
cd "$(dirname "$0")"
CARGO_CACHE="${CARGO_CACHE:-$HOME/.cache/riddle-rm2-cargo}"
mkdir -p "$CARGO_CACHE"
docker run --rm -e CARGO_HOME=/cargo -v "$CARGO_CACHE":/cargo -v "$PWD":/src -w /src \
    rust:1-bookworm sh -c '
set -e
apt-get update -qq >/dev/null
apt-get install -y -qq gcc-arm-linux-gnueabihf libc6-dev-armhf-cross >/dev/null 2>&1
rustup target add armv7-unknown-linux-gnueabihf >/dev/null 2>&1
export CC_armv7_unknown_linux_gnueabihf=arm-linux-gnueabihf-gcc
cargo build --release --target armv7-unknown-linux-gnueabihf
chown -R '"$(id -u):$(id -g)"' /src/target /cargo
'
OUT=dist-rm2/riddle
rm -rf "$OUT"
mkdir -p "$OUT"
cp target/armv7-unknown-linux-gnueabihf/release/riddle "$OUT/"
cp rm2/riddle-rm2.sh rm2/external.manifest.json rm2/oracle.env icon.png oracle.env.example "$OUT/"
echo "Staged $OUT:"
ls -l "$OUT"
