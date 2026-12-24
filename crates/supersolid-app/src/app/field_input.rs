//! Names are typed through the system's text input, so input methods, dead
//! keys and the emoji picker work. The layout's own characters, which other
//! fields take, are Latin letters under a Japanese source and a loose accent
//! for a dead key.
//!
//! Text being composed is part of the field's text from `field_marked` to
//! its end, where the caret always is.
use super::Studio;
use gpui::{
    Bounds, Context, ElementInputHandler, EntityInputHandler, IntoElement, Pixels, Point, Styled,
    UTF16Selection, Window, canvas,
};
use std::ops::Range;

/// The byte offset of a UTF-16 offset in `text`, kept on a character.
fn byte_at(text: &str, utf16: usize) -> usize {
    let mut units = 0;
    for (index, character) in text.char_indices() {
        if units >= utf16 {
            return index;
        }
        units += character.len_utf16();
    }
    text.len()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

impl Studio {
    /// The text of the open field when it is a name rather than a value.
    fn open_name(&self) -> Option<&str> {
        self.active_field
            .as_ref()
            .filter(|(field, _)| field.is_text())
            .map(|(_, text)| text.as_str())
    }

    /// Whether the system sends what is typed next. It does once a frame has
    /// told it about the open field; until then keys are taken directly.
    pub(super) fn system_types_into_field(&self) -> bool {
        self.open_name().is_some() && self.field_input_ready.get()
    }

    /// Tells the system, as part of a frame, that a name is being typed.
    pub(super) fn field_input(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let ready = self.field_input_ready.clone();
        ready.set(false);
        let typing = self.open_name().is_some();
        let focus = self.focus.clone();
        let studio = cx.entity();
        canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                if typing && focus.is_focused(window) {
                    let handler = ElementInputHandler::new(bounds, studio);
                    window.handle_input(&focus, handler, cx);
                    ready.set(true);
                }
            },
        )
        .absolute()
        .size_0()
    }
}

impl EntityInputHandler for Studio {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let text = self.open_name()?;
        let bytes = byte_at(text, range.start)..byte_at(text, range.end.max(range.start));
        *actual = Some(utf16_len(&text[..bytes.start])..utf16_len(&text[..bytes.end]));
        Some(text[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let end = utf16_len(self.open_name()?);
        Some(UTF16Selection {
            range: if self.field_replace { 0 } else { end }..end,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        let text = self.open_name()?;
        let start = text.get(..self.field_marked?)?;
        Some(utf16_len(start)..utf16_len(text))
    }

    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.field_marked = None;
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        input: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_name().is_none() {
            return;
        }
        let marked = self.field_marked.take();
        let Some((_, text)) = self.active_field.as_mut() else {
            return;
        };
        let before = text.clone();
        let mut after = String::new();
        if let Some(range) = range {
            // The accent menu replaces the letter it belongs to.
            after = text.split_off(byte_at(text, range.end.max(range.start)));
            text.truncate(byte_at(text, range.start));
            self.field_replace = false;
        } else if let Some(start) = marked {
            text.truncate(start);
        }
        let kept = text.len();
        self.insert_field_text(input, cx);
        if let Some((_, text)) = self.active_field.as_mut() {
            let refused = text.len() == kept && !input.is_empty();
            if refused && marked.is_none()
                || text.len() + after.len() > crate::text_entry::MAX_BYTES
            {
                *text = before;
            } else {
                text.push_str(&after);
            }
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        input: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.open_name().is_none() {
            return;
        }
        let Some((_, text)) = self.active_field.as_mut() else {
            return;
        };
        let start = match (range, self.field_marked) {
            (Some(range), _) => byte_at(text, range.start),
            (None, Some(start)) => start,
            (None, None) if self.field_replace => 0,
            (None, None) => text.len(),
        };
        if start + input.len() <= crate::text_entry::MAX_BYTES {
            text.truncate(start);
            text.push_str(input);
            self.field_replace = false;
            self.field_marked = (!input.is_empty()).then_some(start);
        }
        cx.notify();
    }

    /// Where the candidate window goes: at the field.
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let field = self.panels.active_field_bounds.get();
        Some(field.map_or(element, |layout| layout.bounds))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
