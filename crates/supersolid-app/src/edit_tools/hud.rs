//! The modelling tools' surfaces, built from the design-system components:
//! the HUD bar (bottom center), the adjust-last-operation panel (bottom
//! left), the Edit sub-toolbar chips (proportional editing and the UV
//! editor), the inspector's Edit actions and the floating edit menus.
use super::menus::{self, EditMenu, MenuItem};
use super::tool::{Phase, ToolKind};
use super::{ModelCommand, ModelField, ToolToggle, command_icon, command_info};
use crate::app::{Command, Field, Studio};
use crate::theme::Colors;
use crate::ui::assets::{Icon, icon};
use crate::ui::components::*;
use crate::ui::modifiers::ModParam;
use crate::ui::tokens::*;
use gpui::{
    AnyElement, Context, Div, MouseButton, SharedString, anchored, div, point, prelude::*, px, rgb,
};

/// A labelled HUD field: the label in muted text, then a compact numeric
/// field driven by the shared field machinery (drag, type, Tab, Return).
fn hud_field(
    t: Colors,
    s: &Studio,
    id: &'static str,
    label: &'static str,
    field: Field,
    width: f32,
    cx: &mut Context<Studio>,
) -> Div {
    row()
        .gap(px(SP_1_5))
        .pl(px(SP_1))
        .child(
            div()
                .text_size(px(TEXT_SM))
                .text_color(rgb(t.text_muted))
                .child(label),
        )
        .child(numeric_field(t, s, id, field, FieldMark::None, label, cx).w(px(width)))
}

/// A tool option as a toggle segment showing its keycap unless `compact`.
fn hud_toggle(
    t: Colors,
    toggle: ToolToggle,
    on: bool,
    compact: bool,
    cx: &mut Context<Studio>,
) -> gpui::Stateful<Div> {
    let info = command_info(ModelCommand::Toggle(toggle));
    let (label, detail) = (info.label, info.detail);
    let key = if compact { None } else { info.shortcut };
    let command = Command::Model(ModelCommand::Toggle(toggle));
    let id = SharedString::from(format!("model-toggle-{toggle:?}"));
    let segment = segment(t, id, on, H_MD)
        .px(px(SP_2))
        .gap(px(SP_1_5))
        .text_size(px(TEXT_SM))
        .child(label)
        .when_some(key, |d, key| d.child(keycaps(t, key)));
    let segment = match detail {
        Some(detail) => segment.tooltip(tip_detail(t, label, detail, key)),
        None => segment.tooltip(tip(t, label, key)),
    };
    on_command(segment, command, cx)
}

fn title(t: Colors, glyph: Icon, label: &'static str) -> Div {
    row()
        .gap(px(SP_1_5))
        .pl(px(SP_1_5))
        .pr(px(SP_1))
        .child(icon(glyph, ICON_MD, t.accent_text))
        .child(
            div()
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text))
                .child(label),
        )
}

fn done_cancel(t: Colors, compact: bool, cx: &mut Context<Studio>) -> Div {
    row()
        .gap(px(2.))
        .child(
            command_button(
                t,
                "model-tool-done",
                "Done",
                Some(Icon::Check),
                Command::Model(ModelCommand::ToolDone),
                Tone::Primary,
                cx,
            )
            .when(!compact, |d| d.child(keycaps(t, "Return"))),
        )
        .child(command_icon_button(t, "model-tool-cancel", cx).tooltip(tip(
            t,
            "Cancel",
            Some("Esc"),
        )))
}

fn command_icon_button(
    t: Colors,
    id: &'static str,
    cx: &mut Context<Studio>,
) -> gpui::Stateful<Div> {
    on_command(
        icon_button(t, id, Icon::Close, false, H_MD),
        Command::Model(ModelCommand::ToolCancel),
        cx,
    )
}

