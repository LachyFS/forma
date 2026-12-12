"""`mallow exec` batches for the render shots S01 to S06.

Usage: python3 batches.py WORK_DIR REPO_ROOT

Writes procedural meshes (geometry.py) and one batch per shot, WORK/S0x.json,
for scripts/shots/build-shots.sh to apply. Every shot has a camera object
named "Shot camera"; per-shot world and sampling settings live in
docs/shots/shots.json.
"""
import json
import math
import os
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import geometry  # noqa: E402

CAMERA = "Shot camera"


def add(kind, name, **fields):
    op = {"op": "add", "kind": kind, "name": name}
    op.update({k: v for k, v in fields.items() if v is not None})
    return op


# OBJ path to the first object imported from it in the shot being built.
IMPORTED = {}


def mesh(name, path, at=(0, 0, 0), scale=None, rotate=None, preset=None, values=None):
    """Import an OBJ and place it; `values` are material fields. Later
    objects from the same OBJ are linked duplicates that share its mesh (so
    the scene file stores it once) with a material of their own."""
    if path in IMPORTED:
        ops = [{"op": "duplicate", "target": IMPORTED[path], "name": name, "linked": True}]
    else:
        IMPORTED[path] = name
        ops = [{"op": "import", "path": path, "name": name, "unit": "m"}]
    transform = {"transform.translation": list(at)}
    if scale is not None:
        transform["transform.scale"] = scale if isinstance(scale, list) else [scale] * 3
    if rotate is not None:
        transform["transform.rotation_deg"] = list(rotate)
    ops.append({"op": "set", "target": name, "values": transform})
    if preset or values:
        op = {"op": "material", "target": name, "single_user": True}
        if preset:
            op["preset"] = preset
        if values:
            op["values"] = values
        ops.append(op)
    return ops


def material(target, preset=None, **values):
    op = {"op": "material", "target": target, "single_user": True}
    if preset:
        op["preset"] = preset
    if values:
        op["values"] = values
    return op


def area(name, at, look_at, energy, width, height, shape="rectangle", color=(1, 1, 1)):
    return add("light", name, light="area", at=list(at), look_at=list(look_at), values={
        "light.energy": energy, "light.width": width, "light.height": height,
        "light.shape": shape, "light.color": list(color)})


def camera(at, look_at, focal_mm):
    return add("camera", CAMERA, at=list(at), look_at=list(look_at),
               values={"camera.focal_length_mm": focal_mm, "camera.sensor_width_mm": 36.0})


def scene(world_color, world_strength, max_bounces=8, samples=1024):
    return {"op": "set", "target": "@scene", "values": {
        "world.color": list(world_color), "world.strength": world_strength,
        "render.max_bounces": max_bounces, "render.max_samples": samples,
        "render.exposure": 0.0}}


def view(at, look_at, focal_mm, aspect=16 / 9):
    """Match the editor's view camera to the shot camera (vertical FOV)."""
    horizontal = 2.0 * math.atan(18.0 / focal_mm)
    vertical = 2.0 * math.atan(math.tan(horizontal / 2.0) / aspect)
    return {"op": "view", "from": list(at), "to": list(look_at), "fov": math.degrees(vertical)}


SWEEP_GREY = {"base_color": [0.6, 0.6, 0.6], "specular_roughness": 0.6}


def s01(m):
    """Material lineup: the 14 OpenPBR presets on a studio sweep."""
    rows = [
        (-1.3, ["gold", "copper", "brushed-aluminum", "car-paint", "clear-glass"]),
        (0.0, ["dispersive-crystal", "jade", "wax", "skin", "velvet"]),
        (1.3, ["soap-bubble", "oil-slick", "rubber", "ceramic"]),
    ]
    ops = [scene((0.03, 0.03, 0.035), 1.0, max_bounces=12)]
    ops += mesh("Sweep", m["sweep"], values=SWEEP_GREY)
    spacing = 1.15
    radius = 0.42
    for z, presets in rows:
        for i, preset in enumerate(presets):
            x = (i - 0.5 * (len(presets) - 1)) * spacing
            ops += mesh(f"Ball {preset}", m["sphere"], at=(x, radius, z), scale=radius,
                        preset=preset)
    ops += [
        area("Key", (-4.0, 5.0, 4.0), (0.0, 0.3, 0.0), 350.0, 3.0, 2.0),
        area("Rim", (3.0, 3.6, -4.5), (0.0, 0.5, 0.0), 300.0, 5.0, 0.8),
        area("Fill", (6.0, 2.2, 3.5), (0.0, 0.5, 0.0), 120.0, 3.0, 3.0),
    ]
    eye, target = (0.0, 3.3, 6.9), (0.0, 0.3, -0.05)
    ops += [camera(eye, target, 50.0), view(eye, target, 50.0)]
    return ops


