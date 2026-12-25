//! Scene outliner: collections and objects as a tree, with kind icons,
//! selection, viewport and render visibility, and inline rename.
//!
//! Each row ends in the same columns: trailing facts (a light's power, a
//! collection's count) right-aligned in one column, then the row toggles
//! (lock, viewport eye, render camera). Toggles show on hover, and stay
//! shown while they are off, so a hidden object says so at a glance.
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use super::{Anchor, MenuKind};
use crate::app::{Command, EditMode, Field, Studio};
use crate::theme::Colors;
use gpui::{prelude::*, *};
use std::collections::{BTreeSet, HashMap};
use supersolid_core::{Object, Scene};

pub(super) const ROW: f32 = 26.;
pub(super) const HEADER: f32 = 36.;
/// Space under the last row.
pub(super) const FOOTER: f32 = SP_2;
const INDENT: f32 = 14.;
/// One row toggle's square.
const TOGGLE: f32 = H_XS;
/// The toggle column: lock, eye and camera.
const TOGGLES_W: f32 = TOGGLE * 3.;
/// The trailing facts column (a light's power, a collection's count).
const META_W: f32 = 48.;

/// Icon for an object's kind. Unknown kinds (for example a future CAD part)
/// fall back on their kind name.
pub(crate) fn kind_icon(kind: &str) -> Icon {
    match kind {
        "mesh" => Icon::Mesh,
        "part" => Icon::Part,
        "sketch" => Icon::Sketch,
        "light" => Icon::Light,
        "camera" => Icon::Camera,
        _ => Icon::Empty,
    }
}

/// The glyph for a light of `kind`, shared by the outliner, the inspector
/// header and the Add menu so each light type reads the same everywhere.
pub(crate) fn light_icon(kind: supersolid_core::LightKind) -> Icon {
    match kind {
        supersolid_core::LightKind::Spot => Icon::LightSpot,
        supersolid_core::LightKind::Sun => Icon::LightSun,
        supersolid_core::LightKind::Area => Icon::LightArea,
        _ => Icon::LightPoint,
    }
}

/// The glyph for an object: its type, and for a light its light type.
pub(crate) fn object_icon(scene: &Scene, object: &Object) -> Icon {
    match super::light_inspector::object_light(object) {
        Some(light) => light_icon(light.kind),
        None => kind_icon(object_kind(scene, object)),
    }
}

/// Emission at or above this (white diffuse is 1) makes a mesh read as a
/// light: an emissive plane is how scenes carry area lights.
const LIGHT_EMISSION: f32 = 1.0;

/// The kind an object is shown as. A mesh that emits light is listed as a
/// light; everything else is its data kind.
pub(crate) fn object_kind<'a>(scene: &Scene, object: &'a Object) -> &'a str {
    let kind = object.kind();
    let emits = kind == "mesh"
        && scene
            .object_material(object.id)
            .is_some_and(|material| material.emission().max_element() >= LIGHT_EMISSION);
    if emits { "light" } else { kind }
}

/// Human name for an object kind, for badges and tooltips.
pub(crate) fn kind_label(kind: &str) -> &'static str {
    match kind {
        "mesh" => "Mesh",
        "part" => "Part",
        "sketch" => "Sketch",
        "light" => "Light",
        "camera" => "Camera",
        "empty" => "Empty",
        _ => "Object",
    }
}

fn kind_ink(t: Colors, kind: &str) -> u32 {
    match kind {
        "light" => t.warning,
        "sketch" => t.accent_text,
        _ => t.text_muted,
    }
}

struct Tree<'a> {
    scene: &'a Scene,
    selected: BTreeSet<u64>,
    active: Option<u64>,
    /// Children listed under each parent (those sharing its collection),
    /// built once so drawing the tree stays linear in the object count.
    children: HashMap<u64, Vec<&'a Object>>,
}

impl<'a> Tree<'a> {
    fn new(scene: &'a Scene, selected: BTreeSet<u64>, active: Option<u64>) -> Self {
        let mut tree = Self {
            scene,
            selected,
            active,
            children: HashMap::new(),
        };
        let mut children: HashMap<u64, Vec<&'a Object>> = HashMap::new();
        for object in &scene.objects {
            if let Some(parent) = object.parent.and_then(|id| scene.object(id))
                && tree.home(parent) == tree.home(object)
            {
                children.entry(parent.id).or_default().push(object);
            }
        }
        tree.children = children;
        tree
    }
}