/// What More tools folds away, in grid order: named in its tooltip, and
/// counted on its chip. Keep in step with `Studio::model_edit_grid`.
const FOLDED_TOOLS: [&str; 16] = [
    "Subdivide",
    "Triangulate",
    "Flip normals",
    "Normals out",
    "Bridge",
    "Delete",
    "Extrude individual",
    "Spin",
    "Screw",
    "UV",
    "Mark seam",
    "Mark sharp",
    "Select loop",
    "Select ring",
    "Grow selection",
    "Shrink selection",
];

impl Studio {
    /// The running tool's HUD bar for `ui::slots::viewport_dock`.
    pub(crate) fn model_tool_hud(&self, t: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(drag) = self.model.modifiers.width_drag.as_ref() {
            return Some(self.bevel_modifier_hud(t, drag.index as u8, cx));
        }
        let tool = self.model.tool.as_ref()?;
        let width = f32::from(self.bounds.get().size.width);
        let compact = width < 820.;
        let mut bar = hud(t)
            .id("model-tool-hud")
            .items_center()
            .h(px(40.))
            .px(px(SP_1_5))
            .gap(px(SP_1_5))
            .child(title(t, tool.kind.icon(), tool.kind.label()))
            .child(vrule(t, 18.));
        for param in tool.kind.params() {
            let field = Field::Model(ModelField::Tool(*param));
            bar = bar.child(hud_field(
                t,
                self,
                param.id(),
                param.label(),
                field,
                if param.unit() == super::Unit::Count {
                    44.
                } else {
                    72.
                },
                cx,
            ));
        }
        if tool.kind == ToolKind::Knife {
            bar = bar.child(
                div()
                    .px(px(SP_1_5))
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_muted))
                    .tabular()
                    .child(match tool.points.len() {
                        0 => "Click to place points".to_owned(),
                        1 => "1 point".to_owned(),
                        n => format!("{n} points"),
                    }),
            );
        }
        let toggles = tool.kind.toggles();
        if !toggles.is_empty() {
            bar = bar.child(vrule(t, 18.));
            let mut group = row().gap(px(2.));
            for toggle in toggles {
                let on = tool.params.toggle(*toggle);
                group = group.child(hud_toggle(t, *toggle, on, compact, cx));
            }
            bar = bar.child(group);
        }
        bar = bar.child(vrule(t, 18.)).child(done_cancel(t, compact, cx));
        let note = tool.error.clone().or_else(|| {
            tool.preview
                .as_ref()
                .and_then(|p| p.note)
                .map(str::to_owned)
        });
        Some(
            col()
                .items_center()
                .gap(px(SP_1_5))
                .child(bar)
                .when_some(note, |d, note| {
                    d.child(
                        hud(t)
                            .px(px(SP_2))
                            .gap(px(SP_1_5))
                            .text_size(px(TEXT_SM))
                            .text_color(rgb(t.warning))
                            .child(icon(Icon::Warning, ICON_SM, t.warning))
                            .child(note),
                    )
                })
                .into_any_element(),
        )
    }

    /// ⌘B in Object mode: the new Bevel modifier's width and segments.
    fn bevel_modifier_hud(&self, t: Colors, index: u8, cx: &mut Context<Self>) -> AnyElement {
        hud(t)
            .id("bevel-modifier-hud")
            .items_center()
            .h(px(40.))
            .px(px(SP_1_5))
            .gap(px(SP_1_5))
            .child(title(t, Icon::Bevel, "Bevel modifier"))
            .child(vrule(t, 18.))
            .child(hud_field(
                t,
                self,
                "bevel-mod-width",
                "Width",
                Field::Model(ModelField::Modifier(index, ModParam::BevelWidth)),
                72.,
                cx,
            ))
            .child(hud_field(
                t,
                self,
                "bevel-mod-segments",
                "Segments",
                Field::Model(ModelField::Modifier(index, ModParam::BevelSegments)),
                44.,
                cx,
            ))
            .child(div().px(px(SP_1)).child(hint(t, "Wheel", "Segments")))
            .child(vrule(t, 18.))
            .child(done_cancel(t, false, cx))
            .into_any_element()
    }

    /// The bottom-left panel adjusting the last finished tool.
    pub(crate) fn model_adjust_panel(
        &self,
        t: Colors,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if self.model.tool.is_some() {
            return None;
        }
        let last = self.last_op_current()?;
        let kind = last.kind;
        let mut panel = hud(t)
            .id("model-adjust-panel")
            .flex_col()
            .items_stretch()
            .w(px(252.))
            .px(px(SP_2 + 2.))
            .pt(px(SP_1_5))
            .pb(px(SP_2))
            .gap(px(2.))
            .child(
                row()
                    .h(px(H_MD))
                    .gap(px(SP_1_5))
                    .child(icon(kind.icon(), ICON_SM, t.accent_text))
                    .child(
                        div()
                            .font_weight(WEIGHT_SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(kind.label()),
                    )
                    .child(spacer())
                    .child(caption(t, "Adjust").text_color(rgb(t.text_faint))),
            );
        for param in kind.params() {
            panel = panel.child(numeric_row(
                t,
                self,
                param.id(),
                param.label(),
                param.suffix(),
                Field::Model(ModelField::Tool(*param)),
                cx,
            ));
        }
        for toggle in kind.toggles() {
            let info = command_info(ModelCommand::Toggle(*toggle));
            panel = panel.child(switch_row(
                t,
                SharedString::from(format!("adjust-toggle-{toggle:?}")),
                info.label,
                info.detail,
                last.params.toggle(*toggle),
                Command::Model(ModelCommand::Toggle(*toggle)),
                cx,
            ));
        }
        if let Some(error) = last.error.clone() {
            panel = panel.child(
                row()
                    .gap(px(SP_1_5))
                    .pt(px(SP_1))
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.danger))
                    .child(icon(Icon::Error, ICON_SM, t.danger))
                    .child(div().flex_1().min_w(px(0.)).child(error)),
            );
        }
        Some(panel.into_any_element())
    }

    /// Edit sub-toolbar chips beside the select-mode control: proportional
    /// editing with its falloff, and the UV editor. `compact` drops the labels
    /// when the viewport is narrow.
    pub(crate) fn edit_chips(
        &self,
        t: Colors,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !self.mesh_editing() {
            return None;
        }
        let p = self.model.proportional;
        // Beside the UV editor its own header closes it, so the UV chip makes
        // room for the proportional control's name.
        let pane_open = self.uv_editor_visible();
        let named = !compact || pane_open;
        let proportional = on_command(
            button_base(
                t,
                "chip-proportional",
                if p.enabled {
                    Tone::Selected
                } else {
                    Tone::Ghost
                },
                H_MD,
            )
            .px(px(SP_2))
            .gap(px(SP_1_5))
            .child(falloff_glyph(t, p.falloff, p.enabled))
            .when(named, |d| {
                d.child(
                    div()
                        .whitespace_nowrap()
                        .text_color(rgb(if p.enabled { t.text } else { t.text_muted }))
                        .child("Proportional"),
                )
            })
            .tooltip(tip_detail(
                t,
                "Proportional editing",
                "Moves pull nearby vertices along · scroll while moving to resize",
                Some("O"),
            )),
            Command::Model(ModelCommand::ToggleProportional),
            cx,
        );
        // The radius is a real field: drag to scrub, click to type.
        let radius = p.enabled.then(|| {
            numeric_field(
                t,
                self,
                "chip-radius",
                Field::Model(ModelField::Radius),
                FieldMark::None,
                "Proportional radius · scroll while moving to resize",
                cx,
            )
            .w(px(64.))
            .h(px(H_SM))
        });
        let falloff = button_base(t, "chip-falloff", Tone::Ghost, H_MD)
            .w(px(22.))
            .child(icon(Icon::ChevronDown, ICON_SM, t.text_muted))
            .tooltip(tip_detail(
                t,
                format!("Falloff · {}", p.falloff.label()),
                "How strongly proportional editing pulls with distance",
                None,
            ))
            .on_click(cx.listener(|s, _, w, cx| {
                cx.stop_propagation();
                s.execute(Command::Model(ModelCommand::Menu(EditMenu::Falloff)), w, cx);
            }));
        let uv_open = self.model.uv.open;
        let uv = on_command(
            button_base(
                t,
                "chip-uv",
                if uv_open { Tone::Selected } else { Tone::Ghost },
                H_MD,
            )
            .px(px(SP_2))
            .gap(px(SP_1_5))
            .child(icon(
                Icon::Grid,
                ICON_MD,
                if uv_open { t.accent_text } else { t.text_muted },
            ))
            .when(!compact, |d| d.child("UV"))
            .tooltip(command_tip(t, Command::Model(ModelCommand::ToggleUvEditor))),
            Command::Model(ModelCommand::ToggleUvEditor),
            cx,
        );
        Some(
            hud(t)
                .child(
                    row()
                        .gap(px(SP_1))
                        .child(proportional)
                        .children(radius)
                        .child(falloff),
                )
                .when(!pane_open, |d| d.child(vrule(t, 18.)).child(uv)),
        )
    }

    /// The inspector's less used Edit tools and the grow and shrink row,
    /// folded under More tools so the modifier stack stays in view. Folded,
    /// a count chip says how many wait inside and the tooltip names them,
    /// so the header never cuts a list mid-word.
    pub(crate) fn model_edit_grid(&self, t: Colors, cx: &mut Context<Self>) -> Div {
        let open = self.model.more_tools;
        let toggle = row()
            .id("edit-more-tools")
            .h(px(H_SM))
            .gap(px(SP_1_5))
            .px(px(SP_1))
            .ml(px(-SP_1))
            .rounded(px(R_SM))
            .cursor_pointer()
            .text_size(px(TEXT_MD))
            .font_weight(WEIGHT_MEDIUM)
            .text_color(rgb(t.text_muted))
            .hover(move |d| d.bg(rgb(t.control_hover)).text_color(rgb(t.text)))
            .child(icon(
                if open {
                    Icon::ChevronDown
                } else {
                    Icon::ChevronRight
                },
                ICON_SM,
                t.text_faint,
            ))
            .child(
                div()
                    .flex_shrink_0()
                    .child(if open { "Fewer tools" } else { "More tools" }),
            )
            .when(!open, |d| {
                d.child(badge(
                    t,
                    format!("+{}", FOLDED_TOOLS.len()),
                    BadgeTone::Neutral,
                ))
                .tooltip(tip_detail(
                    t,
                    "More tools",
                    FOLDED_TOOLS.join(", "),
                    None,
                ))
            })
            .on_click(cx.listener(|s, _, _, cx| {
                cx.stop_propagation();
                s.model.more_tools = !s.model.more_tools;
                cx.notify();
            }));
        if !open {
            return col().child(toggle);
        }
        let tool = |kind: ToolKind, cx: &mut Context<Self>| -> AnyElement {
            let command = Command::Model(ModelCommand::Tool(kind));
            let info = kind.info();
            on_command(
                button(
                    t,
                    SharedString::from(format!("edit-tool-{kind:?}")),
                    info.label,
                    Some(kind.icon()),
                    Tone::Secondary,
                ),
                command,
                cx,
            )
            .min_w(px(0.))
            .justify_start()
            .px(px(SP_2))
            .tooltip(command_tip(t, command))
            .when_some(info.shortcut, |d, key| {
                d.child(spacer()).child(keycaps(t, key))
            })
            .into_any_element()
        };
        let menu = |id: &'static str,
                    label: &'static str,
                    glyph: Icon,
                    menu: EditMenu,
                    key: &'static str,
                    cx: &mut Context<Self>|
         -> AnyElement {
            let command = Command::Model(ModelCommand::Menu(menu));
            on_command(
                button(t, id, label, Some(glyph), Tone::Secondary),
                command,
                cx,
            )
            .min_w(px(0.))
            .justify_start()
            .px(px(SP_2))
            .tooltip(command_tip(t, command))
            .child(spacer())
            .child(keycaps(t, key))
            .into_any_element()
        };
        let plain = |id: &'static str,
                     label: &'static str,
                     glyph: Option<Icon>,
                     command: Command,
                     cx: &mut Context<Self>|
         -> AnyElement {
            on_command(button(t, id, label, glyph, Tone::Secondary), command, cx)
                .min_w(px(0.))
                .justify_start()
                .px(px(SP_2))
                .tooltip(command_tip(t, command))
                .into_any_element()
        };
        let mark = |id: &'static str,
                    label: &'static str,
                    command: ModelCommand,
                    cx: &mut Context<Self>| {
            plain(
                id,
                label,
                command_icon(command),
                Command::Model(command),
                cx,
            )
        };
        let select = |id: &'static str,
                      label: &'static str,
                      command: ModelCommand,
                      cx: &mut Context<Self>| {
            let command = Command::Model(command);
            on_command(button(t, id, label, None, Tone::Secondary), command, cx)
                .flex_1()
                .min_w(px(0.))
                .px(px(SP_1_5))
                .tooltip(command_tip(t, command))
        };
        col()
            .gap(px(SP_1))
            .child(toggle)
            .child(
                div()
                    .grid()
                    .grid_cols(2)
                    .gap(px(SP_1))
                    .child(plain(
                        "edit-subdivide",
                        "Subdivide",
                        Some(Icon::Subdivide),
                        Command::Subdivide,
                        cx,
                    ))
                    .child(plain(
                        "edit-triangulate",
                        "Triangulate",
                        Some(Icon::Triangulate),
                        Command::Triangulate,
                        cx,
                    ))
                    .child(plain(
                        "edit-flip-normals",
                        "Flip normals",
                        Some(Icon::FlipNormals),
                        Command::FlipNormals,
                        cx,
                    ))
                    .child(plain(
                        "edit-normals-out",
                        "Normals out",
                        Some(Icon::NormalsOutside),
                        Command::RecalculateNormals,
                        cx,
                    ))
                    .child(tool(ToolKind::Bridge, cx))
                    .child(menu(
                        "edit-delete",
                        "Delete",
                        Icon::Delete,
                        EditMenu::Delete,
                        "X",
                        cx,
                    ))
                    .child(tool(ToolKind::ExtrudeIndividual, cx))
                    .child(tool(ToolKind::Spin, cx))
                    .child(tool(ToolKind::Screw, cx))
                    .child(menu("edit-uv", "UV", Icon::Grid, EditMenu::Uv, "U", cx))
                    .child(mark("edit-seam", "Mark seam", ModelCommand::Seam(true), cx))
                    .child(mark(
                        "edit-sharp",
                        "Mark sharp",
                        ModelCommand::Sharp(true),
                        cx,
                    )),
            )
            .child(property_row(
                t,
                "Grow",
                row()
                    .flex_1()
                    .gap(px(SP_1))
                    .child(select("edit-loop", "Loop", ModelCommand::SelectLoop, cx))
                    .child(select("edit-ring", "Ring", ModelCommand::SelectRing, cx))
                    .child(select("edit-more", "More", ModelCommand::SelectMore, cx))
                    .child(select("edit-less", "Less", ModelCommand::SelectLess, cx)),
            ))
    }
}

