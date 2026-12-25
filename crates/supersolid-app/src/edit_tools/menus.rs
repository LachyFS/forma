//! The edit menus: Merge (M), Delete (X), UV (U), the proportional falloff
//! picker, the Add modifier search and the modifier stack's action menus.
//! They open at the pointer (or under their button), take the arrow keys,
//! Return and Esc, and the Add modifier menu filters as you type.
use super::{Domain, Falloff, MergeKind, ModelCommand, Projection, command_info};
use crate::app::{Command, Studio};
use crate::ui::modifiers::{ModifierSection, ModifierType};
use glam::Vec2;
use gpui::{Context, KeyDownEvent, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EditMenu {
    Merge,
    Delete,
    Uv,
    Falloff,
    AddModifier,
    /// The modifier header's ⋯ menu.
    Stack,
    /// One modifier row's ⋯ menu.
    ModifierRow(u8),
}

impl EditMenu {
    pub(crate) fn width(self) -> f32 {
        match self {
            Self::Merge | Self::ModifierRow(_) => 200.,
            Self::Delete | Self::Stack => 220.,
            Self::Falloff => 240.,
            Self::Uv => 260.,
            Self::AddModifier => 320.,
        }
    }

    pub(crate) fn title(self) -> Option<&'static str> {
        match self {
            Self::Merge => Some("Merge"),
            Self::Delete => Some("Delete"),
            Self::Uv => Some("UV"),
            Self::Falloff => Some("Proportional falloff"),
            _ => None,
        }
    }
}

/// The open menu.
#[derive(Clone, Debug)]
pub(crate) struct MenuState {
    pub kind: EditMenu,
    /// Window position the menu opens from.
    pub anchor: Vec2,
    /// Highlighted row (an index into `items`).
    pub index: usize,
    /// Add modifier search text.
    pub query: String,
}

