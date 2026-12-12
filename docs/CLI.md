# `mallow`: the headless CLI

`mallow` (crate `crates/meshmallow-cli`) edits, inspects, renders and
exports `.mallow` scenes without opening the app. It is built for scripts
and AI agents: every command has a `--json` mode, errors are specific and
exit non-zero, and multi-step edits run as transactions. It depends on
`meshmallow-core`, `meshmallow-cad` and `meshmallow-render` only.

```sh
cargo install --path crates/meshmallow-cli      # or: cargo run -p meshmallow-cli -- <args>
mallow new scene.mallow --template studio
mallow add scene.mallow sphere --name Ball --at 0,0.6,0 --size 1.2 --preset gold
mallow render scene.mallow -o scene.png --samples 256
```

The agent skill in `skills/meshmallow/` is the task-oriented guide; its
`references/cli.md` lists every flag. This page covers the design, the
op vocabulary and the Blender bridge.

## Commands

| Command | Does |
| --- | --- |
| `new <file> [--template empty\|studio]` | Create a scene |
| `info <file>` | Objects, hierarchy, materials, lights, cameras, bounds, stats |
| `add <file> <kind> [--name --at --rotate --scale --size --look-at --parent --light --preset] [k=v...]` | Add `cube sphere cylinder torus plane cone part-box part-cylinder part-sphere light camera empty` |
| `set <file> <target> k=v...` | Set dotted fields on an object or on `@scene` |
| `remove`, `duplicate`, `rename`, `parent` | Hierarchy and object edits |
| `material <file> <obj> [--preset] [--single-user] [k=v...]` | Presets and material fields |
| `presets` | List material presets |
| `view <file> [--from --to --yaw --pitch --fov --ortho --frame]` | Move the view camera |
| `import <file> <obj\|stl\|step>` | Add geometry from a file |
| `export <file> <out.obj\|.stl\|.step> [--selected a,b]` | Write visible geometry |
| `render <file> -o out.png [--width --height --samples --mode --camera --backend --denoise]` | Render a PNG and report timing |
| `render <file> -o out/frame_####.png --frames 1-120 [--mp4 out.mp4]` | Render an animation as a PNG sequence (and an MP4); `--frame N` renders one frame |
| `key insert\|delete\|interpolation\|frame\|range\|list <file> ...` | Keyframes, the playhead and the playback range |
| `exec <file> <script.json\|-> [--dry-run]` | Apply a JSON batch as one transaction |
| `blender <file> -o scene.py [--render-out --samples --width --height --camera --world]` | Write a Blender 5 script for a Cycles reference |
| `schema [topic]` | JSON schemas of ops and settable fields |

Exit codes: 0 success, 1 failure, 2 usage. With `--json`, failures print
`{"ok": false, "error": ...}` on stdout (plus `op_index` for `exec`).

## How edits work

