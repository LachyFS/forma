//! Title bar: document identity, the primary mode switcher, command search
//! and file actions. Empty stretches drag the window.
use super::TITLEBAR_HEIGHT;
use super::assets::{Icon, icon};
use super::components::*;
use super::modes::{MODES, ModeState};
use super::tokens::*;
use crate::app::{Command, Studio};
use crate::platform_shortcut;
use crate::theme::Colors;
use gpui::{prelude::*, *};

/// macOS draws its window controls over the left of the title bar.
const TRAFFIC_LIGHT_RESERVE: f32 = 76.;
/// The width Windows gives each window button.
const WINDOW_BUTTON: f32 = 46.;

/// Whether the title bar leaves room for the macOS window controls. The
/// browser has none, but on a Mac it keeps the same space so the page lines
/// up with the native app.
fn reserve_traffic_lights() -> bool {
    cfg!(target_os = "macos") || (cfg!(target_family = "wasm") && crate::platform::mac_shortcuts())
}

/// Empty title bar space: drags the window and zooms it on double click.
fn drag_region(id: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_1()
        .min_w(px(SP_2))
        .h_full()
        .window_control_area(WindowControlArea::Drag)
        .on_mouse_down(MouseButton::Left, |event, window, _| {
            if cfg!(target_os = "linux") && event.click_count == 1 {
                window.start_window_move();
            }
        })
        .on_click(|event, window, _| {
            if event.click_count() == 2 {
                window.titlebar_double_click();
            }
        })
}

/// Whether the title bar draws the window's own buttons: on Windows, where
/// a transparent title bar hides the system's, and under Linux compositors
/// that leave them to the application.
fn draws_window_buttons(window: &Window) -> bool {
    cfg!(target_os = "windows")
        || cfg!(target_os = "linux")
            && matches!(window.window_decorations(), Decorations::Client { .. })
}

/// Minimise, maximise or restore, and close, at the right edge.
fn window_buttons(t: Colors, window: &Window) -> Div {
    let line = |d: Div| d.border_1().border_color(rgb(t.text));
    let restore = div()
        .relative()
        .size(px(10.))
        .child(line(div()).absolute().top_0().right_0().size(px(8.)))
        .child(
            line(div())
                .absolute()
                .bottom_0()
                .left_0()
                .size(px(8.))
                .bg(rgb(t.surface)),
        );
    let button = |id: &'static str, area, glyph: AnyElement, act: fn(&mut Window, &mut App)| {
        let hover = if area == WindowControlArea::Close {
            t.danger
        } else {
            t.control_hover
        };
        div()
            .id(id)
            .debug_selector(|| id.into())
            .w(px(WINDOW_BUTTON))
            .h_full()
            .flex()
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .occlude()
            .window_control_area(area)
            .hover(move |d| d.bg(rgb(hover)))
            .child(glyph)
            // Windows acts on the areas itself.
            .when(cfg!(not(target_os = "windows")), |d| {
                d.on_click(move |_, window, cx| act(window, cx))
            })
    };
    row()
        .h_full()
        .flex_shrink_0()
        .ml(px(SP_2))
        .child(button(
            "window-minimize",
            WindowControlArea::Min,
            div()
                .w(px(10.))
                .h(px(1.))
                .bg(rgb(t.text))
                .into_any_element(),
            |window, _| window.minimize_window(),
        ))
        .child(button(
            "window-maximize",
            WindowControlArea::Max,
            if window.is_maximized() {
                restore.into_any_element()
            } else {
                line(div()).size(px(10.)).into_any_element()
            },
            |window, _| window.zoom_window(),
        ))
        .child(button(
            "window-close",
            WindowControlArea::Close,
            icon(Icon::Close, ICON_SM, t.text).into_any_element(),
            |window, cx| window.dispatch_action(Box::new(crate::actions::Quit), cx),
        ))
}

