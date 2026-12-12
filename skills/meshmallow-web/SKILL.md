---
name: meshmallow-web
description: Placeholder for editing a Meshmallow scene open in a web browser through WebMCP tools. The tools do not exist yet; for now use the meshmallow skill and the `mallow` CLI on .mallow files.
---

# Meshmallow in the browser (WebMCP): coming later

Meshmallow's web build does not expose WebMCP tools yet. Until it does, work
on `.mallow` files with the `meshmallow` skill and the `mallow` CLI.

## What is planned

The web build will register one WebMCP tool per scene op, using the same op
vocabulary and JSON shapes as `mallow exec` (defined in
`crates/meshmallow-core/src/ops.rs`, schema from `mallow schema ops`):

| Tool | Does |
| --- | --- |
| `add` | Add a mesh, part, light, camera or empty |
| `set` | Set dotted fields on an object, or `@scene` world, render and view |
| `remove` | Delete an object |
| `duplicate` | Copy an object |
| `rename` | Rename an object |
| `parent` | Parent an object or clear its parent |
| `material` | Apply a preset and material fields |
| `view` | Move or frame the view camera |

`import`, `export` and `render` are file operations and stay CLI-only.

Because the shapes match, an op list that works with
`mallow exec scene.mallow ops.json --dry-run` is the intended input for the
web tools, one op per call. Treat everything on this page as a plan: check
the tools the page actually registers before relying on any of them.
