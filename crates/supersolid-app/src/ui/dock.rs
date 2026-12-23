//! The bottom dock under the viewport: a 32 px tab strip over a resizable
//! panel that can show one tab or two side by side.
//!
//! Tabs come from [`tabs`]. A feature adds its tab with one line there: a
//! [`DockTab`] names the tab and supplies its content, an optional toolbar
//! for the right of the strip, and a hook that runs when the tab is shown.
//!
//! Closed, the dock takes no room at all: its tabs fold into a slim switch
//! at the left of the status bar ([`statusbar_toggles`]), so the viewport
//! keeps the full height. ⌘J shows or hides the panel, ⌘⌥1 to ⌘⌥4 pick tabs
//! by position, and the split button shows a second tab beside the active
//! one.
use super::assets::{Icon, icon};
use super::components::*;
use super::tokens::*;
use crate::app::{Command, Studio};
use crate::theme::Colors;
use gpui::{prelude::*, *};

pub(crate) const STRIP: f32 = 32.;
pub(crate) const DEFAULT_HEIGHT: f32 = 320.;
pub(crate) const MIN_HEIGHT: f32 = 140.;
/// The panel never takes more than this share of the window height.
pub(crate) const MAX_FRACTION: f32 = 0.65;
/// Until the user sizes it, the panel takes this share of the room under
/// the title bar: 60 % for the graph or code, 40 % for the preview above.
pub(crate) const DEFAULT_SHARE: f32 = 0.6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DockCommand {
    /// Show or hide the panel, keeping the active tab.
    Toggle,
    /// Show the panel on this tab.
    Show(&'static str),
    /// Show the tab at this strip position (⌘⌥1 is position 0).
    ShowIndex(usize),
    /// Show a second tab beside the active one, or close the split.
    ToggleSplit,
}

pub(crate) type TabContent = fn(Colors, &Studio, &Window, &mut Context<Studio>) -> AnyElement;
pub(crate) type TabHook = fn(&mut Studio, &mut Window, &mut Context<Studio>);

/// One tab of the dock.
pub(crate) struct DockTab {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: Icon,
    pub content: TabContent,
    /// Controls drawn at the right of the strip while the tab is visible.
    pub toolbar: Option<TabContent>,
    /// Runs whenever the tab becomes visible.
    pub shown: Option<TabHook>,
}

/// The dock's tabs in strip order. Add a tab with one line here.
pub(crate) fn tabs() -> Vec<DockTab> {
    vec![
        crate::material_editor::nodes::tab(),
        crate::material_editor::code::tab(),
    ]
}

fn find(id: &str) -> Option<DockTab> {
    tabs().into_iter().find(|tab| tab.id == id)
}

#[derive(Clone, Debug)]
pub(crate) struct DockState {
    pub open: bool,
    pub active: &'static str,
    /// The tab shown at the right of a split panel.
    pub split: Option<&'static str>,
    pub height: f32,
    /// The user has sized the panel; until then it keeps `DEFAULT_SHARE`.
    pub sized: bool,
    /// The height drawn at the last layout.
    shown_height: std::cell::Cell<f32>,
    /// Pointer y and panel height when a resize began.
    resize: Option<(f32, f32)>,
    /// The tallest the panel may be at the last layout.
    limit: std::cell::Cell<f32>,
}

impl Default for DockState {
    fn default() -> Self {
        Self {
            open: false,
            active: "nodes",
            split: None,
            height: DEFAULT_HEIGHT,
            sized: false,
            shown_height: std::cell::Cell::new(DEFAULT_HEIGHT),
            resize: None,
            limit: std::cell::Cell::new(DEFAULT_HEIGHT * 2.),
        }
    }
}

impl DockState {
    pub(crate) fn shows(&self, id: &str) -> bool {
        self.open && (self.active == id || self.split == Some(id))
    }
    pub(crate) fn resizing(&self) -> bool {
        self.resize.is_some()
    }
}

impl Studio {
    pub(crate) fn execute_dock(
        &mut self,
        command: DockCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dock = &mut self.panels.dock;
        let shown = match command {
            DockCommand::Toggle => {
                dock.open = !dock.open;
                if !dock.open {
                    window.focus(&self.focus, cx);
                }
                dock.open.then_some(dock.active)
            }
            DockCommand::Show(id) => {
                if dock.split == Some(id) && dock.open {
                    dock.split = None;
                }
                dock.active = id;
                dock.open = true;
                Some(id)
            }
            DockCommand::ShowIndex(index) => match tabs().get(index) {
                Some(tab) => {
                    if dock.split == Some(tab.id) {
                        dock.split = None;
                    }
                    dock.active = tab.id;
                    dock.open = true;
                    Some(tab.id)
                }
                None => None,
            },
            DockCommand::ToggleSplit => {
                dock.open = true;
                if dock.split.is_some() {
                    dock.split = None;
                    None
                } else {
                    dock.split = tabs()
                        .into_iter()
                        .map(|tab| tab.id)
                        .find(|id| *id != dock.active);
                    dock.split
                }
            }
        };
        let visible: Vec<&'static str> = [Some(self.panels.dock.active), self.panels.dock.split]
            .into_iter()
            .flatten()
            .filter(|id| shown.is_some() || *id == self.panels.dock.active)
            .collect();
        if self.panels.dock.open {
            for id in visible {
                if let Some(hook) = find(id).and_then(|tab| tab.shown) {
                    hook(self, window, cx);
                }
            }
        }
        // The viewport changes size with the panel.
        self.invalidate(false, cx);
        cx.notify();
    }

    fn begin_dock_resize(
        &mut self,
        event: &MouseDownEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dock = &mut self.panels.dock;
        dock.height = dock.shown_height.get();
        dock.sized = true;
        dock.resize = Some((f32::from(event.position.y), dock.height));
        cx.stop_propagation();
        cx.notify();
    }
}

/// Global dock shortcuts, checked before other workspace keys. Returns true
/// when the key was used.
pub(crate) fn key(
    s: &mut Studio,
    event: &KeyDownEvent,
    window: &mut Window,
    cx: &mut Context<Studio>,
) -> bool {
    let mods = event.keystroke.modifiers;
    if !crate::command_modifier(mods) || event.is_held {
        return false;
    }
    let key = event.keystroke.key.as_str();
    let command = match key {
        "j" if !mods.alt && !mods.shift => DockCommand::Toggle,
        "1" | "2" | "3" | "4" if mods.alt => {
            DockCommand::ShowIndex(key.parse::<usize>().unwrap_or(1) - 1)
        }
        _ => return false,
    };
    s.execute(Command::Dock(command), window, cx);
    true
}

/// Command palette and tooltip text for dock commands.
pub(crate) fn command_info(command: DockCommand) -> crate::ui::commands::CommandInfo {
    let shortcut = |mac, other| Some(crate::platform_shortcut(mac, other));
    let (label, shortcut) = match command {
        DockCommand::Toggle => ("Show or hide the bottom dock", shortcut("⌘ J", "Ctrl J")),
        DockCommand::Show("nodes") | DockCommand::ShowIndex(0) => {
            ("Node editor", shortcut("⌘ ⌥ 1", "Ctrl Alt 1"))
        }
        DockCommand::Show("code") | DockCommand::ShowIndex(1) => {
            ("Shader code", shortcut("⌘ ⌥ 2", "Ctrl Alt 2"))
        }
        DockCommand::Show(_) | DockCommand::ShowIndex(_) => ("Show dock tab", None),
        DockCommand::ToggleSplit => ("Show two dock tabs side by side", None),
    };
    crate::ui::commands::CommandInfo {
        label,
        shortcut,
        detail: None,
    }
}

/// While a dock interaction is active, follow the pointer anywhere in the
/// window. `moved` and `released` receive window coordinates.
pub(crate) fn pointer_capture(
    cx: &mut Context<Studio>,
    moved: fn(&mut Studio, Point<Pixels>, Modifiers, &mut Context<Studio>),
    released: fn(&mut Studio, Point<Pixels>, Modifiers, &mut Window, &mut Context<Studio>),
) -> impl IntoElement {
    let entity = cx.entity().downgrade();
    canvas(
        |_, _, _| {},
        move |_, _, window, _| {
            let on_move = entity.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                if phase == DispatchPhase::Bubble {
                    let _ =
                        on_move.update(cx, |s, cx| moved(s, event.position, event.modifiers, cx));
                }
            });
            let on_up = entity.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Bubble {
                    let _ = on_up.update(cx, |s, cx| {
                        released(s, event.position, event.modifiers, window, cx)
                    });
                }
            });
        },
    )
    .absolute()
    .size_0()
}