impl Tree<'_> {
    /// The collection an object is listed under: its first link, or the root.
    fn home(&self, object: &Object) -> u64 {
        object
            .collections
            .first()
            .copied()
            .unwrap_or(self.scene.root_collection)
    }

    /// Objects listed directly under `collection`: members whose parent is
    /// not listed in the same collection.
    fn roots(&self, collection: u64) -> impl Iterator<Item = &Object> {
        self.scene.objects.iter().filter(move |object| {
            self.home(object) == collection
                && object.parent.is_none_or(|parent| {
                    self.scene
                        .object(parent)
                        .is_none_or(|parent| self.home(parent) != collection)
                })
        })
    }

    /// Children nested under `parent`, when they share its collection.
    fn children(&self, parent: &Object) -> impl Iterator<Item = &Object> {
        self.children.get(&parent.id).into_iter().flatten().copied()
    }

    fn count(&self, collection: u64) -> usize {
        self.scene
            .objects
            .iter()
            .filter(|object| self.home(object) == collection)
            .count()
    }
}

/// The rows of the tree, of which only those in view become elements: every
/// row costs layout and paint time in every frame the window draws, so a
/// scene with hundreds of objects would otherwise spend it on rows nobody
/// sees. All rows are [`ROW`] tall, so the rest is empty space.
struct Rows {
    /// Rows in view, with some to spare on either side.
    view: std::ops::Range<usize>,
    /// Rows so far, in view or not.
    count: usize,
    elements: Vec<AnyElement>,
}

/// Rows built beyond each end of the view: the view's size is the last
/// frame's.
const OVERSCAN: usize = 6;

impl Rows {
    /// Rows for a list scrolled down by `scrolled` and `height` tall.
    fn new(scrolled: f32, height: f32) -> Self {
        // Nothing is laid out before the first frame.
        let height = if height > 0. { height } else { 60. * ROW };
        let first = (scrolled.max(0.) / ROW) as usize;
        let last = ((scrolled.max(0.) + height) / ROW).ceil() as usize;
        Self {
            view: first.saturating_sub(OVERSCAN)..last + OVERSCAN,
            count: 0,
            elements: Vec::new(),
        }
    }

    /// Counts the next row; true when it needs an element.
    fn next(&mut self) -> bool {
        self.count += 1;
        self.view.contains(&(self.count - 1))
    }

    /// Heights of the rows above and below those with elements.
    fn space(&self) -> (f32, f32) {
        let above = self.view.start.min(self.count);
        let below = self.count.saturating_sub(self.view.end);
        (above as f32 * ROW, below as f32 * ROW)
    }
}

fn object_rows(
    t: Colors,
    s: &Studio,
    tree: &Tree,
    object: &Object,
    depth: usize,
    rows: &mut Rows,
    cx: &mut Context<Studio>,
) {
    if rows.next() {
        rows.elements
            .push(object_row(t, s, tree, object, depth, cx));
    }
    for child in tree.children(object) {
        object_rows(t, s, tree, child, depth + 1, rows, cx);
    }
}

