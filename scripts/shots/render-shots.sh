#!/usr/bin/env bash
# Render the shots (docs/shots/shots.json) with Supersolid and Blender Cycles
# and build comparisons.
#
#   scripts/shots/render-shots.sh <round-number> [--samples N] [--ref-samples M]
#       [--only S01,S04] [--no-equal-time] [--no-refs] [--rebuild]
#
# Supersolid stills go to $COOK_DIR/stills/rNN/S0x.png with timings.json;
# Cycles references to $COOK_DIR/refs/render/S0x.png, re-rendered only when
# the generated Blender script (scene, mapping, samples) changed; reference
# left, Supersolid right side-by-sides, an equal-time variant (Supersolid
# given Cycles' render seconds) and color.txt (4 x 4 saturation and
# brightness deltas) to $COOK_DIR/compare/rNN/.
#
# Environment: SOLID (default target/release/solid, then target/debug),
# BLENDER (default /Applications/Blender.app/Contents/MacOS/Blender),
# COOK_DIR (default ./cook), SIDE_BY_SIDE (side-by-side.mjs).
# Needs python3 with Pillow and numpy, node and ffmpeg.
set -euo pipefail
if [ $# -lt 1 ] || [ "$1" = -h ] || [ "$1" = --help ]; then
  sed -n '2,19p' "$0"
  exit 0
fi
exec python3 "$(cd "$(dirname "$0")" && pwd)/render_shots.py" "$@"
