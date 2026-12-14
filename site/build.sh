#!/bin/sh
# Build the demo site into docs/ (served by GitHub Pages from main /docs).
# Needs Rust with the wasm32-unknown-unknown target, python3 and clang.
set -e
cd "$(dirname "$0")"
cargo build --release --target wasm32-unknown-unknown --manifest-path wasm/Cargo.toml
cp wasm/target/wasm32-unknown-unknown/release/gen_web.wasm web/demo/gen.wasm
python3 tools/build_cells.py
python3 tools/subset_fonts.py
cp ../kernel/fonts/OFL.txt web/demo/fonts/OFL.txt
node test/smoke.mjs > /dev/null && echo "smoke test passed"
node test/assembler.mjs
rm -rf ../docs/demo
cp -r web/demo ../docs/demo
cp web/index.html ../docs/index.html
rm -rf ../docs/learn
cp -r web/learn ../docs/learn
touch ../docs/.nojekyll
echo "built docs/index.html, docs/demo/ and docs/learn/"
