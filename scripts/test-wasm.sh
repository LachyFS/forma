#!/usr/bin/env bash
# Run the portable meshmallow-core and meshmallow-cad tests compiled for
# wasm32-unknown-unknown, under Node via wasm-bindgen-test-runner. Native
# `cargo test` runs the same files too.
#
# Environment: JOBS (cargo -j, default 4).
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"
target=wasm32-unknown-unknown
jobs="${JOBS:-4}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"

if ! grep -qx "$target" <<<"$(rustup target list --installed)"; then
  rustup target add "$target"
fi

# The runner must match the wasm-bindgen crate in Cargo.lock exactly.
version="$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
runner_root="target/wasm-bindgen-$version"
if [ ! -x "$runner_root/bin/wasm-bindgen-test-runner" ]; then
  echo "Installing wasm-bindgen-cli $version into $runner_root"
  cargo install -j "$jobs" wasm-bindgen-cli --version "$version" --locked --root "$runner_root"
fi
export CARGO_TARGET_WASM32_UNKNOWN_UNKNOWN_RUNNER="$root/$runner_root/bin/wasm-bindgen-test-runner"

cargo test -j "$jobs" --target "$target" -p meshmallow-core --test portable
cargo test -j "$jobs" --target "$target" -p meshmallow-cad --test portable