fn object_row(
    t: Colors,
    s: &Studio,
    tree: &Tree,
    object: &Object,
    depth: usize,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let id = object.id;
    let selected = tree.selected.contains(&id);
    let active = tree.active == Some(id);
    let visible = object.visible;
    let rendered = object.render_visible;
    let selectable = object.selectable;
    let kind = object_kind(tree.scene, object);
    let renaming = active && s.panels.rename_in_outliner && s.field_is_active(Field::Name);
    let ink = if visible { t.text } else { t.text_faint };
    let light = super::light_inspector::object_light(object);
    let glyph_ink = if !visible {
        t.text_faint
    } else if selected {
        t.accent_text
    } else if let Some(light) = light {
        super::light_inspector::glyph_ink(t, light)
    } else {
        kind_ink(t, kind)
    };
    let group = SharedString::from(format!("outliner-row-{id}"));
    row()
        .id(SharedString::from(format!("object-{id}")))
        .relative()
        .h(px(ROW))
        .flex_shrink_0()
        .pl(px(SP_3 + depth as f32 * INDENT))
        .pr(px(SP_1))
        .mx(px(SP_1))
        .gap(px(SP_1_5))
        .rounded(px(R_SM))
        .group(group.clone())
        .bg(if selected {
            hex(t.accent_soft)
        } else {
            clear()
        })
        .cursor_pointer()
        .hover(move |d| {
            d.bg(rgb(if selected {
                t.accent_soft_hover
            } else {
                t.control_hover
            }))
        })
        .when(active, |d| {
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
        .child(icon(object_icon(tree.scene, object), ICON_SM, glyph_ink))
        .child(if renaming {
            numeric_field(
                t,
                s,
                "outliner-rename",
                Field::Name,
                FieldMark::None,
                "",
                cx,
            )
            .h(px(ROW - 4.))
            .flex_1()
            .min_w(px(0.))
            .into_any_element()
        } else {
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_color(rgb(ink))
                .when(active, |d| d.font_weight(WEIGHT_MEDIUM))
                .child(object.name.clone())
                .into_any_element()
        })
        .when(!renaming, |d| {
            d.child(meta_column(
                super::light_inspector::outliner_summary(t, object, visible),
            ))
        })
        // Row toggles: lock (selectable), viewport visibility and render
        // visibility. Each shows on hover, and stays shown while it is off,
        // so a locked or hidden object says so without hovering.
        .child(
            row()
                .w(px(TOGGLES_W))
                .flex_shrink_0()
                .child(
                    toggle_slot(group.clone(), selectable).child(
                        icon_button(
                            t,
                            SharedString::from(format!("selectable-{id}")),
                            Icon::Lock,
                            false,
                            TOGGLE,
                        )
                        .tooltip(tip(
                            t,
                            if selectable {
                                "Lock · clicks in the viewport pass through it"
                            } else {
                                "Unlock · make it selectable in the viewport"
                            },
                            None,
                        ))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            s.toggle_selectable(id, cx);
                        })),
                    ),
                )
                .child(toggle_slot(group.clone(), visible).child(on_command(
                    icon_button(
                        t,
                        SharedString::from(format!("visibility-{id}")),
                        if visible { Icon::Eye } else { Icon::EyeOff },
                        false,
                        TOGGLE,
                    )
                    .tooltip(tip_detail(
                        t,
                        if visible {
                            "Hide in the viewport"
                        } else {
                            "Show in the viewport"
                        },
                        "Hidden objects are left out of the viewport and of renders",
                        None,
                    )),
                    Command::ToggleVisible(id),
                    cx,
                )))
                .child(
                    toggle_slot(group.clone(), rendered).child(
                        icon_button(
                            t,
                            SharedString::from(format!("render-visibility-{id}")),
                            if rendered {
                                Icon::Camera
                            } else {
                                Icon::CameraOff
                            },
                            false,
                            TOGGLE,
                        )
                        .tooltip(tip_detail(
                            t,
                            if rendered {
                                "Hide in renders"
                            } else {
                                "Show in renders"
                            },
                            "Rendered and image renders leave it out; Solid and Material Preview still draw it",
                            None,
                        ))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            cx.stop_propagation();
                            s.toggle_render_visible(id, cx);
                        })),
                    ),
                ),
        )
        .on_click(cx.listener(move |s, event: &ClickEvent, w, cx| {
            if event.modifiers().shift && s.edit_mode == EditMode::Object {
                // The value being typed belongs to what is selected now.
                if !s.settle_field(cx) {
                    return;
                }
                if s.transform_drag.is_some() {
                    s.finish_transform(false, cx);
                }
                if s.transform_drag.is_some() {
                    return;
                }
                let mut ids = s.listed_ids();
                if !ids.insert(id) {
                    ids.remove(&id);
                }
                s.select_objects(ids, Some(id));
                s.invalidate(false, cx);
            } else {
                s.execute(Command::Select(id), w, cx);
                if event.click_count() == 2 && s.selected == Some(id) {
                    s.begin_field(Field::Name, w, cx);
                    s.panels.rename_in_outliner = true;
                }
            }
        }))
        .into_any_element()
}

