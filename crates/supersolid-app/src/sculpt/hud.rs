//! Sculpt mode's controls: the brush rail, the top bar (radius, strength,
//! direction, falloff, symmetry), the coarse-mesh banner in the dock, the
//! inspector section, status bar hints and the command metadata.
use super::{SculptCommand, SculptField, grouped};
use crate::app::{Command, Field, Studio};
use crate::platform_shortcut;
use crate::theme::Colors;
use crate::ui::PanelSection;
use crate::ui::assets::{Icon, icon};
use crate::ui::commands::CommandInfo;
use crate::ui::components::*;
use crate::ui::tokens::*;
use gpui::{prelude::*, *};
use supersolid_core::sculpt::{Brush, BrushFalloff, MaskEdit};
use supersolid_render::Matcap;

const TOOL: f32 = H_LG;

/// A face count rounded for reading at a glance: 980, 12.4k, 120k, 1.2M.
fn short_count(n: usize) -> String {
    let n = n as f64;
    if n < 1000. {
        format!("{n:.0}")
    } else if n < 10_000. {
        format!("{:.1}k", n / 1000.)
    } else if n < 1_000_000. {
        format!("{:.0}k", n / 1000.)
    } else {
        format!("{:.1}M", n / 1_000_000.)
    }
}

pub(crate) fn brush_icon(brush: Brush) -> Icon {
    match brush {
        Brush::Draw => Icon::BrushDraw,
        Brush::ClayStrips => Icon::BrushClayStrips,
        Brush::Inflate => Icon::BrushInflate,
        Brush::Smooth => Icon::BrushSmooth,
        Brush::Flatten => Icon::BrushFlatten,
        Brush::Crease => Icon::BrushCrease,
        Brush::Grab => Icon::BrushGrab,
        Brush::Pinch => Icon::BrushPinch,
        Brush::Mask => Icon::BrushMask,
    }
}

fn brush_key(brush: Brush) -> &'static str {
    match brush {
        Brush::Draw => "1",
        Brush::ClayStrips => "2",
        Brush::Inflate => "3",
        Brush::Smooth => "4",
        Brush::Flatten => "5",
        Brush::Crease => "6",
        Brush::Grab => "7",
        Brush::Pinch => "8",
        Brush::Mask => "9",
    }
}

/// One brush in the rail: its glyph with the 1-9 key in the corner, or, in
/// the labelled list, glyph, name and key in a row. The tooltip names the
/// brush and says what it does.
fn rail_brush(
    t: Colors,
    brush: Brush,
    on: bool,
    labelled: bool,
    cx: &mut Context<Studio>,
) -> Stateful<Div> {
    let ink = if on { t.accent_text } else { t.text_muted };
    let key = brush_key(brush);
    let base = div()
        .id(SharedString::from(format!("sculpt-brush-{brush:?}")))
        .relative()
        .flex()
        .items_center()
        .h(px(TOOL))
        .rounded(px(R_MD))
        .cursor_pointer()
        .when(on, |d| d.bg(tint(t.accent, 0.16)))
        .when(!on, |d| d.hover(move |d| d.bg(rgb(t.control_hover))))
        .tooltip(command_tip(t, Command::Sculpt(SculptCommand::Brush(brush))));
    let glyph = icon(brush_icon(brush), ICON_LG, ink);
    let item = if labelled {
        base.px(px(SP_2))
            .gap(px(SP_2))
            .child(glyph)
            .child(
                div()
                    .flex_1()
                    .whitespace_nowrap()
                    .text_size(px(TEXT_MD))
                    .when(on, |d| d.font_weight(WEIGHT_MEDIUM))
                    .text_color(rgb(if on { t.accent_text } else { t.text }))
                    .child(brush.label()),
            )
            .child(keycap(t, key))
    } else {
        // The glyph sits a little up and left, clear of the key.
        base.w(px(TOOL))
            .justify_center()
            .child(div().flex().mb(px(3.)).mr(px(3.)).child(glyph))
            .child(
                div()
                    .absolute()
                    .right(px(3.))
                    .bottom(px(1.))
                    .text_size(px(TEXT_XS - 1.))
                    .line_height(px(TEXT_XS))
                    .font_weight(WEIGHT_MEDIUM)
                    .tabular()
                    .text_color(rgb(if on { t.accent_text } else { t.text_faint }))
                    .child(key),
            )
    };
    on_command(item, Command::Sculpt(SculptCommand::Brush(brush)), cx)
}