/// A 16 px thumbnail of a falloff curve.
fn falloff_glyph(t: Colors, falloff: super::Falloff, on: bool) -> impl IntoElement {
    let color = if on { t.accent_text } else { t.text_muted };
    gpui::canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let samples: Vec<gpui::Point<gpui::Pixels>> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.;
                    let weight = if falloff == super::Falloff::Random {
                        // A stable jagged line rather than a fresh random one.
                        (1. - t) * (0.6 + 0.4 * ((i * 7 % 5) as f32 / 4.))
                    } else {
                        falloff.sample(t)
                    };
                    point(
                        gpui::px(x0 + 1. + t * (w - 2.)),
                        gpui::px(y0 + 2. + (1. - weight.clamp(0., 1.)) * (h - 4.)),
                    )
                })
                .collect();
            crate::sketch::overlay::stroke_runs(
                window,
                &[samples],
                1.5,
                crate::sketch::overlay::ink(color, 1.),
            );
        },
    )
    .w(px(ICON_MD))
    .h(px(ICON_MD))
    .flex_shrink_0()
}

/// The open edit menu, floating above everything with its backdrop.
pub(crate) fn floating(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Option<AnyElement> {
    let menu = s.model.menu.as_ref()?;
    let items = menus::items(s, menu);
    let selected = menu.index;
    let kind = menu.kind;
    let search = kind == EditMenu::AddModifier;
    let mut list = col().p(px(SP_1)).gap(px(0.));
    if let Some(title) = kind.title() {
        list = list.child(
            row()
                .h(px(24.))
                .px(px(SP_2))
                .text_size(px(TEXT_SM))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(t.text_muted))
                .child(title),
        );
    }
    if items.is_empty() {
        list = list.child(
            col()
                .items_center()
                .py(px(SP_4))
                .gap(px(2.))
                .child(div().text_color(rgb(t.text)).child(format!(
                    "No modifier matches \u{201c}{}\u{201d}",
                    menu.query
                )))
                .child(caption(t, "Backspace to edit, Esc to close")),
        );
    }
    // A menu whose every row would repeat one glyph shows none: the title
    // already says what the rows do.
    let glyphs: Vec<Option<Icon>> = items
        .iter()
        .filter_map(|item| match item {
            MenuItem::Action { command, .. } => Some(command_icon(*command)),
            _ => None,
        })
        .collect();
    let show_glyphs = glyphs.windows(2).any(|pair| pair[0] != pair[1]);
    let mut number = 0;
    for (index, item) in items.into_iter().enumerate() {
        list = match item {
            MenuItem::Heading(label) => list.child(
                group_label(t, label)
                    .h(px(24.))
                    .px(px(SP_2))
                    .flex_shrink_0()
                    .font_weight(WEIGHT_SEMIBOLD)
                    .text_color(rgb(t.text_muted))
                    .when(index > 0, |d| d.mt(px(SP_1))),
            ),
            MenuItem::Action {
                command,
                label,
                detail,
                shortcut,
                checked,
                danger,
            } => {
                number += 1;
                let active = index == selected;
                let digit = (!search && number <= 9).then(|| format!("{number}"));
                list.child(
                    row()
                        .id(("edit-menu-item", index))
                        .relative()
                        .h(px(if search { 40. } else { 28. }))
                        .flex_shrink_0()
                        .px(px(SP_2))
                        .gap(px(SP_2))
                        .rounded(px(R_SM + 1.))
                        .cursor_pointer()
                        .bg(if active {
                            tint(t.text, if t.dark { 0.075 } else { 0.06 })
                        } else {
                            clear()
                        })
                        .when(active, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top(px(6.))
                                    .bottom(px(6.))
                                    .w(px(2.))
                                    .rounded_full()
                                    .bg(rgb(t.accent)),
                            )
                        })
                        .children(show_glyphs.then(|| {
                            match command_icon(command) {
                                Some(glyph) => icon(
                                    glyph,
                                    ICON_MD,
                                    if danger {
                                        t.danger
                                    } else if active {
                                        t.text
                                    } else {
                                        t.text_muted
                                    },
                                )
                                .into_any_element(),
                                None => div().w(px(ICON_MD)).flex_shrink_0().into_any_element(),
                            }
                        }))
                        .child(
                            col()
                                .flex_1()
                                .min_w(px(0.))
                                .child(
                                    div()
                                        .text_size(px(TEXT_LG))
                                        .text_color(rgb(if danger { t.danger } else { t.text }))
                                        .child(label),
                                )
                                .when_some(detail.filter(|_| search), |d, detail| {
                                    d.child(
                                        div()
                                            .truncate()
                                            .text_size(px(TEXT_SM))
                                            .text_color(rgb(t.text_faint))
                                            .child(detail),
                                    )
                                }),
                        )
                        .when(checked, |d| {
                            d.child(icon(Icon::Check, ICON_SM, t.accent_text))
                        })
                        .when_some(shortcut, |d, key| d.child(keycaps(t, key)))
                        .when_some(digit.filter(|_| shortcut.is_none()), |d, digit| {
                            d.child(
                                div()
                                    .text_size(px(TEXT_SM))
                                    .text_color(rgb(t.text_faint))
                                    .tabular()
                                    .child(digit),
                            )
                        })
                        .on_hover(cx.listener(move |s, hovered, _, cx| {
                            if *hovered
                                && let Some(menu) = s.model.menu.as_mut()
                                && menu.index != index
                            {
                                menu.index = index;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |s, _, w, cx| {
                            cx.stop_propagation();
                            s.model.menu = None;
                            s.execute(Command::Model(command), w, cx);
                        })),
                )
            }
        };
    }
    let search_field = search.then(|| {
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
                    .when(menu.query.is_empty(), |d| {
                        d.child(caret().mr(px(1.))).child(
                            div()
                                .text_color(rgb(t.text_faint))
                                .child("Search modifiers"),
                        )
                    })
                    .when(!menu.query.is_empty(), |d| {
                        d.child(div().text_color(rgb(t.text)).child(menu.query.clone()))
                            .child(caret().ml(px(1.)))
                    }),
            )
    });
    let card = popover(t)
        .id("edit-menu")
        .p(px(0.))
        .w(px(kind.width()))
        .max_h(px(if search { 420. } else { 480. }))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .children(search_field)
        .child(
            div()
                .id("edit-menu-list")
                .flex_1()
                .min_h(px(0.))
                .overflow_y_scroll()
                .child(list),
        )
        .when(search, |d| {
            d.child(
                row()
                    .h(px(30.))
                    .flex_shrink_0()
                    .px(px(SP_3))
                    .gap(px(SP_3))
                    .border_t_1()
                    .border_color(rgb(t.hairline))
                    .bg(rgb(t.raised))
                    .child(hint(t, "↑ ↓", "Choose"))
                    .child(hint(t, "Return", "Add")),
            )
        });
    // Sidebar menus open leftward from the pointer; viewport menus open
    // below and right of it.
    let sidebar = matches!(
        kind,
        EditMenu::AddModifier | EditMenu::Stack | EditMenu::ModifierRow(_)
    );
    let corner = if sidebar {
        gpui::Anchor::TopRight
    } else {
        gpui::Anchor::TopLeft
    };
    let offset = if sidebar { 8. } else { -8. };
    let position = point(px(menu.anchor.x + offset), px(menu.anchor.y + 6.));
    Some(
        div()
            .id("edit-menu-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.model.menu = None;
                    cx.notify();
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|s, _, _, cx| {
                    cx.stop_propagation();
                    s.model.menu = None;
                    cx.notify();
                }),
            )
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .child(
                anchored()
                    .position(position)
                    .anchor(corner)
                    .snap_to_window_with_margin(px(SP_2))
                    .child(card),
            )
            .into_any_element(),
    )
}

impl super::tool::ToolParam {
    /// Element id of the parameter's field.
    pub(crate) fn id(self) -> &'static str {
        use super::tool::ToolParam as P;
        match self {
            P::Cuts => "tool-cuts",
            P::Slide => "tool-slide",
            P::Smoothness => "tool-smoothness",
            P::Width => "tool-width",
            P::Segments => "tool-segments",
            P::Profile => "tool-profile",
            P::Thickness => "tool-thickness",
            P::Depth => "tool-depth",
            P::BridgeCuts => "tool-bridge-cuts",
            P::Twist => "tool-twist",
            P::Distance => "tool-distance",
            P::SpinAngle => "tool-spin-angle",
            P::SpinSteps => "tool-spin-steps",
            P::ScrewTurns => "tool-screw-turns",
            P::ScrewOffset => "tool-screw-rise",
            P::ScrewSteps => "tool-screw-steps",
        }
    }

    pub(crate) fn suffix(self) -> &'static str {
        match self.unit() {
            super::Unit::Length => "m",
            super::Unit::Angle => "°",
            _ => "",
        }
    }
}

#[allow(dead_code)]
fn _phase(_: Phase) {}
