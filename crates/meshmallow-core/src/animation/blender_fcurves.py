"""Sample reference F-curves from Blender for `animation/tests.rs`.

    /Applications/Blender.app/Contents/MacOS/Blender -b --factory-startup \
        --python crates/meshmallow-core/src/animation/blender_fcurves.py -- \
        crates/meshmallow-core/src/animation/blender_fcurves.json

Keys are inserted with `keyframe_insert`, so every curve uses Blender's
defaults (Bezier, auto clamped, continuous acceleration) unless a case
overrides them. Each case records the handles and samples every half frame.
"""
import bpy, json, sys

prefs = bpy.context.preferences.edit
print("Defaults:", prefs.fcurve_new_auto_smoothing, prefs.keyframe_new_interpolation_type,
      prefs.keyframe_new_handle_type)
out = {}


def fcurve_of(ob):
    act = ob.animation_data.action
    if hasattr(act, "fcurves") and len(act.fcurves):
        return act.fcurves[0]
    slot = ob.animation_data.action_slot
    strip = act.layers[0].strips[0]
    return strip.channelbag(slot).fcurves[0]


def make(name, keys, smoothing=None, extrap="CONSTANT", interp=None, easing=None, handle=None):
    ob = bpy.data.objects.new(name, None)
    bpy.context.scene.collection.objects.link(ob)
    for f, v in keys:
        ob.location[0] = v
        ob.keyframe_insert(data_path="location", index=0, frame=f)
    fc = fcurve_of(ob)
    if smoothing:
        fc.auto_smoothing = smoothing
    fc.extrapolation = extrap
    for k in fc.keyframe_points:
        if interp:
            k.interpolation = interp
        if easing:
            k.easing = easing
        if handle:
            k.handle_left_type = handle
            k.handle_right_type = handle
    fc.update()
    samples = []
    lo = keys[0][0] - 3
    hi = keys[-1][0] + 3
    f = lo
    while f <= hi + 1e-6:
        samples.append([round(f, 4), fc.evaluate(f)])
        f += 0.5
    handles = [
        [list(k.handle_left), list(k.co), list(k.handle_right), k.handle_left_type, k.interpolation]
        for k in fc.keyframe_points
    ]
    out[name] = {
        "keys": keys,
        "smoothing": fc.auto_smoothing,
        "extrapolation": extrap,
        "interp": interp,
        "easing": easing,
        "handle": handle,
        "handles": [[[round(x, 6) for x in h[0]], [round(x, 6) for x in h[2]]] for h in handles],
        "samples": [[s[0], round(s[1], 6)] for s in samples],
    }


MIXED = [(1, 0.0), (8, 2.0), (20, -1.0), (26, 4.0), (40, 4.5)]
MONO = [(1, 0.0), (10, 1.0), (14, 3.0), (30, 3.5)]
make("two_default", [(1, 0.0), (11, 1.0)])
make("three_extreme", [(1, 0.0), (24, 2.0), (48, 0.0)])
make("four_mono_cont", MONO)
make("four_mono_none", MONO, smoothing="NONE")
make("five_mixed_cont", MIXED)
make("five_mixed_none", MIXED, smoothing="NONE")
make("auto_unclamped", MIXED, handle="AUTO")
make("auto_unclamped_none", MIXED, smoothing="NONE", handle="AUTO")
make("vector", [(1, 0.0), (8, 2.0), (20, -1.0)], handle="VECTOR")
make("linear_extrap", [(1, 0.0), (8, 2.0), (20, 5.0)], extrap="LINEAR")
make("linear_extrap_auto", [(1, 0.0), (8, 2.0), (20, 5.0)], extrap="LINEAR", handle="AUTO")
make("linear_extrap_linear", [(1, 0.0), (8, 2.0), (20, 5.0)], extrap="LINEAR", interp="LINEAR")
make("constant", [(1, 0.0), (8, 2.0), (20, 5.0)], interp="CONSTANT")
make("linear", [(1, 0.0), (8, 2.0), (20, 5.0)], interp="LINEAR")
for ip in ["SINE", "QUAD", "CUBIC", "QUART", "QUINT", "EXPO", "CIRC", "BACK", "BOUNCE", "ELASTIC"]:
    for e in ["AUTO", "EASE_IN", "EASE_OUT", "EASE_IN_OUT"]:
        make(f"{ip}_{e}", [(1, 0.0), (21, 2.0), (31, -1.0)], interp=ip, easing=e)
json.dump(out, open(sys.argv[-1], "w"), separators=(",", ":"))
print("WROTE", sys.argv[-1])
