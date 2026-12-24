//! The box with a question, such as the one about unsaved changes. On the
//! Mac it is AppKit's and hangs on the window as a sheet. A hidden window
//! gets no sheet, so the same words and buttons are drawn inside it, with the
//! keys AppKit gives them, where the script can read and click them.
use gpui::{
    App, AppContext as _, Context, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, PromptButton,
    PromptHandle, PromptLevel, PromptResponse, Render, RenderablePromptHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, WindowAppearance, div, px, rgb, rgba,
};
use serde_json::{Value, json};
use std::cell::RefCell;

thread_local! {
    static OPEN: RefCell<Option<Value>> = const { RefCell::new(None) };
}

struct Alert {
    message: SharedString,
    detail: Option<SharedString>,
    buttons: Vec<PromptButton>,
    focus: FocusHandle,
}

pub(super) fn build(
    _: PromptLevel,
    message: &str,
    detail: Option<&str>,
    buttons: &[PromptButton],
    handle: PromptHandle,
    window: &mut Window,
    cx: &mut App,
) -> RenderablePromptHandle {
    OPEN.set(Some(json!({
        "question": message,
        "buttons": buttons.iter().map(|button| button.label().to_string()).collect::<Vec<_>>(),
        "note": "On a Mac this box is the system's own and looks like it. The one in the picture stands in for it.",
    })));
    let alert = cx.new(|cx| Alert {
        message: message.to_owned().into(),
        detail: detail.map(|detail| detail.to_owned().into()),
        buttons: buttons.to_vec(),
        focus: cx.focus_handle(),
    });
    handle.with_view(alert, window, cx)
}

/// What the open box asks.
pub(super) fn open() -> Option<Value> {
    OPEN.with_borrow(Clone::clone)
}

/// The button that a key presses: Escape cancels, Return is the first button
/// unless that one cancels, and Space presses the focused one, which GPUI
/// makes the last that does not cancel.
fn pressed(buttons: &[PromptButton], key: &str) -> Option<usize> {
    let mut choices = buttons.iter().enumerate();
    match key {
        "escape" => choices.find(|(_, button)| button.is_cancel()),
        "enter" => choices.next().filter(|(_, button)| !button.is_cancel()),
        "space" => choices.rev().find(|(_, button)| !button.is_cancel()),
        _ => None,
    }
    .map(|(index, _)| index)
}

impl Alert {
    fn answer(&mut self, index: usize, cx: &mut Context<Self>) {
        OPEN.set(None);
        cx.emit(PromptResponse(index));
    }
}

impl EventEmitter<PromptResponse> for Alert {}

impl Focusable for Alert {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Alert {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The window behind a sheet gets no keys, even if it asks for them.
        if !self.focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let (panel, line, control, ink) = if dark {
            (0x2c2c2e, 0xffffff26, 0x4a4a4d, 0xf2f2f2)
        } else {
            (0xf4f4f5, 0x00000026, 0xdcdcde, 0x1c1c1e)
        };
        let buttons = self.buttons.iter().enumerate().map(|(index, button)| {
            div()
                .id(index)
                .h(px(28.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(7.0))
                .bg(rgb(control))
                .child(button.label().clone())
                .on_click(cx.listener(move |alert, _, _, cx| {
                    cx.stop_propagation();
                    alert.answer(index, cx);
                }))
        });
        div()
            .size_full()
            .absolute()
            .top_0()
            .left_0()
            .occlude()
            .flex()
            .items_center()
            .justify_center()
            .bg(rgba(0x00000033))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|alert, event: &KeyDownEvent, _, cx| {
                cx.stop_propagation();
                if let Some(index) = pressed(&alert.buttons, &event.keystroke.key) {
                    alert.answer(index, cx);
                }
            }))
            .child(
                div()
                    .w(px(260.0))
                    .p(px(16.0))
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(rgba(line))
                    .bg(rgb(panel))
                    .text_color(rgb(ink))
                    .text_size(px(13.0))
                    .line_height(px(16.0))
                    .text_center()
                    .child(
                        div()
                            .font_weight(FontWeight::BOLD)
                            .child(self.message.clone()),
                    )
                    .children(
                        self.detail
                            .clone()
                            .map(|detail| div().text_size(px(11.0)).pb(px(6.0)).child(detail)),
                    )
                    .children(buttons),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_press_the_buttons_they_press_on_a_mac() {
        let close = ["Cancel", "Discard changes"].map(PromptButton::from);
        assert_eq!(pressed(&close, "escape"), Some(0));
        assert_eq!(pressed(&close, "enter"), None);
        assert_eq!(pressed(&close, "space"), Some(1));
        let save = ["Save", "Don't Save", "Cancel"].map(PromptButton::from);
        assert_eq!(pressed(&save, "enter"), Some(0));
        assert_eq!(pressed(&save, "space"), Some(1));
        assert_eq!(pressed(&save, "escape"), Some(2));
        assert_eq!(pressed(&save, "x"), None);
    }
}