#[derive(Clone, Debug)]
pub(crate) enum MenuItem {
    Heading(&'static str),
    Action {
        command: ModelCommand,
        label: &'static str,
        detail: Option<&'static str>,
        shortcut: Option<&'static str>,
        checked: bool,
        danger: bool,
    },
}

impl MenuItem {
    pub(crate) fn command(&self) -> Option<ModelCommand> {
        match self {
            Self::Action { command, .. } => Some(*command),
            Self::Heading(_) => None,
        }
    }
}

fn action(command: ModelCommand) -> MenuItem {
    let info = command_info(command);
    MenuItem::Action {
        command,
        label: info.label,
        detail: info.detail,
        shortcut: info.shortcut,
        checked: false,
        danger: false,
    }
}

fn checked(command: ModelCommand, on: bool) -> MenuItem {
    match action(command) {
        MenuItem::Action {
            command,
            label,
            detail,
            shortcut,
            danger,
            ..
        } => MenuItem::Action {
            command,
            label,
            detail,
            shortcut,
            checked: on,
            danger,
        },
        heading => heading,
    }
}

fn labelled(command: ModelCommand, label: &'static str) -> MenuItem {
    match action(command) {
        MenuItem::Action {
            command,
            detail,
            shortcut,
            checked,
            danger,
            ..
        } => MenuItem::Action {
            command,
            label,
            detail,
            shortcut,
            checked,
            danger,
        },
        heading => heading,
    }
}

/// `item` showing its number in the menu instead of a shortcut that starts
/// with opening this menu.
fn numbered(mut item: MenuItem) -> MenuItem {
    if let MenuItem::Action { shortcut, .. } = &mut item {
        *shortcut = None;
    }
    item
}

fn danger(item: MenuItem) -> MenuItem {
    match item {
        MenuItem::Action {
            command,
            label,
            detail,
            shortcut,
            checked,
            ..
        } => MenuItem::Action {
            command,
            label,
            detail,
            shortcut,
            checked,
            danger: true,
        },
        heading => heading,
    }
}

/// Whether every word of `query` appears in the modifier's name, section or
/// description.
pub(crate) fn modifier_matches(kind: ModifierType, query: &str) -> bool {
    let haystack = format!(
        "{} {} {}",
        kind.label(),
        kind.section().label(),
        kind.description()
    )
    .to_lowercase();
    query
        .to_lowercase()
        .split_whitespace()
        .all(|word| haystack.contains(word))
}

/// Rows of the Add modifier menu: recently added first, then each section.
pub(crate) fn add_modifier_items(query: &str, recent: &[ModifierType]) -> Vec<MenuItem> {
    let mut items = Vec::new();
    let recent: Vec<ModifierType> = recent
        .iter()
        .copied()
        .filter(|kind| modifier_matches(*kind, query))
        .collect();
    if query.trim().is_empty() && !recent.is_empty() {
        items.push(MenuItem::Heading("Recent"));
        items.extend(
            recent
                .iter()
                .map(|kind| action(ModelCommand::AddModifier(*kind))),
        );
    }
    for section in ModifierSection::ALL {
        let kinds: Vec<ModifierType> = ModifierType::ALL
            .into_iter()
            .filter(|kind| kind.section() == section && modifier_matches(*kind, query))
            .filter(|kind| !(query.trim().is_empty() && recent.contains(kind)))
            .collect();
        if kinds.is_empty() {
            continue;
        }
        items.push(MenuItem::Heading(section.label()));
        items.extend(
            kinds
                .into_iter()
                .map(|kind| action(ModelCommand::AddModifier(kind))),
        );
    }
    items
}

pub(crate) fn items(studio: &Studio, menu: &MenuState) -> Vec<MenuItem> {
    use ModelCommand as M;
    match menu.kind {
        EditMenu::Merge => {
            let mut items = vec![
                action(M::Merge(MergeKind::Center)),
                action(M::Merge(MergeKind::Collapse)),
                action(M::Merge(MergeKind::Distance)),
            ];
            // Only where the clicks say which vertex was last or first, and
            // at the end, so every row keeps its number.
            let [first, last] = studio.clicked_ends();
            if last.is_some() {
                items.push(action(M::Merge(MergeKind::Last)));
            }
            if first.is_some() {
                items.push(action(M::Merge(MergeKind::First)));
            }
            items
        }
        EditMenu::Delete => vec![
            MenuItem::Heading("Delete"),
            danger(action(M::Delete(Domain::Vertices))),
            danger(action(M::Delete(Domain::Edges))),
            danger(action(M::Delete(Domain::Faces))),
            MenuItem::Heading("Dissolve, keeping the surface"),
            labelled(M::Dissolve(Domain::Vertices), "Vertices"),
            labelled(M::Dissolve(Domain::Edges), "Edges"),
            labelled(M::Dissolve(Domain::Faces), "Faces"),
        ],
        EditMenu::Uv => vec![
            MenuItem::Heading("Unwrap"),
            numbered(labelled(M::Unwrap(false), "Unwrap · angle based")),
            labelled(M::Unwrap(true), "Unwrap · conformal"),
            action(M::Project(Projection::Smart)),
            MenuItem::Heading("Project"),
            labelled(M::Project(Projection::Cube), "Cube"),
            labelled(M::Project(Projection::Cylinder), "Cylinder"),
            labelled(M::Project(Projection::Sphere), "Sphere"),
            MenuItem::Heading("Islands and seams"),
            action(M::PackIslands),
            action(M::RotateUvs),
            action(M::MirrorUvs),
            action(M::AverageIslandScale),
            action(M::Seam(true)),
            action(M::Seam(false)),
            action(M::SeamsFromIslands),
            checked(M::ToggleUvEditor, studio.uv_editor_visible()),
        ],
        EditMenu::Falloff => {
            let p = studio.model.proportional;
            let mut items: Vec<MenuItem> = Falloff::ALL
                .into_iter()
                .map(|falloff| checked(M::SetFalloff(falloff), p.falloff == falloff))
                .collect();
            items.push(MenuItem::Heading("Reach"));
            items.push(checked(M::ToggleConnected, p.connected));
            items
        }
        EditMenu::AddModifier => add_modifier_items(&menu.query, &studio.model.modifiers.recent),
        EditMenu::Stack => vec![
            action(M::ApplyAllModifiers),
            action(M::CollapseModifiers),
            action(M::CopyModifiersToSelected),
        ],
        EditMenu::ModifierRow(index) => {
            let count = studio
                .selected
                .and_then(|id| studio.scene.object_modifiers(id))
                .map_or(0, <[_]>::len);
            let mut items = vec![
                action(M::ApplyModifier(index)),
                action(M::DuplicateModifier(index)),
            ];
            if index > 0 {
                items.push(labelled(M::MoveModifier(index, index - 1), "Move up"));
            }
            if (index as usize) + 1 < count {
                items.push(labelled(M::MoveModifier(index, index + 1), "Move down"));
            }
            items.push(danger(action(M::RemoveModifier(index))));
            items
        }
    }
}

/// The first action at or after `from` in direction `step`, wrapping.
pub(crate) fn step(items: &[MenuItem], from: usize, step: isize) -> usize {
    let len = items.len() as isize;
    if len == 0 {
        return 0;
    }
    let mut index = from as isize;
    for _ in 0..len {
        index = (index + step).rem_euclid(len);
        if items[index as usize].command().is_some() {
            return index as usize;
        }
    }
    from
}

pub(crate) fn first(items: &[MenuItem]) -> usize {
    items
        .iter()
        .position(|i| i.command().is_some())
        .unwrap_or(0)
}

impl Studio {
    pub(crate) fn open_edit_menu(
        &mut self,
        kind: EditMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let needs_mesh = matches!(kind, EditMenu::Merge | EditMenu::Delete | EditMenu::Uv);
        if needs_mesh && !self.mesh_editing() {
            self.status = "Edit a mesh first · Tab enters Edit mode".into();
            return;
        }
        let pointer = window.mouse_position();
        let mut menu = MenuState {
            kind,
            anchor: Vec2::new(pointer.x.into(), pointer.y.into()),
            index: 0,
            query: String::new(),
        };
        menu.index = first(&items(self, &menu));
        self.model.menu = Some(menu);
        cx.notify();
    }