fn collection_rows(
    t: Colors,
    s: &Studio,
    tree: &Tree,
    collection: &supersolid_core::Collection,
    depth: usize,
    rows: &mut Rows,
    cx: &mut Context<Studio>,
) {
    let id = collection.id;
    let open = !s.panels.collapsed_collections.contains(&id);
    if rows.next() {
        rows.elements
            .push(collection_row(t, tree, collection, open, depth, cx));
    }
    if !open {
        return;
    }
    for object in tree.roots(id) {
        object_rows(t, s, tree, object, depth + 1, rows, cx);
    }
    for child in tree
        .scene
        .collections
        .iter()
        .filter(|candidate| candidate.parent == Some(id))
    {
        collection_rows(t, s, tree, child, depth + 1, rows, cx);
    }
}

fn collection_row(
    t: Colors,
    tree: &Tree,
    collection: &supersolid_core::Collection,
    open: bool,
    depth: usize,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let id = collection.id;
    let count = tree.count(id);
    row()
        .id(SharedString::from(format!("collection-{id}")))
        .h(px(ROW))
        .flex_shrink_0()
        .pl(px(SP_1 + depth as f32 * INDENT))
        .pr(px(SP_1))
        .mx(px(SP_1))
        .gap(px(SP_1_5))
        .rounded(px(R_SM))
        .cursor_pointer()
        .hover(move |d| d.bg(rgb(t.control_hover)))
        .child(icon(
            if open {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            12.,
            t.text_faint,
        ))
        .child(icon(
            if open {
                Icon::CollectionOpen
            } else {
                Icon::Collection
            },
            ICON_SM,
            if collection.visible {
                t.text_muted
            } else {
                t.text_faint
            },
        ))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .font_weight(WEIGHT_MEDIUM)
                .text_color(rgb(if collection.visible {
                    t.text
                } else {
                    t.text_faint
                }))
                .child(collection.name.clone()),
        )
        .child(meta_column(Some(
            caption(t, super::format::count(count))
                .tabular()
                .text_color(rgb(t.text_faint)),
        )))
        // The toggle column stays clear, so counts line up with the
        // facts of the object rows beneath.
        .child(div().w(px(TOGGLES_W)).flex_shrink_0())
        .tooltip(tip(t, if open { "Collapse" } else { "Expand" }, None))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.stop_propagation();
            let collapsed = &mut s.panels.collapsed_collections;
            if !collapsed.remove(&id) {
                collapsed.insert(id);
            }
            cx.notify();
        }))
        .into_any_element()
}

pub(super) fn outliner(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let tree = Tree::new(&s.scene, s.listed_ids(), s.selected);
    let scroll = &s.panels.outliner_scroll;
    let height = f32::from(scroll.bounds().size.height);
    let mut rows = Rows::new(-f32::from(scroll.offset().y), height);
    if let Some(root) = s.scene.collection(s.scene.root_collection) {
        collection_rows(t, s, &tree, root, 0, &mut rows, cx);
        if rows.elements.is_empty() {
            // The list became shorter than it was scrolled: show its end,
            // where layout will put the scroll position.
            rows = Rows::new(rows.count as f32 * ROW - height, height);
            collection_rows(t, s, &tree, root, 0, &mut rows, cx);
        }
    }
    let (above, below) = rows.space();
    let space = |height: f32| div().h(px(height)).flex_shrink_0();
    let menu_open = s
        .panels
        .menu
        .as_ref()
        .is_some_and(|menu| menu.kind == MenuKind::Add && menu.from == Anchor::Outliner);
    col()
        .min_h(px(0.))
        .child(
            row()
                .h(px(HEADER))
                .flex_shrink_0()
                .pl(px(SP_3))
                .pr(px(SP_1_5))
                .gap(px(SP_2))
                .child(
                    div()
                        .text_size(px(TEXT_MD))
                        .font_weight(WEIGHT_SEMIBOLD)
                        .child("Scene"),
                )
                .child(spacer())
                .child(
                    icon_button(t, "outliner-add", Icon::Plus, menu_open, H_SM)
                        .relative()
                        .child(s.panels.anchor_cell(Anchor::Outliner).element())
                        .tooltip(tip_detail(
                            t,
                            "Add",
                            "Meshes, parts, sketches and imports",
                            None,
                        ))
                        .on_click(cx.listener(|s, _, _, cx| {
                            cx.stop_propagation();
                            s.open_menu(MenuKind::Add, Anchor::Outliner, cx);
                        })),
                ),
        )
        .child(
            col()
                .id("scene-objects")
                .flex_1()
                .min_h(px(0.))
                .pb(px(SP_2))
                .overflow_y_scroll()
                .track_scroll(&s.panels.outliner_scroll)
                .child(space(above))
                .children(rows.elements)
                .child(space(below))
                .when(s.scene.objects.is_empty(), |d| {
                    d.child(
                        div()
                            .pl(px(SP_3 + INDENT + 20.))
                            .py(px(SP_1))
                            .text_color(rgb(t.text_faint))
                            .child("No objects yet"),
                    )
                }),
        )
}

