//! The Material page's slot list: the selected object's material slots
//! (Blender's material slots), the active slot the rest of the page edits,
//! and in Edit mode the Assign and Select actions for that slot.
//!
//! Slots and face indices live in the scene (`Scene::material_slots`,
//! `Mesh::face_material`), so adding, removing, moving and assigning are
//! scene edits with one undo step each. Which slot is active is editor
//! state kept per object and clamped to the slot count whenever it is read,
//! so undo and slot removal never leave it dangling.
use super::assets::Icon;
use super::color_picker::{pack, to_srgb};
use super::components::*;
use super::tokens::*;
use crate::app::{Command, EditMode, Studio};
use crate::props::PropCommand;
use crate::theme::Colors;
use crate::ui::commands::CommandInfo;
use gpui::{prelude::*, *};
use std::collections::HashMap;
use supersolid_core::{Material, MeshElement, Scene, edge_key};

/// Editor state of the slot list: the active slot of each object.
#[derive(Default)]
pub(crate) struct SlotUi {
    active: HashMap<u64, usize>,
}

impl SlotUi {
    pub(crate) fn forget_document(&mut self) {
        self.active.clear();
    }
}

/// The material in `slot` of `object`, for editing.
pub(crate) fn slot_material_mut(
    scene: &mut Scene,
    object: u64,
    slot: usize,
) -> Option<&mut Material> {
    let id = *scene.material_slots(object).get(slot)?;
    scene.material_mut(id).map(|data| &mut data.material)
}

impl Studio {
    /// The selected object's active material slot, clamped to its slots.
    pub(crate) fn active_slot(&self) -> usize {
        let Some(id) = self.selected else {
            return 0;
        };
        let count = self.scene.material_slots(id).len();
        let chosen = self.panels.props.slots.active.get(&id).copied();
        chosen.unwrap_or(0).min(count.saturating_sub(1))
    }

    /// The material data block of the active slot: what the Material page,
    /// the colour picker, textures and the node editor edit.
    pub(crate) fn active_material_id(&self) -> Option<u64> {
        self.scene
            .material_slots(self.selected?)
            .get(self.active_slot())
            .copied()
    }

    pub(crate) fn active_material(&self) -> Option<&Material> {
        self.scene
            .material(self.active_material_id()?)
            .map(|data| &data.material)
    }

    pub(crate) fn active_material_mut(&mut self) -> Option<&mut Material> {
        let id = self.active_material_id()?;
        self.scene.material_mut(id).map(|data| &mut data.material)
    }

    fn set_active_slot(&mut self, object: u64, slot: usize) {
        self.panels.props.slots.active.insert(object, slot);
    }
}

/// A slot list action, run through `Studio::execute`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SlotCommand {
    /// Make slot `n` the active slot.
    Activate(usize),
    /// Add a slot with a new material after the last one.
    Add,
    /// Remove the active slot; its faces fall back to the slot above.
    Remove,
    MoveUp,
    MoveDown,
    /// Assign the selected faces to the active slot (Edit mode).
    Assign,
    /// Add the active slot's faces to the selection (Edit mode).
    Select,
}

impl SlotCommand {
    pub(crate) fn info(self) -> CommandInfo {
        use crate::props::explained;
        match self {
            SlotCommand::Activate(_) => explained(
                "Material slot",
                "Edit this slot's material below; Assign and Select use it in Edit mode",
            ),
            SlotCommand::Add => explained(
                "Add material slot",
                "A new slot with its own material, after the last slot",
            ),
            SlotCommand::Remove => explained(
                "Remove material slot",
                "Faces using it move to the slot above; the material stays in the file",
            ),
            SlotCommand::MoveUp => explained("Move slot up", "Faces keep their material"),
            SlotCommand::MoveDown => explained("Move slot down", "Faces keep their material"),
            SlotCommand::Assign => explained(
                "Assign to slot",
                "Give the selected faces this slot's material",
            ),
            SlotCommand::Select => explained(
                "Select slot faces",
                "Add the faces that use this slot to the selection",
            ),
        }
    }

    pub(crate) fn icon(self) -> Option<Icon> {
        Some(match self {
            SlotCommand::Add => Icon::Plus,
            SlotCommand::Remove => Icon::Minus,
            SlotCommand::MoveUp => Icon::ChevronUp,
            SlotCommand::MoveDown => Icon::ChevronDown,
            _ => Icon::Material,
        })
    }

