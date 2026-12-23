//! Dropdown menus (Add, Views): anchored to their trigger, keyboard
//! navigable, and dismissed by Escape or any press outside. Typing while the
//! Add menu is open filters it.
use super::super::assets::{Icon, icon};
use super::super::commands::{
    MESH_DETAIL, PART_DETAIL, SKETCH_DETAIL, command_icon, command_info, command_keywords,
};
use super::super::components::*;
use super::super::tokens::*;
use super::super::{Anchor, MenuKind, hud::view_name};
use super::{
    backdrop, contain, float_border, float_shadow, heading, pop_in, selected_fill, selection_bar,
};
use crate::app::{Command, Studio};
use crate::cad::{CadCommand, PartShape};
use crate::sketch::DrawCommand;
use crate::theme::Colors;
use crate::ui::light_inspector::LightCommand;
use gpui::{prelude::*, *};
use std::ops::Range;
use supersolid_core::{LightKind, Primitive};

const ADD_WIDTH: f32 = 280.;
const VIEW_WIDTH: f32 = 224.;
/// Menu rows and section headings. Dense enough that the Add menu, with all
/// four sections open, stays well clear of the bottom of a 960 px window.
const ITEM_H: f32 = H_SM;
const HEADING_H: f32 = 20.;
/// Space between a menu and the edge of the control that opened it.
const MENU_GAP: f32 = SP_2;
/// Longest filter the Add menu accepts; anything longer matches nothing.
const QUERY_MAX: usize = 40;

#[derive(Clone, Copy)]
pub(crate) enum MenuItem {
    /// A section title and a short note on what the section makes. The note
    /// is shown in the footer while one of the section's items is highlighted.
    Heading(&'static str, Option<&'static str>),
    Action {
        command: Command,
        label: &'static str,
        checked: bool,
        /// A muted second word after the label ("Wavefront mesh").
        note: Option<&'static str>,
    },
    Separator,
}

impl MenuItem {
    pub(crate) fn command(&self) -> Option<Command> {
        match self {
            Self::Action { command, .. } => Some(*command),
            _ => None,
        }
    }
}

fn light(command: LightCommand) -> Command {
    Command::Prop(crate::props::PropCommand::Light(command))
}

fn action(command: Command, label: &'static str) -> MenuItem {
    MenuItem::Action {
        command,
        label,
        checked: false,
        note: None,
    }
}

/// An import row: the format, and what it becomes in the scene.
fn import(command: Command, label: &'static str, note: &'static str) -> MenuItem {
    MenuItem::Action {
        command,
        label,
        checked: false,
        note: Some(note),
    }
}

pub(crate) fn items(kind: MenuKind, camera: supersolid_core::Camera) -> Vec<MenuItem> {
    match kind {
        MenuKind::Add => vec![
            MenuItem::Heading("Mesh", Some(MESH_DETAIL)),
            action(Command::Add(Primitive::Cube), "Cube"),
            action(Command::Add(Primitive::Sphere), "Sphere"),
            action(Command::Add(Primitive::Cylinder), "Cylinder"),
            action(Command::Add(Primitive::Torus), "Torus"),
            action(Command::Add(Primitive::Plane), "Plane"),
            MenuItem::Heading("Part", Some(PART_DETAIL)),
            action(Command::Cad(CadCommand::AddPart(PartShape::Box)), "Box"),
            action(
                Command::Cad(CadCommand::AddPart(PartShape::Cylinder)),
                "Cylinder",
            ),
            action(
                Command::Cad(CadCommand::AddPart(PartShape::Sphere)),
                "Sphere",
            ),
            MenuItem::Heading(
                "Light",
                Some("Lights the scene in Material Preview and Rendered"),
            ),
            action(light(LightCommand::Add(LightKind::Point)), "Point"),
            action(light(LightCommand::Add(LightKind::Spot)), "Spot"),
            action(light(LightCommand::Add(LightKind::Sun)), "Sun"),
            action(light(LightCommand::Add(LightKind::Area)), "Area"),
            action(light(LightCommand::AddRig), "Three-point rig"),
            MenuItem::Heading("Sketch", Some(SKETCH_DETAIL)),
            action(Command::Draw(DrawCommand::NewSketch), "New sketch"),
            MenuItem::Heading("Import", Some("Meshes or parts from a file")),
            import(
                Command::ImportGltf,
                "glTF…",
                "Scene with materials and lights",
            ),
            import(Command::ImportObj, "OBJ…", "Wavefront mesh"),
            import(Command::ImportStl, "STL…", "Triangle mesh"),
            import(Command::Cad(CadCommand::ImportStep), "STEP…", "Solid part"),
        ],
        MenuKind::View => {
            let current = view_name(camera);
            let view = |command, label: &'static str| MenuItem::Action {
                command,
                label,
                checked: current == label,
                note: None,
            };
            vec![
                view(Command::ViewFront, "Front"),
                view(Command::ViewBack, "Back"),
                view(Command::ViewRight, "Right"),
                view(Command::ViewLeft, "Left"),
                view(Command::ViewTop, "Top"),
                view(Command::ViewBottom, "Bottom"),
                MenuItem::Separator,
                MenuItem::Action {
                    command: Command::ToggleProjection,
                    label: "Orthographic",
                    checked: camera.orthographic,
                    note: None,
                },
                action(Command::ViewPerspective, "Reset perspective"),
                MenuItem::Separator,
                action(Command::FrameSelected, "Frame selection"),
                action(Command::FrameAll, "Frame all"),
            ]
        }
    }
}

