# UI shots

Eight fixed screen states, captured every round at 1512 x 960 logical and scored against the
Blender reference capture they are paired with. The specs they measure are in
[UX-AUDIT.md](UX-AUDIT.md), section C. The list does not change between rounds; when a feature
is not built yet, capture the closest current state and mark the shot "not yet built" so the
gap stays visible.

## The shots

| Shot | Supersolid state | Blender pair | Proposed scenario | Proxy today |
| --- | --- | --- | --- | --- |
| U1 | Default workspace | `cook/refs/ui/B01-default.png` | `shot-u1-default` | `current/workspace.png` |
| U2 | Edit mode with a modifier stack and a loop cut preview | `cook/refs/ui/B02-edit-modifiers.png` | `shot-u2-edit-modifiers` | `current/edit-mode.png` |
| U3 | Material tab and Nodes dock | `cook/refs/ui/B03-shading-nodes.png` | `shot-u3-material-nodes` | `current/material-preview.png` |
| U4 | Rendered five-sphere scene with the Render tab | `cook/refs/ui/B04-cycles-viewport.png` | `shot-u4-render` | `current/rendered-mode.png`, `current/render-tab.png` |
| U5 | Keyed cube in the Timeline dock, recording on | `cook/refs/ui/B05-animation-dopesheet.png` | `shot-u5-timeline` | not yet built |
| U6 | UV split in Edit mode | `cook/refs/ui/B06-uv-editing.png` | `shot-u6-uv` | not yet built |
| U7 | Sculpt mode with the brush ring | `cook/refs/ui/B07-sculpt.png` | `shot-u7-sculpt` | not yet built |
| U8 | Code dock split with the Agent log | `cook/refs/ui/B08-scripting.png` | `shot-u8-code-agent` | `current/shader-editor.png` (captures blank today) |

Proxy paths are relative to `cook/refs/ui/`. Scenario names are proposals: they need entries in
`crates/supersolid-app/src/capture.rs`, which this design pass does not edit.

### U1. Default workspace (pair: B01)

Setup
- Startup "Studio study" scene, Bracket selected, Object mode, Solid shading.
- Inspector on the Object tab. Dock collapsed to its 32 px tab strip.
- No overlay open, no tool running, status bar showing the default Object mode hints.

Must be visible
- Title bar with four modes (Object, Edit, Sculpt, Draw) and a neutral Export button.
- Outliner with the World row and "Key light" as a real area light with "900 W".
- Inspector tabs above the object header. Units inside fields ("0.35 m", "24°").
- Part history shown once (in the inspector), with no index numbers.

Compare with B01 on
- Can a new user tell what is selected and where to change it within 3 seconds?
- Count of visible controls (B01 shows 11 workspace tabs and three toolbars).
- Accent usage: one meaning only.

### U2. Edit mode with a modifier stack (pair: B02)

Setup
- A mesh "Cube" (2 m) at the origin with Subdivision (level 2), Mirror (X) and Bevel
  (0.08 m, 3 segments), the same stack as B02. Bevel row expanded.
- Edit mode, edge select. Loop cut (⌘R) in its hover phase on a vertical ring with 2 cuts:
  dashed preview, "2 cuts" pointer pill, HUD bar at bottom center.

Must be visible
- Every modifier name in full (B02 truncates to "Su…" and "Mi…").
- Value summaries on collapsed rows. Rollback marker absent (whole stack shown).
- HUD bar with Cuts, Slide, Even E, Flip F, Smoothness and Done; status bar key hints.

Compare with B02 on
- Stack legibility at 304 px sidebar width against Blender's Properties editor.
- Blender shows no tool here; score the HUD on its own against rule D3 and D4.

### U3. Material tab and Nodes dock (pair: B03)

Setup
- Sphere selected, material "Jade": Noise texture (scale 8) into Color ramp into base color,
  coat weight 0.4. The same graph as B03.
