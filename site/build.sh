#!/bin/sh
# Build the demo site into docs/ (served by GitHub Pages from main /docs).
# Needs Rust with the wasm32-unknown-unknown target, python3 and clang.
set -e
cd "$(dirname "$0")"
cargo build --release --target wasm32-unknown-unknown --manifest-path wasm/Cargo.toml
cp wasm/target/wasm32-unknown-unknown/release/gen_web.wasm web/demo/gen.wasm
python3 tools/build_cells.py
python3 tools/subset_fonts.py
node test/smoke.mjs > /dev/null && echo "smoke test passed"
rm -rf ../docs/demo
cp -r web/demo ../docs/demo
cp web/index.html ../docs/index.html
echo "built docs/index.html and docs/demo/"