fn query_words(query: &str) -> Vec<String> {
    query
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect()
}

/// Whether every query word occurs in the item's label, its section, or the
/// words its command answers to ("part cyl" finds the cylinder part).
fn item_matches(label: &str, section: &str, command: Command, words: &[String]) -> bool {
    let haystack = format!(
        "{label} {section} {} {}",
        command_info(command).label,
        command_keywords(command)
    )
    .to_ascii_lowercase();
    words.iter().all(|word| haystack.contains(word.as_str()))
}

/// Byte ranges of `label` that a query word matched, for highlighting.
fn label_matches(label: &str, words: &[String]) -> Vec<Range<usize>> {
    let lower = label.to_ascii_lowercase();
    let mut ranges: Vec<Range<usize>> = words
        .iter()
        .filter_map(|word| {
            lower
                .find(word.as_str())
                .map(|start| start..start + word.len())
        })
        .collect();
    ranges.sort_by_key(|range| range.start);
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        match merged.last_mut() {
            Some(last) if range.start <= last.end => last.end = last.end.max(range.end),
            _ => merged.push(range),
        }
    }
    merged
}

/// The menu as drawn: with a query, only matching actions, under the
/// headings of the sections they belong to. Headings are the only breaks
/// between sections.
pub(crate) fn visible_items(
    kind: MenuKind,
    camera: supersolid_core::Camera,
    query: &str,
) -> Vec<MenuItem> {
    let all = items(kind, camera);
    let words = query_words(query);
    if words.is_empty() {
        return all;
    }
    let mut sections: Vec<(Option<MenuItem>, Vec<MenuItem>)> = vec![(None, Vec::new())];
    let mut section = "";
    for item in all {
        match item {
            MenuItem::Heading(title, _) => {
                section = title;
                sections.push((Some(item), Vec::new()));
            }
            MenuItem::Separator => {}
            MenuItem::Action {
                command,
                label,
                note,
                ..
            } => {
                let label = match note {
                    Some(note) => format!("{label} {note}"),
                    None => label.to_owned(),
                };
                if item_matches(&label, section, command, &words) {
                    sections.last_mut().unwrap().1.push(item);
                }
            }
        }
    }
    let mut visible = Vec::new();
    for (heading, actions) in sections.into_iter().filter(|(_, a)| !a.is_empty()) {
        if heading.is_none() && !visible.is_empty() {
            visible.push(MenuItem::Separator);
        }
        visible.extend(heading);
        visible.extend(actions);
    }
    visible
}

fn is_named_view(command: Command) -> bool {
    matches!(
        command,
        Command::ViewFront
            | Command::ViewBack
            | Command::ViewRight
            | Command::ViewLeft
            | Command::ViewTop
            | Command::ViewBottom
    )
}

/// The note of the section holding item `index`, for the footer.
fn section_note(items: &[MenuItem], index: usize) -> Option<&'static str> {
    items[..=index.min(items.len().saturating_sub(1))]
        .iter()
        .rev()
        .find_map(|item| match item {
            MenuItem::Heading(_, note) => Some(*note),
            _ => None,
        })
        .flatten()
}