- Material preview shading. Inspector on the Material tab. Nodes dock open at 320 px with
  previews on.

Must be visible
- Preview ball, presets (no cream "Light" swatch), Essentials, the Coat lobe expanded,
  weight 0 lobes dimmed and collapsed.
- Base color row replaced by the "Color ramp ›" chip with a filled Color socket dot.
- Four nodes (Noise texture, Color ramp, OpenPBR Surface, Material Output) with category
  stripes, preview thumbnails and typed link colors.

Compare with B03 on
- Space given to the graph versus panels that do not serve the task (B03 spends about a
  quarter of the screen on a file browser and image editor).
- How many rows a user reads to find coat roughness (Principled BSDF lists every input).

### U4. Rendered spheres with the Render tab (pair: B04)

Setup
- Scene "Spheres", built like `build_spheres` in `cook/refs/blender_capture.py`:
  - Five spheres: Red plastic, Gold, Glass (transmission 1), Car paint (coat 1),
    Velvet (fuzz 1).
  - Floor, area light "Key" at 900 W, world color (0.32, 0.34, 0.38) at strength 0.6.
  - Camera at (0, −9.5, 3.4), pitched 73°, 45 mm.
- Rendered shading from the camera, Final preset, accumulated to at least 128 samples and
  denoised. Inspector on the Render tab. Key light selected in the outliner.

Must be visible
- Render tab scene header, Render image button, quality presets, samples, clamp, view
  transform (AgX), output summary.
- Outliner light row with tinted glyph and "900 W"; area light outline gizmo in the viewport.

Compare with B04 on
- Material plausibility side by side (glass, gold, coat, fuzz) at matched exposure.
- Whether render settings are reachable without changing the viewport mode.

### U5. Animation timeline (pair: B05)

Setup
- Cube keyed like B05: location and rotation at frames 1, 24, 48, 72, 100; scale at 1, 60,
  100. Range 1 to 120, playhead on 36.
- Timeline dock open at 220 px, Cube expanded to Location, Rotation, Scale. Record on.
- Inspector on the Object tab so the Transform field diamonds are in view.

Must be visible
- Transport row with the filled record button; the danger dock border, viewport inset border
  and "Recording keys" pill.
- Key shapes for interpolation, a hold bar, the playhead tab reading 36.
- Field diamonds in Transform: hollow for animated, filled accent on a keyed frame.

Compare with B05 on
- Whether recording state is obvious at a glance (B05 shows a small button).
- Row height and key legibility against Blender's dope sheet.

### U6. UV editor (pair: B06)

Setup
- Cube in Edit mode, all faces selected, seams in a cross layout, unwrapped (Angle based).
- UV split open at 45/55 with the checker, sync selection on.

