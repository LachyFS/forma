# Supersolid patch: gpui_platform_apple 0.3.0

This directory is the crates.io release `gpui_platform_apple 0.3.0`
(Apache-2.0, <https://github.com/zed-industries/gpui>), copied from the
registry and used through `[patch.crates-io]` in the workspace `Cargo.toml`.
GPUI draws with this crate on macOS.

It has two additions.

`Window::paint_surface` accepts pixel buffers in
`kCVPixelFormatType_32BGRA` as well as the video format it was written for.
BGRA pixels are sampled as they are, with alpha ignored
(`bgra_surface_fragment` in `src/shaders.metal`, `draw_surfaces` in
`src/metal_renderer.rs`). The viewport renderer draws into such a buffer on
the GPU and GPUI composites it, so a frame is never read back to the CPU,
swizzled and uploaded again (15 MB each way at 2360 x 1600), and it keeps its
exact colours, which 4:2:0 video chroma would blur.

Buffers in the original format are drawn as published.

`src/driven.rs` is for `supersolid --drive` (docs/DRIVING.md), where the window
is not on the screen and Metal gives it no drawables. After `driven::begin()`
every frame goes into a texture of its own, with the time it was drawn and the
time the GPU finished it, and `driven::painted()` tells which characters, icons,
boxes and pictures the last frame has and where. A few lines in
`src/metal_renderer.rs`, `src/metal_atlas.rs` and `src/text_system.rs` hand it
what it needs. Without `begin()` they do nothing.

To verify:

```sh
diff -r ~/.cargo/registry/src/index.crates.io-*/gpui_platform_apple-0.3.0 vendor/gpui_platform_apple
```

Expected output: hunks in `src/metal_renderer.rs`, `src/metal_atlas.rs`,
`src/text_system.rs` and `src/shaders.metal`, and `Only in` lines for
`.cargo-ok`, `.cargo_vcs_info.json`, `Cargo.lock`, `src/driven.rs` and this
file.

Drop the first addition if GPUI accepts BGRA surfaces itself, and the second if
it can draw a hidden window and name what it paints.