/// What the highlighted item makes, for the footer: its name and what it
/// becomes, so the footer says more than the section heading above it.
fn item_note(items: &[MenuItem], index: usize) -> Option<SharedString> {
    let MenuItem::Action { command, label, .. } = items.get(index)? else {
        return None;
    };
    let made = match command {
        Command::Add(_) => "editable polygon mesh",
        Command::Cad(CadCommand::AddPart(_)) => "parametric solid, editable in the timeline",
        Command::Draw(_) => "profiles on a plane, to extrude into a part",
        Command::ImportObj | Command::ImportStl => "opens as an editable polygon mesh",
        Command::ImportGltf => "opens its objects, materials, lights and cameras",
        Command::Cad(CadCommand::ImportStep) => "opens as a solid part",
        _ => return section_note(items, index).map(SharedString::from),
    };
    let name = label.trim_end_matches('\u{2026}');
    Some(format!("{name} \u{b7} {made}").into())
}

fn first_action(items: &[MenuItem]) -> usize {
    items
        .iter()
        .position(|item| item.command().is_some())
        .unwrap_or(0)
}

pub(crate) fn first_item(kind: MenuKind) -> usize {
    first_action(&items(kind, supersolid_core::Camera::default()))
}

/// Next actionable item in `direction`, wrapping and skipping headings.
pub(crate) fn step(items: &[MenuItem], index: usize, direction: isize) -> usize {
    let count = items.len() as isize;
    if count == 0 {
        return 0;
    }
    let mut next = index as isize;
    for _ in 0..count {
        next = (next + direction).rem_euclid(count);
        if items[next as usize].command().is_some() {
            return next as usize;
        }
    }
    index
}

/// Keyboard handling for an open dropdown. Returns whether it consumed the
/// key; every key is consumed while a menu is open. In the Add menu, typing
/// filters, Backspace edits the filter and Escape clears it before closing.
pub(crate) fn handle_key(
    s: &mut Studio,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> bool {
    let Some(menu) = s.panels.menu.as_mut() else {
        return false;
    };
    let items = visible_items(menu.kind, s.scene.camera, &menu.query);
    let keystroke = &event.keystroke;
    let filterable = menu.kind == MenuKind::Add;
    let mut refilter = false;
    match keystroke.key.as_str() {
        "escape" if !menu.query.is_empty() => {
            menu.query.clear();
            refilter = true;
        }
        "escape" => s.panels.menu = None,
        "up" => menu.index = step(&items, menu.index, -1),
        "down" => menu.index = step(&items, menu.index, 1),
        "enter" => {
            if let Some(command) = items.get(menu.index).and_then(|item| item.command()) {
                s.panels.menu = None;
                s.execute(command, window, cx);
            }
        }
        "backspace" if filterable => {
            menu.query.pop();
            refilter = true;
        }
        _ => {
            if filterable
                && !keystroke.modifiers.platform
                && !keystroke.modifiers.control
                && let Some(text) = &keystroke.key_char
                && !text.chars().any(char::is_control)
                && menu.query.len() + text.len() <= QUERY_MAX
                && !(menu.query.is_empty() && text.trim().is_empty())
            {
                menu.query.push_str(text);
                refilter = true;
            }
        }
    }
    if refilter && let Some(menu) = s.panels.menu.as_mut() {
        menu.index = first_action(&visible_items(menu.kind, s.scene.camera, &menu.query));
    }
    cx.notify();
    true
}

/// The Add menu's filter line: what was typed, or how to start.
fn filter_field(t: Colors, query: &str) -> Div {
    let caret = || div().w(px(1.5)).h(px(15.)).bg(rgb(t.focus));
    row()
        .flex_shrink_0()
        .h(px(H_LG))
        .px(px(SP_3))
        .gap(px(SP_2))
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(icon(Icon::Search, ICON_SM, t.text_muted))
        .child(
            row()
                .flex_1()
                .min_w(px(0.))
                .overflow_hidden()
                .whitespace_nowrap()
                .text_size(px(TEXT_LG))
                .when(query.is_empty(), |d| {
                    d.child(caret().mr(px(1.)))
                        .child(div().text_color(rgb(t.text_faint)).child("Type to filter"))
                })
                .when(!query.is_empty(), |d| {
                    d.child(
                        div()
                            .text_color(rgb(t.text))
                            .child(SharedString::from(query.to_owned())),
                    )
                    .child(caret().ml(px(1.)))
                }),
        )
}

/// What the highlighted item's section makes, and the key that adds it: the
/// palette's footer pattern, so section headings stay one word.
fn footer(t: Colors, note: Option<SharedString>) -> Div {
    // Two lines tall for every item, so arrowing through the list never
    // makes the footer jump between one and two lines.
    row()
        .flex_shrink_0()
        .h(px(42.))
        .px(px(SP_3))
        .gap(px(SP_3))
        .border_t_1()
        .border_color(rgb(t.hairline))
        .bg(rgb(t.raised))
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .max_h(px(30.))
                .overflow_hidden()
                .text_size(px(TEXT_SM))
                .line_height(px(15.))
                .text_color(rgb(t.text_muted))
                .when_some(note, |d, note| d.child(note)),
        )
        .child(hint(t, "Return", "Add"))
}

