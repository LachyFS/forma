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
arguments=(build --locked -p supersolid --target-dir "$repository/target")
if [[ "$profile" == release ]]; then arguments+=(--release); fi
cargo "${arguments[@]}"
output="$repository/target/$profile"
bundle="$output/supersolid-linux-$(uname -m)"
if [[ -L "$bundle" ]]; then
    printf 'Refusing symlinked bundle output: %s\n' "$bundle" >&2
    exit 1
fi
mkdir -p -- "$bundle/bin" "$bundle/share/applications" "$bundle/share/mime/packages" "$bundle/share/icons/hicolor/64x64/apps" "$bundle/share/icons/hicolor/scalable/apps"
install -m 755 "$output/supersolid" "$bundle/bin/supersolid"
python3 scripts/setup-denoiser.py --output-dir "$bundle/bin/oidn"
install -m 644 README.md "$bundle/README.md"
# The AppImage is made from bin alone, so the notices belong there.
python3 scripts/notices.py "$bundle/bin"
install -m 644 assets/Supersolid-64.png "$bundle/share/icons/hicolor/64x64/apps/supersolid.png"
install -m 644 assets/Supersolid.svg "$bundle/share/icons/hicolor/scalable/apps/supersolid.svg"
cat > "$bundle/share/applications/studio.forma.editor.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Supersolid
Comment=Geometry editor and GPU renderer
Exec=supersolid %f
Icon=supersolid
Terminal=false
Categories=Graphics;3DGraphics;
MimeType=application/x-supersolid;model/step;model/stl;model/obj;model/gltf-binary;model/gltf+json;
DESKTOP
# Without a type of its own a project is plain JSON to a file manager.
cat > "$bundle/share/mime/packages/supersolid.xml" <<'MIME'
<?xml version="1.0" encoding="UTF-8"?>
<mime-info xmlns="http://www.freedesktop.org/standards/shared-mime-info">
  <mime-type type="application/x-supersolid">
    <comment>Supersolid project</comment>
    <sub-class-of type="application/json"/>
    <glob pattern="*.supersolid"/>
    <glob pattern="*.forma"/>
    <glob pattern="*.mallow"/>
  </mime-type>
</mime-info>
MIME
tar -C "$output" -czf "$bundle.tar.gz" "$(basename -- "$bundle")"
printf 'Bundle: %s.tar.gz\nRun: %s/bin/supersolid\n' "$bundle" "$bundle"
