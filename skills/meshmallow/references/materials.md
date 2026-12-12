# Materials

A mesh or part object uses one material (its first slot). Edit it with
`mallow material <file> <obj> [--preset NAME] key=value...` or
`mallow set <file> <obj> material.key=value`. Several objects can share a
material; `--single-user` gives one object its own copy first.

The field list below is the current model. It is changing (an OpenPBR
Surface model is in progress), so always check what your build supports:

```sh
mallow schema material     # path, type, default, enum values, from the code
```

`set` writes any field the schema lists, including fields added later, and
rejects anything else with the list of known fields.

## Fields today

| Field | Type | Meaning |
| --- | --- | --- |
| `shader` | `pbr`, `glass`, `custom` | Surface model. `glass` is a rough dielectric that transmits; `custom` runs the material's shader code, written in the app. |
| `base_color` | linear RGB 0..1 | Diffuse albedo for dielectrics; F0 reflectance for metals; tint for glass. |
| `metallic` | 0..1 | 0 dielectric, 1 metal. Use 0 or 1 for real materials (see below). |
| `roughness` | 0..1 | GGX roughness (alpha = roughness²). The renderer clamps to at least 0.025. |
| `ior` | 1.01..3 | Index of refraction: dielectric reflectance and glass refraction. |
| `emission` | linear RGB, ≥ 0 | Emitted radiance. The surface lights the scene in Rendered mode. |
| `normal_strength` | number | Strength of the normal map texture, if any. |
| `mapping`, `texture_scale`, `texture_offset`, `textures` | | Image textures and their generated coordinates. Images are loaded in the app; the CLI cannot add them. |
| `custom_code`, `custom_language` | | The custom shader source (Metal or WGSL). |

Colour input: a JSON array is linear RGB; a `"#rrggbb"` string is sRGB and
is converted to linear (so `#808080` becomes about 0.216). One number fills
all three channels.

Aliases: `base_metalness`, `specular_roughness`, `specular_ior` and
`emission_color` are accepted for `metallic`, `roughness`, `ior` and
`emission` (and the reverse once the model uses the OpenPBR names), so
scripts written for either naming keep working.

If your build has OpenPBR fields (`coat_*`, `fuzz_*`, `thin_film_*`,
`subsurface_*`, `transmission_*`, `specular_*`, `emission_luminance`,
`geometry_opacity`), `set` works on them unchanged and `mallow blender` maps
them to the matching Principled BSDF inputs.

## Presets

`mallow presets` lists them. Metal colours are measured F0 reflectances.

| Preset | Shader | base_color | metallic | roughness | ior | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| `default` | pbr | 0.48, 0.53, 0.59 | 0 | 0.36 | 1.5 | Meshmallow's blue-grey |
| `matte-white` | pbr | 0.8, 0.8, 0.8 | 0 | 0.9 | 1.5 | paint, paper |
| `white-plastic` | pbr | 0.8, 0.8, 0.8 | 0 | 0.3 | 1.5 | |
| `red-plastic` | pbr | 0.6, 0.04, 0.03 | 0 | 0.3 | 1.5 | |
| `black-plastic` | pbr | 0.02, 0.02, 0.02 | 0 | 0.4 | 1.5 | |
| `rubber` | pbr | 0.02, 0.02, 0.02 | 0 | 0.85 | 1.5 | |
| `clay` | pbr | 0.5, 0.25, 0.15 | 0 | 0.95 | 1.5 | terracotta |
| `ceramic` | pbr | 0.85, 0.85, 0.82 | 0 | 0.1 | 1.5 | glazed |
| `concrete` | pbr | 0.42, 0.41, 0.39 | 0 | 0.9 | 1.5 | |
| `wood` | pbr | 0.36, 0.2, 0.09 | 0 | 0.6 | 1.5 | untextured oak tone |
| `gold` | pbr | 1.0, 0.766, 0.336 | 1 | 0.2 | | |
| `silver` | pbr | 0.972, 0.96, 0.915 | 1 | 0.15 | | |
| `copper` | pbr | 0.955, 0.638, 0.538 | 1 | 0.25 | | |
| `brass` | pbr | 0.91, 0.778, 0.423 | 1 | 0.3 | | |
| `aluminium` | pbr | 0.913, 0.922, 0.924 | 1 | 0.3 | | machined |
| `steel` | pbr | 0.56, 0.57, 0.58 | 1 | 0.35 | | brushed |
| `chrome` | pbr | 0.55, 0.556, 0.554 | 1 | 0.05 | | mirror |
| `titanium` | pbr | 0.542, 0.497, 0.449 | 1 | 0.3 | | |
| `glass` | glass | 1, 1, 1 | 0 | 0 | 1.5 | window glass |
| `frosted-glass` | glass | 1, 1, 1 | 0 | 0.35 | 1.5 | |
| `water` | glass | 1, 1, 1 | 0 | 0 | 1.33 | |
| `diamond` | glass | 1, 1, 1 | 0 | 0 | 2.42 | |
| `emitter` | pbr | 1, 1, 1 | 0 | 0.5 | 1.5 | emission 10, 10, 10 |

