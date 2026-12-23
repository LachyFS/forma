#!/usr/bin/env bash
# Build the render-shot scenes docs/shots/S01..S06.supersolid with `solid exec`.
#
#   scripts/shots/build-shots.sh [--only S01,S03]
#
# Every scene is procedural (scripts/shots/geometry.py), except S03, which
# starts from docs/scenes/v8-engine.supersolid. Each has a camera object named
# "Shot camera". SOLID picks the binary (default: target/release/solid,
# then target/debug/solid, then `solid` on PATH).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
OUT="$ROOT/docs/shots"
ONLY=""
while [ $# -gt 0 ]; do
  case "$1" in
    --only) ONLY="$2"; shift 2 ;;
    -h|--help) sed -n '2,9p' "$0"; exit 0 ;;
    *) echo "build-shots: unknown argument $1" >&2; exit 2 ;;
  esac
done

if [ -z "${SOLID:-}" ]; then
  for candidate in "$ROOT/target/release/solid" "$ROOT/target/debug/solid"; do
    if [ -x "$candidate" ]; then SOLID="$candidate"; break; fi
  done
  SOLID="${SOLID:-solid}"
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/solid-shots.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT
python3 "$ROOT/scripts/shots/batches.py" "$WORK" "$ROOT"
mkdir -p "$OUT"

for shot in S01 S02 S03 S04 S05 S06; do
  if [ -n "$ONLY" ] && [[ ",$ONLY," != *",$shot,"* ]]; then
    continue
  fi
  scene="$OUT/$shot.supersolid"
  if [ "$shot" = S03 ]; then
    cp "$ROOT/docs/scenes/v8-engine.supersolid" "$scene"
  else
    "$SOLID" new "$scene" --force >/dev/null
  fi
  "$SOLID" exec "$scene" "$WORK/$shot.json" >/dev/null
  echo "built $scene"
done
