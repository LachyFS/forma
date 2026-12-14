"""Render the shots with Meshmallow and Blender Cycles and compare them.

Called by scripts/shots/render-shots.sh; see that file for usage. Outputs,
under COOK_DIR (default: REPO/cook):

  stills/rNN/S0x.png             Meshmallow, at the manifest's samples
  stills/rNN/S0x-equal-time.png  Meshmallow given Cycles' render time
  stills/rNN/timings.json        seconds and samples of every render
  refs/render/S0x.png            Cycles reference (re-rendered only when the
                                 generated Blender script or samples change)
  refs/render/S0x.json, .py, .log
  compare/rNN/all.jpg            reference left, Meshmallow right, one row a shot
  compare/rNN/equal-time.jpg     the same with the equal-time stills
  compare/rNN/S0x.jpg            one shot at full height
  compare/rNN/color.txt          per-region saturation and brightness deltas
"""
import argparse
import hashlib
import json
import os
import shutil
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SHOTS = os.path.join(ROOT, "docs", "shots")
DEFAULT_BLENDER = "/Applications/Blender.app/Contents/MacOS/Blender"
DEFAULT_SIDE_BY_SIDE = os.path.expanduser("~/.claude/skills/cook/scripts/side-by-side.mjs")


def parse_args():
    p = argparse.ArgumentParser(prog="render-shots.sh")
    p.add_argument("round", help="round number, e.g. 02")
    p.add_argument("--samples", type=int, help="Meshmallow samples (default: manifest)")
    p.add_argument("--ref-samples", type=int, help="Cycles samples (default: manifest)")
    p.add_argument("--only", help="comma-separated shot ids, e.g. S01,S04")
    p.add_argument("--no-equal-time", action="store_true", help="skip the equal-time renders")
    p.add_argument("--no-refs", action="store_true", help="never run Blender; use refs on disk")
    p.add_argument("--rebuild", action="store_true", help="rebuild the shot scenes first")
    return p.parse_args()


def find_mallow():
    if os.environ.get("MALLOW"):
        return os.environ["MALLOW"]
    for candidate in ("release", "debug"):
        path = os.path.join(ROOT, "target", candidate, "mallow")
        if os.access(path, os.X_OK):
            return path
    return shutil.which("mallow") or "mallow"


def run_json(command):
    result = subprocess.run(command, capture_output=True, text=True)
    try:
        data = json.loads(result.stdout)
    except json.JSONDecodeError:
        data = {"ok": False, "error": (result.stdout + result.stderr).strip()[-2000:]}
    if result.returncode != 0 or not data.get("ok", False):
        raise RuntimeError(f"{' '.join(command[:3])}: {data.get('error', data)}")
    return data


def world_args(manifest, shot):
    # One pinned view transform for both renderers, so the comparison never
    # mixes tone curves (scenes save their own; new ones default to AgX).
    args = ["--view-transform", shot.get("view_transform", manifest["view_transform"])]
    args += ["--world", shot.get("world", "constant")]
    if "world_rotation" in shot:
        args += ["--world-rotation", str(shot["world_rotation"])]
    if "world_strength" in shot:
        args += ["--world-strength", str(shot["world_strength"])]
    args += ["--indirect-clamp", str(shot.get("indirect_clamp", 10))]
    return args


def render_ours(mallow, manifest, shot, out, samples=None, time_limit=None):
    command = [mallow, "--json", "render", os.path.join(SHOTS, shot["id"] + ".mallow"),
               "-o", out, "--width", str(manifest["width"]), "--height", str(manifest["height"]),
               "--camera", manifest["camera"], "--noise-threshold", "0"] + world_args(manifest, shot)
    if time_limit is not None:
        command += ["--time-limit", f"{time_limit:.3f}"]
    else:
        command += ["--samples", str(samples)]
    report = run_json(command)["render"]
    return {key: report.get(key) for key in (
        "seconds", "samples", "setup_seconds", "gpu_ms_per_sample", "backend", "device", "notes")
        if report.get(key) is not None}


