//! `--ui-capture` states for the modelling work (docs/design/SHOTS-UI.md):
//! U2 (Edit mode with a modifier stack and a loop cut preview) and U6 (the
//! UV split), plus a few review states for the menus and HUDs.
use super::ModelCommand;
use super::menus::{EditMenu, MenuState};
use super::tool::ToolKind;
use crate::app::{Command, EditMode, Studio};
use crate::capture::{Scenario, select_hero};
use glam::{Vec2, Vec3};
use gpui::{Context, Window};
use std::cell::RefCell;
use std::collections::BTreeSet;
use supersolid_core::modifiers::{
    BevelLimitMethod, BevelModifier, MirrorModifier, SubdivisionModifier,
};
use supersolid_core::{Camera, Modifier, ModifierKind, Primitive, Scene, UnwrapOptions};

thread_local! {
    static SAVED: RefCell<Option<Scene>> = const { RefCell::new(None) };
}

/// Replace the scene with one 2 m cube named "Cube", selected.
fn cube_scene(s: &mut Studio, cx: &mut Context<Studio>) -> u64 {
    SAVED.with(|saved| *saved.borrow_mut() = Some(s.scene.clone()));
    let ids: Vec<u64> = s.scene.objects.iter().map(|o| o.id).collect();
    s.select_objects(Default::default(), None);
    for id in ids {
        s.scene.remove(id);
    }
    let id = s.scene.add(Primitive::Cube);
    if let Some(object) = s.scene.object_mut(id) {
        object.name = "Cube".into();
    }
    s.scene.camera = Camera {
        target: Vec3::ZERO,
        yaw: 0.62,
        pitch: 0.42,
        distance: 7.4,
        ..Camera::default()
    };
    s.select_objects([id].into_iter().collect(), Some(id));
    s.invalidate(true, cx);
    id
}

/// Subdivision (level 2), Mirror (X) and Bevel (0.08 m, 3 segments): B02's
/// stack.
fn b02_stack(s: &mut Studio, id: u64) {
    let modifiers = [
        ModifierKind::Subdivision(SubdivisionModifier {
            levels: 2,
            render_levels: 2,
            ..Default::default()
        }),
        ModifierKind::Mirror(MirrorModifier::default()),
        ModifierKind::Bevel(BevelModifier {
            width: 0.08,
            segments: 3,
            limit_method: BevelLimitMethod::Angle,
            angle_limit: 30f32.to_radians(),
            ..Default::default()
        }),
    ];
    for kind in modifiers {
        let _ = s.scene.add_modifier(id, Modifier::new(kind));
    }
}

fn leave(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    s.execute(Command::Model(ModelCommand::ToolCancel), w, cx);
    s.model.menu = None;
    s.model.uv = Default::default();
    s.model.modifiers.expanded.clear();
    s.model.modifiers.width_drag = None;
    s.model.params = Default::default();
    s.model.last = None;
    s.execute(Command::SetEditMode(EditMode::Object), w, cx);
    if let Some(scene) = SAVED.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
        s.dirty = false;
        s.history = Default::default();
    }
    s.status.clear();
    s.panels.scroll_inspector_to(0.);
    select_hero(s, cx);
    s.invalidate(true, cx);
}

/// The screen point a third of the way along the cage edge that runs along
/// X across the top front of the cube: hovering it previews vertical loops.
fn top_front_edge_point(s: &Studio) -> Option<Vec2> {
    let cage = s.selected_cage()?;
    let world = |i: u32| {
        cage.world_transform
            .transform_point3(cage.mesh.positions[i as usize])
    };
    let [a, b] = cage
        .mesh
        .edges()
        .into_iter()
        .filter(|[a, b]| (world(*b) - world(*a)).normalize().dot(Vec3::X).abs() > 0.99)
        .max_by(|e, f| {
            let score = |[a, b]: &[u32; 2]| {
                let mid = (world(*a) + world(*b)) * 0.5;
                mid.y + mid.z
            };
            score(e).total_cmp(&score(f))
        })?;
    s.world_to_screen(world(a).lerp(world(b), 0.36))
}

fn u2(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    let id = cube_scene(s, cx);
    b02_stack(s, id);
    s.model.modifiers.expanded.insert((id, 2));
    s.execute(Command::SetEditMode(EditMode::Edge), w, cx);
    s.reveal_modifier(0, w, cx);
    s.model.params.cuts = 2;
    s.invalidate(true, cx);
    s.execute(Command::Model(ModelCommand::Tool(ToolKind::LoopCut)), w, cx);
    if let Some(point) = top_front_edge_point(s) {
        s.last_mouse = point;
        s.tool_pointer(point, cx);
    }
    s.status.clear();
    cx.notify();
}

/// Seams that unfold a cube into a cross: the four vertical edges and three
/// bottom edges, leaving the top hinged to every side and the bottom to the
/// front.
fn cross_seams(mesh: &supersolid_core::Mesh) -> BTreeSet<[u32; 2]> {
    let p = |i: u32| mesh.positions[i as usize];
    mesh.edges()
        .into_iter()
        .filter(|[a, b]| {
            let (pa, pb) = (p(*a), p(*b));
            let vertical = (pa.y - pb.y).abs() > 1.0e-4;
            let bottom = pa.y < 0. && pb.y < 0.;
            let bottom_front = bottom && pa.z > 0. && pb.z > 0.;
            vertical || (bottom && !bottom_front)
        })
        .collect()
}