fn resize_moved(s: &mut Studio, position: Point<Pixels>, _: Modifiers, cx: &mut Context<Studio>) {
    let dock = &mut s.panels.dock;
    if let Some((start, height)) = dock.resize {
        let limit = dock.limit.get().max(MIN_HEIGHT);
        dock.height = (height + start - f32::from(position.y)).clamp(MIN_HEIGHT, limit);
        s.invalidate(false, cx);
        cx.notify();
    }
}

fn resize_released(
    s: &mut Studio,
    _: Point<Pixels>,
    _: Modifiers,
    _: &mut Window,
    cx: &mut Context<Studio>,
) {
    s.panels.dock.resize = None;
    cx.notify();
}

/// Width the closed dock's status bar switch takes, for the status bar's
/// hint budget. Zero while the dock is open: the strip shows the tabs then.
pub(crate) fn statusbar_toggles_width(s: &Studio) -> f32 {
    if s.panels.dock.open {
        0.
    } else {
        tabs().len() as f32 * 64. + 16.
    }
}

/// The closed dock's tabs as a slim switch for the status bar. Picking one
/// opens the dock on it; the strip and its tabs return with the panel.
pub(crate) fn statusbar_toggles(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<Div> {
    if s.panels.dock.open {
        return None;
    }
    let mut track = row().h(px(STATUSBAR_SWITCH)).flex_shrink_0().gap(px(1.));
    for (index, tab) in tabs().into_iter().enumerate() {
        let id = tab.id;
        track = track.child(
            row()
                .id(ElementId::Name(format!("statusbar-dock-{id}").into()))
                .h_full()
                .px(px(SP_1_5))
                .gap(px(SP_1))
                .rounded(px(R_SM))
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .cursor_pointer()
                .hover(move |d| d.bg(rgb(t.control_hover)).text_color(rgb(t.text)))
                .child(icon(tab.icon, 12., t.text_faint))
                .child(tab.label)
                .tooltip(tip_detail(
                    t,
                    match id {
                        "nodes" => "Open the node editor",
                        "code" => "Open the shader code",
                        _ => tab.label,
                    },
                    "Docks under the viewport · ⌘J hides it again",
                    Some(match index {
                        0 => crate::platform_shortcut("⌘ ⌥ 1", "Ctrl Alt 1"),
                        1 => crate::platform_shortcut("⌘ ⌥ 2", "Ctrl Alt 2"),
                        2 => crate::platform_shortcut("⌘ ⌥ 3", "Ctrl Alt 3"),
                        _ => crate::platform_shortcut("⌘ ⌥ 4", "Ctrl Alt 4"),
                    }),
                ))
                .on_click(cx.listener(move |s, _, window, cx| {
                    cx.stop_propagation();
                    s.execute(Command::Dock(DockCommand::Show(id)), window, cx);
                })),
        );
    }
    Some(track)
}

/// Height of the status bar's dock switch.
const STATUSBAR_SWITCH: f32 = 20.;

/// The viewport with the dock beneath it.
pub(super) fn with_dock(
    t: Colors,
    s: &Studio,
    viewport: AnyElement,
    window: &Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let dock = &s.panels.dock;
    let total = f32::from(window.viewport_size().height);
    let limit = (total * MAX_FRACTION).max(MIN_HEIGHT);
    dock.limit.set(limit);
    let height = if dock.sized {
        dock.height
    } else {
        let room = total - super::TITLEBAR_HEIGHT - super::STATUSBAR_HEIGHT;
        (room * DEFAULT_SHARE).max(DEFAULT_HEIGHT)
    }
    .clamp(MIN_HEIGHT, limit);
    dock.shown_height.set(height);
    let tabs = tabs();
    let active = tabs
        .iter()
        .position(|tab| tab.id == dock.active)
        .unwrap_or(0);
    let split = dock
        .split
        .and_then(|id| tabs.iter().position(|tab| tab.id == id));
    col()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_1()
                .min_h(px(0.))
                .w_full()
                .overflow_hidden()
                .child(viewport),
        )
        // Closed, the dock is not drawn: the status bar holds its switch.
        .when(dock.open, |d| {
            d.child(
                col()
                    .id("dock")
                    .relative()
                    .flex_shrink_0()
                    .w_full()
                    .h(px(height))
                    .bg(rgb(t.surface))
                    .border_t_1()
                    .border_color(rgb(t.hairline))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(resize_handle(t, s, cx))
                    .child(strip(t, s, &tabs, active, split, window, cx))
                    .child(
                        row()
                            .flex_1()
                            .min_h(px(0.))
                            .w_full()
                            .items_start()
                            .border_t_1()
                            .border_color(rgb(t.hairline))
                            .child(pane(&tabs[active], t, s, window, cx))
                            .when_some(split, |d, index| {
                                d.child(div().w(px(1.)).h_full().bg(rgb(t.hairline)))
                                    .child(pane(&tabs[index], t, s, window, cx))
                            }),
                    )
                    .when(dock.resizing(), |d| {
                        d.child(pointer_capture(cx, resize_moved, resize_released))
                    }),
            )
        })
        .into_any_element()
}