    pub(crate) fn group(self) -> &'static str {
        "Material"
    }

    pub(crate) fn keywords(self) -> &'static str {
        "material slot index face assign select multi"
    }

    pub(crate) fn run(self, s: &mut Studio, _window: &mut Window, cx: &mut Context<Studio>) {
        let Some(id) = s.selected else {
            return;
        };
        let slot = s.active_slot();
        match self {
            SlotCommand::Activate(index) => {
                let count = s.scene.material_slots(id).len();
                if index < count {
                    s.set_active_slot(id, index);
                    s.status = format!("Material slot {}", index + 1);
                    s.invalidate(false, cx);
                }
            }
            SlotCommand::Add => {
                let mut added = None;
                s.edit_scene(
                    |scene| {
                        let material = scene
                            .create_material_data("Material", Material::default())
                            .map_err(|error| format!("{error:#}"))?;
                        let index = scene
                            .push_material_slot(id, material)
                            .map_err(|error| format!("{error:#}"))?;
                        added = Some(index);
                        Ok(format!("Added material slot {}", index + 1))
                    },
                    cx,
                );
                if let Some(index) = added {
                    s.set_active_slot(id, index);
                }
            }
            SlotCommand::Remove => {
                let count = s.scene.material_slots(id).len();
                s.edit_scene(
                    |scene| {
                        scene
                            .remove_material_slot(id, slot)
                            .map_err(|error| format!("{error:#}"))?;
                        Ok(format!("Removed material slot {}", slot + 1))
                    },
                    cx,
                );
                // As in Blender, the slot above (which took the faces)
                // becomes active.
                if s.scene.material_slots(id).len() < count {
                    s.set_active_slot(id, slot.saturating_sub(1));
                }
            }
            SlotCommand::MoveUp | SlotCommand::MoveDown => {
                let count = s.scene.material_slots(id).len();
                let to = if self == SlotCommand::MoveUp {
                    slot.checked_sub(1)
                } else {
                    (slot + 1 < count).then_some(slot + 1)
                };
                let Some(to) = to else {
                    return;
                };
                let moving = s.scene.material_slots(id).get(slot).copied();
                s.edit_scene(
                    |scene| {
                        scene
                            .move_material_slot(id, slot, to)
                            .map_err(|error| format!("{error:#}"))?;
                        Ok(format!("Moved material slot to {}", to + 1))
                    },
                    cx,
                );
                // The active slot follows the moved one.
                if s.scene.material_slots(id).get(to).copied() == moving {
                    s.set_active_slot(id, to);
                }
            }
            SlotCommand::Assign => {
                if !edits_faces(s) {
                    s.status = "Enter Edit mode on a mesh to assign faces".into();
                    cx.notify();
                    return;
                }
                let faces = s.selected_faces();
                if faces.is_empty() {
                    s.status = "Select faces to assign".into();
                    cx.notify();
                    return;
                }
                let name = slot_name(&s.scene, id, slot);
                s.edit_scene(
                    |scene| {
                        let changed = scene
                            .assign_faces_to_slot(id, faces.iter().copied(), slot)
                            .map_err(|error| format!("{error:#}"))?;
                        Ok(match changed {
                            0 => format!("The selected faces already use {name}"),
                            1 => format!("Assigned 1 face to {name}"),
                            n => format!("Assigned {n} faces to {name}"),
                        })
                    },
                    cx,
                );
            }
            SlotCommand::Select => {
                if !edits_faces(s) {
                    s.status = "Enter Edit mode on a mesh to select by slot".into();
                    cx.notify();
                    return;
                }
                let Ok(faces) = s.scene.faces_in_slot(id, slot) else {
                    return;
                };
                let Some(mesh) = s.scene.object_mesh(id) else {
                    return;
                };
                let mut elements = s.component_elements();
                for &face in &faces {
                    let vertices = &mesh.faces[face];
                    match s.edit_mode {
                        EditMode::Face => {
                            elements.insert(MeshElement::Face(face));
                        }
                        EditMode::Edge => elements.extend((0..vertices.len()).map(|k| {
                            MeshElement::Edge(edge_key(
                                vertices[k],
                                vertices[(k + 1) % vertices.len()],
                            ))
                        })),
                        EditMode::Vertex => {
                            elements.extend(vertices.iter().map(|&v| MeshElement::Vertex(v)))
                        }
                        EditMode::Object => {}
                    }
                }
                let name = slot_name(&s.scene, id, slot);
                s.set_components(elements);
                s.status = match faces.len() {
                    0 => format!("No faces use {name}"),
                    1 => format!("Selected 1 face of {name}"),
                    n => format!("Selected {n} faces of {name}"),
                };
                s.invalidate(false, cx);
            }
        }
    }
}

