//! Collapsible section for the Material and Render pages and the Light
//! section. It reads like `components::section`, but its open state lives with
//! the page (`PropsUi`), and a section whose effect is off (a lobe at weight
//! 0) reads dimmed while it stays reachable.
use super::assets::Icon;
use super::components::*;
use super::tokens::*;
use crate::app::Studio;
use crate::theme::Colors;
use gpui::{prelude::*, *};

pub(crate) struct Disclosure {
    pub id: &'static str,
    pub title: &'static str,
    pub detail: Option<SharedString>,
    pub open: bool,
    /// The section's effect is off: header and summary read quieter.
    pub dimmed: bool,
}

/// A section header that flips its own open state through `toggle`, and the
/// body `contents` builds only while open.
pub(crate) fn disclosure(
    t: Colors,
    section: Disclosure,
    toggle: impl Fn(&mut Studio) + 'static,
    contents: impl FnOnce(&mut Context<Studio>) -> Div,
    cx: &mut Context<Studio>,
) -> Div {
    let Disclosure {
        id,
        title,
        detail,
        open,
        dimmed,
    } = section;
    let header = row()
        .id(SharedString::from(format!("prop-section-{id}")))
        .h(px(32.))
        .flex_shrink_0()
        .px(px(SP_3))
        .gap(px(SP_1_5))
        .cursor_pointer()
        .group("prop-section-header")
        .child(
            div()
                .flex_1()
                .text_size(px(TEXT_MD))
                .font_weight(WEIGHT_SEMIBOLD)
                .text_color(rgb(if dimmed { t.text_muted } else { t.text }))
                .child(title),
        )
        .when_some(detail, |d, detail| {
            d.child(
                caption(t, detail)
                    .tabular()
                    .when(dimmed, |d| d.text_color(rgb(t.text_faint))),
            )
        })
        .child(
            svg()
                .path(if open {
                    Icon::ChevronDown.path()
                } else {
                    Icon::ChevronRight.path()
                })
                .size(px(ICON_SM))
                .text_color(rgb(t.text_faint))
                .group_hover("prop-section-header", move |d| d.text_color(rgb(t.text))),
        )
        .tooltip(tip(t, if open { "Collapse" } else { "Expand" }, None))
        .on_click(cx.listener(move |s, _, _, cx| {
            cx.stop_propagation();
            toggle(s);
            cx.notify();
        }));
    let body = open.then(|| {
        col()
            .px(px(SP_3))
            .pb(px(SP_3))
            .gap(px(SP_1))
            .child(contents(cx))
    });
    col()
        .flex_shrink_0()
        .border_b_1()
        .border_color(rgb(t.hairline))
        .child(header)
        .children(body)
}
