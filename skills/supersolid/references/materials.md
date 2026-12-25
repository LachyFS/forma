# Materials

A mesh or part object has one or more material slots, and each face uses
one of them (see [Material slots](#material-slots)). Edit slot 0's material
with `solid material <file> <obj> [--preset NAME] key=value...` or
`solid set <file> <obj> material.key=value`, and another slot's with
`solid material <file> <obj> --slot N key=value...`. Several objects can
share a material; `--single-user` gives one object its own copy first.

The material is an OpenPBR Surface 1.1. `solid schema material` prints
every field with its type, default and enum values, from the code. `set`
writes any field the schema lists and rejects anything else with the list
of known fields.

## Fields

| Field | Default | Meaning |
| --- | --- | --- |
| `shader` | `pbr` | `pbr` (OpenPBR), `glass` (same as `transmission_weight` 1) or `custom` (runs `custom_code`). |
| `base_weight`, `base_color` | 1, (0.48, 0.53, 0.59) | Diffuse albedo for dielectrics; F0 for metals. |
| `base_metalness` | 0 | 0 dielectric, 1 metal (F82-tint Schlick). |
| `base_diffuse_roughness` | 0 | 0 Lambert, up to 1 for flat, dusty Oren-Nayar diffuse. |
| `specular_weight`, `specular_color` | 1, white | Dielectric reflectance scale; edge tint (F82) for metals. |
| `specular_roughness` | 0.36 | GGX roughness (alpha = roughness²). |
| `specular_roughness_anisotropy` | 0 | 0 to 1; stretches the highlight along the tangent. |
| `specular_ior` | 1.5 | Dielectric reflectance and refraction. |
| `transmission_weight`, `transmission_color` | 0, white | Glass. The colour is reached at `transmission_depth`, or tints each crossing when the depth is 0. |
| `transmission_depth` | 0 | Metres. Above 0, the interior is a medium. |
| `transmission_scatter`, `transmission_scatter_anisotropy` | black, 0 | Scattering colour of the medium (fog, milky glass) and its Henyey-Greenstein g. |
| `transmission_dispersion_scale`, `transmission_dispersion_abbe_number` | 0, 20 | Dispersion: scale 1 uses the Abbe number as given. |
| `subsurface_weight`, `subsurface_color` | 0, 0.8 | Subsurface scattering (random walk). |
| `subsurface_radius`, `subsurface_radius_scale` | 1, (1, 0.5, 0.25) | Mean free path in metres and its per-channel scale. |
| `subsurface_scatter_anisotropy` | 0 | Henyey-Greenstein g inside. |
| `coat_weight`, `coat_color` | 0, white | Clear coat on top of everything; the colour tints what is under it. |
| `coat_roughness`, `coat_roughness_anisotropy`, `coat_ior` | 0, 0, 1.6 | |
| `coat_darkening` | 1 | Darkening of the base by light trapped under the coat. |
| `fuzz_weight`, `fuzz_color`, `fuzz_roughness` | 0, white, 0.5 | Sheen (velvet, dust). |
| `thin_film_weight`, `thin_film_thickness`, `thin_film_ior` | 0, 0.5 µm, 1.4 | Iridescence (soap, oil). |
| `emission_luminance`, `emission_color` | 0, white | Emitted radiance is luminance × colour, linear. |
| `geometry_opacity` | 1 | Cut-out transparency. |
| `geometry_thin_walled` | false | A thin shell with no interior (bubbles, leaves, paper). |
| `geometry_tangent_rotation` | 0 | Radians; turns the anisotropy direction. |
| `normal_strength`, `mapping`, `texture_scale`, `texture_offset`, `textures` | | Image textures and their generated coordinates. Images are loaded in the app; the CLI cannot add them. |
| `custom_code`, `custom_language` | | The custom shader source (Metal or WGSL). |

Colour input: a JSON array is linear RGB; a `"#rrggbb"` string is sRGB and
is converted to linear (so `#808080` becomes about 0.216). One number fills
all three channels.

Input aliases: `metallic`, `roughness` and `ior` write `base_metalness`,
`specular_roughness` and `specular_ior`; `emission` (an RGB radiance) writes
`emission_luminance` (its largest channel) and `emission_color` (the
normalized colour). Output always uses the OpenPBR names.

## Presets

`solid presets` lists them with descriptions; `solid presets --json`
lists their values. A preset resets the material to the defaults above and
then applies its values, except that a `custom` shader keeps its code. Old
names still work: `glass` is `clear-glass`, `crystal` is
`dispersive-crystal`, `paint` is `car-paint`.

The 14 OpenPBR presets:

| Preset | Key values |
| --- | --- |
| `gold`, `copper` | metal; F0 `base_color` and F82 `specular_color` from measured n, k; roughness 0.18, 0.22 |
| `brushed-aluminum` | metal, roughness 0.35, anisotropy 0.85 |
| `car-paint` | red base, metalness 0.75, under a coat (roughness 0.03, IOR 1.5) |
| `clear-glass` | transmission 1, roughness 0, IOR 1.5 |
| `dispersive-crystal` | transmission 1, IOR 1.75, dispersion scale 1, Abbe 20 |
| `jade`, `wax`, `skin` | subsurface 1 with radii 0.25, 0.15, 0.05 m |
| `velvet` | dark red base, fuzz 1 (pink), specular weight 0.2 |
| `soap-bubble` | thin-walled transmission, thin film 380 nm at IOR 1.33 |
| `oil-slick` | near-black base, thin film 420 nm at IOR 1.5 |
| `rubber` | 0.035 base, diffuse roughness 0.5, specular roughness 0.62 |
| `ceramic` | warm white base, diffuse roughness 0.3, under a coat (roughness 0.04) |

The classic presets: `default`, `matte-white`, `white-plastic`,
`red-plastic`, `black-plastic`, `clay`, `concrete`, `wood`, `silver`,
`brass`, `aluminium`, `steel`, `chrome`, `titanium`, `frosted-glass`,
`water`, `diamond` (Abbe 55) and `emitter` (emission 10).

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

**Metals** use `base_metalness: 1` and their F0 as `base_color` (linear):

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

Values between 0 and 1 for `base_metalness` are for blends (dust on metal, edge
wear). Renderers disagree on them: Supersolid darkens the diffuse part of a
partly metallic surface more than Cycles does (about 5% darker at 0.5).

**IOR**: water 1.33, ice 1.31, acrylic 1.49, glass 1.5 to 1.52,
polycarbonate 1.58, sapphire 1.77, diamond 2.42. Most plastics and paints
are about 1.45 to 1.5; leave `specular_ior` at 1.5 for opaque dielectrics.

**Roughness**: mirror chrome 0.02 to 0.05, polished metal 0.1 to 0.2,
glazed ceramic and glossy paint 0.1 to 0.25, brushed or machined metal 0.25
to 0.45, satin plastic 0.35 to 0.5, matte plastic 0.5 to 0.7, rubber 0.8 to
0.9, chalk, clay and unglazed stone 0.9 to 1.

**Emission** (`emission_luminance` × `emission_color`) is linear radiance,
added to the image directly. At exposure 0
the tone curve maps 0.2 to about mid grey, 1 to near white (about 90% on
screen), and 3 or more to white. Emitters also light other surfaces, so a
panel at 10 or more is a useful light even though it reads as plain white. How much
light a panel casts grows with its area: a 1 m² panel at 10 is a good key
light for an object a few metres away. For a light of a known power, add a
light object instead (`--light area` with `light.energy` in watts).

## Material slots

Slots count from 0. A new object has one slot and every face is in slot 0.

```sh
solid slot add scene.supersolid Box --preset gold --name Trim   # slot 1, a new material
solid slot assign scene.supersolid Box 1 --faces 3              # face 3 uses slot 1
solid material scene.supersolid Box --slot 1 specular_roughness=0.2
solid slot list scene.supersolid Box                            # material and face count per slot
```

- `slot add --material NAME` reuses an existing material; `slot set <slot>
  NAME` (or `--preset`) swaps the material in a slot for this object only.
- `slot remove <slot>` moves its faces to the slot above; `slot move <slot>
  <to>` reorders and every face keeps its material.
- Face indices come from `solid slot select`, `solid info --json`
  (`slot_faces` counts per slot) or a geometry node selection. A cube's
  faces are 0 -Z, 1 +Z, 2 -Y (bottom), 3 +Y (top), 4 -X, 5 +X.
- Slot add, remove and move apply to every object sharing the mesh (linked
  duplicates); the material in a slot is per object.
- Edit tools and modifiers keep each face's slot; Boolean keeps each
  operand's slot numbers. In geometry nodes, `set_material
  material=NAME` assigns its selected faces (see `geometry-nodes.md`).
- glTF primitives, OBJ `usemtl` groups and the Blender bridge all carry
  slots, both ways.

## Glass

`transmission_weight: 1` (or the `clear-glass`, `frosted-glass`, `water`,
`diamond`, `dispersive-crystal` presets). Use closed meshes. With
`transmission_depth` 0, `transmission_color` tints each interface the ray
crosses, so keep it close to white; with a depth, it is the colour reached
after that distance inside (Beer-Lambert), which is the better way to make
coloured glass. Roughness above 0 gives frosted glass. Glass needs many
samples to converge (512 and up).

A box with `transmission_weight` 1, `specular_ior` 1.01, a
`transmission_depth` and a `transmission_scatter` colour is a fog or smoke
volume. Volumes are noisy in Supersolid: it does not sample lights at
scatter events, so beams from small lights take many samples.
