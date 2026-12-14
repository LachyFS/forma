# Meshmallow application icon

The icon is a soft marshmallow wrapped in a quad mesh, on the editor's charcoal tile. It uses an
untextured rounded tile, a near-white body, teal mesh lines and transparent margins.
At 16 and 32 pixels the inner mesh is dropped and the outline is heavier.

The canonical vector definition is `scripts/generate-icon.swift`. Regenerate all
outputs with:

```sh
swift scripts/generate-icon.swift
```

The generator uses only macOS CoreGraphics, ImageIO, and `iconutil`. It creates:

- `Meshmallow.svg`: editable 1024-unit vector master.
- `Meshmallow.png`: 1024-pixel preview with transparency.
- `Meshmallow-64.png`: native-size preview.
- `Meshmallow.icns`: complete macOS icon family, from 16 to 1024 pixels.

The bundle script refreshes an absent or stale icon and installs it in
`Meshmallow.app/Contents/Resources`, with `CFBundleIconFile` in the application plist.