pub(super) fn overlay(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> AnyElement {
    let menu = s.panels.menu.as_ref().unwrap();
    let anchor = menu.anchor;
    let selected = menu.index;
    let kind = menu.kind;
    let add = kind == MenuKind::Add;
    let query = menu.query.clone();
    let words = query_words(&query);
    let items = visible_items(kind, s.scene.camera, &query);
    let note = (!items.is_empty())
        .then(|| item_note(&items, selected))
        .flatten();
    // Rail menus open beside the rail, level with their button; others drop
    // below their trigger. `RAIL_EDGE` is the rail's padding and border
    // around the button, so the gap is measured from the rail itself.
    const RAIL_EDGE: f32 = 4.;
    let (position, corner) = match menu.from {
        Anchor::ToolRail => (
            point(anchor.right() + px(RAIL_EDGE + MENU_GAP), anchor.top()),
            gpui::Anchor::TopLeft,
        ),
        Anchor::Outliner | Anchor::ViewHud => (
            point(anchor.right(), anchor.bottom() + px(MENU_GAP)),
            gpui::Anchor::TopRight,
        ),
    };
    let mut list = col().p(px(SP_1));
    if items.is_empty() {
        list = list.child(
            col()
                .items_center()
                .py(px(SP_4))
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(TEXT_LG))
                        .text_color(rgb(t.text))
                        .child(format!("No matches for \u{201c}{query}\u{201d}")),
                )
                .child(caption(t, "Backspace to edit, Esc to clear")),
        );
    }
    for (index, item) in items.into_iter().enumerate() {
        list = match item {
            // The section's name alone; what it makes is in the footer.
            MenuItem::Heading(label, _) => list.child(
                heading(t, label)
                    .h(px(HEADING_H))
                    .text_color(rgb(t.text))
                    .when(index > 0, |d| d.mt(px(SP_2))),
            ),
            MenuItem::Separator => list.child(
                div()
                    .my(px(SP_1))
                    .mx(px(SP_2))
                    .h(px(1.))
                    .bg(rgb(t.hairline)),
            ),
            MenuItem::Action {
                command,
                label,
                checked,
                note,
            } => {
                let active = index == selected;
                let info = command_info(command);
                let highlight = HighlightStyle {
                    color: Some(hex(t.accent_text)),
                    font_weight: Some(WEIGHT_SEMIBOLD),
                    ..Default::default()
                };
                list.child(
                    row()
                        .id(("menu-item", index))
                        .relative()
                        .h(px(ITEM_H))
                        .flex_shrink_0()
                        .px(px(SP_2))
                        .gap(px(SP_2 + 2.))
                        .rounded(px(R_SM + 1.))
                        .cursor_pointer()
                        // The same highlight as the palette: a soft fill
                        // with the accent bar at the left edge.
                        .bg(if active { selected_fill(t) } else { clear() })
                        .when(active, |d| d.child(selection_bar(t.accent, 6.)))
                        // Named views share one glyph; repeating it adds noise.
                        .child(
                            match command_icon(command)
                                .filter(|_| kind != MenuKind::View || !is_named_view(command))
                            {
                                Some(glyph) => icon(
                                    glyph,
                                    ICON_MD,
                                    // Teal means selected; parts keep their own
                                    // glyph shapes instead of an accent tint.
                                    if active { t.text } else { t.text_muted },
                                )
                                .into_any_element(),
                                None => div().w(px(ICON_MD)).flex_shrink_0().into_any_element(),
                            },
                        )
                        .child(
                            row()
                                .flex_1()
                                .min_w(px(0.))
                                .gap(px(SP_1_5))
                                .child(
                                    div()
                                        .flex_shrink_0()
                                        .text_size(px(TEXT_LG))
                                        .text_color(rgb(t.text))
                                        .child(
                                            StyledText::new(label).with_highlights(
                                                label_matches(label, &words)
                                                    .into_iter()
                                                    .map(|range| (range, highlight)),
                                            ),
                                        ),
                                )
                                .when_some(note, |d, note| {
                                    d.child(
                                        div()
                                            .min_w(px(0.))
                                            .truncate()
                                            .text_size(px(TEXT_MD))
                                            .text_color(rgb(t.text_muted))
                                            .child(note),
                                    )
                                }),
                        )
                        .when(checked, |d| {
                            d.child(icon(Icon::Check, ICON_SM, t.accent_text))
                        })
                        .when_some(info.shortcut, |d, shortcut| d.child(keycaps(t, shortcut)))
                        .on_hover(cx.listener(move |s, hovered, _, cx| {
                            if *hovered
                                && let Some(menu) = s.panels.menu.as_mut()
                                && menu.index != index
                            {
                                menu.index = index;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.panels.close_menu();
                            s.execute(command, w, cx);
                        })),
                )
            }
        };
    }
    let card = popover(t)
        .p(px(0.))
        .w(px(if add { ADD_WIDTH } else { VIEW_WIDTH }))
        .border_color(float_border(t))
        .shadow(float_shadow(t))
        .when(add, |d| d.child(filter_field(t, &query)))
        .child(list)
        .when(add, |d| d.child(footer(t, note)));
    backdrop(
        t,
        "menu-backdrop",
        false,
        |s, _, cx| {
            s.panels.close_menu();
            cx.notify();
        },
        cx,
    )
    .child(
        anchored()
            .position(position)
            .anchor(corner)
            .snap_to_window_with_margin(px(SP_2))
            .child(pop_in(contain(card.id("menu")), ("menu", kind as usize))),
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::{MenuItem, MenuKind, first_item, items, label_matches, step, visible_items};
    use crate::app::Command;
    use crate::cad::{CadCommand, PartShape};
    use supersolid_core::Primitive;

    #[test]
    fn keyboard_steps_skip_headings_and_wrap() {
        let items = items(MenuKind::Add, supersolid_core::Camera::default());
        let first = first_item(MenuKind::Add);
        assert_eq!(items[first].command(), Some(Command::Add(Primitive::Cube)));
        let last = step(&items, first, -1);
        assert_eq!(
            items[last].command(),
            Some(Command::Cad(CadCommand::ImportStep))
        );
        assert_eq!(step(&items, last, 1), first);
        let plane = items
            .iter()
            .position(|item| item.command() == Some(Command::Add(Primitive::Plane)))
            .unwrap();
        assert_eq!(
            items[step(&items, plane, 1)].command(),
            Some(Command::Cad(CadCommand::AddPart(PartShape::Box)))
        );
    }

    #[test]
    fn typing_filters_by_label_and_section_and_keeps_headings() {
        let camera = supersolid_core::Camera::default();
        let commands = |query: &str| -> Vec<Command> {
            visible_items(MenuKind::Add, camera, query)
                .iter()
                .filter_map(MenuItem::command)
                .collect()
        };
        assert_eq!(
            commands("cyl"),
            [
                Command::Add(Primitive::Cylinder),
                Command::Cad(CadCommand::AddPart(PartShape::Cylinder)),
            ]
        );
        // A section name narrows to that section.
        assert_eq!(
            commands("part cyl"),
            [Command::Cad(CadCommand::AddPart(PartShape::Cylinder))]
        );
        assert!(commands("no such thing").is_empty());
        // Matches keep their section heading, which is the only break
        // between sections.
        let shown = visible_items(MenuKind::Add, camera, "sphere");
        assert!(matches!(shown[0], MenuItem::Heading("Mesh", _)));
        assert!(matches!(shown[2], MenuItem::Heading("Part", _)));
        assert_eq!(shown.len(), 4);
        // An import row's note is searchable ("wavefront" finds OBJ).
        assert_eq!(commands("wavefront"), [Command::ImportObj]);
        // The footer describes the highlighted item, not its section.
        let all = items(MenuKind::Add, camera);
        let row_of = |command| {
            all.iter()
                .position(|item| item.command() == Some(command))
                .unwrap()
        };
        assert_eq!(
            super::item_note(&all, row_of(Command::Cad(CadCommand::ImportStep)))
                .map(|note| note.to_string()),
            Some("STEP \u{b7} opens as a solid part".to_owned())
        );
        assert_eq!(
            super::item_note(&all, row_of(Command::Add(Primitive::Cube)))
                .map(|note| note.to_string()),
            Some("Cube \u{b7} editable polygon mesh".to_owned())
        );
        // Matched words highlight separately; touching ones join.
        let ranges = label_matches("Cylinder", &["der".into(), "cy".into()]);
        assert_eq!(ranges, [0..2, 5..8]);
        let joined = label_matches("Cylinder", &["lin".into(), "cy".into()]);
        assert_eq!((joined.len(), joined[0].clone()), (1, 0..5));
    }
}