fn u6(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    let id = cube_scene(s, cx);
    if let Some(mesh) = s.scene.object_mesh_mut(id) {
        mesh.attributes.seams = cross_seams(mesh);
        let _ = mesh.unwrap(&BTreeSet::new(), &UnwrapOptions::default());
    }
    s.scene.camera = Camera {
        target: Vec3::ZERO,
        yaw: 0.62,
        pitch: 0.48,
        distance: 6.4,
        ..Camera::default()
    };
    s.execute(Command::SetEditMode(EditMode::Face), w, cx);
    // The top and front faces, so the canvas shows selected and unselected
    // islands side by side.
    if let Some(mesh) = s.scene.object_mesh(id) {
        let faces = (0..mesh.faces.len())
            .filter(|face| {
                let vertices = &mesh.faces[*face];
                let center = vertices
                    .iter()
                    .map(|v| mesh.positions[*v as usize])
                    .sum::<Vec3>()
                    / vertices.len().max(1) as f32;
                center.y > 0.4 || center.z > 0.4
            })
            .map(supersolid_core::MeshElement::Face)
            .collect();
        // The pointer rests on the right face in the canvas, so its outline
        // shows where it sits on the cube.
        let right = (0..mesh.faces.len()).find(|face| {
            mesh.faces[*face]
                .iter()
                .all(|v| mesh.positions[*v as usize].x > 0.4)
        });
        s.set_components(faces);
        s.model.uv.hover = right;
    }
    s.model.uv.open = true;
    s.model.uv.checker = true;
    s.model.uv.sync = true;
    s.invalidate(true, cx);
    s.status.clear();
    cx.notify();
}

fn add_modifier_menu(s: &mut Studio, _: &mut Window, cx: &mut Context<Studio>) {
    let id = cube_scene(s, cx);
    b02_stack(s, id);
    let width = f32::from(s.bounds.get().size.width);
    s.model.modifiers.recent = vec![
        crate::ui::modifiers::ModifierType::Bevel,
        crate::ui::modifiers::ModifierType::Subdivision,
    ];
    s.model.menu = Some(MenuState {
        kind: EditMenu::AddModifier,
        anchor: Vec2::new(width + 240., 196.),
        index: 1,
        query: String::new(),
    });
    s.invalidate(true, cx);
    cx.notify();
}

fn merge_menu(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    let id = cube_scene(s, cx);
    let _ = id;
    s.execute(Command::SetEditMode(EditMode::Vertex), w, cx);
    s.execute(Command::SelectAll, w, cx);
    let bounds = s.bounds.get();
    s.model.menu = Some(MenuState {
        kind: EditMenu::Merge,
        anchor: Vec2::new(
            f32::from(bounds.origin.x) + f32::from(bounds.size.width) * 0.55,
            f32::from(bounds.origin.y) + f32::from(bounds.size.height) * 0.45,
        ),
        index: 0,
        query: String::new(),
    });
    cx.notify();
}

fn bevel_tool(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) {
    let id = cube_scene(s, cx);
    let _ = id;
    s.execute(Command::SetEditMode(EditMode::Edge), w, cx);
    s.execute(Command::SelectAll, w, cx);
    s.execute(Command::Model(ModelCommand::Tool(ToolKind::Bevel)), w, cx);
    s.model_command(ModelCommand::ToolDone, w, cx);
    s.status.clear();
    cx.notify();
}

/// Save one capture. With `--features offscreen-capture` GPUI renders its last
/// scene into a texture, which works while the screen is locked; otherwise
/// `compositor` reads the window as the user sees it.
#[cfg(not(all(target_os = "linux", feature = "offscreen-capture")))]
pub(crate) fn save_window(
    s: &Studio,
    window: &Window,
    path: &std::path::Path,
    compositor: fn(&Studio, &Window, &std::path::Path) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    #[cfg(feature = "offscreen-capture")]
    {
        let _ = (s, compositor);
        window.render_to_image()?.save(path)?;
        Ok(())
    }
    #[cfg(not(feature = "offscreen-capture"))]
    compositor(s, window, path)
}

pub(crate) fn scenarios() -> Vec<Scenario> {
    vec![
        Scenario {
            name: "shot-u2-edit-modifiers",
            enter: u2,
            leave,
        },
        Scenario {
            name: "shot-u6-uv",
            enter: u6,
            leave,
        },
        Scenario {
            name: "edit-add-modifier",
            enter: add_modifier_menu,
            leave,
        },
        Scenario {
            name: "edit-merge-menu",
            enter: merge_menu,
            leave,
        },
        Scenario {
            name: "edit-bevel-adjust",
            enter: bevel_tool,
            leave,
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::cross_seams;
    use std::collections::BTreeSet;
    use supersolid_core::{Mesh, Primitive, UnwrapOptions};

    #[test]
    fn cross_seams_unfold_the_cube_into_one_island() {
        let mut mesh = Mesh::primitive(Primitive::Cube);
        let seams = cross_seams(&mesh);
        assert_eq!(seams.len(), 7);
        mesh.attributes.seams = seams;
        mesh.unwrap(&BTreeSet::new(), &UnwrapOptions::default())
            .unwrap();
        assert_eq!(mesh.uv_islands(&BTreeSet::new(), 0).len(), 1);
    }
}