    /// Keys while a menu is open; it takes every key.
    pub(crate) fn menu_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let key = event.keystroke.key.as_str();
        let mods = event.keystroke.modifiers;
        let Some(menu) = self.model.menu.clone() else {
            return false;
        };
        let list = items(self, &menu);
        match key {
            "escape" => self.model.menu = None,
            "up" => self.model.menu.as_mut().unwrap().index = step(&list, menu.index, -1),
            "down" => self.model.menu.as_mut().unwrap().index = step(&list, menu.index, 1),
            "enter" => {
                if let Some(command) = list.get(menu.index).and_then(MenuItem::command) {
                    self.model.menu = None;
                    self.execute(Command::Model(command), window, cx);
                }
            }
            "backspace" if menu.kind == EditMenu::AddModifier => {
                let menu = self.model.menu.as_mut().unwrap();
                menu.query.pop();
                let list = items(self, self.model.menu.as_ref().unwrap());
                self.model.menu.as_mut().unwrap().index = first(&list);
            }
            _ => {
                let typed = event
                    .keystroke
                    .key_char
                    .as_deref()
                    .filter(|c| !c.chars().any(char::is_control));
                if menu.kind == EditMenu::AddModifier
                    && !mods.platform
                    && !mods.control
                    && let Some(chars) = typed
                    && menu.query.len() < 40
                {
                    self.model.menu.as_mut().unwrap().query.push_str(chars);
                    let list = items(self, self.model.menu.as_ref().unwrap());
                    self.model.menu.as_mut().unwrap().index = first(&list);
                } else if menu.kind != EditMenu::AddModifier
                    && let Some(chars) = typed
                    && let Some(digit) = chars.chars().next().and_then(|c| c.to_digit(10))
                {
                    // 1–9 run the menu's nth action.
                    let actions: Vec<ModelCommand> =
                        list.iter().filter_map(MenuItem::command).collect();
                    if let Some(command) = actions.get((digit as usize).wrapping_sub(1)) {
                        self.model.menu = None;
                        self.execute(Command::Model(*command), window, cx);
                    }
                } else if mods.platform || mods.control {
                    // Let shortcuts such as undo through, closing the menu.
                    self.model.menu = None;
                    cx.notify();
                    return false;
                }
            }
        }
        cx.notify();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_modifier_search_matches_names_sections_and_descriptions() {
        let commands = |query: &str| -> Vec<ModelCommand> {
            add_modifier_items(query, &[])
                .iter()
                .filter_map(MenuItem::command)
                .collect()
        };
        assert!(commands("").len() >= 15);
        assert_eq!(
            commands("subd"),
            [ModelCommand::AddModifier(ModifierType::Subdivision)]
        );
        assert!(commands("deform").contains(&ModelCommand::AddModifier(ModifierType::Smooth)));
        assert!(commands("no such modifier").is_empty());
    }

    #[test]
    fn recent_modifiers_lead_and_are_not_repeated() {
        let items = add_modifier_items("", &[ModifierType::Bevel]);
        assert!(matches!(items[0], MenuItem::Heading("Recent")));
        assert_eq!(
            items[1].command(),
            Some(ModelCommand::AddModifier(ModifierType::Bevel))
        );
        let bevels = items
            .iter()
            .filter(|i| i.command() == Some(ModelCommand::AddModifier(ModifierType::Bevel)))
            .count();
        assert_eq!(bevels, 1);
        let first_action = first(&items);
        assert_eq!(step(&items, first_action, -1), items.len() - 1);
    }
}