def render_ref(mallow, blender, manifest, shot, refs, samples, allow_render):
    """Write the Blender script; render it when the script changed."""
    sid = shot["id"]
    script = os.path.join(refs, sid + ".py")
    png = os.path.join(refs, sid + ".png")
    meta_path = os.path.join(refs, sid + ".json")
    command = [mallow, "--json", "blender", os.path.join(SHOTS, sid + ".mallow"), "-o", script,
               "--camera", manifest["camera"], "--samples", str(samples),
               "--width", str(manifest["width"]), "--height", str(manifest["height"])]
    command += world_args(manifest, shot)
    if shot.get("post"):
        command += ["--post", os.path.join(SHOTS, shot["post"])]
    bridge = run_json(command)["blender"]
    with open(script, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    meta = {}
    if os.path.exists(meta_path):
        with open(meta_path) as f:
            meta = json.load(f)
    if os.path.exists(png) and meta.get("hash") == digest:
        return dict(meta, rendered_this_round=False, notes=bridge.get("notes", []))
    if not allow_render:
        if os.path.exists(png):
            return dict(meta, rendered_this_round=False, stale=True)
        raise RuntimeError(f"{sid}: no Cycles reference and --no-refs given")
    log = os.path.join(refs, sid + ".log")
    started = time.time()
    with open(log, "w") as f:
        result = subprocess.run([blender, "-b", "--factory-startup", "-P", script, "--",
                                 "--out", png, "--samples", str(samples)],
                                stdout=f, stderr=subprocess.STDOUT)
    wall = time.time() - started
    outcome = None
    with open(log) as f:
        for line in f:
            if line.startswith("MALLOW_RESULT "):
                outcome = json.loads(line[len("MALLOW_RESULT "):])
    if result.returncode != 0 or outcome is None or not os.path.exists(png):
        raise RuntimeError(f"{sid}: Blender failed, see {log}")
    meta = {"hash": digest, "seconds": outcome["seconds"], "samples": outcome["samples"],
            "device": outcome["device"], "blender_wall_seconds": round(wall, 3),
            "notes": bridge.get("notes", [])}
    with open(meta_path, "w") as f:
        json.dump(meta, f, indent=2)
    return dict(meta, rendered_this_round=True)


def side_by_side(pairs, out, height=540):
    tool = os.environ.get("SIDE_BY_SIDE", DEFAULT_SIDE_BY_SIDE)
    if not os.path.exists(tool):
        print(f"render-shots: {tool} not found, skipping {out}", file=sys.stderr)
        return
    files = [path for pair in pairs for path in pair]
    subprocess.run(["node", tool, "--out", out, "--height", str(height)] + files, check=True,
                   capture_output=True)


def color_report(pairs, out):
    """Mean HSV saturation and brightness (value) per cell of a 4 x 4 grid,
    reference against Meshmallow, and their deltas (ours minus ref)."""
    import numpy as np
    from PIL import Image

    def stats(path):
        hsv = np.asarray(Image.open(path).convert("RGB").convert("HSV"), np.float64) / 255.0
        h, w, _ = hsv.shape
        cells = np.zeros((4, 4, 2))
        for row in range(4):
            for col in range(4):
                block = hsv[row * h // 4:(row + 1) * h // 4, col * w // 4:(col + 1) * w // 4]
                cells[row, col] = block[..., 1].mean(), block[..., 2].mean()
        return cells, hsv[..., 1].mean(), hsv[..., 2].mean()

    lines = ["Color check: mean saturation (S) and brightness (V, HSV value) on a 4 x 4 grid,",
             "rows top to bottom. Each cell is ours minus Cycles, in percentage points.", ""]
    for sid, ref, ours in pairs:
        ref_cells, ref_s, ref_v = stats(ref)
        our_cells, our_s, our_v = stats(ours)
        delta = (our_cells - ref_cells) * 100.0
        lines.append(f"{sid}  whole frame: S {ref_s * 100:.1f} -> {our_s * 100:.1f} "
                     f"({(our_s - ref_s) * 100:+.1f}), V {ref_v * 100:.1f} -> {our_v * 100:.1f} "
                     f"({(our_v - ref_v) * 100:+.1f})")
        lines.append("      dS (saturation)                 dV (brightness)")
        for row in range(4):
            s = " ".join(f"{delta[row, col, 0]:+6.1f}" for col in range(4))
            v = " ".join(f"{delta[row, col, 1]:+6.1f}" for col in range(4))
            lines.append(f"      {s}     {v}")
        worst = np.unravel_index(np.argmax(np.abs(delta[..., 1])), (4, 4))
        lines.append(f"      largest brightness gap: row {worst[0] + 1}, column {worst[1] + 1} "
                     f"({delta[worst][1]:+.1f})")
        lines.append("")
    with open(out, "w") as f:
        f.write("\n".join(lines))


def main():
    args = parse_args()
    with open(os.path.join(SHOTS, "shots.json")) as f:
        manifest = json.load(f)
    round_id = f"r{int(args.round):02d}" if args.round.isdigit() else args.round
    cook = os.environ.get("COOK_DIR", os.path.join(ROOT, "cook"))
    stills = os.path.join(cook, "stills", round_id)
    refs = os.path.join(cook, "refs", "render")
    compare = os.path.join(cook, "compare", round_id)
    for folder in (stills, refs, compare):
        os.makedirs(folder, exist_ok=True)
    only = set(args.only.split(",")) if args.only else None
    shots = [s for s in manifest["shots"] if only is None or s["id"] in only]
    mallow = find_mallow()
    blender = os.environ.get("BLENDER", DEFAULT_BLENDER)
    samples = args.samples or manifest["samples"]
    ref_samples = args.ref_samples or manifest["ref_samples"]

    missing = [s["id"] for s in shots
               if args.rebuild or not os.path.exists(os.path.join(SHOTS, s["id"] + ".mallow"))]
    if missing:
        subprocess.run([os.path.join(ROOT, "scripts", "shots", "build-shots.sh"),
                        "--only", ",".join(missing)], check=True, env=dict(os.environ, MALLOW=mallow))

    timings_path = os.path.join(stills, "timings.json")
    timings = {"round": round_id, "width": manifest["width"], "height": manifest["height"],
               "mallow": mallow, "shots": {}}
    if os.path.exists(timings_path):
        with open(timings_path) as f:
            timings["shots"] = json.load(f).get("shots", {})
    pairs, equal_pairs, failures = [], [], []
    for shot in shots:
        sid = shot["id"]
        entry = {"title": shot.get("title", "")}
        still = os.path.join(stills, sid + ".png")
        try:
            entry["ours"] = render_ours(mallow, manifest, shot, still, samples=samples)
            print(f"{sid} ours: {entry['ours']['samples']} samples in {entry['ours']['seconds']} s")
            entry["cycles"] = render_ref(mallow, blender, manifest, shot, refs, ref_samples,
                                         not args.no_refs)
            print(f"{sid} cycles: {entry['cycles'].get('samples')} samples in "
                  f"{entry['cycles'].get('seconds')} s"
                  + (" (rendered)" if entry["cycles"].get("rendered_this_round") else " (cached)"))
            ref = os.path.join(refs, sid + ".png")
            pairs.append((sid, ref, still))
            side_by_side([(ref, still)], os.path.join(compare, sid + ".jpg"), height=720)
            if not args.no_equal_time and entry["cycles"].get("seconds"):
                equal = os.path.join(stills, sid + "-equal-time.png")
                entry["equal_time"] = render_ours(mallow, manifest, shot, equal,
                                                  time_limit=entry["cycles"]["seconds"])
                print(f"{sid} ours at equal time: {entry['equal_time']['samples']} samples")
                equal_pairs.append((ref, equal))
        except (RuntimeError, subprocess.CalledProcessError) as error:
            entry["error"] = str(error)
            failures.append(sid)
            print(f"{sid} failed: {error}", file=sys.stderr)
        timings["shots"][sid] = entry
        with open(timings_path, "w") as f:
            json.dump(timings, f, indent=2)
    # The round's contact sheets and color check cover every shot that has a
    # still and a reference, so `--only` re-renders keep the other shots.
    if pairs or equal_pairs:
        pairs, equal_pairs = [], []
        for shot in manifest["shots"]:
            sid = shot["id"]
            ref = os.path.join(refs, sid + ".png")
            still = os.path.join(stills, sid + ".png")
            equal = os.path.join(stills, sid + "-equal-time.png")
            if os.path.exists(ref) and os.path.exists(still):
                pairs.append((sid, ref, still))
            if os.path.exists(ref) and os.path.exists(equal):
                equal_pairs.append((ref, equal))
    if pairs:
        side_by_side([(ref, still) for _, ref, still in pairs], os.path.join(compare, "all.jpg"))
        color_report(pairs, os.path.join(compare, "color.txt"))
    if equal_pairs:
        side_by_side(equal_pairs, os.path.join(compare, "equal-time.jpg"))
    print(f"stills: {stills}\ncompare: {compare}")
    if failures:
        sys.exit(f"render-shots: failed shots: {', '.join(failures)}")


if __name__ == "__main__":
    main()