fn mode_switcher(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> impl IntoElement {
    segmented(t).children(MODES.iter().map(|mode| {
        let state = (mode.state)(s);
        let active = state == ModeState::Active;
        let ink = if active { t.text } else { t.text_muted };
        let mut segment = segment(
            t,
            SharedString::from(format!("mode-{}", mode.id)),
            active,
            24.,
        )
        .px(px(SP_2 + 2.))
        .child(icon(
            mode.icon,
            ICON_SM,
            if active { t.accent_text } else { ink },
        ))
        .child(mode.label);
        segment = match state {
            ModeState::Active => segment.tooltip(tip_detail(t, mode.label, mode.hint, None)),
            ModeState::Available(command) => on_command(
                segment.tooltip(tip_detail(t, mode.label, mode.hint, mode.shortcut)),
                command,
                cx,
            ),
            ModeState::Unavailable(reason) => disabled(segment)
                .cursor_default()
                .tooltip(tip_detail(t, mode.label, reason, None)),
        };
        segment
    }))
}

/// Opens the command palette. While the palette is open the field rests: the
/// palette's own input has the caret, and two focused inputs read as two
/// places to type.
fn search_field(t: Colors, compact: bool, s: &Studio, cx: &mut Context<Studio>) -> AnyElement {
    let open = s.palette_open && !s.palette_exports_only;
    if compact {
        return command_icon(
            t,
            "commands",
            Icon::Search,
            Command::TogglePalette,
            open,
            H_MD,
            cx,
        )
        .into_any_element();
    }
    on_command(
        row()
            .id("commands")
            .w(px(232.))
            .h(px(H_MD))
            .px(px(SP_2 + 2.))
            .gap(px(SP_2))
            .rounded(px(R_MD))
            .bg(rgb(t.field))
            .border_1()
            .border_color(rgb(if t.dark { t.hairline } else { t.border }))
            .cursor_pointer()
            .hover(move |d| d.bg(rgb(t.field_hover)).border_color(rgb(t.border)))
            .child(icon(Icon::Search, ICON_SM, t.text_faint))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_color(rgb(t.text_faint))
                    .child("Search commands"),
            )
            .child(keycaps(t, platform_shortcut("⌘ K", "Ctrl K")))
            .tooltip(command_tip(t, Command::TogglePalette)),
        Command::TogglePalette,
        cx,
    )
    .into_any_element()
}

/// One-click image export, plus a chevron that lists every export format.
/// With nothing in the scene there is nothing to export, so the pair steps
/// back from the primary accent to a neutral button.
fn export_controls(
    t: Colors,
    compact: bool,
    s: &Studio,
    cx: &mut Context<Studio>,
) -> impl IntoElement {
    let formats_open = s.palette_open && s.palette_exports_only;
    let primary = !s.scene.objects.is_empty();
    let (tone, ink, divider, open_fill) = if primary {
        (
            Tone::Primary,
            t.on_primary,
            t.primary_hover,
            t.primary_hover,
        )
    } else {
        (Tone::Secondary, t.text_muted, t.border, t.control_active)
    };
    row()
        .flex_shrink_0()
        .rounded(px(R_MD))
        .overflow_hidden()
        .child(on_command(
            button_base(t, "export-image", tone, H_MD)
                .px(px(SP_2 + 2.))
                .rounded_r(px(0.))
                .when(!primary, |d| d.border_r_0().text_color(rgb(ink)))
                .font_weight(WEIGHT_MEDIUM)
                .child(icon(Icon::ExportImage, ICON_SM, ink))
                .when(!compact, |d| d.child("Export"))
                .tooltip(command_tip(t, Command::ExportImage)),
            Command::ExportImage,
            cx,
        ))
        .child(div().w(px(1.)).h(px(H_MD)).bg(rgb(divider)))
        .child(
            button_base(t, "export-formats", tone, H_MD)
                .w(px(24.))
                .rounded_l(px(0.))
                .when(!primary, |d| d.border_l_0())
                .when(formats_open, |d| d.bg(rgb(open_fill)))
                .child(icon(Icon::ChevronDown, ICON_SM, ink))
                .tooltip(tip_detail(
                    t,
                    "Export formats",
                    "PNG image, Wavefront OBJ, STL or STEP",
                    None,
                ))
                .on_click(cx.listener(|s, _, window, cx| {
                    cx.stop_propagation();
                    s.execute(Command::TogglePalette, window, cx);
                    if s.palette_open {
                        s.palette_exports_only = true;
                        s.palette_query.clear();
                        s.palette_index = 0;
                    }
                })),
        )
}