/// Whether the editor is in a component mode on an editable mesh, where
/// Assign and Select apply.
fn edits_faces(s: &Studio) -> bool {
    s.edit_mode.is_component()
        && s.selected
            .and_then(|id| s.scene.object(id))
            .is_some_and(|object| object.data.is_editable_mesh())
}

fn slot_name(scene: &Scene, object: u64, slot: usize) -> String {
    scene
        .material_slots(object)
        .get(slot)
        .and_then(|&id| scene.material(id))
        .map_or_else(|| format!("slot {}", slot + 1), |data| data.name.clone())
}

fn command(command: SlotCommand) -> Command {
    Command::Prop(PropCommand::Slot(command))
}

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// The slot list at the top of the Material page: one row per slot with
/// its material's swatch, name and user count, the active slot marked as in
/// the outliner; add, remove and reorder controls; and in Edit mode Assign
/// and Select for the active slot.
pub(crate) fn section(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    let id = s.selected?;
    let slots = s.scene.material_slots(id).to_vec();
    if slots.is_empty() {
        return None;
    }
    let active = s.active_slot();
    let faces = s.scene.slot_face_counts(id);
    let editable = s
        .scene
        .object(id)
        .is_some_and(|object| object.data.is_editable_mesh());
    let rows =
        slots
            .iter()
            .enumerate()
            .map(|(index, &material)| {
                let data = s.scene.material(material);
                let name = data.map_or_else(|| "Missing material".to_owned(), |d| d.name.clone());
                let swatch = data.map_or(0x808080, |d| pack(to_srgb(d.material.base_color)));
                let users = s.scene.material_users(material);
                let selected = index == active;
                let detail = if editable {
                    Some(plural(
                        faces.get(index).copied().unwrap_or(0),
                        "face",
                        "faces",
                    ))
                } else {
                    None
                };
                on_command(
                    row()
                        .id(SharedString::from(format!("material-slot-{index}")))
                        .relative()
                        .h(px(H_SM + 2.))
                        .flex_shrink_0()
                        .pl(px(SP_2 + 2.))
                        .pr(px(SP_2))
                        .gap(px(SP_2))
                        .rounded(px(R_SM))
                        .cursor_pointer()
                        .bg(if selected {
                            hex(t.accent_soft)
                        } else {
                            clear()
                        })
                        .hover(move |d| {
                            d.bg(rgb(if selected {
                                t.accent_soft_hover
                            } else {
                                t.control_hover
                            }))
                        })
                        .when(selected, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left(px(0.))
                                    .top(px(6.))
                                    .bottom(px(6.))
                                    .w(px(2.))
                                    .rounded_full()
                                    .bg(rgb(t.accent)),
                            )
                        })
                        .child(
                            div()
                                .size(px(12.))
                                .flex_shrink_0()
                                .rounded_full()
                                .bg(rgb(swatch))
                                .border_1()
                                .border_color(rgb(t.border_strong)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(TEXT_MD))
                                .text_color(rgb(t.text))
                                .when(selected, |d| d.font_weight(WEIGHT_MEDIUM))
                                .child(name),
                        )
                        .children(detail.map(|detail| {
                            caption(t, detail).tabular().text_color(rgb(t.text_faint))
                        }))
                        .child(
                            caption(t, plural(users, "user", "users"))
                                .tabular()
                                .w(px(48.))
                                .flex()
                                .justify_end(),
                        )
                        .tooltip(tip_detail(
                            t,
                            format!("Slot {}", index + 1),
                            if users > 1 {
                                "Shared material: edits change every object that uses it"
                            } else {
                                "Edit this slot's material below"
                            },
                            None,
                        )),
                    command(SlotCommand::Activate(index)),
                    cx,
                )
            })
            .collect::<Vec<_>>();
    let tool = |name: &'static str,
                glyph: Icon,
                which: SlotCommand,
                enabled: bool,
                cx: &mut Context<Studio>| {
        let button = command_icon(t, name, glyph, command(which), false, H_SM, cx);
        if enabled { button } else { disabled(button) }
    };
    let count = slots.len();
    let tools = row()
        .gap(px(SP_1 / 2.))
        .child(tool(
            "material-slot-add",
            Icon::Plus,
            SlotCommand::Add,
            count < supersolid_core::MAX_MATERIAL_SLOTS,
            cx,
        ))
        .child(tool(
            "material-slot-remove",
            Icon::Minus,
            SlotCommand::Remove,
            count > 1,
            cx,
        ))
        .child(vrule(t, 14.))
        .child(tool(
            "material-slot-up",
            Icon::ChevronUp,
            SlotCommand::MoveUp,
            active > 0,
            cx,
        ))
        .child(tool(
            "material-slot-down",
            Icon::ChevronDown,
            SlotCommand::MoveDown,
            active + 1 < count,
            cx,
        ));
    let in_edit = editable && s.edit_mode.is_component();
    let actions = row()
        .gap(px(SP_1))
        .when(in_edit, |d| {
            d.child(command_button(
                t,
                "material-slot-assign",
                "Assign",
                None,
                command(SlotCommand::Assign),
                Tone::Secondary,
                cx,
            ))
            .child(command_button(
                t,
                "material-slot-select",
                "Select",
                None,
                command(SlotCommand::Select),
                Tone::Secondary,
                cx,
            ))
        })
        .child(spacer())
        .child(tools);
    Some(
        col()
            .flex_shrink_0()
            .px(px(SP_3))
            .pt(px(SP_2))
            .pb(px(SP_3))
            .gap(px(SP_1_5))
            .border_b_1()
            .border_color(rgb(t.hairline))
            .child(
                row()
                    .h(px(H_SM))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(TEXT_MD))
                            .font_weight(WEIGHT_SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child("Material slots"),
                    )
                    .child(caption(t, plural(count, "slot", "slots")).tabular()),
            )
            .child(
                col()
                    .p(px(2.))
                    .gap(px(1.))
                    .rounded(px(R_MD))
                    .bg(rgb(t.sunken))
                    .border_1()
                    .border_color(rgb(t.hairline))
                    .children(rows),
            )
            .child(actions),
    )
}

