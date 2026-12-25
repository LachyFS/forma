//! The questions the Studio asks with `Window::prompt`, for the browser,
//! which has no dialogs of its own. GPUI's stand-in asks for a system font,
//! and the browser build has none: showing it would end the page.
use super::super::assets::Icon;
use super::super::components::*;
use super::super::tokens::*;
use super::scrim_color;
use crate::app::Studio;
use gpui::{prelude::*, *};

struct Question {
    message: SharedString,
    detail: Option<SharedString>,
    answers: Vec<SharedString>,
    /// The answer Enter gives. It starts on the first, which always leaves
    /// everything as it is; Esc gives that one too.
    chosen: usize,
    focus: FocusHandle,
}

/// Show questions in the window. For `App::set_prompt_builder`.
pub(crate) fn ask_in_window(cx: &mut App) {
    cx.set_prompt_builder(|_, message, detail, answers, handle, window, cx| {
        let question = cx.new(|cx| Question {
            message: message.to_owned().into(),
            detail: detail.map(|detail| detail.to_owned().into()),
            answers: answers
                .iter()
                .map(|answer| answer.label().clone())
                .collect(),
            chosen: 0,
            focus: cx.focus_handle(),
        });
        handle.with_view(question, window, cx)
    });
}

impl Question {
    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let count = self.answers.len();
        let back = event.keystroke.modifiers.shift;
        match event.keystroke.key.as_str() {
            "escape" => cx.emit(PromptResponse(0)),
            "enter" | "space" => cx.emit(PromptResponse(self.chosen)),
            "left" => self.choose((self.chosen + count - 1) % count, cx),
            "tab" if back => self.choose((self.chosen + count - 1) % count, cx),
            "right" | "tab" => self.choose((self.chosen + 1) % count, cx),
            _ => {}
        }
    }

    fn choose(&mut self, answer: usize, cx: &mut Context<Self>) {
        self.chosen = answer;
        cx.notify();
    }
}

impl EventEmitter<PromptResponse> for Question {}

impl Focusable for Question {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Question {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // An agent can act meanwhile, and the Studio takes the keyboard for
        // every command. Every frame draws the question, so taking it back
        // here also works while the page is in the background, which focus
        // events do not. No key may reach what the question covers.
        window.focus(&self.focus, cx);
        let studio = window.root::<Studio>().flatten();
        let Some(t) = studio.map(|studio| studio.read(cx).theme_colors()) else {
            return div().into_any_element();
        };
        let answers = self.answers.iter().enumerate().map(|(answer, label)| {
            let tone = if answer == self.chosen {
                Tone::Primary
            } else {
                Tone::Secondary
            };
            button(t, ("answer", answer), label.clone(), None, tone)
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(PromptResponse(answer))))
        });
        div()
            .absolute()
            .inset_0()
            .occlude()
            .bg(scrim_color(t))
            .flex()
            .items_center()
            .justify_center()
            .text_color(rgb(t.text))
            .text_size(px(TEXT_MD))
            .font_family(FONT_UI)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .child(
                dialog(t)
                    .w(px(420.))
                    .max_w(relative(0.92))
                    .child(dialog_header(
                        t,
                        Some(Icon::Warning),
                        self.message.clone(),
                        self.detail.clone(),
                    ))
                    .child(dialog_footer(t).child(spacer()).children(answers)),
            )
            .into_any_element()
    }
}