def s02(m):
    """Cornell-style interior: red and green walls, ceiling area light, glass
    and metal spheres, a tall diffuse box."""
    white = {"base_color": [0.73, 0.73, 0.73], "specular_roughness": 0.9, "specular_weight": 0.5}
    w, h, d, t = 3.6, 4.0, 2.0, 0.1  # half width, height, half depth, thickness
    walls = [
        ("Floor", (0, -t / 2, 0), [2 * w + 2 * t, t, 2 * d + 2.0], white),
        ("Ceiling", (0, h + t / 2, 0), [2 * w + 2 * t, t, 2 * d + 2.0], white),
        ("Back wall", (0, h / 2, -d - t / 2), [2 * w + 2 * t, h + 2 * t, t], white),
        ("Red wall", (-w - t / 2, h / 2, 0.5), [t, h + 2 * t, 2 * d + 1.0],
         dict(white, base_color=[0.63, 0.065, 0.05])),
        ("Green wall", (w + t / 2, h / 2, 0.5), [t, h + 2 * t, 2 * d + 1.0],
         dict(white, base_color=[0.14, 0.45, 0.091])),
    ]
    ops = [scene((0.0, 0.0, 0.0), 0.0, max_bounces=12)]
    for name, at, size, values in walls:
        ops.append(add("cube", name, at=list(at), size=size))
        ops.append(material(name, **values))
    ops.append(add("cube", "Tall box", at=[-1.2, 1.2, -0.7], size=[1.2, 2.4, 1.2],
                   rotate=[0, 22, 0]))
    ops.append(material("Tall box", **white))
    ops += mesh("Glass ball", m["sphere"], at=(-0.9, 0.75, 1.0), scale=0.75, preset="clear-glass")
    ops += mesh("Metal ball", m["sphere"], at=(1.5, 0.75, 0.2), scale=0.75, preset="silver",
                values={"specular_roughness": 0.08})
    ops.append(area("Ceiling light", (0.0, h - 0.01, 0.0), (0.0, 0.0, 0.0), 150.0, 1.4, 1.4))
    eye, target = (0.0, 2.0, 8.7), (0.0, 2.0, 0.0)
    ops += [camera(eye, target, 35.0), view(eye, target, 35.0)]
    return ops


def s03(m):
    """Product hero: the V8 engine study, a three-light rig, the studio
    environment, an 85 mm three-quarter view."""
    target = (0.0, 1.35, -0.1)
    yaw, pitch, distance = math.radians(38.0), math.radians(20.0), 21.5
    eye = (target[0] + distance * math.sin(yaw) * math.cos(pitch),
           target[1] + distance * math.sin(pitch),
           target[2] + distance * math.cos(yaw) * math.cos(pitch))
    ops = [scene((0.05, 0.05, 0.055), 1.0, max_bounces=8)]
    ops += mesh("Sweep", m["sweep_large"], at=(0.0, -0.275, 0.0), rotate=(0, math.degrees(yaw), 0),
                values={"base_color": [0.32, 0.33, 0.35], "specular_roughness": 0.5})
    # Coat the petrol enamel cam covers (#71 is the first of the two
    # identically named covers; they share the material).
    ops.append({"op": "material", "target": "#71",
                "values": {"coat_weight": 1.0, "coat_roughness": 0.04, "coat_ior": 1.5}})
    ops += [
        area("Key", (-6.5, 8.0, 7.0), target, 1500.0, 4.0, 3.0),
        area("Rim", (4.0, 6.5, -8.0), target, 1500.0, 6.0, 1.2),
        area("Fill", (10.0, 3.0, 2.0), target, 400.0, 4.0, 4.0),
    ]
    ops += [camera(eye, target, 85.0), view(eye, target, 85.0)]
    return ops


def s04(m):
    """Volume: a spot light through homogeneous fog. The fog is the interior
    medium of a closed box (transmission depth and scatter, not thin
    walled) that holds the floor, pillars and the light."""
    ops = [scene((0.0, 0.0, 0.0), 0.0, max_bounces=8)]
    concrete = {"base_color": [0.5, 0.5, 0.5], "specular_roughness": 0.8}
    ops.append(add("cube", "Floor", at=[0, -0.1, 0], size=[7.6, 0.2, 7.6]))
    ops.append(material("Floor", **concrete))
    for i, (x, z) in enumerate([(-1.0, -1.0), (0.2, -0.4), (1.3, 0.3)]):
        name = f"Pillar {i + 1}"
        ops.append(add("cube", name, at=[x, 1.5, z], size=[0.35, 3.0, 0.35]))
        ops.append(material(name, **concrete))
    ops += mesh("Ball", m["sphere"], at=(-0.4, 0.5, 1.4), scale=0.5, preset="ceramic")
    ops.append(add("cube", "Fog", at=[0, 2.0, 0], size=[8.0, 5.0, 8.0]))
    ops.append(material("Fog", base_color=[1, 1, 1], specular_ior=1.01, specular_roughness=0.0,
                        transmission_weight=1.0, transmission_color=[0.92, 0.92, 0.92],
                        transmission_depth=4.0, transmission_scatter=[1.0, 1.0, 1.0],
                        transmission_scatter_anisotropy=0.3, geometry_thin_walled=False))
    ops.append(add("light", "Spot", light="spot", at=[-2.6, 4.0, -2.2], look_at=[0.6, 0.0, 0.6],
                   values={"light.energy": 4000.0, "light.radius": 0.3,
                           "light.spot_angle": math.radians(40.0), "light.spot_blend": 0.2,
                           "light.color": [1.0, 0.92, 0.8]}))
    eye, target = (0.6, 2.2, 9.5), (0.0, 1.4, 0.0)
    ops += [camera(eye, target, 35.0), view(eye, target, 35.0)]
    return ops