/// The left rail while sculpting: one button per brush with its 1-9 key,
/// the mask brush set apart at the end, and a toggle that shows the
/// brushes' names beside their glyphs.
pub(crate) fn rail(t: Colors, s: &Studio, cx: &mut Context<Studio>) -> Div {
    let current = s.sculpt.brush;
    let labelled = s.sculpt.rail_labels;
    let separator = || {
        div()
            .mx(px(SP_1_5))
            .my(px(3.))
            .h(px(1.))
            .bg(rgba(t.hud_border))
    };
    let shaping = Brush::ALL.into_iter().filter(|b| !b.is_mask());
    let mut rail = hud(t)
        .flex_col()
        .items_stretch()
        .when(labelled, |d| d.w(px(156.)));
    for brush in shaping {
        rail = rail.child(rail_brush(t, brush, brush == current, labelled, cx));
    }
    let names = div()
        .id("sculpt-rail-names")
        .flex()
        .items_center()
        .justify_center()
        .h(px(H_XS + 2.))
        .rounded(px(R_SM))
        .cursor_pointer()
        .hover(move |d| d.bg(rgb(t.control_hover)))
        .child(icon(
            if labelled {
                Icon::Collapse
            } else {
                Icon::Expand
            },
            12.,
            t.text_faint,
        ))
        .tooltip(tip(
            t,
            if labelled {
                "Hide brush names"
            } else {
                "Show brush names"
            },
            None,
        ))
        .on_click(cx.listener(|s, _, _, cx| {
            cx.stop_propagation();
            s.sculpt.rail_labels = !s.sculpt.rail_labels;
            cx.notify();
        }));
    rail.child(separator())
        .child(rail_brush(
            t,
            Brush::Mask,
            current == Brush::Mask,
            labelled,
            cx,
        ))
        .child(separator())
        .child(names)
}

