#!/usr/bin/env bash
# Builds the engine that runs inside another program (onslicer serve) and
# tests its Rust side. For the CI of that program, from any folder:
#   build-helper.sh <macos|windows> <arm64|x64> <out dir>
# Result: <out dir>/bin/onslicer-engine[.exe]. The page is inside the binary.
set -euo pipefail

os=${1:?os} arch=${2:?arch} out=${3:?out dir}
case "$os-$arch" in
  macos-arm64) target=aarch64-apple-darwin exe= ;;
  macos-x64) target=x86_64-apple-darwin exe= ;;
  windows-x64) target=x86_64-pc-windows-msvc exe=.exe ;;
  *) echo "cannot build for $os $arch" >&2; exit 2 ;;
esac
out=$(cd "$out" && pwd)
cd "$(dirname "$0")/.."

npm ci
rustup target add "$target"
# Builds dist/ first, which the Rust side needs.
npx tauri build --no-bundle --target "$target"
(cd src-tauri && cargo test --locked)

mkdir -p "$out/bin"
cp "src-tauri/target/$target/release/onslicer$exe" "$out/bin/onslicer-engine$exe"
