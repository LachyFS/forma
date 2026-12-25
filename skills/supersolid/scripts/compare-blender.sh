#!/bin/sh
# Render a scene with Supersolid and with Blender Cycles, then put the two
# images side by side (Supersolid left, Cycles right).
#
#   compare-blender.sh scene.supersolid out-dir [samples] [width] [height] [extra solid flags...]
#
# Needs `solid` (or $SOLID), Blender 5 (or $BLENDER) and ffmpeg. Extra
# flags such as `--camera Cam`, `--world studio` or `--indirect-clamp 0`
# go to both `solid render` and `solid blender`. Prints the three PNGs.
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

solid=${SOLID:-solid}
if [ -z "${BLENDER:-}" ]; then
    if [ -x /Applications/Blender.app/Contents/MacOS/Blender ]; then
        BLENDER=/Applications/Blender.app/Contents/MacOS/Blender
    else
        BLENDER=blender
    fi
fi

mkdir -p "$out"
"$solid" render "$scene" -o "$out/supersolid.png" --samples "$samples" \
    --width "$width" --height "$height" "$@"
"$solid" blender "$scene" -o "$out/scene.py" --samples "$samples" \
    --width "$width" --height "$height" "$@" > /dev/null
"$BLENDER" -b --factory-startup -P "$out/scene.py" -- --out "$out/cycles.png" \
    --samples "$samples" 2>&1 | grep '^SOLID_RESULT' || {
    echo "Blender failed; run it by hand to see why:" >&2
    echo "  $BLENDER -b -P $out/scene.py -- --out $out/cycles.png" >&2
    exit 1
}
ffmpeg -y -loglevel error -i "$out/supersolid.png" -i "$out/cycles.png" \
    -filter_complex hstack "$out/side-by-side.png"
echo "$out/supersolid.png"
echo "$out/cycles.png"
echo "$out/side-by-side.png"