/// A falloff curve drawn into an icon-sized box.
fn curve_glyph(t: Colors, falloff: BrushFalloff, on: bool) -> impl IntoElement {
    let color = if on { t.accent_text } else { t.text_muted };
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            let w = f32::from(bounds.size.width);
            let h = f32::from(bounds.size.height);
            let x0 = f32::from(bounds.origin.x);
            let y0 = f32::from(bounds.origin.y);
            let samples: Vec<Point<Pixels>> = (0..=20)
                .map(|i| {
                    let x = i as f32 / 20.0;
                    // The brush profile, centre in the middle of the box.
                    let weight = falloff.weight((x * 2.0 - 1.0).abs());
                    point(
                        px(x0 + 1.0 + x * (w - 2.0)),
                        px(y0 + 2.0 + (1.0 - weight) * (h - 4.0)),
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

/// A matcap swatch: a small ball in the material's colour with a highlight
/// from the upper left, the way the matcap lights a form.
fn matcap_ball(matcap: Matcap, side: f32) -> Div {
    let highlight = side * 0.42;
    div()
        .relative()
        .size(px(side))
        .flex_shrink_0()
        .rounded_full()
        .bg(rgb(matcap.swatch()))
        .border_1()
        .border_color(rgba(0x0000_0040))
        .overflow_hidden()
        .child(
            div()
                .absolute()
                .left(px(side * 0.16))
                .top(px(side * 0.12))
                .size(px(highlight))
                .rounded_full()
                .bg(rgba(0xffff_ff55)),
        )
        .child(
            div()
                .absolute()
                .left(px(side * 0.26))
                .top(px(side * 0.2))
                .size(px(highlight * 0.42))
                .rounded_full()
                .bg(rgba(0xffff_ffaa)),
        )
}

impl Studio {
    /// The top bar beside the rail: radius, strength, direction, falloff,
    /// symmetry and the matcap. In a viewport `width` too narrow for the
    /// labelled bar beside the rail and the view controls, the labels go.
    pub(crate) fn sculpt_chips(
        &self,
        t: Colors,
        width: f32,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        self.sculpt.session.as_ref()?;
        let compact = width < 1150. + if self.sculpt.rail_labels { 124. } else { 0. };
        let settings = self.sculpt.current();
        let brush = self.sculpt.brush;
        let label = |text: &'static str| {
            div()
                .pl(px(SP_1))
                .whitespace_nowrap()
                .text_color(rgb(t.text_muted))
                .child(text)
        };
        let field = |id: &'static str,
                     f: SculptField,
                     tip: &'static str,
                     width: f32,
                     cx: &mut Context<Self>| {
            numeric_field(t, self, id, Field::Sculpt(f), FieldMark::None, tip, cx)
                .w(px(width))
                .h(px(H_SM))
        };
        let radius = row()
            .gap(px(SP_1_5))
            .when(!compact, |d| d.child(label("Radius")))
            .child(field(
                "sculpt-radius",
                SculptField::Radius,
                "Brush radius on screen · F in the viewport",
                44.,
                cx,
            ))
            .child(
                div()
                    .text_size(px(TEXT_SM))
                    .text_color(rgb(t.text_faint))
                    .child("px"),
            );
        let strength = row()
            .gap(px(SP_1_5))
            .when(!compact, |d| d.child(label("Strength")))
            .child(field(
                "sculpt-strength",
                SculptField::Strength,
                "How hard the brush works · ⇧ F in the viewport",
                48.,
                cx,
            ));
        let direction = brush.directions().map(|(add, subtract)| {
            let choice = |id: &'static str,
                          glyph: Icon,
                          name: &'static str,
                          on: bool,
                          value: bool,
                          cx: &mut Context<Self>| {
                on_command(
                    segment(t, id, on, 22.)
                        .w(px(26.))
                        .px(px(0.))
                        .child(icon(
                            glyph,
                            ICON_SM,
                            if on { t.accent_text } else { t.text_muted },
                        ))
                        .tooltip(tip_detail(
                            t,
                            name,
                            if value {
                                platform_shortcut(
                                    "Hold ⌘ while stroking to switch for one stroke",
                                    "Hold Ctrl while stroking to switch for one stroke",
                                )
                            } else {
                                "The brush's main direction"
                            },
                            None,
                        )),
                    Command::Sculpt(SculptCommand::SetSubtract(value)),
                    cx,
                )
            };
            segmented(t)
                .child(choice(
                    "sculpt-add",
                    Icon::Plus,
                    add,
                    !settings.subtract,
                    false,
                    cx,
                ))
                .child(choice(
                    "sculpt-subtract",
                    Icon::Minus,
                    subtract,
                    settings.subtract,
                    true,
                    cx,
                ))
        });
        let open = self.sculpt.falloff_menu;
        let falloff = button_base(
            t,
            "sculpt-falloff",
            if open { Tone::Selected } else { Tone::Ghost },
            H_MD,
        )
        .relative()
        .px(px(SP_1_5))
        .gap(px(SP_1_5))
        .child(curve_glyph(t, settings.falloff, open))
        .when(!compact, |d| {
            d.child(
                div()
                    .whitespace_nowrap()
                    .text_size(px(TEXT_MD))
                    .text_color(rgb(if open { t.accent_text } else { t.text }))
                    .child(settings.falloff.label()),
            )
        })
        .child(icon(Icon::ChevronDown, ICON_SM, t.text_muted))
        .tooltip(tip_detail(
            t,
            format!("{} falloff", settings.falloff.label()),
            "How the brush fades towards its rim",
            None,
        ))
        .on_click(cx.listener(|s, _, w, cx| {
            cx.stop_propagation();
            s.execute(Command::Sculpt(SculptCommand::FalloffMenu), w, cx);
        }))
        .when(open, |d| d.child(falloff_menu(t, settings.falloff, cx)));
        let symmetry = row()
            .gap(px(SP_1))
            .child(
                row()
                    .id("sculpt-symmetry-label")
                    .gap(px(SP_1))
                    .pl(px(SP_1))
                    .child(icon(Icon::FlipDirection, ICON_SM, t.text_muted))
                    .when(!compact, |d| {
                        d.child(
                            div()
                                .whitespace_nowrap()
                                .text_color(rgb(t.text_muted))
                                .child("Mirror"),
                        )
                    })
                    .tooltip(tip_detail(
                        t,
                        "Symmetry",
                        "Mirror strokes across the object's own axes",
                        None,
                    )),
            )
            .child(segmented(t).children((0..3).map(|axis| {
                let on = self.sculpt.symmetry[axis];
                let name = ["X", "Y", "Z"][axis];
                on_command(
                    segment(
                        t,
                        SharedString::from(format!("sculpt-symmetry-{axis}")),
                        on,
                        22.,
                    )
                    .w(px(22.))
                    .px(px(0.))
                    .child(name)
                    .tooltip(tip_detail(
                        t,
                        format!("{name} symmetry"),
                        format!("Mirror strokes across the object's {name} axis"),
                        None,
                    )),
                    Command::Sculpt(SculptCommand::ToggleSymmetry(axis)),
                    cx,
                )
            })));
        let matcap_open = self.sculpt.matcap_menu;
        let matcap = button_base(
            t,
            "sculpt-matcap",
            if matcap_open {
                Tone::Selected
            } else {
                Tone::Ghost
            },
            H_MD,
        )
        .relative()
        .px(px(SP_1_5))
        .gap(px(SP_1))
        .child(matcap_ball(self.sculpt.matcap, 16.))
        .child(icon(Icon::ChevronDown, ICON_SM, t.text_muted))
        .tooltip(tip_detail(
            t,
            format!("{} matcap", self.sculpt.matcap.label()),
            "The studio material the sculpt is shaded with",
            None,
        ))
        .on_click(cx.listener(|s, _, w, cx| {
            cx.stop_propagation();
            s.execute(Command::Sculpt(SculptCommand::MatcapMenu), w, cx);
        }))
        .when(matcap_open, |d| {
            d.child(matcap_menu(t, self.sculpt.matcap, cx))
        });
        Some(
            hud(t)
                .gap(px(SP_1_5))
                .pr(px(SP_1))
                .child(radius)
                .child(strength)
                .child(vrule(t, 18.))
                .children(direction)
                .when(brush.directions().is_some(), |d| d.child(vrule(t, 18.)))
                .child(falloff)
                .child(vrule(t, 18.))
                .child(symmetry)
                .child(vrule(t, 18.))
                .child(matcap),
        )
    }

    /// The dock while sculpting: progress of a remesh, or the coarse-mesh
    /// offer.
    pub(crate) fn sculpt_dock(&self, t: Colors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.sculpt.session.as_ref()?;
        if let Some(busy) = session.busy_label() {
            return Some(
                hud(t)
                    .px(px(SP_3))
                    .h(px(H_LG + 6.))
                    .gap(px(SP_2))
                    .child(icon(Icon::Grid, ICON_MD, t.accent_text))
                    .child(div().text_color(rgb(t.text)).child(busy))
                    .child(caption(t, "Brushes wait until it finishes"))
                    .into_any_element(),
            );
        }
        if !session.is_coarse() || session.stroke.is_some() {
            return None;
        }
        let faces = self.sculpt_remesh_faces();
        Some(
            hud(t)
                .pl(px(SP_3))
                .pr(px(SP_1))
                .h(px(H_LG + 6.))
                .gap(px(SP_2))
                .child(icon(Icon::Info, ICON_MD, t.text_muted))
                .child(
                    div()
                        .text_color(rgb(t.text))
                        .child("This mesh is coarse for sculpting."),
                )
                .child(caption(
                    t,
                    format!("A remesh gives about {} even faces.", grouped(faces)),
                ))
                .child(
                    command_button(
                        t,
                        "sculpt-dock-subdivide",
                        "Subdivide",
                        None,
                        Command::Sculpt(SculptCommand::Subdivide),
                        Tone::Ghost,
                        cx,
                    )
                    .h(px(H_MD)),
                )
                .child(
                    command_button(
                        t,
                        "sculpt-dock-remesh",
                        "Remesh",
                        Some(Icon::Grid),
                        Command::Sculpt(SculptCommand::Remesh),
                        Tone::Primary,
                        cx,
                    )
                    .h(px(H_MD)),
                )
                .into_any_element(),
        )
    }

    /// The inspector's Sculpt section.
    pub(crate) fn sculpt_section(&self, t: Colors, cx: &mut Context<Self>) -> Option<Div> {
        let session = self.sculpt.session.as_ref()?;
        let brush = self.sculpt.brush;
        let settings = self.sculpt.current();
        let header = row()
            .gap(px(SP_2 + 2.))
            .py(px(SP_1))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(32.))
                    .flex_shrink_0()
                    .rounded(px(R_MD))
                    .bg(tint(t.accent, 0.14))
                    .child(icon(brush_icon(brush), ICON_LG, t.accent_text)),
            )
            .child(
                col()
                    .flex_1()
                    .min_w(px(0.))
                    .gap(px(1.))
                    .child(
                        div()
                            .font_weight(WEIGHT_SEMIBOLD)
                            .text_color(rgb(t.text))
                            .child(brush.label()),
                    )
                    .child(
                        div()
                            .text_size(px(TEXT_SM))
                            .line_height(px(15.))
                            .text_color(rgb(t.text_muted))
                            .child(brush.description()),
                    ),
            );
        let segmented_row = |label: &'static str, control: Div| {
            row()
                .min_h(px(ROW_H))
                .gap(px(SP_2))
                .child(
                    div()
                        .w(px(LABEL_W))
                        .flex_shrink_0()
                        .text_color(rgb(t.text_muted))
                        .child(label),
                )
                .child(control)
        };
        let direction = brush.directions().map(|(add, subtract)| {
            let choice = |id: &'static str,
                          name: &'static str,
                          on: bool,
                          value: bool,
                          cx: &mut Context<Self>| {
                on_command(
                    segment(t, id, on, 20.).flex_1().child(name),
                    Command::Sculpt(SculptCommand::SetSubtract(value)),
                    cx,
                )
            };
            segmented_row(
                "Direction",
                segmented(t)
                    .flex_1()
                    .child(choice("sculpt-dir-add", add, !settings.subtract, false, cx))
                    .child(choice(
                        "sculpt-dir-subtract",
                        subtract,
                        settings.subtract,
                        true,
                        cx,
                    )),
            )
        });
        let falloff_name = row()
            .gap(px(SP_2))
            .child(div().w(px(LABEL_W)).flex_shrink_0())
            .child(caption(t, format!("{} falloff", settings.falloff.label())));
        let falloff = segmented_row(
            "Falloff",
            segmented(t)
                .flex_1()
                .children(BrushFalloff::ALL.into_iter().map(|falloff| {
                    let on = falloff == settings.falloff;
                    on_command(
                        segment(
                            t,
                            SharedString::from(format!("sculpt-falloff-{falloff:?}")),
                            on,
                            20.,
                        )
                        .flex_1()
                        .px(px(0.))
                        .child(curve_glyph(t, falloff, on))
                        .tooltip(tip(
                            t,
                            format!("{} falloff", falloff.label()),
                            None,
                        )),
                        Command::Sculpt(SculptCommand::SetFalloff(falloff)),
                        cx,
                    )
                })),
        );
        let symmetry = segmented_row(
            "Symmetry",
            segmented(t).flex_1().children((0..3).map(|axis| {
                let on = self.sculpt.symmetry[axis];
                let name = ["X", "Y", "Z"][axis];
                on_command(
                    segment(t, SharedString::from(format!("sculpt-sym-{axis}")), on, 20.)
                        .flex_1()
                        .child(name),
                    Command::Sculpt(SculptCommand::ToggleSymmetry(axis)),
                    cx,
                )
            })),
        );
        let mask =
            |id: &'static str, label: &'static str, edit: MaskEdit, cx: &mut Context<Self>| {
                command_button(
                    t,
                    id,
                    label,
                    None,
                    Command::Sculpt(SculptCommand::Mask(edit)),
                    Tone::Secondary,
                    cx,
                )
                .flex_1()
                .min_w(px(0.))
            };
        let busy = session.busy.is_some();
        // The mesh now against what a remesh at the voxel size gives: two
        // labelled figures side by side, split by a rule.
        let figure = |label: &'static str, value: String, note: String| {
            col()
                .flex_1()
                .min_w(px(0.))
                .gap(px(1.))
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_muted))
                        .child(label),
                )
                .child(
                    div()
                        .tabular()
                        .font_weight(WEIGHT_MEDIUM)
                        .text_color(rgb(t.text))
                        .child(value),
                )
                .child(
                    div()
                        .text_size(px(TEXT_SM))
                        .text_color(rgb(t.text_faint))
                        .child(note),
                )
        };
        let detail = row()
            .gap(px(SP_3))
            .px(px(SP_2))
            .py(px(SP_1_5))
            .rounded(px(R_MD))
            .bg(rgb(t.sunken))
            .child(figure(
                "Mesh now",
                format!("{} faces", grouped(session.faces)),
                format!("{} vertices", grouped(session.mesh.vertex_count())),
            ))
            .child(vrule(t, 30.))
            .child(figure(
                "Remesh result",
                format!("About {} faces", short_count(self.sculpt_remesh_faces())),
                "at this voxel size".to_owned(),
            ));
        let remesh = col()
            .gap(px(SP_1))
            .child(detail)
            .child(numeric_row(
                t,
                self,
                "sculpt-voxel",
                "Voxel size",
                "m",
                Field::Sculpt(SculptField::VoxelSize),
                cx,
            ))
            .child(
                row()
                    .gap(px(SP_1))
                    .child(
                        command_button(
                            t,
                            "sculpt-remesh",
                            if busy { "Working…" } else { "Remesh" },
                            Some(Icon::Grid),
                            Command::Sculpt(SculptCommand::Remesh),
                            Tone::Secondary,
                            cx,
                        )
                        .flex_1()
                        .when(busy, disabled),
                    )
                    .child(
                        command_button(
                            t,
                            "sculpt-subdivide",
                            "Subdivide",
                            Some(Icon::Subdivide),
                            Command::Sculpt(SculptCommand::Subdivide),
                            Tone::Secondary,
                            cx,
                        )
                        .flex_1()
                        .when(busy, disabled),
                    ),
            );
        let contents = col()
            .gap(px(SP_1))
            .child(header)
            .child(numeric_row(
                t,
                self,
                "sculpt-radius-row",
                "Radius",
                "px",
                Field::Sculpt(SculptField::Radius),
                cx,
            ))
            .child(numeric_row(
                t,
                self,
                "sculpt-strength-row",
                "Strength",
                "",
                Field::Sculpt(SculptField::Strength),
                cx,
            ))
            .children(direction)
            .child(falloff)
            .child(falloff_name)
            .child(numeric_row(
                t,
                self,
                "sculpt-spacing-row",
                "Spacing",
                "%",
                Field::Sculpt(SculptField::Spacing),
                cx,
            ))
            .when(
                !brush.is_mask() && brush != Brush::Smooth && brush != Brush::Grab,
                |d| {
                    d.child(numeric_row(
                        t,
                        self,
                        "sculpt-autosmooth-row",
                        "Auto-smooth",
                        "",
                        Field::Sculpt(SculptField::AutoSmooth),
                        cx,
                    ))
                },
            )
            .child(symmetry)
            .child(switch_row(
                t,
                "sculpt-front-faces",
                "Front faces only",
                Some("Leave surfaces facing away alone"),
                self.sculpt.front_faces_only,
                Command::Sculpt(SculptCommand::ToggleFrontFaces),
                cx,
            ))
            .child(div().h(px(SP_2)))
            .child(
                row()
                    .gap(px(SP_2))
                    .child(
                        div()
                            .text_color(rgb(t.text))
                            .font_weight(WEIGHT_MEDIUM)
                            .child("Mask"),
                    )
                    .child(caption(t, "Dark areas are protected")),
            )
            .child(
                row()
                    .gap(px(SP_1))
                    .child(mask("sculpt-mask-invert", "Invert", MaskEdit::Invert, cx))
                    .child(mask("sculpt-mask-clear", "Clear", MaskEdit::Clear, cx))
                    .child(mask("sculpt-mask-fill", "Fill", MaskEdit::Fill, cx)),
            )
            .child(div().h(px(SP_2)))
            .child(
                row()
                    .gap(px(SP_2))
                    .child(
                        div()
                            .text_color(rgb(t.text))
                            .font_weight(WEIGHT_MEDIUM)
                            .child("Detail"),
                    )
                    .child(caption(t, "Mesh density for brushes")),
            )
            .child(remesh);
        Some(section(
            t,
            self,
            PanelSection::Sculpt,
            "Sculpt",
            Some(brush.label().into()),
            contents,
            cx,
        ))
    }

    /// Status bar hints while sculpting.
    pub(crate) fn sculpt_hints(&self) -> Option<Vec<(&'static str, &'static str)>> {
        let session = self.sculpt.session.as_ref()?;
        if let Some(adjust) = session.adjust {
            return Some(vec![
                (
                    "Move",
                    if adjust.strength {
                        "Strength"
                    } else {
                        "Radius"
                    },
                ),
                ("Click", "Keep"),
                ("Esc", "Cancel"),
            ]);
        }
        let brush = self.sculpt.brush;
        let invert = brush.directions().map(|(add, subtract)| {
            if self.sculpt.current().subtract {
                add
            } else {
                subtract
            }
        });
        let mut hints = vec![(
            "Drag",
            if brush == Brush::Grab {
                "Pull"
            } else {
                "Sculpt"
            },
        )];
        hints.extend(invert.map(|label| (platform_shortcut("⌘", "Ctrl"), label)));
        if brush != Brush::Smooth {
            hints.push(("⇧", "Smooth"));
        }
        hints.extend([
            ("F", "Radius"),
            ("⇧ F", "Strength"),
            ("1–9", "Brushes"),
            ("Ctrl Tab", "Leave"),
        ]);
        Some(hints)
    }
}

