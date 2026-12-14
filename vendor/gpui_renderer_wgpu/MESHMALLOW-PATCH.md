# Meshmallow patch: gpui_renderer_wgpu 0.3.0

This directory is the crates.io release `gpui_renderer_wgpu 0.3.0`
(Apache-2.0, <https://github.com/zed-industries/gpui>, git sha
`531fd5df2f7fb9c6f8406f885c5254dfa5755ba9` per `.cargo_vcs_info.json`),
copied from the registry and used through `[patch.crates-io]` in the
workspace `Cargo.toml`. GPUI draws with this crate on Linux, Windows and in
the browser; macOS uses GPUI's Metal renderer and never runs it.

Meshmallow's browser build needs three things the published crate does not
offer. All of them are additions: with nothing calling them, the crate
behaves exactly as published.

1. **The window's WebGPU device, shared** (`src/web_sharing.rs`, new, and
   `src/wgpu_context.rs`). In the browser, the context creation asks the
   adapter for the storage buffer sizes and timestamp queries the viewport
   renderer needs (`shared_limits`), then publishes the device and queue
   (`shared_device()`). meshmallow-render renders the viewport on that same
   device, so its frames can be drawn without leaving the GPU. Native builds
   compile none of this.
2. **Atlas images backed by application textures** (`src/web_sharing.rs`,
   `src/wgpu_atlas.rs`). `register_external_image(image_id, texture)`
   makes GPUI draw the `RenderImage` with that id straight from `texture`:
   the atlas gives it a dedicated texture slot that wraps the application's
   texture instead of uploading pixels. The viewport's film texture is
   registered once per size and presented with no copy and no CPU readback.
   wasm only.
3. **Text rasterization options** (`src/text_tuning.rs`, new,
   `src/cosmic_text_system.rs`, `src/wgpu_renderer.rs`). `set_text_tuning`
   turns outline hinting on or off, adds faux-bold weight, and overrides the
   gamma and contrast that the `GPUI_FONTS_*` environment variables
   otherwise set. The browser build uses it so Inter has the weight it has
   through Core Text in the native macOS app. The defaults are upstream's.

4. **Frame capture for `--ui-capture` on Linux** (`src/frame_capture.rs`,
   new, and `src/wgpu_renderer.rs`). `capture_next_frame()` asks the next
   `WgpuRenderer::draw` to render the same scene once more into an
   offscreen texture and send its pixels back. The headless renderer's
   readback moved into `WgpuRendererCore::read_texture` so both share it.
   Linux needs this because Wayland cannot read a window and Xwayland with
   the NVIDIA driver returns stale copies of one. Compiled only with the
   `test-support` feature (Meshmallow's `offscreen-capture`).

`src/gpui_renderer_wgpu.rs` declares the new modules and re-exports their
public items. The registry's `.cargo-ok` marker and the crate's own
`Cargo.lock` (ignored by Cargo for dependencies) were not copied. No new
dependencies.

To verify:

```sh
diff -r ~/.cargo/registry/src/index.crates.io-*/gpui_renderer_wgpu-0.3.0 vendor/gpui_renderer_wgpu
```

Expected output: hunks in the five files named above, `Only in` lines for
`.cargo-ok`, `Cargo.lock`, `src/frame_capture.rs`, `src/text_tuning.rs`,
`src/web_sharing.rs` and this file.

Drop this patch if GPUI gains a supported way to share its WebGPU device and
to draw application textures (upstream `PaintSurface` covers this on macOS
only as of 0.3.0). When upgrading GPUI, re-apply the hunks to the new
release or check that the browser build still presents frames in place
(`node scripts/verify-web.mjs`).