Must be visible
- Islands with tints, red seams in both views, UV toolbar, footer stats ("6 islands · …
  coverage · stretch · px/m").
- The 3D view still fills more than half the viewport.

Compare with B06 on
- Steps from Object mode to this state (Blender needs a workspace switch).
- Selection sync clarity: selected faces match in both views.

### U7. Sculpt (pair: B07)

Setup
- Ico sphere "Clay", subdivision level 6, with the same bumps as B07. Sculpt mode, Draw brush.
- Pointer over the sphere so the radius ring, falloff ring and "48 px" label show. X symmetry
  on.

Must be visible
- Brush rail with ten brushes and More; sculpt bar with Radius, Strength, Add or Subtract,
  Symmetry, Falloff, Stabilize, Detail and Remesh.
- No permanent asset shelf.

Compare with B07 on
- Viewport area left for the model (B07 spends about 100 px on its asset shelf).
- Settings density in the bar against Blender's header.

### U8. Code and Agent (pair: B08)

Setup
- Sphere with a custom WGSL surface. Dock split: Code on the left, Agent on the right.
- The code contains one deliberate error, so the editor shows a squiggle, a Problems entry
  and "Showing last working version".
- Agent log with one run of four calls from WebMCP, one of them "needs approval". Status bar
  shows "Agent · 3 changes".

Must be visible
- Status pill, Live apply toggle, Problems and Parameters columns.
- Run header with Revert run, entry rows with source chips, object chips and result chips.
- The viewport still showing the scene above the dock.

Compare with B08 on
- Can a user tell which call changed which object (B08's Info log lists operator calls as
  plain text)?
- Error location and next step in the code editor.

## Scoring

Score each shot and its Blender pair from 1 to 5 on six criteria. Two reviewers score
independently; use the lower score when they differ by more than one.

| Criterion | 1 | 3 | 5 |
| --- | --- | --- | --- |
| Legibility | Labels truncated or too small to read at 100% | Readable with effort | Every label and value reads at a glance |
| Hierarchy | No clear first read | Main element findable | The task's main element reads first, secondary recedes |
| Density fit | Crowded or wasteful for the task | Acceptable | Space goes to the work; controls are where the task needs them |
| Affordance | Controls look inert | Most controls look interactive | Every control shows how to use it (drag, click, type) |
| State visibility | Modes or toggles invisible | Visible on inspection | Every non-default state is a labelled chip or pill |
| Consistency | Each panel invents its own look | Minor drift | Same row anatomy, field, colors and HUD grammar everywhere |

A shot passes when every criterion scores at least as high as its Blender pair, the mean is
4.0 or more, and every objective check below holds. A shot may never score lower than it did
in the previous round on any criterion.

## Objective checks (every shot)

1. The PNG is 3024 x 1920 (1512 x 960 logical at 2x). If the display clamps the window, the
   harness logs the actual size and the shot is marked "short window".
2. No primary label is truncated: object names, tab titles, modifier names, node titles.
3. No overlay is captured mid-animation: cards are fully opaque, scrims settled.
4. The status bar text matches the state shown; no message left over from another scenario.
5. Body text contrast is at least 4.5:1 against its surface; icons and faint text at least
   3:1.
6. At most one accent-filled button is visible.
7. At least 60% of the viewport is not covered by floating UI.
8. None of the banned styling appears: eyebrow labels, monospace uppercase labels, purple
   gradients or purple accents, beige or cream surfaces, decorative counters such as 01 or
   02, glowing orbs, decorative particles, em dashes.

## Running a round

Supersolid (after the scenarios exist in `capture.rs`):

```sh
./target/debug/supersolid --ui-capture cook/refs/ui/rounds/<round> \
  shot-u1-default shot-u2-edit-modifiers shot-u3-material-nodes shot-u4-render \
  shot-u5-timeline shot-u6-uv shot-u7-sculpt shot-u8-code-agent
```

Until then, capture the proxies listed above (`--ui-capture DIR workspace edit-mode …`) and
mark unbuilt shots.

Blender references only need refreshing when Blender is upgraded. Run one process per state,
as documented at the top of `cook/refs/blender_capture.py`:

```sh
for s in B01 B02 B03 B04 B05 B06 B07 B08; do
  BLENDER_CAPTURE_ONLY=$s /Applications/Blender.app/Contents/MacOS/Blender \
    --factory-startup --window-geometry 0 0 1512 960 --python cook/refs/blender_capture.py
done
```

## Harness requirements

- Wait MOTION_BASE (150 ms) plus two frames after opening any overlay, or disable motion in
  capture mode. Today nine overlay scenarios capture blank (see UX-AUDIT B9).
- Apply the theme to the viewport in the same frame as the chrome before capturing.
- Clear transient status messages between scenarios.
- Log the actual window size with each PNG. To get a true 960 px height, capture on a display
  with at least 1000 logical px of usable height, or on Linux under a virtual X server at
  1512 x 960 with Mesa Vulkan, as the render smoke tests already do.
- Blender captures at 1512 x 856 and Supersolid at 1512 x 884 on the current machine. Compare
  pairs at the same scale and note the height difference in the score sheet.