/// The falloff list under the top bar's falloff button.
fn falloff_menu(t: Colors, current: BrushFalloff, cx: &mut Context<Studio>) -> impl IntoElement {
    deferred(
        popover(t)
            .absolute()
            .top(px(H_MD + 6.))
            .left(px(-4.))
            .w(px(168.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(group_label(t, "Falloff"))
            .children(BrushFalloff::ALL.into_iter().map(|falloff| {
                let on = falloff == current;
                on_command(
                    row()
                        .id(SharedString::from(format!(
                            "sculpt-falloff-item-{falloff:?}"
                        )))
                        .h(px(H_SM + 2.))
                        .px(px(SP_2))
                        .gap(px(SP_2))
                        .rounded(px(R_SM))
                        .cursor_pointer()
                        .hover(move |d| d.bg(rgb(t.control_hover)))
                        .child(curve_glyph(t, falloff, on))
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgb(if on { t.accent_text } else { t.text }))
                                .child(falloff.label()),
                        )
                        .when(on, |d| d.child(icon(Icon::Check, ICON_SM, t.accent_text))),
                    Command::Sculpt(SculptCommand::SetFalloff(falloff)),
                    cx,
                )
            })),
    )
    .with_priority(2)
}

/// The matcap list under the top bar's matcap button.
fn matcap_menu(t: Colors, current: Matcap, cx: &mut Context<Studio>) -> impl IntoElement {
    deferred(
        popover(t)
            .absolute()
            .top(px(H_MD + 6.))
            .right(px(-4.))
            .w(px(176.))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(group_label(t, "Matcap"))
            .children(Matcap::ALL.into_iter().map(|matcap| {
                let on = matcap == current;
                on_command(
                    row()
                        .id(SharedString::from(format!("sculpt-matcap-item-{matcap:?}")))
                        .h(px(H_MD))
                        .px(px(SP_2))
                        .gap(px(SP_2))
                        .rounded(px(R_SM))
                        .cursor_pointer()
                        .hover(move |d| d.bg(rgb(t.control_hover)))
                        .child(matcap_ball(matcap, 18.))
                        .child(
                            div()
                                .flex_1()
                                .text_color(rgb(if on { t.accent_text } else { t.text }))
                                .child(matcap.label()),
                        )
                        .when(on, |d| d.child(icon(Icon::Check, ICON_SM, t.accent_text))),
                    Command::Sculpt(SculptCommand::SetMatcap(matcap)),
                    cx,
                )
            })),
    )
    .with_priority(2)
}