/// The right-aligned column for a row's trailing fact, the same width on
/// every row so the facts share one right edge.
fn meta_column(content: Option<Div>) -> Div {
    row()
        .w(px(META_W))
        .flex_shrink_0()
        .justify_end()
        .children(content)
}

/// One toggle's place in the toggle column: hidden until the row is
/// hovered while `on`, always shown while off.
fn toggle_slot(group: SharedString, on: bool) -> Div {
    div()
        .flex()
        .when(on, |d| d.opacity(0.).group_hover(group, |d| d.opacity(1.)))
}

impl Studio {
    /// Include or leave out an object in Rendered and image renders. The
    /// viewport's Solid and Material Preview draw it either way. One undo
    /// step.
    pub(crate) fn toggle_render_visible(&mut self, id: u64, cx: &mut Context<Self>) {
        self.end_live_tool(cx);
        self.history.checkpoint(&self.scene);
        let Some(object) = self.scene.object_mut(id) else {
            return;
        };
        object.render_visible = !object.render_visible;
        self.status = format!(
            "{} {}",
            if object.render_visible {
                "Shown in renders:"
            } else {
                "Hidden in renders:"
            },
            object.name
        );
        self.mark_edited();
        self.invalidate(true, cx);
    }

    /// Lock or unlock an object: a locked object stays visible but clicks in
    /// the viewport pass through it. One undo step.
    pub(crate) fn toggle_selectable(&mut self, id: u64, cx: &mut Context<Self>) {
        self.end_live_tool(cx);
        self.history.checkpoint(&self.scene);
        let Some(object) = self.scene.object_mut(id) else {
            return;
        };
        object.selectable = !object.selectable;
        self.status = format!(
            "{} {}",
            if object.selectable {
                "Unlocked"
            } else {
                "Locked"
            },
            object.name
        );
        self.mark_edited();
        self.invalidate(false, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::{ROW, Rows, Tree, object_kind};
    use crate::app::Field;
    use crate::testing::{NONE, TestStudio};
    use crate::viewport::mouse_point;
    use gpui::{Modifiers, MouseButton};
    use std::collections::BTreeSet;
    use supersolid_core::{Primitive, Scene, Vec3};

    /// A Shift-click on another object's row makes that one active.
    #[test]
    fn a_typed_value_stays_with_its_object_when_a_row_is_added() {
        let mut scene = Scene::empty();
        let a = scene.add(Primitive::Cube);
        let b = scene.add(Primitive::Cube);
        let mut test = TestStudio::open(scene);
        let mut type_then_add = |field: Field, text: &str| {
            test.update(|s, w, cx| {
                s.select_objects([a].into(), Some(a));
                s.begin_field(field, w, cx);
            });
            test.keys(text);
            let row = test.update(|s, _, _| {
                // The list starts with the space of the rows above the view,
                // then come the collections and the first cube.
                let index = 1 + s.scene.collections.len() + 1;
                let row = s.panels.outliner_scroll.bounds_for_item(index).unwrap();
                mouse_point(row.center())
            });
            let shift = Modifiers {
                shift: true,
                ..NONE
            };
            test.press(row, MouseButton::Left, shift);
            test.release(row, MouseButton::Left, shift);
            let beside = test.update(|s, _, _| {
                let bounds = s.bounds.get();
                let (origin, corner) = (
                    mouse_point(bounds.origin),
                    mouse_point(bounds.bottom_right()),
                );
                origin.lerp(corner, 0.25)
            });
            test.update(|s, _, _| assert_eq!(s.selected, Some(b), "the row was clicked"));
            test.click(beside);
            test.update(|s, _, _| {
                [a, b].map(|id| {
                    let object = s.scene.object(id).unwrap();
                    (object.name.clone(), object.transform.translation.y)
                })
            })
        };
        let [_, (name, y)] = type_then_add(Field::Translation(1), "5");
        assert_eq!(y, 0.);
        let [first, second] = type_then_add(Field::Name, "b r k t");
        assert_eq!(first, ("brkt".to_owned(), 5.));
        assert_eq!(second, (name, 0.));
    }

    #[test]
    fn emissive_meshes_list_as_lights() {
        let mut scene = Scene::empty();
        let lamp = scene.add(Primitive::Plane);
        let glow = scene.add(Primitive::Cube);
        let plain = scene.add(Primitive::Cube);
        scene
            .object_material_mut(lamp)
            .unwrap()
            .set_emission(Vec3::new(12.0, 10.5, 9.0));
        scene
            .object_material_mut(glow)
            .unwrap()
            .set_emission(Vec3::splat(0.2));
        let kind = |id| object_kind(&scene, scene.object(id).unwrap()).to_owned();
        assert_eq!(kind(lamp), "light");
        assert_eq!(kind(glow), "mesh", "a faint glow is still a mesh");
        assert_eq!(kind(plain), "mesh");
    }

    #[test]
    fn only_rows_in_view_become_elements() {
        let built = |scrolled: f32, height: f32, total: usize| {
            let mut rows = Rows::new(scrolled, height);
            let built: Vec<usize> = (0..total).filter(|_| rows.next()).collect();
            let (above, below) = rows.space();
            // Space and elements always add up to the whole list.
            assert_eq!(above + below + built.len() as f32 * ROW, total as f32 * ROW);
            (built.first().copied(), built.len())
        };
        assert_eq!(built(0., 260., 5), (Some(0), 5));
        assert_eq!(built(0., 260., 1000), (Some(0), 16));
        assert_eq!(built(2600., 260., 1000), (Some(94), 22));
        assert_eq!(built(25_740., 260., 1000), (Some(984), 16));
        // Scrolled past a list that just got shorter: nothing in view yet.
        assert_eq!(built(9000., 260., 20), (None, 0));
        // Before the first layout a screenful is built.
        assert_eq!(built(0., 0., 1000), (Some(0), 66));
    }

    #[test]
    fn children_are_grouped_once_and_stay_in_their_collection() {
        let mut scene = Scene::empty();
        let parent = scene.add(Primitive::Cube);
        let kids: Vec<u64> = (0..3).map(|_| scene.add(Primitive::Cube)).collect();
        for &kid in &kids {
            scene.set_parent(kid, Some(parent), false).unwrap();
        }
        // A child linked into another collection is listed there instead.
        let other = scene.add_collection("Other", None).unwrap();
        scene.link_object(kids[2], other).unwrap();
        scene.unlink_object(kids[2], scene.root_collection).unwrap();
        let tree = Tree::new(&scene, BTreeSet::new(), None);
        let listed: Vec<u64> = tree
            .children(scene.object(parent).unwrap())
            .map(|o| o.id)
            .collect();
        assert_eq!(listed, kids[..2]);
        // Large flat scenes build the tree in linear time.
        let mut scene = Scene::empty();
        let root = scene.add(Primitive::Plane);
        for _ in 0..1500 {
            let id = scene.add(Primitive::Plane);
            scene.set_parent(id, Some(root), false).unwrap();
        }
        let started = std::time::Instant::now();
        let tree = Tree::new(&scene, BTreeSet::new(), None);
        let total: usize = scene.objects.iter().map(|o| tree.children(o).count()).sum();
        assert_eq!(total, 1500);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