def s05(m):
    """Caustics and dispersion: a crystal prism and a glass ball on a floor
    under a small sun."""
    ops = [scene((0.02, 0.025, 0.035), 1.0, max_bounces=16)]
    ops.append(add("cube", "Floor", at=[0, -0.05, 0], size=[20.0, 0.1, 20.0]))
    ops.append(material("Floor", base_color=[0.75, 0.75, 0.75], specular_roughness=0.7))
    ops += mesh("Prism", m["prism"], at=(-0.7, 0.0, 0.0), rotate=(0, -25, 0),
                preset="dispersive-crystal")
    ops += mesh("Glass ball", m["sphere"], at=(0.8, 0.45, 0.3), scale=0.45, preset="clear-glass")
    ops.append(add("light", "Sun", light="sun", at=[-3.0, 3.0, -4.0], look_at=[0.0, 0.0, 0.0],
                   values={"light.energy": 5.0, "light.sun_angle": math.radians(1.5),
                           "light.color": [1.0, 0.97, 0.92]}))
    eye, target = (0.3, 1.7, 4.8), (0.0, 0.15, 0.1)
    ops += [camera(eye, target, 50.0), view(eye, target, 50.0)]
    return ops


def s06(m, root):
    """Custom WGSL surface code (marble, wood, checker) next to plain presets."""
    ops = [scene((0.03, 0.03, 0.035), 1.0, max_bounces=8)]
    ops += mesh("Sweep", m["sweep"], values=SWEEP_GREY)
    custom = [("Marble ball", "S06-marble.wgsl"), ("Wood ball", "S06-wood.wgsl"),
              ("Checker ball", "S06-checker.wgsl")]
    plain = [("Ceramic ball", "ceramic"), ("Gold ball", "gold"), ("Rubber ball", "rubber")]
    radius, spacing = 0.4, 1.1
    # Plain balls first: presets keep a custom shader, so the custom balls
    # (linked copies) must not be the source the plain ones copy from.
    for i, (name, preset) in enumerate(plain):
        ops += mesh(name, m["sphere"], at=((i - 1) * spacing, radius, -0.7), scale=radius,
                    preset=preset)
    for i, (name, path) in enumerate(custom):
        with open(os.path.join(root, "docs", "shots", path)) as f:
            code = f.read()
        ops += mesh(name, m["sphere"], at=((i - 1) * spacing, radius, 0.7), scale=radius,
                    preset="default",
                    values={"shader": "custom", "custom_language": "wgsl", "custom_code": code,
                            "base_color": [0.8, 0.8, 0.8], "specular_roughness": 0.3})
    ops += [
        area("Key", (-3.5, 4.5, 3.5), (0.0, 0.3, 0.0), 350.0, 2.5, 2.0),
        area("Fill", (4.5, 2.0, 3.0), (0.0, 0.4, 0.0), 100.0, 3.0, 3.0),
    ]
    eye, target = (0.0, 2.6, 6.0), (0.0, 0.3, 0.0)
    ops += [camera(eye, target, 50.0), view(eye, target, 50.0)]
    return ops


def main():
    work, root = sys.argv[1], sys.argv[2]
    os.makedirs(work, exist_ok=True)
    meshes = {
        "sphere": os.path.join(work, "sphere.obj"),
        "sweep": os.path.join(work, "sweep.obj"),
        "sweep_large": os.path.join(work, "sweep-large.obj"),
        "prism": os.path.join(work, "prism.obj"),
    }
    geometry.sphere(meshes["sphere"])
    geometry.sweep(meshes["sweep"])
    geometry.sweep(meshes["sweep_large"], width=44.0, front=14.0, back=7.0, radius=5.0,
                   height=18.0)
    geometry.prism(meshes["prism"])
    builders = {"S01": s01, "S02": s02, "S03": s03, "S04": s04, "S05": s05,
                "S06": lambda m: s06(m, root)}
    for shot, build in builders.items():
        IMPORTED.clear()
        ops = build(meshes)
        with open(os.path.join(work, f"{shot}.json"), "w") as f:
            json.dump(ops, f, indent=1)


if __name__ == "__main__":
    main()