/// Label, shortcut and explanation of a sculpt command.
pub(crate) fn command_info(command: SculptCommand) -> CommandInfo {
    use SculptCommand as S;
    let info = |label, shortcut, detail| CommandInfo {
        label,
        shortcut,
        detail,
    };
    match command {
        S::Toggle => info(
            "Sculpt mode",
            Some("Ctrl Tab"),
            Some("Shape the selected mesh with brushes, like clay"),
        ),
        S::Exit => info("Leave Sculpt mode", Some("Ctrl Tab"), None),
        S::Brush(brush) => info(
            brush.label(),
            Some(brush_key(brush)),
            Some(brush.description()),
        ),
        S::SetSubtract(false) => info("Main direction", None, None),
        S::SetSubtract(true) => info(
            "Second direction",
            Some(platform_shortcut("⌘", "Ctrl")),
            None,
        ),
        S::ToggleSymmetry(0) => info("X symmetry", None, Some("Mirror strokes across X")),
        S::ToggleSymmetry(1) => info("Y symmetry", None, Some("Mirror strokes across Y")),
        S::ToggleSymmetry(_) => info("Z symmetry", None, Some("Mirror strokes across Z")),
        S::SetFalloff(falloff) => info(falloff.label(), None, None),
        S::FalloffMenu => info("Falloff", None, None),
        S::SetMatcap(matcap) => info(
            match matcap {
                Matcap::Clay => "Clay matcap",
                Matcap::Wax => "Red wax matcap",
                Matcap::Metal => "Metal matcap",
                Matcap::Slate => "Slate matcap",
            },
            None,
            Some("Shade the sculpt with this studio material"),
        ),
        S::MatcapMenu => info("Matcap", None, None),
        S::ToggleFrontFaces => info(
            "Front faces only",
            None,
            Some("Leave surfaces facing away from you alone"),
        ),
        S::Mask(MaskEdit::Invert) => info(
            "Invert mask",
            Some(platform_shortcut("⌘ I", "Ctrl+I")),
            Some("Protect what was free and free what was protected"),
        ),
        S::Mask(MaskEdit::Clear) => info(
            "Clear mask",
            Some(platform_shortcut("⌥ A", "Alt+A")),
            Some("Free the whole mesh for brushes"),
        ),
        S::Mask(MaskEdit::Fill) => info(
            "Mask everything",
            None,
            Some("Protect the whole mesh, then erase where you want to work"),
        ),
        S::Remesh => info(
            "Voxel remesh",
            None,
            Some("Rebuild the mesh as even faces at the voxel size, for detail everywhere"),
        ),
        S::Subdivide => info(
            "Subdivide for sculpting",
            None,
            Some("Four faces for each one, keeping the shape smooth"),
        ),
        S::Radius(true) => info("Larger brush", Some("]"), None),
        S::Radius(false) => info("Smaller brush", Some("["), None),
    }
}