## Real-world values

**Base colour of dielectrics** (linear). Real surfaces sit between about
0.03 and 0.85. Pure 0 or 1 never occurs and makes lighting look wrong.

| Surface | Linear albedo |
| --- | --- |
| Charcoal, black rubber | 0.02 to 0.04 |
| Fresh asphalt | 0.04 to 0.05 |
| Bare soil, dark wood | 0.08 to 0.15 |
| Green grass | 0.10 to 0.20 (green channel highest) |
| Concrete, sand | 0.30 to 0.45 |
| Light wood, skin (average) | 0.35 to 0.55 |
| White paint, paper | 0.70 to 0.85 |
| Fresh snow | 0.80 to 0.90 |

**Metals** use `metallic: 1` and their F0 as `base_color` (linear):

| Metal | base_color |
| --- | --- |
| Silver | 0.972, 0.960, 0.915 |
| Aluminium | 0.913, 0.922, 0.924 |
| Gold | 1.000, 0.766, 0.336 |
| Copper | 0.955, 0.638, 0.538 |
| Brass | 0.910, 0.778, 0.423 |
| Platinum | 0.673, 0.637, 0.585 |
| Nickel | 0.660, 0.609, 0.526 |
| Iron | 0.562, 0.565, 0.578 |
| Chromium | 0.550, 0.556, 0.554 |
| Titanium | 0.542, 0.497, 0.449 |

Values between 0 and 1 for `metallic` are for blends (dust on metal, edge
wear). Renderers disagree on them: Meshmallow darkens the diffuse part of a
partly metallic surface more than Cycles does (about 5% darker at 0.5).

**IOR**: water 1.33, ice 1.31, acrylic 1.49, glass 1.5 to 1.52,
polycarbonate 1.58, sapphire 1.77, diamond 2.42. Most plastics and paints
are about 1.45 to 1.5; leave `ior` at 1.5 for opaque dielectrics.

**Roughness**: mirror chrome 0.02 to 0.05, polished metal 0.1 to 0.2,
glazed ceramic and glossy paint 0.1 to 0.25, brushed or machined metal 0.25
to 0.45, satin plastic 0.35 to 0.5, matte plastic 0.5 to 0.7, rubber 0.8 to
0.9, chalk, clay and unglazed stone 0.9 to 1.

**Emission** is linear radiance, added to the image directly. At exposure 0
the tone curve maps 0.2 to about mid grey, 1 to near white (about 90% on
screen), and 3 or more to white. Emitters also light other surfaces, so a
panel at 10 or more is a useful light even though it reads as plain white. How much
light a panel casts grows with its area: a 1 m² panel at 10 is a good key
light for an object a few metres away. For a light of a known power, add a
light object instead (`--light area` with `light.energy` in watts).

## Glass

`shader: glass` (or the `glass`, `frosted-glass`, `water`, `diamond`
presets). Use closed meshes; the tint (`base_color`) applies at each
interface the ray crosses, so keep it close to white. Roughness above 0 gives
frosted glass. Glass needs many samples to converge (512 and up).