The op vocabulary lives in `meshmallow-core` (`src/ops.rs`): serde types
for `add`, `set`, `remove`, `duplicate`, `rename`, `parent`, `material`,
`view` and the animation ops `insert_keyframe`, `delete_keyframe`,
`set_frame`, `set_frame_range` and `set_interpolation` (see
[Animation](#animation)), with `apply(scene, op)` and `apply_batch`. Both the CLI and the
planned WebMCP tools use it. `apply` works on a copy and swaps it in only if
the op succeeded and `Scene::validate` passes, so a failed op never leaves a
half-edited scene.

`set` is generic. For each section (`transform`, `material`, `light`,
`camera`, `empty`, `part`, and on `@scene` `world`, `render`, `view`) it
serializes the current value to JSON, writes the dotted path, deserializes
it back into the Rust type and runs the scene validators. A key that does
not round-trip is rejected with the list of known fields. New fields added
to `Material` or `Light` therefore work in `set`, `schema` and the Blender
bridge with no CLI change.

Parts are regenerated in-process through `meshmallow_cad::worker::handle`
(the same handler the app's worker process runs), so `info`, `render`,
`export` and `blender` always see current tessellations.

`mallow schema` output is generated with `schemars` (behind core's optional
`schema` feature) and by probing each settable type's serde form.

## Rendering

`mallow render` drives `meshmallow_render::Renderer` exactly as the app's
Rendered, Material Preview, Solid and Wireframe modes do, accumulating
samples until the target and writing a PNG (`--denoise` uses Open Image
Denoise). It reports wall time, setup time and GPU milliseconds per sample.

Meshmallow's renderer does not yet light scenes from light objects. So that
lights still work headlessly, `mallow render` adds temporary emissive
stand-ins in Rendered mode, using the same radiance as Blender's lights:

| Light | Stand-in | Radiance |
| --- | --- | --- |
| Point, power P, radius r | sphere of radius r | L = P / (4π² r²) |
| Area, power P, radius r | one-sided disk of radius r (black backing) | L = P / (π · πr²) |
| Sun, irradiance E, angular diameter θ | distant disk subtending θ | L = E / (π sin²(θ/2)) |
| Spot | none (skipped with a note) | |

Very small lights are enlarged until the radiance fits in a 32-bit float,
with a note. The stand-ins are visible to the camera, unlike Blender's
lights by default. `--no-light-proxies` turns them off. When the renderer
supports light objects natively, this code should go.

`--camera NAME` renders through a camera object by converting it to the
view camera: focal length and sensor width give the field of view (sensor
fit to the image's larger side, as Blender's Auto fit), orthographic scale,
clipping. The view camera has no roll, so roll is reported and ignored.

## Animation

A scene carries an `animation` block (`meshmallow_core::animation`): a frame
rate, a playback range, the current frame, and one action per animated
object. An action holds F-curves, one per scalar channel, named by the same
dotted paths `set` uses: `transform.translation.x`, `transform.rotation.y`
(radians), `transform.scale.z`, `visible`, `material.base_color.r`,
`material.specular_roughness`, `light.energy`, `light.color.g`,
`camera.focal_length_mm`, and any other number in those sections. Scenes
without keys serialize exactly as before, and older files load unchanged.

Curves follow Blender's F-curve model, checked against samples exported from
Blender 5 (`animation/blender_fcurves.json`): constant, linear and Bezier
interpolation; the Penner easings (sine, quad, cubic, quart, quint, expo,
circ, back, bounce, elastic) with in, out and in-out; and auto clamped,
auto, vector, aligned and free handles with Blender's handle smoothing.
The presets `smooth`, `linear`, `constant`, `ease-in`, `ease-out`,
`ease-in-out`, `back`, `bounce` and `elastic` pick an interpolation and an
easing in one word.

Evaluation writes animated values into the scene at the current frame, so
`info`, `render`, `export` and `blender` all see the scene as it is at that
frame with no extra step. `set_frame` (or `mallow key frame`) moves the
playhead and re-evaluates. An edit to an animated value holds until the
next frame change unless it is keyed; `set` says so in its output.
Evaluating 1000 animated objects (9 transform curves each) takes about
0.2 ms; `cargo bench -p meshmallow-core --bench animation` measures it.

```sh
mallow key range scene.mallow --start 1 --end 48 --fps 24
mallow key insert scene.mallow Ball --frame 1 transform.translation=-1.5,0.5,0
mallow key insert scene.mallow Ball --frame 24 transform.translation=0,1.6,0 transform.rotation_deg=0,90,45
mallow key insert scene.mallow Ball --frame 48 transform.translation=1.5,0.5,0 --ease ease-in-out
mallow key insert scene.mallow Ball --frame 12 location        # key current values
mallow key interpolation scene.mallow Ball --frames 24 --ease bounce
mallow key delete scene.mallow Ball --frame 12
mallow key list scene.mallow
mallow render scene.mallow --frames 1-48 -o out/frame_####.png --mp4 out/ball.mp4
```

`key insert` takes paths (key the current values) and `path=value` pairs
(set, then key). Group paths expand to their components: `location`,
`rotation`, `scale`, `transform`, `material.base_color`. `rotation_deg`
takes degrees. Keying a rotation unwraps it toward the existing curve, so a
key never spins the long way round.

`render --frames A-B` (or `--frames scene` for the playback range) renders
each frame with one renderer, so the GPU starts once; `#`s in `-o` become
the zero-padded frame number, and without any, `_####` is added before the
extension. `--mp4` then runs ffmpeg (H.264, yuv420p, CRF 18, at the scene's
frame rate). Without ffmpeg on the PATH the PNGs are kept and a note says
so. `--frame N` renders one frame of the animation.

In `exec`, the animation ops are:

| Op | Fields |
| --- | --- |
| `insert_keyframe` | `target`, `frame` (default current), `paths` and/or `values` (`{"transform.translation": [0, 1, 0]}`), `ease`, `interpolation`, `easing`, `handles` |
| `delete_keyframe` | `target`, `frame` (default current) or `all: true`, `paths` |
| `set_frame` | `frame` |
| `set_frame_range` | `start`, `end`, `fps` (each optional) |
| `set_interpolation` | `target`, `paths`, `frames` (default every key), `ease`, `interpolation`, `easing`, `handles` |

`mallow info --json` reports an `animation` block (range, fps, frame, key
frames and each animated object's channels) when the scene has keys.

## Blender bridge

`mallow blender scene.mallow -o scene.py` writes one self-contained Python
file (meshes embedded as zlib and base64) that rebuilds the scene in
Blender 5 and renders it with Cycles:

```sh
mallow blender docs/scenes/v8-engine.mallow -o scene.py
blender -b -P scene.py -- --out ref.png --samples 128
```

Script arguments after `--`: `--out PNG`, `--samples N`, `--width`,
`--height`, `--denoise/--no-denoise`, `--device auto|gpu|cpu`,
`--view-transform NAME`, `--view-exposure STOPS`,
`--show-lights/--no-show-lights`, `--blend FILE`, `--seed N`, `--keep-exr`.
Without `--out` it only builds the scene. It prints
`MALLOW_RESULT {...}` with the render time.

### What is exported

- **Meshes**: every visible mesh and part instance as world-space
  triangles, converted from +Y up to Blender's +Z up ((x, y, z) to
  (x, -z, y)). Shading uses custom split normals equal to the renderer's own
  per-corner normals: angle-weighted face normals within 45 degrees of the
  triangle's normal, computed in mesh space and transformed by the
  inverse-transpose. Degenerate triangles are dropped, as the renderer does.
  Mirrored transforms flip the winding.
- **Materials**: one Principled BSDF per material, filled from the
  material's serialized JSON (table below). Emissive materials sample both
  sides, matching Meshmallow's two-sided emission.
- **Lights**: native Blender lights with the same units. Point and spot:
  watts, `shadow_soft_size` = radius, soft falloff off. Area: watts, disk
  of diameter 2r. Sun: `strength` in W/m², `angle` = the light's angular
  diameter. Spot `spot_size` is the full cone angle, blend 0. Lights shine
  along their local -Y in Meshmallow and local -Z in Blender; the matrix
  converts. Scale is dropped.
- **Camera**: the view camera (`--camera view`, vertical sensor fit, lens
  from the vertical field of view) or a camera object (focal length, sensor
  width with Auto fit, orthographic scale, clipping).
- **World**: the scene's constant colour and strength, or with
  `--world studio` Meshmallow's procedural Studio rig evaluated into an
  equirectangular image (lighting only; the camera sees the dark viewport
  backdrop, as Material Preview does by default).
- **Cycles settings**: GGX (single scatter) everywhere, no light clamping,
  no glossy blur, caustics on, box pixel filter 1 px wide, adaptive sampling
  off, all bounce limits equal to the scene's `render.max_bounces`, GPU when
  available (Metal, OptiX, CUDA, HIP or oneAPI).

### Material mapping

The mapping reads JSON, so OpenPBR Surface fields are used when the
material has them and ignored when it does not.

| Meshmallow / OpenPBR | Principled BSDF |
| --- | --- |
| `base_color` × `base_weight` | Base Color |
| `metallic` / `base_metalness` | Metallic |
| `roughness` / `specular_roughness` | Roughness (clamped to at least 0.025, as the renderer does) |
| `ior` / `specular_ior` | IOR |
| `base_diffuse_roughness` | Diffuse Roughness |
| `specular_weight` | Specular IOR Level = 0.5 × weight |
| `specular_color` | Specular Tint |
| `specular_roughness_anisotropy` | Anisotropic |
| `shader: glass`, `transmission_weight` | Transmission Weight (glass: 1, metallic 0) |
| `transmission_color` (depth 0) | mixed into Base Color |
| `transmission_color` + `transmission_depth` | Volume Absorption: density and colour from Beer-Lambert so transmittance equals the colour at that depth |
| `subsurface_weight`, `_color`, `_radius`, `_radius_scale`, `_scatter_anisotropy` | Subsurface Weight, Base Color mix, Scale, Radius, Anisotropy |
| `coat_weight`, `_color`, `_roughness`, `_ior` | Coat Weight, Tint, Roughness, IOR |
| `fuzz_weight`, `_color`, `_roughness` | Sheen Weight, Tint, Roughness |
| `thin_film_thickness` (µm), `thin_film_ior` | Thin Film Thickness (nm, × 1000), Thin Film IOR |
| `emission` (radiance) | Emission Color = e / max(e), Strength = max(e) |
| `emission_color` × `emission_luminance` | same, luminance treated as linear radiance |
| `geometry_opacity` | Alpha |

Not mapped, each reported as a note when present: coat anisotropy and
darkening, thin-walled geometry, dispersion, transmission scattering,
`thin_film_weight` below 1 (applied as 1), image textures (flat factors are
used), custom shader code (its PBR factors are used), normal maps.

### View transform

Meshmallow's display transform is exposure, then
`x(2.51x + 0.03) / (x(2.43x + 0.59) + 0.14)` (Narkowicz's ACES fit,
without his 0.6 input scale), then the sRGB curve. No stock Blender view
matches it exactly, so by default (`--view-transform meshmallow`) the script
renders a linear EXR, applies that exact curve in NumPy and writes the PNG
itself. The EXR is deleted unless `--keep-exr`.

For a `.blend` or a stock view, the closest is **ACES 1.3 with +1.05 stops**
(`--view-transform "ACES 1.3" --view-exposure 1.05`; saved `.blend` files
use it). Measured with Blender's own OpenColorIO config against the exact
curve, best exposure found by search, mean absolute error in display units
(0 to 1):

| Blender view | Best exposure | Grey ramp error | Saturated colours error | On the spheres render |
| --- | --- | --- | --- | --- |
| exact curve (default) | | 0 | 0 | 0.013 (sampling noise floor) |
| ACES 1.3 | +1.05 | 0.004 | 0.040 | 0.016 |
| Khronos PBR Neutral | +0.75 | 0.022 | 0.047 | 0.026 |
| ACES 2.0 | +1.35 | 0.029 | 0.056 | 0.034 |
| Standard | +0.20 | 0.040 | 0.044 | 0.056 |
| AgX | +0.55 | 0.046 | 0.063 | 0.046 |
| Filmic | +0.30 | 0.049 | 0.056 | 0.038 |

ACES 1.3 tracks grey closely but desaturates bright saturated colours more
than the fitted curve.

### Verification

Run on an Apple M4 Pro with Blender 5.0.1, 1280 × 720, Cycles at 128
samples, comparing `mallow render` with the script's output:

| Scene | Meshmallow | Cycles | Mean abs. difference | Notes |
| --- | --- | --- | --- | --- |
| `docs/scenes/v8-engine.mallow` (world light only) | 128 spp, 0.92 s | 128 spp, 0.96 s | 0.002 overall | Framing identical. Mid-tones on the engine about 7% brighter in Cycles (see below). |
| Material spheres (area + point light, 7 presets, glass) | 512 spp, 7.2 s | 128 spp, 2.1 s | 0.012 (noise) | Image means equal to 0.1%. Highlights, shadows, glass and metals match. |
| Sun + camera object (35 mm, 36 mm sensor) | 512 spp, 5.2 s | 128 spp, 2.9 s | 0.005 | Framing, shadow direction and exposure match. |

Cycles times are its render call after the first run; the first Cycles run
on a machine also compiles Metal kernels (about 70 s here).

Differences that are the renderers, not the bridge:

- **Partly metallic materials.** For `metallic` strictly between 0 and 1,
  Meshmallow scales the diffuse lobe by `(1 - F)` where F uses the
  metal-tinted F0, so the dielectric part is darker than Cycles' linear blend
  of a dielectric and a metal BSDF. A test with spheres at metallic 0, 0.5
  and 1 matched within 0.1% at 0 and 1 and was 5.6% darker in Meshmallow at
  0.5. The V8 uses metallic 0.45 to 0.85, hence its darker mid-tones.
- **Noise.** At equal samples Cycles is much cleaner in these scenes.
  Meshmallow's next-event estimation picks emissive triangles uniformly
  (its light pdf divides by the emitter triangle count), where Cycles uses a
  light tree, so Meshmallow needs several times the samples for the same
  grain.
- **Material Preview is not path traced.** `--world studio` lights Cycles
  with the same Studio rig, but Cycles adds shadows and interreflection that
  Material Preview's one-frame lighting omits, so the preview reads brighter
  and flatter.
- **Light objects.** Blender lights are invisible to the camera by default;
  `mallow render`'s stand-ins are visible. `--show-lights` makes Cycles show
  them too (verified identical in size and position for a point light).
- **Spot lights** render only in Blender.
