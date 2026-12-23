# Supersolid application icon

The icon is one solid with two natures: its left half is a hard-edged cube and
its right half a smooth sphere, on the editor's charcoal tile. A supersolid is
matter that is solid and fluid at once, and the app keeps exact CAD parts and
freeform meshes in one scene. It uses an untextured rounded tile, near-white
cube faces, a mint sphere and transparent margins. At 16 pixels the sphere's
shaded rim is dropped.

The canonical vector definition is `scripts/generate-icon.swift`. Regenerate all
outputs with:

```sh
swift scripts/generate-icon.swift
```

The generator uses only macOS CoreGraphics, ImageIO, and `iconutil`. It creates:

- `Supersolid.svg`: editable 1024-unit vector master.
- `Supersolid.png`: 1024-pixel preview with transparency.
- `Supersolid-64.png`: native-size preview.
- `Supersolid.icns`: complete macOS icon family, from 16 to 1024 pixels.

The bundle script refreshes an absent or stale icon and installs it in
`Supersolid.app/Contents/Resources`, with `CFBundleIconFile` in the application plist.
