#!/usr/bin/env bash
# Build Supersolid for the browser into web/dist/: index.html, the
# wasm-bindgen JavaScript glue, the WebAssembly module and the WebMCP test
# scripts. Serve it with scripts/serve-web.sh.
#
# Environment:
#   SUPERSOLID_WEB_TOOLCHAIN  Rust toolchain for the wasm build (default 1.100.0;
#                             GPUI 0.3 needs a newer one than rust-toolchain.toml)
#   WASM_OPT                  path to wasm-opt, or "0" to skip it (default: look on
#                             PATH and in the wasm-pack cache, skip if absent)
#   WASM_OPT_LEVEL            wasm-opt level (default -Oz, about 3% smaller than
#                             -O2)
#   JOBS                      cargo -j (default 4)
#   PROFILE                   cargo profile (default web: sized for download, with
#                             the geometry code at full speed; see Cargo.toml).
#                             "release" builds faster.
#   CARGO_ARGS                extra arguments for cargo build (word-split), e.g.
#                             --config 'profile.web.package."supersolid-core".codegen-units=8'
#   CARGO_TARGET_DIR          cargo's target directory (default target)
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
cd "$root"

toolchain="${SUPERSOLID_WEB_TOOLCHAIN:-1.100.0}"
target=wasm32-unknown-unknown
jobs="${JOBS:-4}"
profile="${PROFILE:-web}"
out=web/dist
target_dir="${CARGO_TARGET_DIR:-target}"
export CARGO_PROFILE_DEV_DEBUG="${CARGO_PROFILE_DEV_DEBUG:-0}"

if ! grep -qx "$target" <<<"$(rustup "+$toolchain" target list --installed)"; then
  echo "Adding the $target target to Rust $toolchain"
  rustup target add --toolchain "$toolchain" "$target"
fi

echo "Building supersolid-web ($profile profile, $target, Rust $toolchain)"
# shellcheck disable=SC2086
cargo "+$toolchain" build -j "$jobs" --profile "$profile" -p supersolid-web --target "$target" ${CARGO_ARGS:-}
wasm="$target_dir/$target/$profile/supersolid_web.wasm"

# The wasm-bindgen CLI must match the wasm-bindgen crate in Cargo.lock
# exactly. Use a matching one on PATH, or install that version under target/.
bindgen_version="$(awk '/^name = "wasm-bindgen"$/ { getline; gsub(/version = |"/, ""); print; exit }' Cargo.lock)"
bindgen=""
if command -v wasm-bindgen >/dev/null && [ "$(wasm-bindgen --version | awk '{print $2}')" = "$bindgen_version" ]; then
  bindgen="$(command -v wasm-bindgen)"
else
  bindgen_root="$target_dir/wasm-bindgen-$bindgen_version"
  bindgen="$bindgen_root/bin/wasm-bindgen"
  if [ ! -x "$bindgen" ]; then
    echo "Installing wasm-bindgen-cli $bindgen_version into $bindgen_root"
    cargo "+$toolchain" install -j "$jobs" wasm-bindgen-cli --version "$bindgen_version" --locked --root "$bindgen_root"
  fi
fi

rm -rf "$out"
mkdir -p "$out"
"$bindgen" --target web --no-typescript --out-dir "$out" --out-name supersolid_web "$wasm"

opt="${WASM_OPT:-}"
if [ -z "$opt" ]; then
  opt="$(command -v wasm-opt || true)"
  if [ -z "$opt" ]; then
    for candidate in "$HOME"/Library/Caches/.wasm-pack/wasm-opt-*/bin/wasm-opt "$HOME"/.cache/.wasm-pack/wasm-opt-*/bin/wasm-opt; do
      if [ -x "$candidate" ]; then opt="$candidate"; break; fi
    done
  fi
fi
if [ -n "$opt" ] && [ "$opt" != "0" ] && [ -x "$opt" ]; then
  level="${WASM_OPT_LEVEL:--Oz}"
  echo "Optimizing with $("$opt" --version) ($level)"
  "$opt" "$level" "$out/supersolid_web_bg.wasm" -o "$out/supersolid_web_bg.opt.wasm"
  mv "$out/supersolid_web_bg.opt.wasm" "$out/supersolid_web_bg.wasm"
else
  echo "wasm-opt not found; skipping (set WASM_OPT to its path to enable)"
fi

cp web/index.html web/webmcp-shim.js web/webmcp-harness.js "$out/"

raw="$(wc -c < "$out/supersolid_web_bg.wasm" | tr -d ' ')"
gz="$(gzip -9 -c "$out/supersolid_web_bg.wasm" | wc -c | tr -d ' ')"
br=""
if command -v brotli >/dev/null; then
  br="$(brotli -c -q 11 "$out/supersolid_web_bg.wasm" | wc -c | tr -d ' ')"
fi
mib() { awk -v bytes="$1" 'BEGIN { printf "%.2f MiB", bytes / 1048576 }'; }
echo
echo "web/dist/supersolid_web_bg.wasm: $(mib "$raw") raw, $(mib "$gz") gzip -9${br:+, $(mib "$br") brotli -q 11}"
echo "Serve it with: scripts/serve-web.sh"