pub(crate) fn command_glyph(command: SculptCommand) -> Option<Icon> {
    use SculptCommand as S;
    Some(match command {
        S::Toggle | S::Exit => Icon::SculptMode,
        S::Brush(brush) => brush_icon(brush),
        S::SetSubtract(false) => Icon::Plus,
        S::SetSubtract(true) => Icon::Minus,
        S::ToggleSymmetry(_) => Icon::FlipDirection,
        S::Mask(MaskEdit::Clear) => Icon::Close,
        S::Mask(_) => Icon::BrushMask,
        S::Remesh => Icon::Grid,
        S::Subdivide => Icon::Subdivide,
        S::SetFalloff(_)
        | S::FalloffMenu
        | S::SetMatcap(_)
        | S::MatcapMenu
        | S::ToggleFrontFaces
        | S::Radius(_) => return None,
    })
}

pub(crate) fn command_keywords(command: SculptCommand) -> &'static str {
    use SculptCommand as S;
    match command {
        S::Toggle | S::Exit => "sculpt clay brush mode zbrush",
        S::Brush(_) => "sculpt brush tool",
        S::Mask(_) => "sculpt mask protect freeze",
        S::Remesh => "sculpt voxel remesh retopology density resolution",
        S::Subdivide => "sculpt subdivide density multires detail",
        S::ToggleSymmetry(_) => "sculpt mirror symmetry",
        S::SetMatcap(_) | S::MatcapMenu => "sculpt matcap material shading clay wax metal slate",
        _ => "sculpt",
    }
}

