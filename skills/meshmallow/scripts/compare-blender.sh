#!/bin/sh
# Render a scene with Meshmallow and with Blender Cycles, then put the two
# images side by side (Meshmallow left, Cycles right).
#
#   compare-blender.sh scene.mallow out-dir [samples] [width] [height] [extra mallow flags...]
#
# Needs `mallow` (or $MALLOW), Blender 5 (or $BLENDER) and ffmpeg. Extra
# flags such as `--camera Cam`, `--world studio` or `--indirect-clamp 0`
# go to both `mallow render` and `mallow blender`. Prints the three PNGs.
set -eu

if [ "$#" -lt 2 ]; then
    sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
fi
scene=$1
out=$2
samples=${3:-128}
width=${4:-1280}
height=${5:-720}
shift $(( $# < 5 ? $# : 5 ))

mallow=${MALLOW:-mallow}
if [ -z "${BLENDER:-}" ]; then
    if [ -x /Applications/Blender.app/Contents/MacOS/Blender ]; then
        BLENDER=/Applications/Blender.app/Contents/MacOS/Blender
    else
        BLENDER=blender
    fi
fi

mkdir -p "$out"
"$mallow" render "$scene" -o "$out/meshmallow.png" --samples "$samples" \
    --width "$width" --height "$height" "$@"
"$mallow" blender "$scene" -o "$out/scene.py" --samples "$samples" \
    --width "$width" --height "$height" "$@" > /dev/null
"$BLENDER" -b --factory-startup -P "$out/scene.py" -- --out "$out/cycles.png" \
    --samples "$samples" 2>&1 | grep '^MALLOW_RESULT' || {
    echo "Blender failed; run it by hand to see why:" >&2
    echo "  $BLENDER -b -P $out/scene.py -- --out $out/cycles.png" >&2
    exit 1
}
ffmpeg -y -loglevel error -i "$out/meshmallow.png" -i "$out/cycles.png" \
    -filter_complex hstack "$out/side-by-side.png"
echo "$out/meshmallow.png"
echo "$out/cycles.png"
echo "$out/side-by-side.png"