pub(super) fn titlebar(
    t: Colors,
    s: &Studio,
    window: &Window,
    cx: &mut Context<Studio>,
) -> AnyElement {
    let buttons = draws_window_buttons(window);
    let taken = if buttons { 3. * WINDOW_BUTTON } else { 0. };
    let compact = f32::from(window.viewport_size().width) - taken < 1240.;
    row()
        .h(px(TITLEBAR_HEIGHT))
        .flex_shrink_0()
        .px(px(SP_2))
        // The close button reaches the corner, where it is easiest to hit.
        .when(buttons, |d| d.pr(px(0.)))
        .bg(rgb(t.surface))
        .border_b_1()
        .border_color(rgb(t.hairline))
        // Left: identity. Equal flex on both sides keeps the switcher centered.
        .child(
            row()
                .flex_1()
                .flex_basis(px(0.))
                .min_w(px(0.))
                .h_full()
                .gap(px(SP_2))
                .when(reserve_traffic_lights(), |d| {
                    d.child(
                        drag_region("titlebar-traffic-lights")
                            .flex_none()
                            .flex_basis(px(TRAFFIC_LIGHT_RESERVE - SP_2)),
                    )
                })
                .child(
                    row()
                        .id("document-title")
                        .min_w(px(0.))
                        .gap(px(SP_1_5))
                        .child(
                            div()
                                .min_w(px(0.))
                                .overflow_hidden()
                                .text_ellipsis()
                                .whitespace_nowrap()
                                .text_size(px(TEXT_LG))
                                .font_weight(WEIGHT_MEDIUM)
                                .text_color(rgb(t.text))
                                .child(s.project_name.clone()),
                        )
                        .when(s.dirty, |d| d.child(dot(t.text_muted, 6.)))
                        .when(s.autosave_problem.is_some(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .whitespace_nowrap()
                                    .text_color(rgb(t.warning))
                                    .child("Not saved in this browser"),
                            )
                        })
                        .tooltip(tip(
                            t,
                            if let Some(problem) = &s.autosave_problem {
                                problem.clone()
                            } else if s.dirty {
                                "Unsaved changes".into()
                            } else {
                                "All changes saved".into()
                            },
                            Some(platform_shortcut("⌘ S", "Ctrl+S")),
                        )),
                )
                .child(drag_region("titlebar-drag-left")),
        )
        .child(mode_switcher(t, s, cx))
        .child(
            row()
                .flex_1()
                .flex_basis(px(0.))
                .min_w(px(0.))
                .h_full()
                .gap(px(SP_1))
                .child(drag_region("titlebar-drag-right"))
                .child(search_field(t, compact, s, cx))
                .child(command_icon(
                    t,
                    "color-theme",
                    Icon::Theme,
                    Command::ToggleTheme,
                    s.theme_picker.is_some(),
                    H_MD,
                    cx,
                ))
                .child(div().mx(px(SP_1)).child(vrule(t, 16.)))
                .child(command_icon(
                    t,
                    "open",
                    Icon::Open,
                    Command::Open,
                    false,
                    H_MD,
                    cx,
                ))
                .child(command_icon(
                    t,
                    "save",
                    Icon::Save,
                    Command::Save,
                    false,
                    H_MD,
                    cx,
                ))
                .child(div().w(px(SP_1)))
                .child(export_controls(t, compact, s, cx)),
        )
        // Beside the flexible sides, which may overflow in a narrow window.
        .when(buttons, |d| d.child(window_buttons(t, window)))
        .into_any_element()
}