/// Palette rows: label, shortcut, command.
pub(crate) fn palette_commands() -> Vec<(&'static str, &'static str, Command)> {
    use SculptCommand as S;
    let mut rows = vec![("Sculpt mode", "Ctrl Tab", Command::Sculpt(S::Toggle))];
    for brush in Brush::ALL {
        let label = match brush {
            Brush::Draw => "Draw brush",
            Brush::ClayStrips => "Clay strips brush",
            Brush::Inflate => "Inflate brush",
            Brush::Smooth => "Smooth brush",
            Brush::Flatten => "Flatten brush",
            Brush::Crease => "Crease brush",
            Brush::Grab => "Grab brush",
            Brush::Pinch => "Pinch brush",
            Brush::Mask => "Mask brush",
        };
        rows.push((label, brush_key(brush), Command::Sculpt(S::Brush(brush))));
    }
    for command in [
        S::Mask(MaskEdit::Invert),
        S::Mask(MaskEdit::Clear),
        S::Mask(MaskEdit::Fill),
        S::Remesh,
        S::Subdivide,
        S::ToggleSymmetry(0),
        S::ToggleSymmetry(1),
        S::ToggleSymmetry(2),
        S::ToggleFrontFaces,
        S::SetMatcap(Matcap::Clay),
        S::SetMatcap(Matcap::Wax),
        S::SetMatcap(Matcap::Metal),
        S::SetMatcap(Matcap::Slate),
    ] {
        let info = command_info(command);
        rows.push((
            info.label,
            info.shortcut.unwrap_or(""),
            Command::Sculpt(command),
        ));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::short_count;

    #[test]
    fn face_counts_round_for_reading() {
        assert_eq!(short_count(980), "980");
        assert_eq!(short_count(12_400), "12k");
        assert_eq!(short_count(4_560), "4.6k");
        assert_eq!(short_count(120_241), "120k");
        assert_eq!(short_count(1_240_000), "1.2M");
    }
}