/// `--ui-capture` states: a cube with a red top in a second slot, beside a
/// sphere sharing the red material, on the Material page in Material
/// Preview; and the same cube in face Edit mode after Select.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn capture_scenarios() -> Vec<crate::capture::Scenario> {
    use crate::capture::Scenario;
    vec![
        Scenario {
            name: "material-slots",
            enter: |s, w, cx| {
                slots_scene(s, w, cx);
            },
            leave: leave_slots_scene,
        },
        Scenario {
            name: "material-slots-edit",
            enter: |s, w, cx| {
                slots_scene(s, w, cx);
                s.execute(Command::SetEditMode(EditMode::Face), w, cx);
                s.execute(command(SlotCommand::Select), w, cx);
            },
            leave: |s, w, cx| {
                s.execute(Command::SetEditMode(EditMode::Object), w, cx);
                leave_slots_scene(s, w, cx);
            },
        },
    ]
}

#[cfg(not(target_family = "wasm"))]
thread_local! {
    static SAVED: std::cell::RefCell<Option<(Scene, Option<u64>)>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Build the two-slot scene, select the cube with its red slot active and
/// open the Material page. Returns the cube.
#[cfg(not(target_family = "wasm"))]
fn slots_scene(s: &mut Studio, w: &mut Window, cx: &mut Context<Studio>) -> u64 {
    use crate::ui::InspectorTab;
    use supersolid_core::{Primitive, Vec3};
    use supersolid_render::RenderMode;
    SAVED.with(|saved| *saved.borrow_mut() = Some((s.scene.clone(), s.selected)));
    let mut scene = Scene::empty();
    let floor = scene.add(Primitive::Plane);
    if let Some(object) = scene.object_mut(floor) {
        object.name = "Floor".into();
        object.transform.scale = Vec3::splat(8.);
    }
    if let Some(material) = scene.object_material_mut(floor) {
        material.base_color = Vec3::splat(0.06);
        material.specular_roughness = 0.7;
    }
    let cube = scene.add(Primitive::Cube);
    let sphere = scene.add(Primitive::Sphere);
    let porcelain = Material {
        base_color: Vec3::new(0.82, 0.8, 0.76),
        specular_roughness: 0.32,
        ..Material::default()
    };
    let lacquer = Material {
        base_color: Vec3::new(0.62, 0.035, 0.03),
        specular_roughness: 0.22,
        ..Material::default()
    };
    let built = (|| -> anyhow::Result<()> {
        let porcelain = scene.create_material_data("Porcelain", porcelain)?;
        let lacquer = scene.create_material_data("Red lacquer", lacquer)?;
        scene.assign_material(cube, 0, porcelain)?;
        scene.push_material_slot(cube, lacquer)?;
        scene.assign_material(sphere, 0, lacquer)?;
        let mesh = scene.object_mesh(cube).cloned().unwrap_or_default();
        let top = mesh.positions.iter().map(|p| p.y).fold(f32::MIN, f32::max);
        let faces = mesh
            .faces
            .iter()
            .enumerate()
            .filter(|(_, face)| {
                face.iter()
                    .all(|&v| (mesh.positions[v as usize].y - top).abs() < 1e-4)
            })
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
        scene.assign_faces_to_slot(cube, faces, 1)?;
        Ok(())
    })();
    if let Err(error) = built {
        s.status = format!("{error:#}");
    }
    if let Some(object) = scene.object_mut(cube) {
        object.transform.translation = Vec3::new(-1., 1., 0.);
        object.transform.rotation = Vec3::new(0., 0.35, 0.);
    }
    if let Some(object) = scene.object_mut(sphere) {
        object.transform.translation = Vec3::new(1.5, 0.7, 1.);
        object.transform.scale = Vec3::splat(0.7);
    }
    scene.camera.target = Vec3::new(0.25, 0.75, 0.4);
    scene.camera.yaw = 0.62;
    scene.camera.pitch = 0.6;
    scene.camera.distance = 8.5;
    s.scene = scene;
    s.select_objects([cube].into_iter().collect(), Some(cube));
    s.set_active_slot(cube, 1);
    s.execute(Command::SetMode(RenderMode::MaterialPreview), w, cx);
    s.set_inspector_tab(InspectorTab::Material, cx);
    s.panels.scroll_inspector_to(0.);
    s.invalidate(true, cx);
    cube
}

#[cfg(not(target_family = "wasm"))]
fn leave_slots_scene(s: &mut Studio, _: &mut Window, cx: &mut Context<Studio>) {
    if let Some((scene, selected)) = SAVED.with(|saved| saved.borrow_mut().take()) {
        s.scene = scene;
        s.select_objects(selected.into_iter().collect(), selected);
        s.dirty = false;
    }
    s.set_inspector_tab(crate::ui::InspectorTab::Object, cx);
    s.invalidate(true, cx);
}

#[cfg(test)]
mod tests {
    use super::{plural, slot_material_mut};
    use supersolid_core::{Material, Mesh, Primitive, Scene, Vec3};

    #[test]
    fn slot_material_mut_edits_only_that_slot() {
        let mut scene = Scene::empty();
        let mesh = scene
            .create_mesh_data("Cube", Mesh::primitive(Primitive::Cube))
            .unwrap();
        let first = scene
            .create_material_data("First", Material::default())
            .unwrap();
        let second = scene
            .create_material_data("Second", Material::default())
            .unwrap();
        let object = scene
            .instantiate_mesh("Cube", mesh, vec![first, second])
            .unwrap();
        slot_material_mut(&mut scene, object, 1).unwrap().base_color = Vec3::X;
        assert_eq!(scene.material(second).unwrap().material.base_color, Vec3::X);
        assert_ne!(scene.material(first).unwrap().material.base_color, Vec3::X);
        assert!(slot_material_mut(&mut scene, object, 2).is_none());
    }

    #[test]
    fn counts_read_as_words() {
        assert_eq!(plural(1, "user", "users"), "1 user");
        assert_eq!(plural(3, "face", "faces"), "3 faces");
        assert_eq!(plural(0, "face", "faces"), "0 faces");
    }
}
