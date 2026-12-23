#!/bin/sh
# Render a quick, small PNG of a scene to check an edit, and print a short
# summary of the scene beside it.
#
#   look.sh scene.supersolid [out.png] [samples] [extra solid render flags...]
#
# Defaults: <scene>.look.png, 48 samples, 640x360. Use `--mode preview` for
# an instant noise-free frame (Studio lighting, no scene lights), or
# `--camera Name` to look through a camera object.
set -eu

if [ "$#" -lt 1 ]; then
    sed -n '2,9p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
fi
scene=$1
png=${2:-${scene%.supersolid}.look.png}
samples=${3:-48}
shift $(( $# < 3 ? $# : 3 ))

solid=${SOLID:-solid}
"$solid" render "$scene" -o "$png" --width 640 --height 360 --samples "$samples" "$@"
"$solid" info "$scene" | sed -n '1,4p'
echo "$png"
