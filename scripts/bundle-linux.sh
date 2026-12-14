#!/usr/bin/env bash
# Build a portable directory on the host Linux architecture.
set -euo pipefail
profile="${1:-release}"
if [[ $# -gt 1 || ! "$profile" =~ ^(debug|release)$ ]]; then
    printf 'Usage: %s [debug|release]\n' "$0" >&2
    exit 2
fi
if [[ "$(uname -s)" != Linux ]]; then
    printf 'Build the Linux bundle on Linux.\n' >&2
    exit 1
fi
repository="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd -P)"
cd -- "$repository"
arguments=(build --locked -p meshmallow --target-dir "$repository/target")
if [[ "$profile" == release ]]; then arguments+=(--release); fi
cargo "${arguments[@]}"
output="$repository/target/$profile"
bundle="$output/meshmallow-linux-$(uname -m)"
if [[ -L "$bundle" ]]; then
    printf 'Refusing symlinked bundle output: %s\n' "$bundle" >&2
    exit 1
fi
mkdir -p -- "$bundle/bin" "$bundle/share/applications" "$bundle/share/icons/hicolor/64x64/apps" "$bundle/share/icons/hicolor/scalable/apps"
install -m 755 "$output/meshmallow" "$bundle/bin/meshmallow"
python3 scripts/setup-denoiser.py --output-dir "$bundle/bin/oidn"
install -m 644 README.md "$bundle/README.md"
install -m 644 THIRD_PARTY_NOTICES.md "$bundle/THIRD_PARTY_NOTICES.md"
install -m 644 assets/Meshmallow-64.png "$bundle/share/icons/hicolor/64x64/apps/meshmallow.png"
install -m 644 assets/Meshmallow.svg "$bundle/share/icons/hicolor/scalable/apps/meshmallow.svg"
cat > "$bundle/share/applications/studio.meshmallow.editor.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Meshmallow
Comment=Geometry editor and GPU renderer
Exec=meshmallow %f
Icon=meshmallow
Terminal=false
Categories=Graphics;3DGraphics;
DESKTOP
tar -C "$output" -czf "$bundle.tar.gz" "$(basename -- "$bundle")"
printf 'Bundle: %s.tar.gz\nRun: %s/bin/meshmallow\n' "$bundle" "$bundle"
