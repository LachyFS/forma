Supersolid 0.3.0 is the first release under the new name: Forma is now Supersolid. It adds CAD parts, a full set of mesh tools, a new renderer, a version that runs in the browser and a command line tool.

Your projects, theme and update settings carry over. `.forma` files still open, and new projects save as `.supersolid`.

**CAD parts**

- Draw sketches on the ground or on any flat face, then extrude or revolve them. Push and pull faces, chamfer edges, and join, cut or intersect bodies.
- Every step stays on a timeline. Change a value, suppress a step or roll back, and the part follows. Pockets, holes and chamfers move with the face they are on.
- Import and export STEP. Convert between parts and editable meshes. Parts and meshes share one scene.

**Meshes, materials and animation**

- More than 30 edit tools, among them loop cut, knife, bevel, bridge, spin and proportional editing, plus 16 modifiers and geometry nodes.
- Sculpting, UV unwrapping with a UV editor, and keyframe animation with a curve view.
- OpenPBR materials with a node editor, or written as WGSL code that runs in the viewport and in renders.

**Rendering**

- One path tracer on macOS, Windows and Linux with area, spot, point and sun lights, volumes, subsurface scattering, thin film and dispersion.
- Orbiting, dragging and editing large scenes is much quicker. On macOS most hover and tool feedback appears on the next frame. Some drags still take a few frames.

**Files and automation**

- glTF scenes in and out, with materials, lights and animation. OBJ files keep their materials.
- `solid`, a command line tool built from source, edits, renders and exports projects without a window. It also writes 3MF files for 3D printing.
- The whole studio builds for Chrome on WebGPU, with tools that AI agents can call. You build and host it yourself for now.

**Safer with your work**

- Supersolid asks before it closes, quits or replaces a project with unsaved changes. Saving and exporting replace a file only once the new one is complete.
- Damaged or unusual files are reported instead of closing the app.

**Known limits**

- Parts have no fillets yet. Chamfers work on straight edges between flat faces.
- Joining or cutting with spheres and tori usually fails. The step is marked on the timeline and skipped.
- STEP bodies you import cannot be cut or joined until you convert them to a mesh and back.
- Sketches have typed dimensions while you draw, but no constraints. Lengths in the app are in metres; you can type other units, such as `25mm`.

The README has the full list.

**Upgrading from 0.2.1 or later:** use **Updates → Restart to update** once the new version has downloaded, or install the package manually. On macOS the updated app keeps its file name, `Forma.app`. You can rename it in Finder while it is closed.

**Upgrading from 0.2.0 or earlier:** download and install this release once. Later releases can then update from inside the app.

Download the package for your operating system and processor below. `SHA256SUMS` contains SHA-256 checksums for every asset. The `.nupkg` and `update-*.json` files are for the updater.

- **macOS:** Unzip and move `Supersolid.app` to Applications. Choose `macos-arm64` for Apple silicon or `macos-x86_64` for Intel. These builds are ad-hoc signed, not Developer ID signed or notarized; macOS may require approval in System Settings → Privacy & Security.
- **Windows x64:** Run the `.exe` installer. These builds are unsigned and may trigger SmartScreen. A DirectX 12 GPU/driver is required.
- **Linux x86_64:** Make the `.AppImage` executable (`chmod +x Supersolid-*.AppImage`) and run it from a writable location. Built on Ubuntu 24.04; requires glibc 2.39+, desktop runtime libraries, an X11/Wayland session, and a Vulkan GPU/driver. Install the FUSE 2 compatibility library, or launch with `APPIMAGE_EXTRACT_AND_RUN=1` if FUSE is unavailable.

Keep the macOS app bundle intact. See the repository README for controls, platform dependencies, and current limitations.