fn pane(
    tab: &DockTab,
    t: Colors,
    s: &Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .flex_1()
        .min_w(px(0.))
        .h_full()
        .overflow_hidden()
        .child((tab.content)(t, s, window, cx))
}

fn resize_handle(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> impl IntoElement {
    let dragging = s.panels.dock.resizing();
    div()
        .id("dock-resize")
        .absolute()
        .left_0()
        .right_0()
        .top(px(-4.))
        .h(px(8.))
        .flex()
        .items_center()
        .cursor(CursorStyle::ResizeUpDown)
        .group("dock-resize")
        .child(
            div()
                .h(px(2.))
                .w_full()
                .when(dragging, |d| d.bg(rgb(t.accent)))
                .group_hover("dock-resize", move |d| d.bg(rgb(t.accent_border))),
        )
        .on_mouse_down(MouseButton::Left, cx.listener(Studio::begin_dock_resize))
        .on_click(cx.listener(|s, event: &ClickEvent, _, cx| {
            if event.click_count() == 2 {
                s.panels.dock.sized = false;
                s.invalidate(false, cx);
                cx.notify();
            }
        }))
}

fn strip(
    t: Colors,
    s: &Studio,
    tabs: &[DockTab],
    active: usize,
    split: Option<usize>,
    window: &Window,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let dock = &s.panels.dock;
    let toolbars: Vec<AnyElement> = [Some(active), split]
        .into_iter()
        .flatten()
        .filter(|_| dock.open)
        .filter_map(|index| tabs[index].toolbar.map(|toolbar| toolbar(t, s, window, cx)))
        .collect();
    let bar = row()
        .h(px(STRIP))
        .flex_shrink_0()
        .w_full()
        .px(px(SP_2))
        .gap(px(SP_1));
    // The tabs are one segmented control: one choice, shown as such.
    let mut track = segmented(t);
    for (index, tab) in tabs.iter().enumerate() {
        let on = dock.open && (index == active || Some(index) == split);
        let id = tab.id;
        track = track.child(
            segment(
                t,
                ElementId::Name(format!("dock-tab-{id}").into()),
                on,
                H_MD - 6.,
            )
            .px(px(SP_2))
            .child(icon(
                tab.icon,
                ICON_SM,
                if on { t.accent_text } else { t.text_muted },
            ))
            .child(tab.label)
            .tooltip(tip(
                t,
                tab.label,
                Some(match index {
                    0 => crate::platform_shortcut("⌘ ⌥ 1", "Ctrl Alt 1"),
                    1 => crate::platform_shortcut("⌘ ⌥ 2", "Ctrl Alt 2"),
                    2 => crate::platform_shortcut("⌘ ⌥ 3", "Ctrl Alt 3"),
                    _ => crate::platform_shortcut("⌘ ⌥ 4", "Ctrl Alt 4"),
                }),
            ))
            .on_click(cx.listener(move |s, _, window, cx| {
                cx.stop_propagation();
                let command = if s.panels.dock.open && s.panels.dock.active == id {
                    DockCommand::Toggle
                } else {
                    DockCommand::Show(id)
                };
                s.execute(Command::Dock(command), window, cx);
            })),
        );
    }
    let mut bar = bar.child(track).child(spacer());
    for (index, toolbar) in toolbars.into_iter().enumerate() {
        if index > 0 {
            bar = bar.child(vrule(t, 16.));
        }
        bar = bar.child(toolbar);
    }
    bar.child(vrule(t, 16.))
        .child(command_icon(
            t,
            "dock-split",
            Icon::Views,
            Command::Dock(DockCommand::ToggleSplit),
            dock.open && dock.split.is_some(),
            H_SM,
            cx,
        ))
        .child(command_icon(
            t,
            "dock-toggle",
            if dock.open {
                Icon::ChevronDown
            } else {
                Icon::ChevronUp
            },
            Command::Dock(DockCommand::Toggle),
            false,
            H_SM,
            cx,
        ))
}

/// A tab toolbar's status: a dot and a short state, as text rather than a
/// pill so it never reads as a control. A good state keeps muted text.
pub(crate) fn status_text(t: Colors, ink: u32, text: impl Into<SharedString>) -> Div {
    row()
        .h(px(H_SM))
        .px(px(SP_1))
        .gap(px(SP_1_5))
        .flex_shrink_0()
        .rounded(px(R_SM))
        .text_size(px(TEXT_SM))
        .font_weight(WEIGHT_MEDIUM)
        .text_color(rgb(if ink == t.success { t.text_muted } else { ink }))
        .tabular()
        .child(dot(ink, 6.))
        .child(text.into())
}

/// The empty state of a dock tab: a glyph, a title, a line and actions.
pub(crate) fn empty(
    t: Colors,
    glyph: Icon,
    title: &'static str,
    body: impl Into<SharedString>,
) -> Div {
    col()
        .size_full()
        .items_center()
        .justify_center()
        .gap(px(SP_2))
        .bg(rgb(t.sunken))
        .child(
            div()
                .size(px(40.))
                .rounded(px(R_LG))
                .bg(rgb(t.raised))
                .border_1()
                .border_color(rgb(t.border))
                .flex()
                .items_center()
                .justify_center()
                .child(icon(glyph, ICON_LG, t.text_muted)),
        )
        .child(
            div()
                .text_size(px(TEXT_LG))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text))
                .child(title),
        )
        .child(
            div()
                .max_w(px(380.))
                .text_center()
                .text_size(px(TEXT_MD))
                .line_height(px(17.))
                .text_color(rgb(t.text_muted))
                .child(body.into()),
        )
}
